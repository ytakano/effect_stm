//! Host experiment for bounded, destination-specific request combining.
use super::*;

#[path = "hierarchy/dispatch.rs"]
mod dispatch;
#[path = "hierarchy/index.rs"]
mod index;
#[path = "hierarchy/simulation.rs"]
mod simulation;

use dispatch::{Config, Hub, Record, Request, position, ticket};
use index::{Probes, Search};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use stm_backends::SsStmDouble;

const WINDOW: usize = 128;
const THREADS: usize = 18;
const WORKERS: [usize; 7] = [1, 2, 4, 8, 12, 16, 18];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    First,
    Double,
    Scan,
    Hint,
    Longer,
    Wide,
    Quick,
    Medium,
    Flat,
    Local,
    Probe,
    Adaptive,
    AdaptiveHint,
    AdaptiveFlat,
    Busy,
    Burst,
    Confirm,
    FixedDouble,
}

impl Method {
    fn adaptive(self) -> bool {
        matches!(
            self,
            Self::Adaptive
                | Self::AdaptiveHint
                | Self::AdaptiveFlat
                | Self::Busy
                | Self::Burst
                | Self::Confirm
        )
    }
}

const PILOT: &[(Method, &str)] = &[
    (Method::First, "first"),
    (Method::Double, "double"),
    (Method::Scan, "scan4"),
    (Method::Hint, "hint4"),
    (Method::Longer, "long4"),
];

const TUNING: &[(Method, &str)] = &[
    (Method::Longer, "long4"),
    (Method::Wide, "long8"),
    (Method::Quick, "quick8"),
    (Method::Medium, "medium8"),
    (Method::Flat, "flat8"),
    (Method::Local, "local4"),
];

const METHODS: &[(Method, &str)] = &[
    (Method::First, "first"),
    (Method::Double, "double"),
    (Method::Probe, "probe"),
    (Method::Medium, "medium8"),
    (Method::Adaptive, "adaptive"),
    (Method::AdaptiveHint, "adaptive_hint"),
    (Method::AdaptiveFlat, "adaptive_flat"),
    (Method::Busy, "busy"),
    (Method::Burst, "burst"),
    (Method::Confirm, "confirm"),
    (Method::FixedDouble, "fixed_double"),
];
const LOADS: &[&str] = &[
    "private", "pairs", "four", "eight", "hot", "striped", "change", "skew", "delay",
];

#[derive(Clone, Copy)]
struct Stage {
    workers: usize,
    load: &'static str,
    phase: usize,
    round: usize,
    windows: usize,
}

