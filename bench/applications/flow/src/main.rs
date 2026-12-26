//! Fixed-size streams of G2 polymer updates on pinned workers.
#![forbid(unsafe_code)]
#![recursion_limit = "256"]

mod groups;
#[path = "../../graph/src/model.rs"]
#[allow(
    dead_code,
    reason = "Unchanged G2 model also defines unused social and first-event helpers."
)]
mod model;
mod pipeline;
mod update;

include!(concat!(env!("OUT_DIR"), "/shared.rs"));

use groups::Parents;
use model::{Config, Graph, Stream};
use nix::{
    sched::{CpuSet, sched_getaffinity, sched_setaffinity},
    unistd::Pid,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

const BATCH: usize = 1024;

struct Roles {
    draw: Option<usize>,
    trace: Option<usize>,
    update: Vec<usize>,
    first: usize,
    partition: bool,
}

impl Roles {
    fn assign(mode: &str, cpus: &[usize], seq: bool) -> Self {
        let n = cpus.len();
        assert_eq!(
            cpus.iter().collect::<BTreeSet<_>>().len(),
            n,
            "duplicate CPU"
        );
        let (draw, trace, partition) = match (mode, n) {
            ("plain", 1) => (false, false, false),
            ("draw", 2) => (true, false, false),
            ("trace", 2) => (false, true, false),
            ("pipe", 3) => (true, true, false),
            ("components", 1 | 3 | 5 | 7) if !seq => (false, false, true),
            ("mixed", 3 | 5 | 7) if !seq => (true, true, true),
            _ => panic!("invalid CPU count or method for {mode}"),
        };
        let first = usize::from(draw);
        Self {
            draw: draw.then_some(cpus[0]),
            trace: trace.then_some(cpus[n - 1]),
            update: cpus[first..n - usize::from(trace)].to_vec(),
            first,
            partition,
        }
    }
}

fn pin(cpu: usize) {
    let mut mask = CpuSet::new();
    mask.set(cpu).expect("invalid CPU");
    let tid = Pid::from_raw(0);
    sched_setaffinity(tid, &mask).expect("CPU unavailable");
    assert_eq!(sched_getaffinity(tid).unwrap(), mask);
}

fn options() -> (Config, String) {
    let mut args = std::env::args().skip(1);
    let mut verify = false;
    let mut options = BTreeMap::new();
    while let Some(key) = args.next() {
        if key == "--verify" {
            assert!(!verify, "duplicate --verify");
            verify = true;
        } else {
            assert!(
                options
                    .insert(key, args.next().expect("missing argument"))
                    .is_none(),
                "duplicate option"
            );
        }
    }
    let mut take = |k: &str| options.remove(k).unwrap_or_else(|| panic!("missing {k}"));
    let mode = take("--mode");
    let c = Config {
        case: take("--case"),
        shape: take("--shape"),
        size: take("--size").parse().unwrap(),
        prob: take("--prob").parse().unwrap(),
        clock: take("--clock"),
        batch: take("--batch").parse().unwrap(),
        method: take("--method"),
        workers: take("--workers").parse().unwrap(),
        cpus: take("--cpus")
            .split(',')
            .map(|s| s.parse().unwrap())
            .collect(),
        seed: take("--seed").parse().unwrap(),
        initial_seed: options
            .remove("--initial-seed")
            .map_or(42, |s| s.parse().unwrap()),
        verify,
        diagnostic: false,
        observe: false,
    };
    assert!(options.is_empty(), "unknown option");
    assert!(matches!(c.case.as_str(), "chain" | "branch"));
    assert!(matches!(c.shape.as_str(), "one" | "many"));
    assert!(matches!(c.size, 64 | 1024 | 16384));
    assert!(matches!(c.method.as_str(), "seq" | "ss-auto" | "ss-cell"));
    assert!(c.prob == 0 && c.clock == "continuous" && c.batch == BATCH);
    assert_eq!(c.workers, c.cpus.len());
    (c, mode)
}

fn execute(c: &Config, mode: &str) -> Value {
    let seq = c.method == "seq";
    let roles = Roles::assign(mode, &c.cpus, seq);
    pin(roles.update[0]);
    let init = Instant::now();
    let initial = Graph::initial(c);
    let stm = (!seq).then(|| engine::create(&initial, &c.method));
    let mut sequential = seq.then(|| initial.clone());
    let init_ns = init.elapsed().as_nanos();

    let start = Instant::now();
    let parents = stm.as_ref().map(|_| Parents::new(&initial));
    let stream = Stream::new(&initial, c.seed, 0, false);
    let trace = pipeline::Trace::new(c.verify.then(|| initial.clone()));
    let mut stats = update::Stats::new(c.workers);
    let engine = stm.as_deref().zip(parents.as_ref());
    let (drawn, trace) = if roles.partition {
        let (machine, parents) = engine.unwrap();
        update::parallel(&mut stats, &roles, stream, trace, machine, parents)
    } else {
        update::single(
            &mut stats,
            &roles,
            stream,
            trace,
            sequential.as_mut(),
            engine,
        )
    };
    let digest = model::hex(trace.digest);
    let process_ns = start.elapsed().as_nanos();

    let (state, mut data) = if let Some(machine) = stm {
        let mut details = machine.metadata(&c.method);
        details["attempt_limit"] = json!(8);
        details["version_bits"] = json!(64);
        let state = machine.recover(&initial).expect("failed to recover forest");
        assert!(parents.unwrap().matches(&state), "stale parent index");
        (state, details)
    } else {
        (
            sequential.unwrap(),
            json!({"version_mode":"NA","groups":0,"group_words":0,"fallback":null}),
        )
    };
    let counts = &stats.counts;
    let committed = counts.committed();
    let changes = counts.codes[4] + counts.codes[5];
    let chunks = stats.widths.iter().sum::<usize>();
    let width_histogram: BTreeMap<usize, usize> = stats
        .widths
        .into_iter()
        .enumerate()
        .filter(|(_, n)| *n != 0)
        .collect();
    let outcomes: BTreeMap<&str, usize> = model::REASONS.into_iter().zip(counts.codes).collect();
    if let Some((index, reason)) = counts.failure {
        data["failure"] = json!({"candidate":index,"error":format!("{reason:?}")});
    } else {
        assert_eq!(drawn, trace.count, "incomplete trace");
        assert_eq!(committed, drawn, "missing or repeated update");
        assert_eq!(stats.commits.iter().sum::<usize>(), drawn);
        if let Some(expected) = trace.reference {
            assert_eq!(expected, state, "final state mismatch");
        }
    }
    let final_sample = state.observe().expect("invalid final forest");
    let values = json!({
        "case":c.case,"shape":c.shape,"size":c.size,"prob":c.prob,"clock":c.clock,
        "batch":c.batch,"mode":mode,"method":c.method,"workers":c.workers,"cpus":c.cpus,
        "seed":c.seed,"initial_seed":c.initial_seed,"diagnostic":false,"observe":false,
        "verify":c.verify,"rng":"splitmix64-v1","init_ns":init_ns,"process_ns":process_ns,
        "status":counts.status(),"invariants":counts.status()!="invalid",
        "input_hash":initial.hash(),"initial":initial.observe().unwrap(),"final":final_sample,
        "state_hash":state.hash(),"trace_hash":digest,
        "requests":committed+counts.failed,"changes":changes,"rejected":committed-changes,
        "committed":committed,"drawn":drawn,"ordered_prefix":trace.count,
        "attempts":counts.attempts,"conflicts":counts.conflicts,"retry_limits":counts.limits,
        "outcomes":outcomes,"worker_commits":stats.commits,"batches":chunks,
        "stages":chunks,"width_histogram":width_histogram,"width_unit":"chunk",
        "component_count":roles.partition.then_some(stats.component_count),
        "max_component":roles.partition.then_some(stats.max_component),
    });
    data.as_object_mut()
        .unwrap()
        .extend(values.as_object().unwrap().clone());
    data
}

fn main() {
    let (c, mode) = options();
    let output = std::thread::Builder::new()
        .stack_size(128 * 1024 * 1024)
        .spawn(move || execute(&c, &mode))
        .unwrap()
        .join()
        .unwrap();
    println!("{output}");
}

#[cfg(test)]
mod tests;
