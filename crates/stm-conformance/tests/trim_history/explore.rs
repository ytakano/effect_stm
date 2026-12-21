//! Explore both starting workers and all prefixes with at most two
//! preemptions. Finishing a worker forces a switch at no extra cost.
use super::*;
use schedule::Mode;
use std::{
    fs,
    io::{BufWriter, Write},
    path::PathBuf,
};

fn encode(choices: &str) -> String {
    let mut runs = vec![0usize];
    let mut previous = choices.as_bytes()[0];
    for byte in choices.bytes() {
        if previous != byte {
            runs.push(0);
            previous = byte;
        }
        *runs.last_mut().unwrap() += 1;
    }
    format!(
        "{}/{}",
        &choices[..1],
        runs.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("-")
    )
}

fn decode(code: &str) -> String {
    let (first, runs) = code.split_once('/').unwrap();
    assert!(matches!(first, "0" | "1"));
    let mut worker = first == "1";
    let mut result = String::new();
    for run in runs.split('-') {
        let n = run.parse::<usize>().unwrap();
        assert!(n > 0 && n <= 4096 - result.len());
        result.extend(std::iter::repeat_n(if worker { '1' } else { '0' }, n));
        worker = !worker;
    }
    assert_eq!(encode(&result), code);
    result
}

fn directory() -> PathBuf {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/stm-trim-history")
        .join(profile)
}

fn model<B: SegmentedBackend, M: Driver>() {
    let dir = directory();
    fs::create_dir_all(&dir).unwrap();
    let source = format!("{}-{:?}", B::ID, M::SCHEME);
    let path = dir.join(format!("{source}.txt"));
    let mut log = BufWriter::new(fs::File::create(&path).unwrap());
    writeln!(
        log,
        "# {source} SeqCst workers=2 attempts=1 switches<=2 forced=excluded"
    )
    .unwrap();
    let mut total = 0;
    let mut prefixes = 0;
    let mut shortest = None;
    for &case in CASES {
        let state = State::new::<Observed<B>, M>(case.1);
        let mut queue = vec![String::new()];
        let mut counts = [0usize; 3];
        let mut max_events = 0;
        let start = prefixes;
        writeln!(log, "# {case:?} initial={:?}", state.published()).unwrap();
        while let Some(prefix) = queue.pop() {
            let (run, result) = run::execute::<B, M>(case, &prefix, Mode::Explore(&mut queue));
            let code = encode(&run.choices);
            writeln!(log, "{source} {} {code}", case.0).unwrap();
            prefixes += run.trace.len();
            max_events = max_events.max(run.choices.len());
            if let Err(n) = result
                && shortest.is_none_or(|old| n < old)
            {
                shortest = Some(n);
                fs::write(path.with_extension("failure.txt"), format!(
                    "{source} {} {code}\nprefix={n} initial={state:?} final={:?} status={:?}\n{:#?}",
                    case.0, run.final_image, run.final_status, &run.trace[..n.min(run.trace.len())]
                )).unwrap();
            }
            if counts[run.switches] == 0 {
                let (again, checked) = run::execute::<B, M>(case, &decode(&code), Mode::Replay);
                assert_eq!(again, run);
                assert_eq!(checked, result);
            }
            counts[run.switches] += 1;
        }
        assert_eq!(counts[0], 2);
        assert!(counts.iter().all(|&n| n > 0));
        let completed = counts.iter().sum::<usize>();
        total += completed;
        writeln!(
            log,
            "# {} completed={completed} prefixes={} by_switches={counts:?} max_steps={max_events}",
            case.0,
            prefixes - start
        )
        .unwrap();
        log.flush().unwrap();
    }
    writeln!(
        log,
        "# completed={total} prefixes={prefixes} cutoff=0 shortest_failure={shortest:?}"
    )
    .unwrap();
    log.flush().unwrap();
    assert_eq!(shortest, None, "see {}", path.display());
    println!("{source} completed={total} prefixes={prefixes}");
}

fn every_policy<B: SegmentedBackend>() {
    model::<B, stm::FreeList>();
    model::<B, stm::WorkerFreeList<2>>();
    model::<B, stm::Indexed>();
    model::<B, stm::Bitmap>();
    model::<B, stm::HierarchicalBitmap>();
}

macro_rules! backends {
    ($($test:ident: $b:ty),+) => {
        $(
            #[test]
            fn $test() {
                every_policy::<$b>();
            }
        )+

        #[test]
        #[ignore = "set STM_TRIM_REPLAY to one non-comment line"]
        fn replay() {
            use stm_spi::Backend;
            let input = std::env::var("STM_TRIM_REPLAY").unwrap();
            let fields: Vec<_> = input.split_whitespace().collect();
            let [source, name, code] = fields[..] else { panic!("expected source, case and choices") };
            let (backend, scheme) = source.rsplit_once('-').unwrap();
            let case = *CASES.iter().find(|c| c.0 == name).unwrap();
            let choices = decode(code);
            match backend {
                $(<$b>::ID => replay_policy::<$b>(scheme, case, &choices),)+
                _ => panic!("unknown backend"),
            }
        }
    };
}

fn replay_policy<B: SegmentedBackend>(scheme: &str, case: Case, choices: &str) {
    let (run, result) = match scheme {
        "List" => run::execute::<B, stm::FreeList>(case, choices, Mode::Replay),
        "Worker" => run::execute::<B, stm::WorkerFreeList<2>>(case, choices, Mode::Replay),
        "Index" => run::execute::<B, stm::Indexed>(case, choices, Mode::Replay),
        "Bits" => run::execute::<B, stm::Bitmap>(case, choices, Mode::Replay),
        "Tree" => run::execute::<B, stm::HierarchicalBitmap>(case, choices, Mode::Replay),
        _ => panic!("unknown policy"),
    };
    println!("{case:?} {run:#?}");
    assert!(result.is_ok(), "{result:?}");
}

backends!(
    global: Global<Recorder>,
    tl2: Tl2<Recorder>,
    norec: Norec<Recorder>,
    dctl: Dctl<Recorder>,
    dcotl: Dcotl<Recorder>,
    two_plsf: TwoPlsf<Recorder>,
    multiverse: Multiverse<Recorder>
);
