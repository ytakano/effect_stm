//! Drive the AOT calls to both boundaries under controlled contention.
//! This peer and its script are linked only in the unit test executable.
use super::*;
use crate::{details, input::Input, metadata::Manifest, verify::Run};
use std::{cell::Cell, fs};
use stm::{Attempt, Fault};

struct Contended;
thread_local! {
    static DENY: Cell<u32> = const { Cell::new(0) };
}

impl Backend for Contended {
    const ID: &'static str = GlobalLock::ID;
    type Store<const N: usize> = <GlobalLock as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = <GlobalLock as Backend>::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        <GlobalLock as Backend>::Tx<'a, N, R, W>;

    fn init<const N: usize>(values: [u32; N]) -> Self::Store<N> {
        GlobalLock::init(values)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        GlobalLock::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        GlobalLock::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        if DENY.get() == 0 {
            return GlobalLock::begin(store, scratch);
        }
        DENY.set(DENY.get() - 1);
        let mut peer = GlobalLock::scratch::<1, 1>();
        let held = GlobalLock::begin(store, &mut peer).unwrap();
        let result = GlobalLock::begin(store, scratch);
        held.abort();
        result
    }
}

#[cfg(feature = "diagnostic")]
type BackendUnderTest = Measured<Contended>;
#[cfg(not(feature = "diagnostic"))]
type BackendUnderTest = Contended;

fn exercise(input: &Input, data: &mut Measurement) -> Result<()> {
    const LATENCY: bool = !cfg!(feature = "diagnostic");
    let policy = Policy::max_attempts(8).unwrap();
    let db = ring::Stm::<BackendUnderTest, N>::new(input.initial.as_slice().try_into()?);
    let start = Instant::now();
    for (stream, worker) in input.streams.iter().zip(&mut data.workers) {
        let mut out = Output::new::<LATENCY>(worker.cpu, stream.requests.len())?;
        let mut contexts = [
            ring::Context::<_, EXTENDED_R, W>::new(),
            ring::Context::new(),
        ];
        for (i, &op) in stream.requests.iter().enumerate() {
            let QueueOp {
                queue,
                head,
                tail,
                enqueue,
            } = QueueOp::new(&db, op)?;
            out.operations[i] = op.kind();
            // Fill for 128 pairs, drain for 256, then add 16 IDs so
            // worker 1 can execute all 400 pairs without blocking.
            let pair = i / 2;
            let lost = enqueue.is_some() == (128..384).contains(&pair);
            let denied = if stream.worker != 0 {
                0
            } else if lost {
                8
            } else if pair == 127 || pair == 383 {
                1
            } else {
                0
            };
            DENY.set(denied);
            let cx = &mut contexts[usize::from(enqueue.is_none())];
            if let Some(id) = enqueue {
                record!(
                    out,
                    i,
                    LATENCY,
                    cx,
                    policy,
                    ring::enqueue::bind(&db, queue, head, tail, id)
                );
            } else {
                record!(
                    out,
                    i,
                    LATENCY,
                    cx,
                    policy,
                    ring::dequeue::bind(&db, queue, head, tail)
                );
            }
            assert_eq!(DENY.get(), 0);
            if denied == 1 {
                assert_eq!(out.reports[i].result, Err(Error::WouldBlock));
                assert_eq!((out.reports[i].attempts, out.reports[i].conflicts), (2, 1));
                #[cfg(feature = "diagnostic")]
                {
                    let r = out.diagnostic.requests[i];
                    assert_eq!((r.counts.aborts, r.counts.begin_failures), (1, 1));
                    assert_eq!((r.final_read_slots, r.final_write_slots), (2, 0));
                }
            }
        }
        #[cfg(feature = "diagnostic")]
        <ring::Stm<BackendUnderTest, N> as Benchmark>::finish(contexts, &mut out)?;
        *worker = out.stats(stream.worker);
    }
    data.elapsed_ns = nanos(start.elapsed());
    data.final_cells = db.into_values().into();
    Ok(())
}

