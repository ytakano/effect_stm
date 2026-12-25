//! Isolate payload costs from traversal and allocation. Use the compiler's
//! actual array and List descriptors with a stable, preallocated page.
use super::*;
use std::sync::Barrier;
use stm::spi::{Attempt, AttemptOutcome, Fault, SegmentGuard, SegmentedBackend};

macro_rules! layout {
    ($name:ident, $first:ident:$ty:ident $(, $word:ident)*) => {
        stm::stm_module!{
            pub mod $name {
                pub struct Item { $first:$ty $(,$word:u32)* }
                pub shared {
                    rows:[Item;16],
                    #[growable] items:List<Item,16>,
                }
                pub transaction update(i:u32)->u32 {
                    let v=read(rows[i]); write(rows[i],v);
                    items.push_back(v);
                    i
                }
            }
        }
    };
}
layout!(single, a:u32);
layout!(pair, a:u32, b);
layout!(quad, a:u32, b, c, d);
layout!(eight, a:u32, b, c, d, e, f, g, h);
layout!(wide, a:u64, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p);

pub const APPS: &[&str] = &[
    "fixed-head",
    "fixed-tail",
    "fixed-full",
    "fixed-read100",
    "fixed-read95",
    "fixed-read50",
    "fixed-update2",
    "fixed-update4",
    "fixed-update8",
    "fixed-update17",
    "fixed-spread",
    "fixed-fallback",
    "node-head",
    "node-tail",
    "node-full",
    "node-read100",
    "node-read95",
    "node-read50",
    "node-update2",
    "node-update4",
    "node-update8",
    "node-update17",
    "node-spread",
    "node-fallback",
];
const PREFIX: usize = 16 * 17;
const BATCH: u64 = 320;
struct Page<'a, C>(&'a [C]);
impl<C> SegmentGuard<C> for Page<'_, C> {
    type Cell<'a>
        = &'a C
    where
        Self: 'a;
    fn cell(&self, offset: usize) -> Option<&C> {
        self.0.get(offset)
    }
}

fn apply(mut tx: impl Attempt, slot: usize, width: usize, write: bool) -> Result<u32, Fault> {
    let old = tx.read(slot)?;
    for i in 1..width {
        assert_eq!(tx.read(slot + i)?, old);
    }
    if write {
        let new = old.checked_add(1).ok_or(Fault::Arithmetic)?;
        for i in 0..width {
            tx.write(slot + i, new)?;
        }
    }
    tx.commit()?;
    Ok(old)
}

