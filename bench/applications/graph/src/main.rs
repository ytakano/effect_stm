#![forbid(unsafe_code)]
mod engine;
mod model;
mod run;
mod schedule;
mod transitions;

#[cfg(test)]
mod tests;
use model::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn parse() -> Value {
    let mut args = std::env::args().skip(1);
    let mut flags = BTreeSet::new();
    let mut opts = BTreeMap::new();
    while let Some(arg) = args.next() {
        if matches!(
            arg.as_str(),
            "--verify" | "--observe" | "--diagnostic" | "--transitions"
        ) {
            assert!(flags.insert(arg), "duplicate flag");
        } else {
            assert!(
                opts.insert(arg, args.next().expect("missing value"))
                    .is_none(),
                "duplicate option"
            );
        }
    }
    if flags.contains("--transitions") {
        assert!(opts.is_empty() && flags.len() == 1);
        return transitions::tables();
    }
    let seed: u64 = opts
        .remove("--seed")
        .expect("--seed required")
        .parse()
        .unwrap();
    if let Some(case) = opts.remove("--first") {
        let samples: u64 = opts
            .remove("--samples")
            .expect("--samples required")
            .parse()
            .unwrap();
        assert!(
            matches!(case.as_str(), "social" | "chain" | "branch")
                && samples > 0
                && flags.is_empty()
                && opts.is_empty()
        );
        let mut out = Vec::new();
        for seed in seed..seed.checked_add(samples).unwrap() {
            let mut g = Graph::hand(&case);
            let machine = engine::create(&g, "ss-auto");
            let mut worker = machine.worker();
            let mut scheduler = schedule::Scheduler::new(&g, 1);
            let initial = g.clone();
            let mut stream = Stream::new(&g, seed, 1, false);
            if case == "social" {
                stream.rate = 1.0;
            }
            stream.stop = f64::INFINITY;
            loop {
                let e = stream.next().unwrap();
                assert!(scheduler.push(e));
                let code = worker(scheduler.jobs[0]).code.unwrap();
                scheduler.complete(&[code]);
                assert_eq!(code, g.step(e).1);
                let kind = match code {
                    1 | 2 => "imitate",
                    3 => "rewire",
                    4 => "attach",
                    5 => "detach",
                    _ => continue,
                };
                out.push(json!({"seed":seed,"time":e.time,"kind":kind}));
                break;
            }
            drop(worker);
            assert_eq!(machine.recover(&initial).unwrap(), g);
        }
        return Value::Array(out);
    }
    let mut take = |k: &str| opts.remove(k).unwrap_or_else(|| panic!("missing {k}"));
    let c = Config {
        case: take("--case"),
        size: take("--size").parse().unwrap(),
        shape: take("--shape"),
        prob: take("--prob").parse().unwrap(),
        clock: take("--clock"),
        batch: take("--batch").parse().unwrap(),
        method: take("--method"),
        workers: take("--workers").parse().unwrap(),
        cpus: take("--cpus")
            .split(',')
            .map(|i| i.parse().unwrap())
            .collect(),
        seed,
        initial_seed: opts
            .remove("--initial-seed")
            .map_or(42, |x| x.parse().unwrap()),
        verify: flags.contains("--verify"),
        observe: flags.contains("--observe"),
        diagnostic: flags.contains("--diagnostic"),
    };
    assert!(opts.is_empty(), "unknown arguments");
    assert!(matches!(c.size, 64 | 1024 | 16384) && matches!(c.batch, 1 | 64 | 1024));
    assert!(matches!(
        c.method.as_str(),
        "seq"
            | "staged"
            | "mutex"
            | "direct"
            | "ss-auto"
            | "ss-cell"
            | "ss-identity"
            | "tl2"
            | "norec"
    ));
    assert!(
        matches!(c.workers, 1 | 3 | 5 | 7)
            && c.cpus.len() == c.workers
            && c.cpus.iter().collect::<BTreeSet<_>>().len() == c.workers
    );
    assert!(c.workers == 1 || !matches!(c.method.as_str(), "seq" | "staged"));
    assert!(matches!(c.clock.as_str(), "continuous" | "discrete"));
    match c.case.as_str() {
        "social" => assert!(matches!(c.shape.as_str(), "ring" | "star") && c.prob <= 2),
        "chain" | "branch" => assert!(
            matches!(c.shape.as_str(), "one" | "many") && c.prob == 0 && c.clock == "continuous"
        ),
        _ => panic!("unknown model"),
    }
    run::run(&c)
}

fn main() {
    let result = std::thread::Builder::new()
        .stack_size(128 * 1024 * 1024)
        .spawn(parse)
        .unwrap()
        .join()
        .unwrap();
    println!("{result}");
}