impl Stage {
    fn target(self, id: usize) -> usize {
        match self.load {
            "private" => id,
            "pairs" => id / 2,
            "four" => id / 4,
            "eight" => id / 8,
            "hot" | "delay" => 0,
            "striped" => id % 2,
            "skew" => {
                if id < self.workers * 3 / 4 {
                    0
                } else {
                    id
                }
            }
            "change" => match self.phase {
                0 | 3 => id,
                1 | 4 => 0,
                2 => id / 2,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    }

    fn layout(self) -> (Vec<Worker>, [u32; N]) {
        assert!((1..=THREADS).contains(&self.workers));
        assert!((1..=96).contains(&self.windows));
        // As in --scale, use holes at multiples of 16. Only the final
        // two destinations need extra holes between the original 16.
        let mut initial = std::array::from_fn(|i| (i % 31 + 1) as u32);
        let team = (0..self.workers)
            .map(|id| {
                let t = self.target(id);
                let hot = 64 * (t % 16) + 32 * (t / 16);
                initial[hot] = 0;
                let slots = std::array::from_fn(|i| if i == 0 { hot } else { 16 * id + i });
                Worker::with_slots(id, self.round, self.windows * WINDOW, slots)
            })
            .collect();
        (team, initial)
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Route {
    #[default]
    Direct,
    Nearby,
    Wide,
    Patient,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Selector {
    route: Route,
    quiet: bool,
    pending_high: bool,
    cursor: usize,
}

impl Selector {
    // One decision per window. Never change the route of a pending request.
    fn advance(&mut self, conflicts: usize, grouped: usize, withdrawals: usize, short: bool) {
        use Route::*;
        if self.route == Direct {
            let (enter, wide) = if short {
                (56, 80)
            } else {
                (WINDOW, 2 * WINDOW)
            };
            self.route = if conflicts >= wide {
                Wide
            } else if conflicts >= enter {
                Nearby
            } else {
                Direct
            };
        } else if grouped < WINDOW / 4 && conflicts < WINDOW / 4 && withdrawals < WINDOW / 4 {
            // Leave only after two consecutive quiet windows.
            if self.quiet {
                self.route = Direct;
                self.quiet = false;
            } else {
                self.quiet = true;
            }
        } else {
            self.quiet = false;
            self.route = match self.route {
                Nearby if withdrawals >= WINDOW / 4 || conflicts >= WINDOW / 2 => Wide,
                Wide if withdrawals >= WINDOW / 8 || conflicts >= WINDOW / 2 => Patient,
                Patient if withdrawals < WINDOW / 32 && conflicts < WINDOW / 16 => Wide,
                route => route,
            }
        }
    }

    fn confirm(&mut self, conflicts: usize) {
        debug_assert_eq!(self.route, Route::Direct);
        let high = conflicts >= 64;
        if self.pending_high && high {
            self.route = if conflicts >= 96 {
                Route::Wide
            } else {
                Route::Nearby
            };
            self.pending_high = false;
        } else {
            self.pending_high = high;
        }
    }

    fn config(&self, strategy: Method, delay: bool) -> Option<Config> {
        let method = match strategy {
            Method::FixedDouble => Method::Medium,
            m if m.adaptive() => match self.route {
                Route::Direct => Method::Double,
                Route::Nearby => Method::Local,
                Route::Wide => Method::Medium,
                Route::Patient => Method::Quick,
            },
            m => m,
        };
        if matches!(method, Method::First | Method::Double | Method::Probe) {
            return None;
        }
        let (cap, leader_spins, offer_spins) = match method {
            Method::Longer => (4, 8, 512),
            Method::Wide => (8, 8, 512),
            Method::Quick => (8, 0, 512),
            Method::Medium | Method::Flat => (8, 0, 256),
            Method::Local => (4, 0, 128),
            _ => (4, 8, 64),
        };
        let mut search = Search {
            hint: matches!(strategy, Method::Hint | Method::AdaptiveHint),
            fanout: [4; 5],
            depth: 5,
            take: 3,
            cursor: self.cursor,
        };
        if method == Method::Flat || strategy == Method::AdaptiveFlat {
            search.fanout = [512, 1, 1, 1, 1];
            search.depth = 1;
        }
        if method == Method::Local && strategy != Method::AdaptiveFlat {
            search.depth = 1;
        }
        Some(Config {
            search,
            check_busy: matches!(strategy, Method::Busy | Method::Burst | Method::Confirm),
            cap,
            leader_spins,
            offer_spins,
            delay,
        })
    }
}

struct Guard<'a>(&'a AtomicBool);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(true, SeqCst);
        }
    }
}

struct Log {
    records: Vec<Record>,
    latency: Vec<u64>,
    probes: Probes,
    switches: usize,
    local: usize,
    patient: usize,
}

#[derive(Default)]
struct ResultRow {
    switches: usize,
    local: usize,
    patient: usize,
    ns: u128,
    stats: Stats,
    attempts: u64,
    batches: usize,
    committed: usize,
    withdrawn: usize,
    direct: usize,
    probes: Probes,
    failures: Vec<usize>,
    p95: u64,
    p99: u64,
}

fn stage<const TRACK: bool, B: Backend>(
    s: Stage,
    method: Method,
    states: &mut [Selector],
) -> ResultRow {
    let (mut team, initial) = s.layout();
    let q = s.windows * WINDOW;
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let hub = Hub::new(
        s.workers,
        s.workers,
        matches!(method, Method::Hint | Method::AdaptiveHint),
    );
    let mut logs: Vec<_> = (0..s.workers)
        .map(|_| Log {
            records: vec![Record::Direct; q],
            latency: vec![0; if TRACK { q } else { 0 }],
            probes: Probes::default(),
            switches: 0,
            local: 0,
            patient: 0,
        })
        .collect();
    let inputs = logs.iter_mut().zip(states).enumerate().collect();
    let ns = timed::<B, _>(&mut team, inputs, |worker, cx, (id, (log, state))| {
        let _guard = Guard(&hub.failed);
        let target = s.target(id);
        let slot = worker.slots[0];
        let mut selector = *state;
        let mut probes = Probes::default();
        let mut switches = 0;
        let mut local = 0;
        let mut patient = 0;
        let mut start = 0;
        while start < q {
            let short = matches!(method, Method::Burst | Method::Confirm)
                && selector.route == Route::Direct;
            let end = (start + if short { 32 } else { WINDOW }).min(q);
            let range = start..end;
            start = end;
            let config = selector.config(method, s.load == "delay");
            if !TRACK && config.is_none() {
                worker.execute_range(&db, cx, Path::First, &Role::Solo, range.clone());
            } else {
                for i in range.clone() {
                    let begin = TRACK.then(Instant::now);
                    if let Some(mut cfg) = config {
                        let sum = worker.prepare(&db, cx, i);
                        let request = Request {
                            id,
                            i,
                            target,
                            slot,
                            sum,
                        };
                        cfg.search.cursor = selector.cursor;
                        let (record, report) =
                            hub.execute::<TRACK, B, N>(&db, cx, request, cfg, &mut probes);
                        log.records[i] = record;
                        worker.reports[i] = report;
                        selector.cursor = (selector.cursor + 1) % s.workers;
                    } else {
                        worker.execute_range(&db, cx, Path::First, &Role::Solo, i..i + 1);
                    }
                    if let Some(begin) = begin {
                        log.latency[i] = begin.elapsed().as_nanos() as u64;
                    }
                }
            }
            if method.adaptive() || method == Method::Probe {
                let length = range.len();
                let conflicts = worker.reports[range.clone()]
                    .iter()
                    .map(|r| r.conflicts as usize)
                    .sum();
                let (mut grouped, mut withdrawals) = (0, 0);
                if config.is_some() {
                    for r in &log.records[range] {
                        grouped += usize::from(matches!(r, Record::Batch(..) | Record::Joined(_)));
                        withdrawals += usize::from(*r == Record::Withdrawn);
                    }
                }
                let before = selector.route;
                if method == Method::Probe {
                    std::hint::black_box(conflicts);
                } else {
                    local += length * usize::from(before == Route::Nearby);
                    patient += length * usize::from(before == Route::Patient);
                    if short && method == Method::Confirm {
                        selector.confirm(conflicts);
                    } else if short || length == WINDOW {
                        selector.advance(conflicts, grouped, withdrawals, short);
                    }
                    switches += usize::from(before != selector.route);
                }
            }
        }
        log.switches = switches;
        log.local = local;
        log.patient = patient;
        *state = selector;
        log.probes = probes;
        Instant::now()
    });
    hub.check_empty();
    let mut result = ResultRow {
        ns,
        ..Default::default()
    };
    let mut previous = vec![vec![None; q]; s.workers];
    let mut latency = Vec::new();
    for (id, (log, worker)) in logs.iter().zip(&team).enumerate() {
        result.switches += log.switches;
        result.local += log.local;
        result.patient += log.patient;
        latency.extend_from_slice(&log.latency);
        result.probes.election_cas += log.probes.election_cas;
        result.probes.delays += log.probes.delays;
        result.probes.words += log.probes.words;
        result.probes.rmws += log.probes.rmws;
        result.probes.levels += log.probes.levels;
        result
            .failures
            .push(worker.reports.iter().filter(|r| r.result.is_err()).count());
        for (i, &record) in log.records.iter().enumerate() {
            result.attempts += u64::from(worker.reports[i].attempts);
            match record {
                Record::Direct => result.direct += 1,
                Record::Solo | Record::Joined(_) => (),
                Record::Withdrawn => result.withdrawn += 1,
                Record::Batch(members, n) => {
                    assert!((2..=8).contains(&n));
                    result.batches += 1;
                    result.committed += usize::from(worker.reports[i].result.is_ok());
                    assert_eq!(members[0], ticket(id, i));
                    let mut seen = [false; THREADS];
                    seen[id] = true;
                    for pair in members[..n].windows(2) {
                        let (peer, j) = position(pair[1]);
                        assert!(!seen[peer]);
                        seen[peer] = true;
                        assert_eq!(logs[peer].records[j], Record::Joined(members[0]));
                        assert!(previous[peer][j].replace(position(pair[0])).is_none());
                    }
                }
            }
        }
    }
    if TRACK {
        assert!(result.probes.delays <= result.batches);
        assert!(result.probes.election_cas <= q * s.workers - result.direct);
        latency.sort_unstable();
        let quantile = |p: usize| latency[(latency.len() * p).div_ceil(100) - 1];
        result.p95 = quantile(95);
        result.p99 = quantile(99);
    }
    result.stats = verify(&team, initial, db.into_values(), |id, i| {
        let pred = previous[id][i];
        assert_eq!(
            pred.is_some(),
            matches!(logs[id].records[i], Record::Joined(_))
        );
        pred
    });
    assert_eq!(
        result.stats.cold_attempts as usize,
        q * s.workers - result.direct
    );
    result
}

fn measure<const TRACK: bool>(s: Stage, method: Method, states: &mut [Selector]) -> ResultRow {
    if method.adaptive() || matches!(method, Method::Double | Method::Probe | Method::FixedDouble) {
        stage::<TRACK, SsStmDouble>(s, method, states)
    } else {
        stage::<TRACK, SsStm>(s, method, states)
    }
}

fn suite<const TRACK: bool>(
    methods: &[(Method, &str)],
    loads: &[&'static str],
    rounds: usize,
    windows: usize,
) {
    println!(
        "mode,workers,load,phase,round,method,requests,elapsed_ns,successes,exhausted,attempts,cold_attempts,physical_attempts,commits,direct,batches,batch_ok,joined,joined_ok,withdrawn,words,rmws,levels,p95_ns,p99_ns,worker_exhausted,switches,local,patient,election_cas,delays"
    );
    for p in WORKERS {
        for &load in loads {
            for round in 0..rounds {
                for j in 0..methods.len() {
                    let (method, name) = methods[(j + round) % methods.len()];
                    let mut states = vec![Selector::default(); p];
                    let phases = if load == "change" { 5 } else { 1 };
                    for phase in 0..phases {
                        let s = Stage {
                            workers: p,
                            load,
                            phase,
                            round,
                            windows,
                        };
                        measure::<TRACK>(
                            Stage { windows: 4, ..s },
                            method,
                            &mut vec![Selector::default(); p],
                        );
                        let r = measure::<TRACK>(s, method, &mut states);
                        let t = r.stats;
                        let failures = r
                            .failures
                            .iter()
                            .map(usize::to_string)
                            .collect::<Vec<_>>()
                            .join("|");
                        let mode = if TRACK { "diagnostic" } else { "speed" };
                        let requests = p * windows * WINDOW;
                        println!(
                            "{mode},{p},{load},{phase},{round},{name},{requests},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{failures},{},{},{},{},{}",
                            r.ns,
                            t.successes,
                            t.exhausted,
                            r.attempts,
                            t.cold_attempts,
                            t.hot_attempts,
                            t.hot_commits,
                            r.direct,
                            r.batches,
                            r.committed,
                            t.pair_requests,
                            t.pairs,
                            r.withdrawn,
                            r.probes.words,
                            r.probes.rmws,
                            r.probes.levels,
                            r.p95,
                            r.p99,
                            r.switches,
                            r.local,
                            r.patient,
                            r.probes.election_cas,
                            r.probes.delays
                        );
                    }
                }
            }
        }
    }
}

pub(super) fn run(args: &[String]) {
    match args {
        [mode] if mode == "speed" => suite::<false>(METHODS, LOADS, METHODS.len(), 48),
        [mode] if mode == "diagnostic" => suite::<true>(METHODS, LOADS, 3, 24),
        [mode] if mode == "simulate" => simulation::run(),
        [mode] if mode == "pilot" => suite::<false>(PILOT, &["private", "hot"], 5, 48),
        [mode] if mode == "tuning" => suite::<false>(TUNING, &["hot"], 6, 48),
        [mode] if mode == "sizes" => {
            let (slot, target) = dispatch::sizes();
            println!(
                "hub,slot,target,index,selector,config,record,context_double,tx,store_1024,store_8192"
            );
            println!(
                "{},{slot},{target},{},{},{},{},{},{},{},{}",
                size_of::<Hub>(),
                size_of::<index::Index>(),
                size_of::<Selector>(),
                size_of::<Config>(),
                size_of::<Record>(),
                size_of::<batch::Context<SsStmDouble, 16, 16>>(),
                size_of::<<SsStmDouble as Backend>::Tx<'static, N, 16, 16>>(),
                size_of::<batch::Stm<SsStmDouble, N>>(),
                size_of::<batch::Stm<SsStmDouble, 8192>>()
            );
        }
        _ => panic!("usage: ss_stm_paths --hierarchy pilot|tuning|speed|diagnostic|simulate|sizes"),
    }
}

#[cfg(test)]
#[path = "hierarchy/tests.rs"]
mod tests;
