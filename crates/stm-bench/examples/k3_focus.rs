//! Compare direct execution and two K3 participation rules on the bank DSL.
#![forbid(unsafe_code)]

use std::{
    ffi::OsString,
    sync::{Barrier, Mutex},
    thread,
    time::{Duration, Instant},
};
use stm::{Backend, Error, Policy, Report};
use stm_backends::{Norec, SsStmDouble};
use stm_k3::{Adapter, K3, Role, Selector};
use stm_workloads::explicit::bank;
use verify::{Stats, verify};

#[cfg(test)]
#[path = "k3_focus/tests.rs"]
mod tests;
#[path = "k3_focus/verify.rs"]
mod verify;

const N: usize = 1024;
const INITIAL: u32 = 100_000;
const HOT: usize = 768;
const STRIDE: usize = 32;
const Q: usize = 4096;
const WARMUP: usize = 256;
const _: () = assert!(7 * Q < INITIAL as usize && stm_k3::MAX_WORKERS * STRIDE <= HOT);

fn initial() -> [u32; N] {
    let mut image = [INITIAL; N];
    for i in 1..8 {
        image[HOT + i] += i as u32;
    }
    image
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Request {
    Read,
    Increment,
    Transfer { from: usize, amount: u32 },
}

impl Request {
    fn write_bound(self) -> u32 {
        match self {
            Self::Read => bank::read8::WRITE_BOUND,
            Self::Increment => bank::increment::WRITE_BOUND,
            Self::Transfer { .. } => bank::transfer::WRITE_BOUND,
        }
    }
}

struct Bank<B: Backend>(bank::Stm<B, N>);

impl<B: Backend> Bank<B> {
    fn new(image: [u32; N]) -> Self {
        Self(bank::Stm::<B>::with_layout(bank::Layout::fixed(image)).unwrap())
    }
}

impl<B: Backend> Adapter for Bank<B> {
    type Context = bank::Context<B, 8, 8>;
    type Request = Request;
    type Output = u32;

    fn key(&self, request: Request) -> Option<usize> {
        (request.write_bound() > 0).then_some(HOT)
    }

    fn run(&self, cx: &mut Self::Context, request: Request, policy: Policy) -> Report<u32> {
        let db = &self.0;
        let var = |i| db.values().at(i).unwrap();
        match request {
            Request::Read => bank::read8::bind(
                db,
                var(HOT),
                var(HOT + 1),
                var(HOT + 2),
                var(HOT + 3),
                var(HOT + 4),
                var(HOT + 5),
                var(HOT + 6),
                var(HOT + 7),
            )
            .unwrap()
            .run(cx, policy),
            Request::Increment => bank::increment::bind(db, var(HOT)).unwrap().run(cx, policy),
            Request::Transfer { from, amount } => {
                bank::transfer::bind(db, var(from), var(HOT), amount)
                    .unwrap()
                    .run(cx, policy)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Load {
    Hot,
    Transfer,
    Mix25,
    Mix50,
    Mix75,
    Mix87,
    Switch,
}

const LOADS: [(Load, &str); 7] = [
    (Load::Hot, "hot"),
    (Load::Transfer, "transfer"),
    (Load::Mix25, "mix25"),
    (Load::Mix50, "mix50"),
    (Load::Mix75, "mix75"),
    (Load::Mix87, "mix87"),
    (Load::Switch, "switch"),
];

fn inputs(load: Load, workers: usize, round: usize, q: usize) -> Vec<Vec<Request>> {
    assert!((1..=stm_k3::MAX_WORKERS).contains(&workers) && (1..=Q).contains(&q));
    (0..workers)
        .map(|id| {
            (0..q)
                .map(|i| match load {
                    Load::Transfer => Request::Transfer {
                        from: id * STRIDE,
                        amount: 1 + ((5 * i + 3 * id + round) % 7) as u32,
                    },
                    Load::Mix25 if i % 4 == 0 => Request::Read,
                    Load::Mix50 if i % 2 == 0 => Request::Read,
                    Load::Mix75 if i % 4 != 3 => Request::Read,
                    Load::Mix87 if i % 8 != 7 => Request::Read,
                    Load::Switch if (q / 4..3 * q / 4).contains(&i) && i % 4 != 3 => Request::Read,
                    _ => Request::Increment,
                })
                .collect()
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Direct,
    Uniform,
    Ratio,
}

impl Mode {
    fn selector(self) -> Option<Selector> {
        match self {
            Self::Direct => None,
            Self::Uniform => Some(Selector::uniform()),
            Self::Ratio => Some(Selector::ratio()),
        }
    }
}

const MODES: [(Mode, &str); 3] = [
    (Mode::Direct, "direct"),
    (Mode::Uniform, "uniform"),
    (Mode::Ratio, "ratio"),
];

struct Event {
    report: Report<u32>,
    role: Role,
    enabled: bool,
    elapsed: Duration,
}

struct Finish<'a>(&'a Barrier);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.wait();
    }
}

fn measure<B: Backend, const LATENCY: bool>(
    input: &[Vec<Request>],
    load: Load,
    mode: Mode,
    limit: u32,
) -> Stats {
    let group = K3::new(Bank::<B>::new(initial()), input.len(), N, limit).unwrap();
    let mut logs: Vec<Vec<Event>> = input
        .iter()
        .map(|requests| {
            requests
                .iter()
                .map(|_| Event {
                    report: Report {
                        result: Err(Error::Budget),
                        attempts: 0,
                        conflicts: 0,
                    },
                    role: Role::Solo,
                    enabled: false,
                    elapsed: Duration::ZERO,
                })
                .collect()
        })
        .collect();
    let launch = &Mutex::new(());
    let barrier = &Barrier::new(input.len() + 1);
    let ns = thread::scope(|scope| {
        // Prevent a partial spawn from stranding workers at the first barrier.
        let launching = launch.lock().unwrap();
        let handles: Vec<_> = logs
            .iter_mut()
            .enumerate()
            .map(|(id, log)| {
                let mut worker = group.worker(id).unwrap();
                let mut cx = bank::Context::<B, 8, 8>::new();
                let mut selector = mode.selector();
                let requests = &input[id];
                scope.spawn(move || {
                    drop(launch.lock().unwrap());
                    barrier.wait();
                    barrier.wait();
                    // Keep thread teardown outside the interval, including on panic.
                    let _finish = Finish(barrier);
                    for (event, &request) in log.iter_mut().zip(requests) {
                        let start = LATENCY.then(Instant::now);
                        let enabled = selector.as_ref().is_some_and(Selector::enabled);
                        let (report, role) = worker.run(&mut cx, request, enabled);
                        if let Some(selector) = &mut selector {
                            selector.observe(request.write_bound(), &report, role);
                        }
                        let elapsed = start.map_or(Duration::ZERO, |t| t.elapsed());
                        *event = Event {
                            report,
                            role,
                            enabled,
                            elapsed,
                        };
                    }
                    Instant::now()
                })
            })
            .collect();
        drop(launching);
        barrier.wait();
        let start = Instant::now();
        barrier.wait();
        barrier.wait();
        let end = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .max()
            .unwrap();
        end.duration_since(start).as_nanos()
    });
    let actual = group.into_adapter().0.into_values();
    verify::<LATENCY>(input, &logs, load, mode, limit, actual, ns)
}

fn order(launch: usize, round: usize) -> [usize; 6] {
    [0, 1, 5, 2, 4, 3].map(|offset| (launch + round + offset) % 6)
}

fn counts(values: &[usize]) -> String {
    values
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join("|")
}

const HEADER: &str = "series,launch,round,limit,workers,load,backend,mode,requests,successes,exhausted,attempts,updates,update_ok,active,leaders,joined,ns,p99_ns,success_p99_ns,update_p99_ns,worker_ok,worker_update_ok";

fn run<const LATENCY: bool>(launch: usize) {
    let series = if LATENCY { "latency" } else { "speed" };
    println!("{HEADER}");
    for limit in [8, 16] {
        for workers in [8, 18] {
            for (load, name) in LOADS {
                let warmup = inputs(load, workers, 0, WARMUP);
                for round in 0..6 {
                    let input = inputs(load, workers, round, Q);
                    for method in order(launch, round) {
                        let (mode, mode_name) = MODES[method % 3];
                        let backend = ["ss", "norec"][method / 3];
                        let trial = |requests: &[Vec<Request>]| match method / 3 {
                            0 => measure::<SsStmDouble, LATENCY>(requests, load, mode, limit),
                            1 => measure::<Norec, LATENCY>(requests, load, mode, limit),
                            _ => unreachable!(),
                        };
                        if round == 0 {
                            trial(&warmup);
                        }
                        let Stats {
                            successes,
                            exhausted,
                            attempts,
                            updates,
                            update_ok,
                            active,
                            leaders,
                            joined,
                            ns,
                            percentiles,
                            worker_ok,
                            worker_update_ok,
                        } = trial(&input);
                        let requests = workers * Q;
                        let [all, ok, update] =
                            percentiles.map(|v| v.map(|x| x.to_string()).unwrap_or_default());
                        let ok_counts = counts(&worker_ok);
                        let update_counts = counts(&worker_update_ok);
                        println!(
                            "{series},{launch},{round},{limit},{workers},{name},{backend},{mode_name},{requests},{successes},{exhausted},{attempts},{updates},{update_ok},{active},{leaders},{joined},{ns},{all},{ok},{update},{ok_counts},{update_counts}"
                        );
                    }
                }
            }
        }
    }
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(bool, usize), &'static str> {
    const USAGE: &str = "usage: k3_focus (speed | latency) LAUNCH (0..3)";
    let latency = match args.next().as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("speed") => false,
        Some("latency") => true,
        _ => return Err(USAGE),
    };
    let arg = args.next().ok_or(USAGE)?;
    let launch = arg.to_str().and_then(|s| s.parse().ok()).ok_or(USAGE)?;
    if launch >= 4 || args.next().is_some() {
        return Err(USAGE);
    }
    Ok((latency, launch))
}

fn main() -> Result<(), &'static str> {
    let (latency, launch) = parse(std::env::args_os().skip(1))?;
    if latency {
        run::<true>(launch);
    } else {
        run::<false>(launch);
    }
    Ok(())
}