#[test]
fn ring_real_aot_full_and_empty_verify_and_summarize() -> Result<()> {
    let root = std::env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("ring-aot-{}", std::process::id()));
    fs::create_dir(&root)?;
    let mode = if cfg!(feature = "diagnostic") {
        Mode::Diagnostic
    } else {
        Mode::Latency
    };
    let source = include_str!("../../../../bench/smoke.toml")
        .replace(
            r#""read8", "private-inc", "hot-inc", "transfer", "mixed""#,
            r#""ring""#,
        )
        .replace("read_cap = 16", "read_cap = 17")
        .replace("workers = [1, 2]", "workers = [2]")
        .replace("requests_per_worker = 1000", "requests_per_worker = 800")
        .replace("max_attempts = [1, 8]", "max_attempts = [8]")
        .replace("seeds = [11, 29]", "seeds = [11]")
        .replace(
            "throughput",
            if mode == Mode::Latency {
                "latency"
            } else {
                "diagnostic"
            },
        );
    let manifest = Manifest::new(&source, mode, None)?;
    fs::write(root.join("config.toml"), source)?;
    fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    crate::run(&root, &manifest, &crate::budget::Budget::default())?;
    let group = manifest.config.groups().next().unwrap();
    let input = group.generate(800);
    let input_hash = crate::hash(&input)?;
    let trial = Trial {
        manifest: &manifest,
        group,
        limit: 8,
        order: 0,
        backend: lookup(GlobalLock::ID)?,
        input: &input,
        input_hash: &input_hash,
    };
    let log = root.join("runs.jsonl");
    let mut rows = fs::read_to_string(&log)?
        .lines()
        .map(serde_json::from_str::<Run>)
        .collect::<Result<Vec<_>, _>>()?;
    let file = root.join(format!("workers/{}.json.zst", trial.id()));
    let (mut data, _) = details::load(
        &file,
        &rows[0].details_compression,
        details::worker_limit(mode, 2, 800)?,
    )?;
    exercise(&input, &mut data)?;
    trial.check(&data)?;
    rows[0] = trial.row(&data, true, details::write(fs::File::create(file)?, &data)?);
    assert_eq!(
        rows[0].other_errors,
        BTreeMap::from([("WouldBlock".into(), 2)])
    );
    fs::write(
        log,
        rows.iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()?
            .join("\n"),
    )?;
    crate::inspect(&root, "verify", None)?;
    crate::inspect(&root, "summarize", None)?;
    let text = fs::read_to_string(root.join("paired.csv"))?;
    let header = text.lines().next().unwrap();
    for (op, c, l, b, streak) in [
        ("enqueue", 543, 256, 1, 256),
        ("dequeue", 655, 144, 1, 128),
        ("all", 1198, 400, 2, 2),
    ] {
        let row = text
            .lines()
            .skip(1)
            .find(|line| line.starts_with("global-try,") && line.split(',').nth(8) == Some(op))
            .unwrap();
        let fields: BTreeMap<_, _> = header.split(',').zip(row.split(',')).collect();
        let mut expected = vec![
            ("commits", c),
            ("retry_limit", l),
            ("would_block", b),
            ("attempts", c + l * 8 + b * 2),
            ("conflicts", l * 8 + b),
            ("nonfinal_conflicts", l * 7 + b),
            ("max_retry_streak", streak),
        ];
        expected.push((
            if mode == Mode::Latency {
                "would_block_samples"
            } else {
                "aborts"
            },
            b,
        ));
        for (key, value) in expected {
            assert_eq!(fields[key].parse::<f64>()?, f64::from(value), "{op} {key}");
        }
        assert_eq!(fields["would_block_rate"].parse::<f64>()?, 0.00125);
    }
    let index = data.workers[0]
        .terminal
        .iter()
        .position(Terminal::is_blocked)
        .unwrap();
    let worker = &mut data.workers[0];
    worker.conflicts[index] += 1;
    assert!(trial.check(&data).is_err());
    data.workers[0].conflicts[index] -= 1;
    data.workers[0].errors.clear();
    assert!(trial.check(&data).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}