fn measure<B: SegmentedBackend>(case: Case<'_>, mut row: Row, width: usize) -> Result<Row> {
    let (prefix, name) = row.app.split_once('-').unwrap();
    let segmented = prefix == "node";
    let stride = if segmented { width + 5 } else { width };
    let skip = if segmented { 3 } else { 0 };
    let first = if segmented { PREFIX + skip } else { 0 };
    let reads = match name {
        "head" | "tail" | "full" | "read100" => 20,
        "read95" => 19,
        "read50" => 10,
        _ => 0,
    };
    let used = if matches!(name, "head" | "tail") {
        1
    } else {
        width
    };
    let shift = if name == "tail" { width - 1 } else { 0 };
    let store = B::init([0; PREFIX]);
    let cells = (0..16 * stride)
        .map(|_| B::init_cell(0))
        .collect::<Vec<_>>();
    let ready = Barrier::new(case.clocks.len());
    let mut expected = [0u32; 16];
    let mut start = u64::MAX;
    let mut end = 0;
    thread::scope(|s| -> Result<()> {
        let mut handles = vec![];
        let (store, cells, ready) = (&store, &cells, &ready);
        for (id, cal) in case.clocks.iter().enumerate() {
            handles.push(s.spawn(move || {
                pin(cal.cpu).unwrap();
                let mut timer = Monitor::new(cal).unwrap();
                let mut scratch = B::scratch::<17, 17>();
                let mut stats = Stats::default();
                let mut hist = Histogram::default();
                let mut written = [0u32; 16];
                let key = (case.seed as usize + if name == "spread" { 2 * id } else { 0 }) % 16;
                let slot = first + key * stride + shift;
                ready.wait();
                timer.start();
                let a = raw_ns();
                let b = loop {
                    for n in 0..BATCH {
                        let write = (n * 7 + u64::from(case.seed) + id as u64) % 20 >= reads;
                        let before = if case.series == Series::Latency {
                            timer.stamp()
                        } else {
                            0
                        };
                        // Keep the same retry delay across both physical layouts
                        // to isolate slot access, including the outer resubmission.
                        let mut attempt = 0;
                        loop {
                            attempt += 1;
                            stats.attempts += 1;
                            let result = if segmented {
                                B::begin_with_segments(store, &mut scratch, Page(cells))
                                    .and_then(|tx| apply(tx, slot, used, write))
                            } else {
                                B::begin(store, &mut scratch)
                                    .and_then(|tx| apply(tx, slot, used, write))
                            };
                            match result {
                                Ok(old) => {
                                    std::hint::black_box(old);
                                    B::record_attempt(&mut scratch, AttemptOutcome::Committed);
                                    break;
                                }
                                Err(Fault::Conflict(reason)) => {
                                    stats.conflicts += 1;
                                    B::record_attempt(
                                        &mut scratch,
                                        AttemptOutcome::Conflict(reason),
                                    );
                                    assert!(attempt < 131072, "starved");
                                    if attempt % 8 == 0 {
                                        stats.failures += 1;
                                    }
                                    B::retry_backoff(&scratch, reason, 1 + (attempt - 1) % 8);
                                }
                                Err(e) => panic!("kernel fault {e:?}"),
                            }
                        }
                        if case.series == Series::Latency {
                            let after = timer.stamp();
                            hist.record(timer.elapsed_ns(before, after));
                        }
                        written[key] += u32::from(write);
                        stats.calls += 1;
                        if n % 32 == 31 {
                            timer.poll(stats.calls as usize);
                        }
                    }
                    let b = raw_ns();
                    if b - a >= case.ns {
                        break b;
                    }
                };
                timer.finish(stats.calls as usize);
                if let Some(counts) = B::take_counters(&mut scratch) {
                    stats.cas = counts.cas_attempts.unwrap();
                    stats.scans = counts.scanned_entries.unwrap();
                    stats.validations = counts.validations.unwrap();
                }
                (a, b, stats, hist, written, timer.into_trace())
            }));
        }
        for h in handles {
            let (a, b, stats, hist, written, trace) = h.join().unwrap();
            start = start.min(a);
            end = end.max(b);
            row.worker_calls.push(stats.calls);
            row.worker_ns.push(b - a);
            row.stats.merge(stats);
            row.hist.merge(hist);
            row.traces.push(trace);
            for (v, n) in expected.iter_mut().zip(written) {
                *v = v.checked_add(n).unwrap();
            }
        }
        Ok(())
    })?;
    row.ns = end - start;
    row.rounds = row.stats.calls / BATCH;
    check_traces(case.clocks, &row.traces)?;
    ensure!(row.stats.calls + row.stats.conflicts == row.stats.attempts);
    let mut image = B::into_values(store).to_vec();
    image.extend(cells.into_iter().map(B::into_value));
    let mut wanted = vec![0; image.len()];
    for (k, v) in expected.into_iter().enumerate() {
        let pos = first + k * stride;
        wanted[pos..pos + width].fill(v);
    }
    ensure!(image == wanted, "wrong payload or overwritten header");
    Ok(row)
}

pub fn run(case: Case<'_>, app: &'static str, engine: &'static str) -> Result<Row> {
    let row = Row::new(case, app, engine);
    macro_rules! select {
        ($module:ident,$width:literal) => {{
            type M = $module::__VersionGroups;
            type Identity = Separate<{ M::NODE_HEADS.len() }>;
            let fallback = $width == 1;
            if fallback {
                ensure!(M::NODE_HEADS.is_empty() && M::FAMILIES.is_empty());
            } else {
                ensure!(
                    M::NODE_HEADS.len() == $width + 5
                        && M::NODE_HEADS[3..3 + $width].iter().all(|&i| i == 3)
                );
                ensure!(
                    M::FAMILIES.len() == 1
                        && M::FAMILIES[0].rows == 16
                        && M::FAMILIES[0]
                            .columns
                            .iter()
                            .copied()
                            .eq((0..$width).map(|i| (i, $width)))
                );
            }
            match (engine, case.series == Series::Diagnostic) {
                ("ss", false) => measure::<SsStm>(case, row, $width),
                ("ss", true) => measure::<SsStmWithCounters>(case, row, $width),
                ("identity", false) => measure::<GroupedSsStm<Identity>>(case, row, $width),
                ("identity", true) => {
                    measure::<GroupedSsStmWithCounters<Identity>>(case, row, $width)
                }
                ("grouped", false) if fallback => measure::<SsStm>(case, row, $width),
                ("grouped", true) if fallback => measure::<SsStmWithCounters>(case, row, $width),
                ("grouped", false) => measure::<GroupedSsStm<M>>(case, row, $width),
                ("grouped", true) => measure::<GroupedSsStmWithCounters<M>>(case, row, $width),
                _ => unreachable!(),
            }
        }};
    }
    match app.split_once('-').unwrap().1 {
        "fallback" => select!(single, 1),
        "update2" => select!(pair, 2),
        "update8" => select!(eight, 8),
        "head" | "tail" | "full" | "update17" => select!(wide, 17),
        _ => select!(quad, 4),
    }
}
