//! Paired host comparison for issue #36. No changes to the fixed benchmark suite.
#![forbid(unsafe_code)]

use std::{
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};
use stm::{
    Backend, Error, Policy,
    dispatch::{Report, SharedError},
};
use stm_backends::{Norec, SsStm, SsStmBase};
use stm_delegation::{Delegation, MultiKeyDelegation, Role, Runtime, SingleKeyDelegation};

const WORKERS: usize = 8;
const COUNT: usize = 20_000;
const LIMIT: u32 = 16;
const REPEATS: usize = 3;

stm::stm_module! {
    pub mod data {
        pub shared {
            hot: u32 = 0,
            a: u32 = 100000, b: u32 = 100000, c: u32 = 0,
        }
        pub transaction increment() -> u32 {
            let next = read(hot) + 1;
            write(hot, next);
            next
        }
        pub transaction observe() -> u32 { read(hot) }
        pub transaction transfer(back: bool) -> u32 {
            let x = read(a);
            let y = read(b);
            if back {
                write(b, y - 1);
                write(a, x + 1);
                return y - 1;
            }
            write(a, x - 1);
            write(b, y + 1);
            x - 1
        }
        pub transaction forward() -> u32 {
            let x = read(a);
            let y = read(b);
            let z = read(c);
            write(a, x + 1);
            write(b, y + 1);
            write(c, z + 1);
            z + 1
        }
        pub transaction reverse() -> u32 {
            let z = read(c);
            let y = read(b);
            let x = read(a);
            write(c, z + 1);
            write(b, y + 1);
            write(a, x + 1);
            z + 1
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Load {
    Hot,
    Transfer,
    Mixed,
    Switch,
    Multi,
}

#[derive(Clone, Copy)]
enum Op {
    Increment,
    Observe,
    Transfer(bool),
    Forward,
    Reverse,
}

fn input(load: Load, worker: usize, i: usize) -> Op {
    let even = (worker + i).is_multiple_of(2);
    match load {
        Load::Hot => Op::Increment,
        Load::Transfer => Op::Transfer(even),
        Load::Mixed if !(worker + i).is_multiple_of(4) => Op::Observe,
        Load::Switch if (COUNT / 3..2 * COUNT / 3).contains(&i) => Op::Observe,
        Load::Mixed | Load::Switch => Op::Increment,
        Load::Multi if even => Op::Forward,
        Load::Multi => Op::Reverse,
    }
}

struct Sample {
    // Each pass times a whole request, a member's wait, or neither.
    ns: Option<u64>,
    report: Report<u32, SharedError>,
    role: Role,
}

struct Trace {
    start: Instant,
    finish: Instant,
    slot: &'static str,
    samples: Vec<Sample>,
}

fn measure<W: Send>(
    load: Load,
    request_clock: bool,
    workers: Vec<(W, &'static str)>,
    run: impl Fn(&mut W, Op) -> (Report<u32, SharedError>, Role, Option<Duration>) + Sync,
) -> Vec<Trace> {
    let gate = &Barrier::new(workers.len());
    let run = &run;
    thread::scope(|scope| {
        let jobs: Vec<_> = workers
            .into_iter()
            .enumerate()
            .map(|(id, (mut w, slot))| {
                scope.spawn(move || {
                    let ops: Vec<_> = (0..COUNT).map(|i| input(load, id, i)).collect();
                    let mut samples = Vec::with_capacity(COUNT);
                    // Touch sample storage before the gate, including the first run.
                    samples.resize_with(COUNT, || Sample {
                        ns: None,
                        report: Report {
                            result: Ok(0),
                            attempts: 0,
                            conflicts: 0,
                        },
                        role: Role::Solo,
                    });
                    std::hint::black_box(&samples);
                    samples.clear();
                    gate.wait();
                    let start = Instant::now();
                    for &op in &ops {
                        let now = request_clock.then(Instant::now);
                        let (report, role, wait) = run(&mut w, op);
                        let ns = now
                            .map(|t| t.elapsed())
                            .or(wait)
                            .map(|duration| duration.as_nanos().try_into().unwrap());
                        samples.push(Sample { ns, report, role });
                    }
                    Trace {
                        start,
                        finish: Instant::now(),
                        slot,
                        samples,
                    }
                })
            })
            .collect();
        jobs.into_iter().map(|job| job.join().unwrap()).collect()
    })
}

// Both paths bind the same typed calls inside the measured interval.
macro_rules! invoke {
    ($db:expr, $op:expr, $call:ident => $body:expr) => {
        match $op {
            Op::Increment => {
                let $call = data::increment::bind($db).unwrap();
                $body
            }
            Op::Observe => {
                let $call = data::observe::bind($db).unwrap();
                $body
            }
            Op::Transfer(back) => {
                let $call = data::transfer::bind($db, back).unwrap();
                $body
            }
            Op::Forward => {
                let $call = data::forward::bind($db).unwrap();
                $body
            }
            Op::Reverse => {
                let $call = data::reverse::bind($db).unwrap();
                $body
            }
        }
    };
}

#[derive(Default)]
struct Storage {
    runtime: usize,
    worker: usize,
    initial: usize,
    registered: usize,
}

fn delegated<B: Backend, D: Delegation>(
    db: &data::Stm<B>,
    load: Load,
    mode: D,
    q: usize,
    request_clock: bool,
) -> (Vec<Trace>, Storage) {
    let runtime = Runtime::builder(db)
        .delegation(mode)
        .max_attempts(LIMIT)
        .max_delegates(q)
        .yield_hook(thread::yield_now)
        .build()
        .unwrap();
    let initial = runtime.allocated_bytes();
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let worker = runtime.worker().unwrap();
            let slot = if worker.id().is_some() {
                "registered"
            } else {
                "overflow"
            };
            (worker, slot)
        })
        .collect();
    let storage = Storage {
        runtime: size_of_val(&runtime),
        worker: size_of_val(&workers[0].0),
        initial,
        registered: runtime.allocated_bytes(),
    };
    (
        measure(load, request_clock, workers, |w, op| {
            let (report, role) = invoke!(db, op, call => w.run_report(call).unwrap());
            #[cfg(feature = "wait-timing")]
            let wait = w.last_reply_wait();
            #[cfg(not(feature = "wait-timing"))]
            let wait = None;
            (report, role, wait)
        }),
        storage,
    )
}

fn direct<B: Backend>(db: &data::Stm<B>, load: Load, request_clock: bool) -> (Vec<Trace>, Storage) {
    let policy = Policy::max_attempts(LIMIT).unwrap();
    let workers = (0..WORKERS)
        .map(|_| (data::Context::<B>::new(), "direct"))
        .collect();
    (
        measure(
            load,
            request_clock,
            workers,
            |cx, op| invoke!(db, op, call => (call.run(cx, policy).into_dispatch(), Role::Solo, None)),
        ),
        Storage {
            worker: size_of::<data::Context<B>>(),
            ..Storage::default()
        },
    )
}

fn jain(rates: &[f64]) -> Option<f64> {
    let squares: f64 = rates.iter().map(|x| x * x).sum();
    (squares > 0.0).then(|| rates.iter().sum::<f64>().powi(2) / (rates.len() as f64 * squares))
}

fn p99(times: &mut [u64]) -> f64 {
    times.sort_unstable();
    let pos = (times.len() - 1) * 99;
    let lo = times[pos / 100];
    let hi = times[pos.div_ceil(100)];
    lo as f64 + (hi - lo) as f64 * (pos % 100) as f64 / 100.0
}

#[derive(Default)]
struct Counts {
    requests: usize,
    successes: usize,
    updates: usize,
    committed: usize,
    attempts: u64,
    conflicts: u64,
    leaders: usize,
    members: usize,
    served: usize,
    times: Vec<u64>,
}

impl Counts {
    fn record(&mut self, sample: &Sample, op: Op) {
        let Sample { report, role, ns } = sample;
        let update = !matches!(op, Op::Observe);
        let ok = report.result.is_ok();
        if !ok {
            assert!(matches!(
                report.result,
                Err(SharedError::Stm(Error::RetryLimit { .. }))
            ));
            assert_eq!(report.attempts, LIMIT);
        }
        assert!((1..=LIMIT).contains(&report.attempts));
        assert_eq!(report.attempts, report.conflicts + u32::from(ok));
        if !update {
            assert_eq!(*role, Role::Solo);
        }
        self.requests += 1;
        if cfg!(feature = "wait-timing") {
            assert_eq!(ns.is_some(), matches!(role, Role::Member(_)));
        }
        if let Some(ns) = ns {
            self.times.push(*ns);
        }
        self.successes += usize::from(ok);
        self.updates += usize::from(update);
        self.committed += usize::from(ok && update);
        self.attempts += u64::from(report.attempts);
        self.conflicts += u64::from(report.conflicts);
        match role {
            Role::Solo => (),
            Role::Leader(turns) => {
                self.leaders += 1;
                self.served += turns
                    .batches()
                    .map(|batch| batch.ids().len() - 1)
                    .sum::<usize>();
            }
            Role::Member(_) => self.members += 1,
        }
    }

    fn print(&mut self, key: &str, ns: u128, fairness: &str, worst: &str) -> f64 {
        let n = self.requests;
        let wait_timing = cfg!(feature = "wait-timing");
        let quantile = if self.times.is_empty() {
            "NA".to_owned()
        } else {
            assert_eq!(self.times.len(), if wait_timing { self.members } else { n });
            format!("{:.2}", p99(&mut self.times))
        };
        let (latency, extra) = if wait_timing {
            ("NA", format!(",{quantile}"))
        } else {
            (quantile.as_str(), String::new())
        };
        let rate = self.successes as f64 * 1e9 / ns as f64;
        println!(
            "{key},{ns},{n},{},{},{},{},{},{},{},{rate:.3},{:.8},{latency},{:.8},{worst},{fairness}{extra}",
            self.successes,
            self.updates,
            self.committed,
            self.attempts,
            self.conflicts,
            self.leaders,
            self.members,
            self.committed as f64 / self.updates as f64,
            (n - self.successes) as f64 / n as f64
        );
        rate
    }
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Direct,
    Single,
    Multi,
}

fn compare<B: Backend>(rep: usize, load: Load, mode: Mode, q: usize, request_clock: bool) {
    let db = data::Stm::<B>::new().unwrap();
    let (traces, storage) = match mode {
        Mode::Direct => direct(&db, load, request_clock),
        Mode::Single => delegated(&db, load, SingleKeyDelegation, q, request_clock),
        Mode::Multi => delegated(&db, load, MultiKeyDelegation, q, request_clock),
    };
    let key = format!(
        "{rep},{},{load:?},{mode:?},{q},{WORKERS},{LIMIT},{},{},{},{},{},{}",
        B::ID,
        size_of_val(&db),
        size_of::<data::Context<B>>(),
        storage.runtime,
        storage.worker,
        storage.initial,
        storage.registered
    );
    let first = traces.iter().map(|t| t.start).min().unwrap();
    let last = traces.iter().map(|t| t.finish).max().unwrap();
    let mut all = Counts::default();
    let mut rates = Vec::new();
    let mut worst = 0usize;
    let (mut hot, mut a, mut b, mut c) = (0, 100000, 100000, 0);
    for (id, trace) in traces.into_iter().enumerate() {
        let mut worker = Counts::default();
        assert_eq!(trace.samples.len(), COUNT);
        for (i, sample) in trace.samples.iter().enumerate() {
            let op = input(load, id, i);
            worker.record(sample, op);
            all.record(sample, op);
            if sample.report.result.is_ok() {
                match op {
                    Op::Observe => (),
                    Op::Increment => hot += 1,
                    Op::Transfer(true) => {
                        b -= 1;
                        a += 1;
                    }
                    Op::Transfer(false) => {
                        a -= 1;
                        b += 1;
                    }
                    Op::Forward | Op::Reverse => {
                        a += 1;
                        b += 1;
                        c += 1;
                    }
                }
            }
        }
        if trace.slot != "registered" {
            assert_eq!(worker.leaders + worker.members, 0);
        }
        worst = worst.max(COUNT - worker.successes);
        let wall = (trace.finish - first).as_nanos();
        rates.push(worker.print(&format!("{key},{id},{}", trace.slot), wall, "NA", "NA"));
    }
    let values = db.into_values();
    assert_eq!((values.hot, values.a, values.b, values.c), (hot, a, b, c));
    assert_eq!(all.members, all.served);
    let fairness = jain(&rates).map_or_else(|| "NA".to_owned(), |x| format!("{x:.8}"));
    let worst = format!("{:.8}", worst as f64 / COUNT as f64);
    all.print(
        &format!("{key},all,all"),
        (last - first).as_nanos(),
        &fairness,
        &worst,
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let request_clock = match (args.next().as_deref(), args.next()) {
        (None, None) => !cfg!(feature = "wait-timing"),
        (Some("--no-request-clock"), None) if !cfg!(feature = "wait-timing") => false,
        _ => {
            eprintln!("usage: compare [--no-request-clock], or compare with feature wait-timing");
            std::process::exit(2);
        }
    };
    let extra = if cfg!(feature = "wait-timing") {
        ",reply_wait_p99_ns"
    } else {
        ""
    };
    println!(
        "repeat,backend,load,mode,capacity,workers,limit,store_bytes,context_bytes,runtime_bytes,worker_bytes,initial_heap_bytes,registered_heap_bytes,worker,slot,wall_ns,requests,successes,updates,committed_updates,attempts,conflicts,leaders,members,success_per_s,update_success,p99_ns,limit_rate,worst_limit_rate,jain{extra}"
    );
    for rep in 0..REPEATS {
        for load in [
            Load::Hot,
            Load::Transfer,
            Load::Mixed,
            Load::Switch,
            Load::Multi,
        ] {
            let mut modes = [Mode::Direct, Mode::Single, Mode::Multi];
            modes.rotate_left(rep % 3);
            for mode in modes {
                for q in [255, 2] {
                    if q == 2 && (!matches!(load, Load::Hot) || matches!(mode, Mode::Direct)) {
                        continue;
                    }
                    compare::<SsStmBase>(rep, load, mode, q, request_clock);
                    compare::<SsStm>(rep, load, mode, q, request_clock);
                    compare::<Norec>(rep, load, mode, q, request_clock);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_and_fairness() {
        assert_eq!(p99(&mut [100, 0]), 99.0);
        assert_eq!(p99(&mut [9]), 9.0);
        assert_eq!(jain(&[0.0, 0.0]), None);
        assert_eq!(jain(&[0.0, 2.0]), Some(0.5));
        assert_eq!(jain(&[1.5; WORKERS]), Some(1.0));
    }
}
