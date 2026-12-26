#![forbid(unsafe_code)]
#![recursion_limit = "256"]

mod effect;
mod mesh;
mod store;
mod upstream;

use app_instruments::Timer;
use effect_stm::prelude::{Norec, SsStm, Tl2};
use mesh::{Candidate, MAX_PASSES, Mesh, Outcome};
use rayon::prelude::*;
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Mutex, time::Instant};
use store::{Fast, Response, Store};
use upstream::Upstream;

struct Options {
    case: String,
    size: usize,
    shape: String,
    distribution: String,
    method: String,
    cpus: Vec<usize>,
    seed: u64,
    diagnostic: bool,
}
impl Options {
    fn parse() -> Self {
        let mut args = std::env::args().skip(1);
        let mut diagnostic = false;
        let mut flags = BTreeMap::new();
        while let Some(k) = args.next() {
            if k == "--diagnostic" {
                diagnostic = true;
            } else {
                assert!(
                    flags
                        .insert(k, args.next().expect("missing value"))
                        .is_none()
                );
            }
        }
        let mut get = |k: &str| flags.remove(k).unwrap_or_else(|| panic!("missing {k}"));
        let cpus = get("--cpus")
            .split(',')
            .map(|n| n.parse().unwrap())
            .collect::<Vec<usize>>();
        let workers: usize = get("--workers").parse().unwrap();
        assert!(workers == cpus.len() && workers > 0 && workers <= 64);
        for (i, &cpu) in cpus.iter().enumerate() {
            assert!(cpu < CpuSet::MAX_CPU && !cpus[..i].contains(&cpu));
        }
        let o = Self {
            case: get("--case"),
            size: get("--size").parse().unwrap(),
            shape: get("--shape"),
            distribution: get("--distribution"),
            method: get("--method"),
            cpus,
            seed: get("--seed").parse().unwrap(),
            diagnostic,
        };
        assert!(flags.is_empty());
        assert!((1..=512).contains(&o.size));
        assert!(matches!(&*o.shape, "regular" | "jitter" | "irregular"));
        assert!(matches!(
            (&*o.case, &*o.distribution),
            ("h1", "hot" | "uniform" | "disjoint") | ("h2", "adaptive")
        ));
        assert!(o.method != "seq" || workers == 1);
        o
    }
}
fn pin(cpu: usize) {
    let mut set = CpuSet::new();
    set.set(cpu);
    sched_setaffinity(None, &set).unwrap();
    assert_eq!(sched_getaffinity(None).unwrap(), set);
}

#[derive(Default)]
struct Counts {
    requests: u64,
    changes: u64,
    stale: u64,
    geometry: u64,
    surface: u64,
    limits: u64,
    capacity: u64,
    attempts: u64,
    conflicts: u64,
    latency: Vec<u64>,
    success: Vec<u64>,
}
impl Counts {
    fn record(&mut self, r: Response, ns: Option<u64>) {
        self.requests += 1;
        self.attempts += u64::from(r.attempts);
        self.conflicts += u64::from(r.conflicts);
        match r.result {
            Outcome::Changed => self.changes += 1,
            Outcome::Stale => self.stale += 1,
            Outcome::Geometry => self.geometry += 1,
            Outcome::Surface => self.surface += 1,
            Outcome::Limit => self.limits += 1,
            Outcome::Capacity => self.capacity += 1,
            Outcome::Injected => unreachable!(),
        }
        if let Some(ns) = ns {
            self.latency.push(ns);
            if r.result == Outcome::Changed {
                self.success.push(ns);
            }
        }
    }

    fn merge(&mut self, mut other: Self) {
        self.requests += other.requests;
        self.changes += other.changes;
        self.stale += other.stale;
        self.geometry += other.geometry;
        self.surface += other.surface;
        self.limits += other.limits;
        self.capacity += other.capacity;
        self.attempts += other.attempts;
        self.conflicts += other.conflicts;
        self.latency.append(&mut other.latency);
        self.success.append(&mut other.success);
    }
}

thread_local! { static LOCAL: std::cell::RefCell<Worker> = std::cell::RefCell::new(Worker::default()); }

#[derive(Default)]
struct Worker {
    timer: Option<Timer>,
    counts: Counts,
}

impl Worker {
    fn batch(&mut self, batch: &[Candidate], mut perform: impl FnMut(Candidate, u32) -> Response) {
        for &c in batch {
            let stamp = self.timer.as_mut().map(Timer::begin);
            let reply = perform(c, 0);
            let ns = stamp.map(|t| self.timer.as_mut().unwrap().end(t));
            self.counts.record(reply, ns);
        }
    }
}

