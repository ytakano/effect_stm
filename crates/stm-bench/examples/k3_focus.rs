//! Compare direct execution and two K3 participation rules on the bank DSL.
#![forbid(unsafe_code)]

use std::{
    collections::HashSet,
    ffi::OsString,
    io,
    sync::{Barrier, Mutex},
    thread,
    time::{Duration, Instant},
};
use stm::{Backend, Error, Policy, Report};
use stm_backends::{Norec, SsStmDouble};
use stm_k3::{Adapter, BatchLayout, K3, MAX_WORKERS, Role, Selector};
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
const N8: usize = (1 << 8) * STRIDE;
const N10: usize = (1 << 10) * STRIDE;
const N12: usize = (1 << 12) * STRIDE;
const N16: usize = (1 << 16) * STRIDE;
const Q: usize = 4096;
const WARMUP: usize = 256;
const _: () = {
    assert!(STRIDE >= 8 && HOT.is_multiple_of(STRIDE) && HOT + STRIDE <= N);
    assert!(7 * Q < INITIAL as usize);
    // Even the largest cumulative credit plus all eight read cells fits.
    assert!(7 * Q * MAX_WORKERS + 8 * (INITIAL as usize + 7) <= u32::MAX as usize);
};

// Keep the original small store until the first source would reach HOT.
// Larger stores provide one stride per encodable ID plus the shared stride.
fn cells(workers: usize) -> usize {
    match BatchLayout::new(workers).unwrap() {
        BatchLayout::Bits8 if workers * STRIDE <= HOT => N,
        BatchLayout::Bits8 => N8,
        BatchLayout::Bits10 => N10,
        BatchLayout::Bits12 => N12,
        BatchLayout::Bits16 => N16,
    }
}

// Reserve the whole stride containing the shared destination and read set.
fn source(id: usize) -> usize {
    let offset = id * STRIDE;
    if offset < HOT {
        offset
    } else {
        offset + STRIDE
    }
}

