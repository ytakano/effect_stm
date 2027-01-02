//! Short host comparison. Timings and diagnostic counts use separate runs.
#![forbid(unsafe_code)]

use serde_json::json;
use std::{sync::Barrier, thread, time::Instant};
use stm::{
    Policy,
    containers::Failure,
    spi::{SegmentedBackend, VersionGroups},
};
use stm_backends::{GroupedSsStm, GroupedSsStmWithCounters, SsStm, SsStmWithCounters};
use stm_host::Host;

stm::stm_module! {
    pub mod graph {
        pub struct Site { state:u32, peer:u32, wide:u64 }
        pub shared { #[growable(initial=3)] blocks: Deque<[Site; 17], 3> }
        pub transaction push()->u32 {
            blocks.push_back([Site { state:0, peer:0, wide:0u64 };17]);
            blocks.len()
        }
        pub transaction pop()->u32 { blocks.pop_back(); blocks.len() }
        pub transaction set(b:u32,j:u32,second:bool,v:u32)->u32 {
            if second { write(blocks[b][j].state, v); return v; }
            write(blocks[b][j].peer, v);
            v
        }
        pub transaction inc(b:u32,j:u32,second:bool)->u32 {
            if second {
                let v=read(blocks[b][j].state)+1;
                write(blocks[b][j].state,v);
                return v;
            }
            let n=read(blocks[b][j].peer)+1;
            write(blocks[b][j].peer,n);
            n
        }
        pub transaction wide(b:u32,j:u32)->u32 {
            let n=read(blocks[b][j].wide)+1u64;
            write(blocks[b][j].wide,n);
            cast::<u32>(n)
        }
        pub transaction whole(b:u32,j:u32)->u32 {
            local { tmp:[Site;17]=[Site {state:0,peer:0,wide:0u64};17] }
            tmp.copy_from(read(blocks[b]));
            let old=tmp.get(j);
            tmp.set(j, Site { state:old.state, peer:old.peer+1, wide:old.wide });
            write(blocks[b],tmp.to_array());
            old.peer+1
        }
    }
}

use graph::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Work {
    Set,
    Inc,
    Wide,
    Whole,
    Resize,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Field,
    Site,
    Hot,
    Block,
}

struct Sample {
    start: Instant,
    end: Instant,
    ok: u64,
    attempts: u64,
    reasons: [u64; 5],
    details: Option<stm::spi::SpecializationDetails>,
    counts: Option<stm::Counters>,
    last: u32,
}

// Replay the resizing worker in isolation. Every distinct written cell
// (or representative) then contributes exactly one successful lock CAS.
fn resize_profile<B: SegmentedBackend>(rounds: u32, p: Policy) -> (u64, u64) {
    let builder = Stm::<B>::hosted(Host);
    let bytes = builder.maximum_bytes().unwrap();
    let db = builder.budget(bytes).new().unwrap();
    let mut ctx = Context::<B>::new();
    for n in 1..=2 {
        assert_eq!(push::bind(&db).unwrap().run(&mut ctx, p).result, Ok(n));
    }
    ctx.take_counters();
    for k in 1..=rounds {
        if k % 2 == 1 {
            assert_eq!(push::bind(&db).unwrap().run(&mut ctx, p).result, Ok(3));
        } else {
            assert_eq!(pop::bind(&db).unwrap().run(&mut ctx, p).result, Ok(2));
        }
    }
    let details = ctx.specialization_details().unwrap();
    assert_eq!(details.attempts, u64::from(rounds));
    (
        details.read_registrations,
        ctx.take_counters().unwrap().cas_attempts.unwrap(),
    )
}

fn run<B: SegmentedBackend>(
    work: Work,
    target: Target,
    workers: usize,
    rounds: u32,
    diagnostic: bool,
    trial: u32,
) {
    let p = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let builder = Stm::<B>::hosted(Host);
    let bytes = builder.maximum_bytes().unwrap();
    let db = builder.budget(bytes).new().unwrap();
    let mut setup = Context::<B>::new();
    for n in 1..=2 {
        assert_eq!(push::bind(&db).unwrap().run(&mut setup, p).result, Ok(n));
    }
    let ready = Barrier::new(workers);
    let results = thread::scope(|scope| {
        let tasks = (0..workers)
            .map(|id| {
                let db = &db;
                let ready = &ready;
                scope.spawn(move || {
                    let mut ctx = Context::<B>::new();
                    let mut ok = 0u64;
                    let mut attempts = 0u64;
                    let mut reasons = [0u64; 5];
                    let b = u32::from(target == Target::Block && id == 1);
                    let j = u32::from(target == Target::Site && id == 1);
                    let second = target == Target::Field && id == 1;
                    let mut last = 0;
                    ready.wait();
                    let start = Instant::now();
                    for k in 1..=rounds {
                        let result = match work {
                            Work::Set => set::bind(db, b, j, second, k).unwrap().run(&mut ctx, p),
                            Work::Resize if id == 1 => {
                                if k % 2 == 0 {
                                    pop::bind(db).unwrap().run(&mut ctx, p)
                                } else {
                                    push::bind(db).unwrap().run(&mut ctx, p)
                                }
                            }
                            Work::Inc | Work::Resize => {
                                inc::bind(db, b, j, second).unwrap().run(&mut ctx, p)
                            }
                            Work::Wide => wide::bind(db, b, j).unwrap().run(&mut ctx, p),
                            Work::Whole => whole::bind(db, b, j).unwrap().run(&mut ctx, p),
                        };
                        attempts += u64::from(result.attempts);
                        for (sum, n) in reasons.iter_mut().zip(result.reasons) {
                            *sum += u64::from(n);
                        }
                        match result.result {
                            Ok(_) => {
                                ok += 1;
                                last = k;
                            }
                            Err(Failure::RetryLimit { .. }) if work != Work::Resize || id == 0 => {}
                            err => panic!("unexpected result: {err:?}"),
                        }
                    }
                    let end = Instant::now();
                    Sample {
                        start,
                        end,
                        ok,
                        attempts,
                        reasons,
                        details: ctx.specialization_details(),
                        counts: ctx.take_counters(),
                        last,
                    }
                })
            })
            .collect::<Vec<_>>();
        tasks
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    let elapsed = results.iter().map(|r| r.end).max().unwrap()
        - results.iter().map(|r| r.start).min().unwrap();
    let mut ok = 0;
    let mut attempts = 0;
    let mut reasons = [0u64; 5];
    let (mut reads, mut rechecks, mut cas) = (0, 0, 0);
    for r in &results {
        ok += r.ok;
        attempts += r.attempts;
        for (sum, count) in reasons.iter_mut().zip(r.reasons) {
            *sum += count;
        }
        if diagnostic {
            reads += r.details.unwrap().read_registrations;
            rechecks += r.details.unwrap().rechecked_versions;
            cas += r.counts.unwrap().cas_attempts.unwrap();
        }
    }
    assert_eq!(attempts, ok + reasons.iter().sum::<u64>());
    let image = db.into_values().unwrap();
    assert_eq!(image.blocks().len(), 2);
    for (b, block) in image.blocks().enumerate() {
        for (j, site) in block.iter().enumerate() {
            let mut expected = Site {
                state: 0,
                peer: 0,
                wide: 0,
            };
            for (id, r) in results.iter().enumerate() {
                if (work == Work::Resize && id == 1)
                    || b != usize::from(target == Target::Block && id == 1)
                    || j != usize::from(target == Target::Site && id == 1)
                {
                    continue;
                }
                let field = if target == Target::Field && id == 1 {
                    &mut expected.state
                } else {
                    &mut expected.peer
                };
                match work {
                    Work::Set if target == Target::Hot => {
                        // Either worker may have committed the last overwrite.
                        assert!(results.iter().any(|r| r.last != 0 && r.last == site.peer));
                        *field = site.peer;
                    }
                    Work::Set => *field = r.last,
                    Work::Wide => expected.wide += r.ok,
                    _ => *field += u32::try_from(r.ok).unwrap(),
                }
            }
            assert_eq!(*site, expected);
        }
    }
    let bounds = match work {
        Work::Set => (set::READ_BOUND, set::WRITE_BOUND),
        Work::Inc => (inc::READ_BOUND, inc::WRITE_BOUND),
        Work::Wide => (wide::READ_BOUND, wide::WRITE_BOUND),
        Work::Whole => (whole::READ_BOUND, whole::WRITE_BOUND),
        Work::Resize => (READ_BOUND as u32, WRITE_BOUND as u32),
    };
    // Successful indexed updates have a fixed footprint. Check it against
    // the diagnostic runs without contention before reporting the totals.
    let grouped = B::ID.contains("grouped");
    let (read_log, write_log, representatives) = match work {
        Work::Set => (7 * ok, ok, ok),
        Work::Inc => (8 * ok, ok, ok),
        Work::Wide => (9 * ok, 2 * ok, ok),
        Work::Whole => (75 * ok, 68 * ok, 51 * ok),
        Work::Resize => {
            assert_eq!(results[1].ok, u64::from(rounds));
            let n = results[0].ok;
            let (r, w) = resize_profile::<SsStmWithCounters>(rounds, p);
            let (rg, g) = resize_profile::<GroupedSsStmWithCounters<__VersionGroups>>(rounds, p);
            assert_eq!(r, rg);
            (8 * n + r, n + w, n + g)
        }
    };
    let locks = if grouped { representatives } else { write_log };
    if diagnostic {
        assert!(reads >= read_log && cas >= locks);
        if attempts == ok {
            assert_eq!((reads, cas), (read_log, locks));
        }
    }
    if workers == 1 {
        assert_eq!(ok, u64::from(rounds));
    }
    println!(
        "{}",
        json!({
            "trial": trial, "engine": B::ID,
            "work": format!("{work:?}"), "target": format!("{target:?}"),
            "workers": workers, "rounds": rounds, "bounds": bounds,
            "success": ok, "attempts": attempts, "conflicts": reasons,
            "exhausted": u64::from(rounds) * workers as u64 - ok,
            "worker_success": results.iter().map(|r| r.ok).collect::<Vec<_>>(),
            "derived_committed": {
                "reads": read_log, "writes": write_log, "representatives": locks
            },
            "diagnostic": diagnostic.then_some(json!({
                "cas": cas, "rechecked": rechecks, "reads": reads
            })),
            "elapsed_ns": (!diagnostic).then_some(elapsed.as_nanos()),
            "success_per_sec": (!diagnostic).then(|| (ok as f64 / elapsed.as_secs_f64()).round() as u64)
        })
    );
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--stack") {
        return stack::probe();
    }
    let heads = __VersionGroups::NODE_HEADS;
    assert_eq!(&heads[5..9], &[5, 6, 7, 7]);
    for trial in 1..=3 {
        for n in [1, 2] {
            for target in [Target::Hot, Target::Field, Target::Site, Target::Block] {
                if n == 1 && target != Target::Hot {
                    continue;
                }
                for work in [Work::Set, Work::Inc, Work::Wide, Work::Whole, Work::Resize] {
                    if target == Target::Field && !matches!(work, Work::Set | Work::Inc) {
                        continue;
                    }
                    if work == Work::Resize && (n != 2 || target != Target::Hot) {
                        continue;
                    }
                    let count = if matches!(work, Work::Whole | Work::Resize) {
                        512
                    } else {
                        16_384
                    };
                    run::<SsStm>(work, target, n, count, false, trial);
                    run::<GroupedSsStm<__VersionGroups>>(work, target, n, count, false, trial);
                    run::<SsStmWithCounters>(work, target, n, count, true, trial);
                    run::<GroupedSsStmWithCounters<__VersionGroups>>(
                        work, target, n, count, true, trial,
                    );
                }
            }
        }
    }
}

// Keep the stack probe separate from the concurrent fixture and its timings.
mod stack {
    use super::{Host, Policy, SsStm};
    use std::hint::black_box;
    stm::stm_module! {
        pub mod large {
            pub struct Site { state:u32, peer:u32 }
            pub shared { #[growable(initial=4)] blocks: Deque<[Site;256],4096> }
            pub transaction append(site:Site)->u32 {
                blocks.push_back([site;256]);
                blocks.len()
            }
            pub transaction connect(i:u32,j:u32)->bool {
                write(blocks[i/256][i%256].peer,j);
                write(blocks[j/256][j%256].peer,i);
                true
            }
        }
    }

    #[inline(never)]
    fn marker() {
        black_box(());
    }
    #[inline(never)]
    fn warm() {
        black_box(&mut [0u8; 2 * 1024 * 1024]);
    }
    #[inline(never)]
    pub fn probe() {
        use large::*;
        warm();
        let p = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        let builder = Stm::<SsStm>::hosted(Host);
        let bytes = builder.maximum_bytes().unwrap();
        println!(
            "initial={} maximum={} context={} connect={} K={} R={} W={} temp={}",
            builder.initial_bytes().unwrap(),
            bytes,
            size_of::<Context<SsStm>>(),
            size_of::<Context<SsStm, 13, 2>>(),
            connect::K,
            connect::READ_BOUND,
            connect::WRITE_BOUND,
            connect::TEMP_WORDS
        );
        marker();
        let db = black_box(builder.budget(bytes).new().unwrap());
        let store_bytes = size_of_val(&db);
        marker();
        let mut cx = Context::<SsStm>::new();
        for n in 1..=2 {
            assert_eq!(
                append::bind(&db, Site { state: n, peer: 0 })
                    .unwrap()
                    .run(&mut cx, p)
                    .result,
                Ok(n)
            );
        }
        marker();
        assert_eq!(
            connect::bind(&db, black_box(255), 256)
                .unwrap()
                .run(&mut cx, p)
                .result,
            Ok(true)
        );
        marker();
        let mut small = Context::<SsStm, 13, 2>::new();
        assert_eq!(
            connect::bind(&db, black_box(255), 256)
                .unwrap()
                .run(&mut small, p)
                .result,
            Ok(true)
        );
        marker();
        let values = black_box(db.into_values().unwrap());
        marker();
        println!("store={store_bytes} bytes");
        let mut iter = values.blocks();
        assert_eq!(iter.next().unwrap()[255].peer, 256);
        assert_eq!(iter.next().unwrap()[0].peer, 255);
    }
}
