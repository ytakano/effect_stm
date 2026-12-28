//! Single-store mixed workload. Each worker completes whole 15:1 cycles.
#![forbid(unsafe_code)]
use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
use std::{
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use stm::{Error, Policy, Report};
use stm_backends::{
    SS_ADAPTIVE, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_REREAD, SS_SELECTIVE, SS_STATIC,
    SsStm,
};

const N: usize = 256;
const PAIRS: usize = N / 2;
const DURATION: Duration = Duration::from_millis(120);

stm::stm_module! {
    pub mod tx {
        pub transaction eight(data: Array<8, u32>) -> u32 {
            read(data[0]) + read(data[1]) + read(data[2]) + read(data[3])
            + read(data[4]) + read(data[5]) + read(data[6]) + read(data[7])
        }
        pub transaction scan(data: Array<256, u32>, n: u32) -> u32 {
            let mut total = 0;
            for i in 0..bounded(n, 256) {
                total = total + read(data[i]);
            }
            total
        }
        pub transaction flip(data: Array<256, u32>, index: u32) -> u32 {
            let right = index + 1;
            let a = read(data[index]);
            let b = read(data[right]);
            write(data[index], b);
            write(data[right], a);
            a
        }
    }
}

fn pin(cpu: usize) {
    let mut mask = CpuSet::new();
    mask.set(cpu);
    sched_setaffinity(None, &mask).unwrap();
    assert!(sched_getaffinity(None).unwrap() == mask && sched_getcpu() == cpu);
}

#[derive(Default)]
struct Counts {
    success: u64,
    limits: u64,
    conflicts: u64,
    attempts: u64,
}

impl Counts {
    fn add(&mut self, report: Report<u32>) -> Option<u32> {
        self.attempts += u64::from(report.attempts);
        self.conflicts += u64::from(report.conflicts);
        match report.result {
            Ok(value) => {
                self.success += 1;
                Some(value)
            }
            Err(Error::RetryLimit { .. }) => {
                assert_eq!((report.attempts, report.conflicts), (8, 8));
                self.limits += 1;
                None
            }
            Err(error) => panic!("unexpected STM error: {error:?}"),
        }
    }

    fn json(&self) -> String {
        format!(
            r#"{{"success":{},"limits":{},"conflicts":{},"attempts":{}}}"#,
            self.success, self.limits, self.conflicts, self.attempts
        )
    }
}

struct Worker {
    start: Instant,
    end: Instant,
    cycles: u64,
    reads: Counts,
    writes: Counts,
    flips: [u64; PAIRS],
    ones: [u64; PAIRS],
}

struct Shared {
    db: tx::Stm<SsStm, N>,
    barrier: Barrier,
    stop: AtomicBool,
}

fn work(shared: &Shared, id: usize, n: usize, cpu: usize) -> Worker {
    pin(cpu);
    let mut cx = tx::Context::<SsStm, N, 2>::new();
    let policy = Policy::max_attempts(8).unwrap();
    let read_policy =
        policy.with_instruction_budget(if n == 8 { tx::eight::K } else { tx::scan::K });
    let write_policy = policy.with_instruction_budget(tx::flip::K);
    let db = &shared.db;
    let mut reads = Counts::default();
    let mut writes = Counts::default();
    let mut flips = [0; PAIRS];
    let mut ones = [0; PAIRS];
    let mut cycles = 0u64;
    let mut bad_read = 0;
    shared.barrier.wait();
    shared.barrier.wait();
    let start = Instant::now();
    loop {
        for _ in 0..15 {
            let report = if n == 8 {
                tx::eight::bind(db, db.values().slice(0).unwrap())
                    .unwrap()
                    .run(&mut cx, read_policy)
            } else {
                tx::scan::bind(db, db.values().slice(0).unwrap(), n as u32)
                    .unwrap()
                    .run(&mut cx, read_policy)
            };
            if let Some(sum) = reads.add(report) {
                bad_read |= sum ^ (n as u32 / 2);
            }
        }
        // A conflict consumes a request but never changes the input schedule.
        let pair = (13 * id + cycles as usize) % (n / 2);
        let report = tx::flip::bind(db, db.values().slice(0).unwrap(), (2 * pair) as u32)
            .unwrap()
            .run(&mut cx, write_policy);
        if let Some(previous) = writes.add(report) {
            flips[pair] += 1;
            ones[pair] += u64::from(previous);
        }
        cycles += 1;
        if shared.stop.load(SeqCst) {
            break;
        }
    }
    let end = Instant::now();
    assert_eq!(bad_read, 0);
    assert_eq!(sched_getcpu(), cpu);
    Worker {
        start,
        end,
        cycles,
        reads,
        writes,
        flips,
        ones,
    }
}

fn measure(n: usize, workers: usize) {
    let initial = std::array::from_fn(|i| u32::from(i % 2 == 0));
    let shared = Shared {
        db: tx::Stm::with_layout(tx::Layout::fixed(initial)).unwrap(),
        barrier: Barrier::new(workers + 1),
        stop: AtomicBool::new(false),
    };
    let (start, results) = thread::scope(|scope| {
        let state = &shared;
        let jobs: Vec<_> = (0..workers)
            .map(|id| scope.spawn(move || work(state, id, n, 2 * (id + 1))))
            .collect();
        shared.barrier.wait();
        let start = Instant::now();
        shared.barrier.wait();
        thread::sleep(DURATION.saturating_sub(start.elapsed()));
        shared.stop.store(true, SeqCst);
        let results: Vec<_> = jobs.into_iter().map(|j| j.join().unwrap()).collect();
        (start, results)
    });
    let elapsed = results
        .iter()
        .map(|w| (w.end - start).as_nanos())
        .max()
        .unwrap();
    let values = shared.db.into_values();
    for pair in 0..PAIRS {
        let flips: u64 = results.iter().map(|w| w.flips[pair]).sum();
        let ones: u64 = results.iter().map(|w| w.ones[pair]).sum();
        assert_eq!(ones, flips.div_ceil(2));
        let odd = (flips % 2) as u32;
        assert_eq!(&values[2 * pair..2 * pair + 2], &[1 - odd, odd]);
    }
    let mut reports = Vec::new();
    for (id, w) in results.iter().enumerate() {
        reports.push(format!(
            r#"{{"cpu":{},"start_ns":{},"end_ns":{},"cycles":{},"reads":{},"writes":{},"flips":{:?},"ones":{:?}}}"#,
            2*(id+1), (w.start-start).as_nanos(), (w.end-start).as_nanos(), w.cycles,
            w.reads.json(), w.writes.json(), w.flips, w.ones
        ));
    }
    println!(
        r#"{{"words":{n},"workers":{workers},"elapsed_ns":{elapsed},"target_ns":{},"ordered":{SS_ORDERED},"position":{SS_POSITION},"static":{SS_STATIC},"adaptive":{SS_ADAPTIVE},"loop_prefetch":{SS_LOOP_PREFETCH},"reread":{SS_REREAD},"selective":{SS_SELECTIVE},"values":{values:?},"reports":[{}]}}"#,
        DURATION.as_nanos(),
        reports.join(",")
    );
}

fn main() {
    pin(0);
    for n in [8, 64, 256, 6] {
        for workers in [1, 7] {
            measure(n, workers);
        }
    }
}

#[test]
fn one_cycle_per_worker_on_the_current_cpu() {
    let cpu = sched_getcpu();
    for n in [8, 64, 256, 6] {
        for workers in [1, 7] {
            let shared = Shared {
                db: tx::Stm::with_layout(tx::Layout::fixed(std::array::from_fn(|i| {
                    u32::from(i % 2 == 0)
                })))
                .unwrap(),
                barrier: Barrier::new(workers),
                stop: AtomicBool::new(true),
            };
            let state = &shared;
            let results = thread::scope(|scope| {
                let jobs: Vec<_> = (0..workers)
                    .map(|id| scope.spawn(move || work(state, id, n, cpu)))
                    .collect();
                jobs.into_iter()
                    .map(|j| j.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let cells = shared.db.into_values();
            for worker in &results {
                assert_eq!(worker.cycles, 1);
                assert_eq!(worker.reads.success + worker.reads.limits, 15);
                assert_eq!(worker.writes.success + worker.writes.limits, 1);
            }
            for i in 0..PAIRS {
                let count = results.iter().map(|w| w.flips[i]).sum::<u64>();
                let odd = (count % 2) as u32;
                assert_eq!(&cells[2 * i..2 * i + 2], &[1 - odd, odd]);
            }
        }
    }
}