fn initial<const CELLS: usize>() -> [u32; CELLS] {
    let mut image = [INITIAL; CELLS];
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

struct Bank<B: Backend, const CELLS: usize = N>(bank::Stm<B, CELLS>);

impl<B: Backend, const CELLS: usize> Bank<B, CELLS> {
    fn new(image: [u32; CELLS]) -> Self {
        Self(bank::Stm::<B>::with_layout(bank::Layout::fixed(image)).unwrap())
    }
}

impl<B: Backend, const CELLS: usize> Adapter for Bank<B, CELLS> {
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
    assert!((1..=MAX_WORKERS).contains(&workers) && (1..=Q).contains(&q));
    (0..workers)
        .map(|id| {
            (0..q)
                .map(|i| match load {
                    Load::Transfer => Request::Transfer {
                        from: source(id),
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

// Keep all workers behind the gate until every spawn succeeds. If a spawn
// fails, the guard drops with the gate closed and no worker enters a barrier.
fn spawn_workers<'s, T: Send + 's>(
    scope: &'s thread::Scope<'s, '_>,
    gate: &'s Mutex<bool>,
    jobs: impl IntoIterator<Item = impl FnOnce() -> T + Send + 's>,
) -> io::Result<Vec<thread::ScopedJoinHandle<'s, Option<T>>>> {
    let mut ready = gate.lock().unwrap();
    let mut handles = Vec::new();
    for job in jobs {
        handles.push(thread::Builder::new().spawn_scoped(scope, move || {
            let run = gate.lock().is_ok_and(|guard| *guard);
            run.then(job)
        })?);
    }
    *ready = true;
    Ok(handles)
}

// Probe large configurations before allocating any inputs or event logs.
fn check_threads(workers: usize) -> io::Result<()> {
    let gate = &Mutex::new(false);
    thread::scope(|scope| {
        spawn_workers(scope, gate, std::iter::repeat_n(|| (), workers))?;
        Ok(())
    })
}

fn measure<B: Backend, const LATENCY: bool>(
    input: &[Vec<Request>],
    load: Load,
    mode: Mode,
    limit: u32,
) -> io::Result<Stats> {
    let cells = cells(input.len());
    let trial = || match cells {
        N => measure_bank::<B, LATENCY, N>(input, load, mode, limit),
        N8 => measure_bank::<B, LATENCY, N8>(input, load, mode, limit),
        N10 => measure_bank::<B, LATENCY, N10>(input, load, mode, limit),
        N12 => measure_bank::<B, LATENCY, N12>(input, load, mode, limit),
        N16 => measure_bank::<B, LATENCY, N16>(input, load, mode, limit),
        _ => unreachable!(),
    };
    if cells <= N8 {
        return trial();
    }
    // Debug builds can keep several by-value copies during store construction
    // and recovery. Only the controller needs this space, never the workers.
    thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(cells * 256)
            .spawn_scoped(scope, trial)?
            .join()
            .unwrap()
    })
}

#[inline(never)]
fn measure_bank<B: Backend, const LATENCY: bool, const CELLS: usize>(
    input: &[Vec<Request>],
    load: Load,
    mode: Mode,
    limit: u32,
) -> io::Result<Stats> {
    let bank = Bank::<B, CELLS>::new(initial());
    let group = K3::new(bank, input.len(), HOT + 1, limit).unwrap();
    assert_eq!(group.batch_layout(), BatchLayout::new(input.len()).unwrap());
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
    let launch = &Mutex::new(false);
    let barrier = &Barrier::new(input.len() + 1);
    let ns = thread::scope(|scope| {
        let jobs = logs.iter_mut().enumerate().map(|(id, log)| {
            let mut worker = group.worker(id).unwrap();
            let mut cx = bank::Context::<B, 8, 8>::new();
            let mut selector = mode.selector();
            let requests = &input[id];
            move || {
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
            }
        });
        let handles = spawn_workers(scope, launch, jobs)?;
        barrier.wait();
        let start = Instant::now();
        barrier.wait();
        barrier.wait();
        let end = handles
            .into_iter()
            .map(|h| h.join().unwrap().unwrap())
            .max()
            .unwrap();
        Ok::<_, io::Error>(end.duration_since(start).as_nanos())
    })?;
    let actual = group.into_adapter().0.into_values();
    Ok(verify::<LATENCY, CELLS>(
        input, &logs, load, mode, limit, actual, ns,
    ))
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

const HEADER: &str = "series,launch,round,limit,workers,load,backend,mode,requests,successes,exhausted,attempts,updates,update_ok,active,leaders,joined,ns,p99_ns,success_p99_ns,update_p99_ns,worker_ok,worker_update_ok,id_bits,width";

fn run<const LATENCY: bool>(launch: usize, worker_counts: &[usize]) -> io::Result<()> {
    let max = *worker_counts.iter().max().unwrap();
    if cells(max) > N8 {
        // A large trial also starts one controller with an enlarged stack.
        check_threads(max + 1)?;
    }
    let series = if LATENCY { "latency" } else { "speed" };
    println!("{HEADER}");
    for limit in [8, 16] {
        for &workers in worker_counts {
            let layout = BatchLayout::new(workers).unwrap();
            let (id_bits, width) = (layout.id_bits(), layout.width());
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
                            trial(&warmup)?;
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
                        } = trial(&input)?;
                        let requests = workers * Q;
                        let [all, ok, update] =
                            percentiles.map(|v| v.map(|x| x.to_string()).unwrap_or_default());
                        let ok_counts = counts(&worker_ok);
                        let update_counts = counts(&worker_update_ok);
                        println!(
                            "{series},{launch},{round},{limit},{workers},{name},{backend},{mode_name},{requests},{successes},{exhausted},{attempts},{updates},{update_ok},{active},{leaders},{joined},{ns},{all},{ok},{update},{ok_counts},{update_counts},{id_bits},{width}"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
enum Command {
    Plan,
    Run { latency: bool, launch: usize },
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(Command, Vec<usize>), &'static str> {
    const USAGE: &str = "usage: k3_focus ((speed | latency) LAUNCH (0..3) | --plan) [--workers N[,N...]] (distinct counts in 1..=65535)";
    let command = match args.next().as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--plan") => Command::Plan,
        Some(series @ ("speed" | "latency")) => {
            let arg = args.next().ok_or(USAGE)?;
            let launch = arg.to_str().and_then(|s| s.parse().ok()).ok_or(USAGE)?;
            if launch >= 4 {
                return Err(USAGE);
            }
            Command::Run {
                latency: series == "latency",
                launch,
            }
        }
        _ => return Err(USAGE),
    };
    let Some(flag) = args.next() else {
        return Ok((command, vec![8, 18]));
    };
    if flag != "--workers" {
        return Err(USAGE);
    }
    let arg = args.next().ok_or(USAGE)?;
    let mut workers = Vec::new();
    let mut seen = HashSet::new();
    for field in arg.to_str().ok_or(USAGE)?.split(',') {
        if field.starts_with('0') || !field.bytes().all(|b| b.is_ascii_digit()) {
            return Err(USAGE);
        }
        let n = field.parse().map_err(|_| USAGE)?;
        if BatchLayout::new(n).is_err() || !seen.insert(n) {
            return Err(USAGE);
        }
        workers.push(n);
    }
    if args.next().is_some() {
        return Err(USAGE);
    }
    Ok((command, workers))
}

fn plan(mut output: impl io::Write, worker_counts: &[usize]) -> io::Result<()> {
    writeln!(output, "workers,id_bits,width,cells")?;
    for &workers in worker_counts {
        let layout = BatchLayout::new(workers).unwrap();
        writeln!(
            output,
            "{workers},{},{},{}",
            layout.id_bits(),
            layout.width(),
            cells(workers)
        )?;
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let (command, workers) = parse(std::env::args_os().skip(1)).map_err(anyhow::Error::msg)?;
    match command {
        Command::Plan => plan(io::stdout().lock(), &workers)?,
        Command::Run {
            latency: true,
            launch,
        } => run::<true>(launch, &workers)?,
        Command::Run {
            latency: false,
            launch,
        } => run::<false>(launch, &workers)?,
    }
    Ok(())
}