fn latency(samples: &mut [u64]) -> Value {
    samples.sort_unstable();
    let percentile = |q: usize| samples.get((samples.len() * q).div_ceil(100).saturating_sub(1));
    json!({"samples":samples.len(),"p50_ns":percentile(50),"p99_ns":percentile(99)})
}

struct Job<'a> {
    start: Instant,
    conversion: Instant,
    options: &'a Options,
    input: &'a Mesh,
    fixed: Vec<Candidate>,
    hash: String,
}

fn run<S: Store>(job: Job<'_>, db: Option<&S>) -> Value {
    let Job {
        start,
        conversion,
        options: o,
        input,
        mut fixed,
        hash,
    } = job;
    let convert_ns = conversion.elapsed().as_nanos();
    let h2 = o.case == "h2";
    let cpus = o.cpus.clone();
    let p = cpus.len();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(p)
        .start_handler(move |i| pin(cpus[i]))
        .build()
        .unwrap();
    pool.broadcast(|ctx| {
        LOCAL.set(Worker {
            timer: o.diagnostic.then(|| Timer::start(o.cpus[ctx.index()])),
            counts: Counts::default(),
        })
    });
    let mut state = input.clone();
    let mut quality = Vec::new();
    let init_ns = start.elapsed().as_nanos();
    let processing = Instant::now();
    let mut verify_ns = 0;
    let mut output_ns = 0;
    let mut search_ns = 0;
    let mut update_ns = 0;
    let mut status = "ok";
    let mut flips = 0;
    let mut goal = 0.;
    let mut passes = 0;
    let mut valid = true;
    if h2 {
        let (mut q, excess) = state.quality();
        goal = if o.shape == "regular" {
            excess
        } else {
            excess * 0.70
        };
        q["elapsed_ns"] = json!(processing.elapsed().as_nanos() - verify_ns);
        q["goal"] = json!(goal);
        q["flips"] = json!(0);
        quality.push(q);
        status = if excess <= goal {
            "initial"
        } else {
            "unreached"
        };
    }
    for round in 1..=if h2 { MAX_PASSES } else { 1 } {
        if status == "initial" {
            break;
        }
        passes = round;
        let search = Instant::now();
        if h2 {
            fixed = pool.install(|| {
                (1..state.darts.len() as u32)
                    .into_par_iter()
                    .filter(|&e| e < state.darts[e as usize].twin)
                    .filter_map(|e| state.candidate(e, true))
                    .collect()
            });
        }
        search_ns += search.elapsed().as_nanos();
        let update = Instant::now();
        if let Some(db) = db {
            pool.broadcast(|ctx| {
                let i = ctx.index();
                let range = (i * fixed.len() / p)..((i + 1) * fixed.len() / p);
                LOCAL.with_borrow_mut(|w| w.batch(&fixed[range], db.worker()));
            });
        } else {
            pool.install(|| {
                LOCAL.with_borrow_mut(|w| {
                    w.batch(&fixed, |q, _| Response::once(q.apply(&mut state.darts)))
                })
            });
        }
        update_ns += update.elapsed().as_nanos();
        let output = Instant::now();
        if let Some(db) = db {
            state.darts = db.snapshot();
        }
        output_ns += output.elapsed().as_nanos();
        let checking = Instant::now();
        valid = state.verify(input);
        verify_ns += checking.elapsed().as_nanos();
        if !valid {
            break;
        }
        if h2 {
            let total = pool
                .broadcast(|_| LOCAL.with_borrow(|w| w.counts.changes))
                .into_iter()
                .sum::<u64>();
            let (mut q, excess) = state.quality();
            q["elapsed_ns"] = json!(processing.elapsed().as_nanos() - verify_ns);
            q["goal"] = json!(goal);
            q["flips"] = json!(total);
            q["pass_flips"] = json!(total - flips);
            q["candidates"] = json!(fixed.len());
            q["search_ns"] = json!(search_ns);
            q["update_ns"] = json!(update_ns);
            q["convert_ns"] = json!(output_ns);
            quality.push(q);
            flips = total;
            if excess <= goal {
                status = "ok";
                break;
            }
        }
    }
    let process_ns = if h2 {
        processing.elapsed().as_nanos() - verify_ns
    } else {
        update_ns
    };
    let mut stats = Counts::default();
    let mut clocks = Vec::new();
    let mut by_worker = Vec::new();
    for (counts, clock) in pool.broadcast(|_| {
        let w = LOCAL.take();
        (w.counts, w.timer.map(Timer::finish))
    }) {
        if let Some(clock) = clock {
            clocks.push(clock);
        }
        by_worker.push(counts.requests);
        stats.merge(counts);
    }
    if stats.limits > 0 {
        status = "retry_limit";
    }
    if stats.capacity > 0 {
        status = "capacity";
    }
    if !valid {
        status = "invalid";
    }
    let rejected = stats.stale + stats.geometry + stats.surface;
    assert_eq!(
        stats.requests,
        stats.changes + stats.limits + stats.capacity + rejected
    );
    let overlap = fixed
        .windows(2)
        .filter(|w| w[0].ids.iter().any(|i| w[1].ids.contains(i)))
        .count();
    let mut row = json!({
        "case":o.case,"size":o.size,"shape":o.shape,"distribution":o.distribution,
        "method":o.method,"workers":p,"cpus":o.cpus,"seed":o.seed,
        "status":status,"init_ns":init_ns,"process_ns":process_ns,
        "verify_ns":verify_ns,"identity":o.method=="ss-identity",
        "convert_in_ns":convert_ns,"convert_out_ns":output_ns,
        "search_ns":search_ns,"update_ns":update_ns,
        "requests":stats.requests,"changes":stats.changes,"rejected":rejected,
        "stale":stats.stale,"geometry":stats.geometry,"surface":stats.surface,
        "retry_limits":stats.limits,"capacity":stats.capacity,"unanswered":0,
        "attempts":stats.attempts,"conflicts":stats.conflicts,
        "input_hash":hash,"state_hash":state.hash(&[]),"invariants":valid,
        "version_mode":"NA","groups":0,"group_words":0,"fallback":null,
        "quality":quality,"passes":passes,"per_worker":by_worker,
        "dart_count":state.darts.len()-1,"candidate_bytes":fixed.len()*size_of::<Candidate>(),
        "adjacent_overlap":overlap,"adjacent_pairs":fixed.len().saturating_sub(1),
        "diagnostic":o.diagnostic,"clocks":clocks,"attempt_limit":null,
    });
    if let Some(db) = db {
        row.as_object_mut()
            .unwrap()
            .extend(db.details().as_object().unwrap().clone());
    }
    if o.diagnostic {
        row["latency"] = latency(&mut stats.latency);
        row["success_latency"] = latency(&mut stats.success);
    }
    row
}

