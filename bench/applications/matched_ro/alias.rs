//! Isolate dynamic read/write aliasing in one fixed-store update.
#![forbid(unsafe_code)]

use std::{
    fs::File,
    hint::black_box,
    io::{Read, Write},
    os::unix::fs::FileTypeExt,
    path::Path,
    time::Instant,
};
use stm::{Backend, Policy};
use stm_backends::TrialSs;

const N: usize = 65;
const CALLS: u32 = 200_000;

stm::stm_module! {
    pub mod tx {
        pub shared { values: [u32; 65] }
        pub transaction update(src: u32, dst: u32) -> u32 {
            let next = read(values[src]) + 1;
            write(values[dst], next);
            next
        }
    }
}

struct Perf {
    ctl: File,
    ack: File,
}

impl Perf {
    fn new(dir: &Path) -> Self {
        let ctl = dir.join("ctl");
        let ack = dir.join("ack");
        assert!(ctl.metadata().unwrap().file_type().is_fifo());
        assert!(ack.metadata().unwrap().file_type().is_fifo());
        Self {
            ctl: File::options().write(true).open(ctl).unwrap(),
            ack: File::open(ack).unwrap(),
        }
    }

    fn send(&mut self, command: &[u8]) {
        self.ctl.write_all(command).unwrap();
        let mut reply = [0; 4];
        self.ack.read_exact(&mut reply[..1]).unwrap();
        // Some versions of perf append a NUL to the first acknowledgement.
        let start = usize::from(command != b"disable\n" || reply[0] != 0);
        self.ack.read_exact(&mut reply[start..]).unwrap();
        assert_eq!(&reply, b"ack\n");
    }
}

#[derive(Default)]
struct Totals {
    commits: u32,
    attempts: u64,
    conflicts: u64,
    sum: u64,
}

#[inline(never)]
fn batch<B: Backend>(
    db: &tx::Stm<B>,
    cx: &mut tx::Context<B, 16, 8>,
    policy: Policy,
    src: u32,
    dst: u32,
    calls: u32,
) -> Totals {
    let mut totals = Totals::default();
    for _ in 0..calls {
        let report = tx::update::bind(db, black_box(src), black_box(dst))
            .unwrap()
            .run(cx, policy);
        totals.attempts += u64::from(report.attempts);
        totals.conflicts += u64::from(report.conflicts);
        if let Ok(next) = report.result {
            totals.commits += 1;
            totals.sum += u64::from(next);
        }
    }
    black_box(totals)
}

fn run<B: Backend>(arm: &str, src: u32, dst: u32, calls: u32, mut perf: Option<Perf>) {
    let db = tx::Stm::<B>::with_initial(tx::Initial { values: [0; N] }).unwrap();
    let mut cx = tx::Context::new();
    let policy = Policy::max_attempts(8).unwrap();
    let start = if let Some(p) = &mut perf {
        p.send(b"enable\n");
        None
    } else {
        Some(Instant::now())
    };
    let Totals {
        commits,
        attempts,
        conflicts,
        sum,
    } = batch(&db, &mut cx, policy, src, dst, calls);
    let elapsed_ns = start.map_or(0, |s| s.elapsed().as_nanos());
    if let Some(p) = &mut perf {
        p.send(b"disable\n");
    }
    assert_eq!(commits, calls);
    let n = u64::from(calls);
    assert_eq!(attempts, n);
    assert_eq!(conflicts, 0);
    assert_eq!(sum, if src == dst { n * (n + 1) / 2 } else { n });
    let values = db.into_values().values;
    let mut expected = [0; N];
    expected[dst as usize] = if src == dst { calls } else { 1 };
    assert_eq!(values, expected);
    println!(
        r#"{{"arm":"{arm}","src":{src},"dst":{dst},"commits":{commits},"attempts":{attempts},"conflicts":{conflicts},"sum":{sum},"values":{values:?},"elapsed_ns":{elapsed_ns}}}"#
    );
}

fn dispatch(arm: &str, src: u32, dst: u32, calls: u32, perf: Option<Perf>) {
    type Ordered = TrialSs<false, false>;
    type Matched = TrialSs<true, false, false, false, false, false, false, true>;
    type Split = TrialSs<true, true, false, true, false, false, false, true>;
    type Pair = TrialSs<true, true, false, true, false, false, false, true, true>;
    match arm {
        "ordered" => run::<Ordered>(arm, src, dst, calls, perf),
        "matched-ro" => run::<Matched>(arm, src, dst, calls, perf),
        "split-ro" => run::<Split>(arm, src, dst, calls, perf),
        "pair-ro" => run::<Pair>(arm, src, dst, calls, perf),
        _ => panic!("unknown arm"),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let arm = args.next().unwrap();
    let src = args.next().unwrap().parse().unwrap();
    let dst = args.next().unwrap().parse().unwrap();
    assert!(src == 0 && matches!(dst, 0 | 1 | 64));
    let perf = args.next().map(|dir| Perf::new(Path::new(&dir)));
    assert!(args.next().is_none());
    dispatch(&arm, src, dst, CALLS, perf);
}

#[test]
fn same_distinct_and_colliding_updates() {
    for arm in ["ordered", "matched-ro", "split-ro", "pair-ro"] {
        for dst in [0, 1, 64] {
            dispatch(arm, 0, dst, 3, None);
        }
    }
}