macro_rules! dispatch {
    ($function:ident, $module:ident) => {
        #[inline(never)]
        fn $function(job: Job<'_>) -> Value {
            use effect::$module::{Auto, Control, create};
            let input = &job.input.darts;
            match job.options.method.as_str() {
                "ss-auto" => run(job, Some(&create::<Auto>(input))),
                "ss-cell" => run(job, Some(&create::<SsStm>(input))),
                "ss-identity" => run(job, Some(&create::<Control>(input))),
                "tl2" => run(job, Some(&create::<Tl2>(input))),
                "norec" => run(job, Some(&create::<Norec>(input))),
                _ => panic!("unsupported method"),
            }
        }
    };
}
dispatch!(small, small);
dispatch!(medium, medium);
dispatch!(large, large);

fn evaluate(o: &Options) -> Value {
    pin(o.cpus[0]);
    let start = Instant::now();
    let input = Mesh::generate(o.size, &o.shape, o.seed);
    let fixed = if o.case == "h1" {
        input.requests(o.size, &o.distribution, o.seed)
    } else {
        vec![]
    };
    let hash = input.hash(&fixed);
    let job = Job {
        start,
        conversion: Instant::now(),
        options: o,
        input: &input,
        fixed,
        hash,
    };
    match &*o.method {
        "seq" => run::<Fast>(job, None),
        "mutex" => run(job, Some(&Mutex::new(input.darts.clone()))),
        "fast" => run(job, Some(&Fast::new(&input.darts))),
        "upstream" => run(job, Some(&Upstream::new(&input, o.case == "h2"))),
        _ => match input.darts.len() {
            ..=8193 => small(job),
            8194..=131073 => medium(job),
            131074..=1572865 => large(job),
            _ => json!({
                "case":o.case,"size":o.size,"shape":o.shape,"distribution":o.distribution,
                "method":o.method,"workers":o.cpus.len(),"cpus":o.cpus,"seed":o.seed,
                "diagnostic":o.diagnostic,"status":"unsupported",
                "fallback":"fixed capacity is 1572864 active darts",
                "dart_count":input.darts.len()-1,"unanswered":job.fixed.len(),
                "init_ns":start.elapsed().as_nanos(),"process_ns":null,
                "requests":0,"changes":0,"attempts":0,"conflicts":0,
                "retry_limits":0,"rejected":0,"version_mode":"NA",
                "groups":0,"group_words":0,"input_hash":job.hash,"state_hash":null,
                "quality":[],"invariants":null,
            }),
        },
    }
}
fn main() {
    let options = Options::parse();
    let row = std::thread::Builder::new()
        .stack_size(2usize << 30)
        .spawn(move || evaluate(&options))
        .unwrap()
        .join()
        .unwrap();
    println!("{row}");
    if row["status"] != "unsupported" && row["invariants"] != true {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;
