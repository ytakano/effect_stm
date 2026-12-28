//! The builder inserts the original STAMP modules and layout constants.
#![forbid(unsafe_code)]

use std::{hint::black_box, time::Instant};
use stm::{
    Backend, Counters,
    dispatch::{BoundCall, Store},
    spi::ScanDetails,
};
use stm_backends::{
    SS_ADAPTIVE, SS_INDEX, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_REREAD, SS_SELECTIVE,
    SS_STATIC, SsStm, SsStmWithCounters,
};

// STAMP's direct executor prepares and decodes the module's common request.
fn issue<S: Store<Failure = stm::Error>, C: BoundCall<S>>(
    db: S,
    cx: &mut S::Context,
    call: C,
    budget: u32,
) -> C::Output {
    let p = black_box(call).prepare(&db).unwrap();
    let policy = stm::Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(budget);
    let report = db.run(cx, p.request, policy).map(C::decode);
    assert_eq!((report.attempts, report.conflicts), (1, 0));
    report.result.unwrap()
}

// Only the bound calls and output buffer stores are timed. Check every word
// before reusing the small buffer. Diagnostics cover the last valid position.
fn measure<const W: usize>(
    diag: bool,
    cells: &[u32],
    start: usize,
    rows: usize,
    mut call: impl FnMut(usize) -> [u32; W],
) -> (usize, u64, u128) {
    let mut results = [[0; W]; 512];
    let mut elapsed = 0;
    let mut checksum = 0;
    let mut next = if diag { rows - 1 } else { 0 };
    let batches = if diag { 1 } else { 512 };
    let size = if diag { 1 } else { results.len() };
    if !diag {
        for i in 0..1024 {
            black_box(call(start + W * (i % rows)));
        }
    }
    for _ in 0..batches {
        let first = next;
        let before = (!diag).then(Instant::now);
        for row in &mut results[..size] {
            *row = black_box(call(black_box(start + next * W)));
            next = (next + 1) % rows;
        }
        if let Some(t) = before {
            elapsed += t.elapsed().as_nanos();
        }
        for (i, row) in results[..size].iter().enumerate() {
            let pos = start + (first + i) % rows * W;
            assert_eq!(row.as_slice(), &cells[pos..pos + W]);
            checksum += row.iter().copied().map(u64::from).sum::<u64>();
        }
    }
    (batches * size, checksum, elapsed)
}

fn emit(
    name: &str,
    n: usize,
    positions: usize,
    values: &[u32],
    result: (usize, u64, u128),
    diagnostics: Option<(ScanDetails, Counters)>,
) {
    let (requests, checksum, elapsed) = result;
    let metrics = if let Some((d, counts)) = diagnostics {
        assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(
            counts.validations,
            Some(d.revalidate.calls + d.finalize.calls)
        );
        format!(
            r#""slot_first":{},"slot_hits":{},"loop_prepared":{},"loop_extensions":{},"prefetched":{},"revalidate_calls":{},"revalidate":{},"cas_attempts":{},"scanned_entries":{}"#,
            d.slot_first,
            d.slot_hits,
            d.loop_prepared,
            d.loop_extensions,
            d.prefetched,
            d.revalidate.calls,
            d.revalidate.entries,
            counts.cas_attempts.unwrap(),
            d.scanned_entries()
        )
    } else {
        format!(r#""elapsed_ns":{elapsed}"#)
    };
    println!(
        r#"{{"case":"{name}","n":{n},"stop":{positions},"ordered":{SS_ORDERED},"position":{SS_POSITION},"static":{SS_STATIC},"adaptive":{SS_ADAPTIVE},"loop_prefetch":{SS_LOOP_PREFETCH},"index":"{SS_INDEX}","reread":{SS_REREAD},"selective":{SS_SELECTIVE},"requests":{requests},"checksum":{checksum},"cells":{values:?},{metrics}}}"#
    );
}

macro_rules! probe {
    ($name:ident, $diag:expr, $words:expr, $start:expr, $rows:expr, |$db:ident, $cx:ident, $at:ident| $body:expr) => {{
        let initial: [u32; N] = std::array::from_fn(|i| i as u32 + 1);
        let store = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
        let $db = &store;
        let mut context = Store::context(&$db);
        let result = measure::<$words>($diag, &initial, $start, $rows, |$at| {
            let $cx = &mut context;
            $body
        });
        let scans = $diag.then(|| {
            (
                context.scan_details().unwrap(),
                context.take_counters().unwrap(),
            )
        });
        let cells = store.into_values();
        assert_eq!(cells, initial);
        emit(stringify!($name), $words, $rows, &cells, result, scans);
    }};
}

mod labyrinth {
    use super::*;
    // INSERT labyrinth

    pub fn run<B: Backend>(diag: bool) {
        probe!(copy_grid, diag, 8, 0, WORDS / 8, |db, cx, at| {
            let call = tx::copy_grid::bind(db, db.values().slice(at).unwrap()).unwrap();
            let v = issue(db, cx, call, BUDGET);
            [v.a, v.b, v.c, v.d, v.e, v.f, v.g, v.h]
        });
    }
}

mod kmeans {
    use super::*;
    // INSERT kmeans

    pub fn run<B: Backend>(diag: bool) {
        probe!(aggregate, diag, 17, SUMS, MAX_CLUSTERS, |db, cx, at| {
            let call = tx::aggregate::bind(db, db.values().slice(at).unwrap()).unwrap();
            let v = issue(db, cx, call, BUDGET);
            [
                (v.first >> 32) as u32,
                v.first as u32,
                v.b,
                v.c,
                v.d,
                v.e,
                v.f,
                v.g,
                v.h,
                v.i,
                v.j,
                v.k,
                v.l,
                v.m,
                v.n,
                v.o,
                v.p,
            ]
        });
        probe!(load, diag, 1, NEXT, 3, |db, cx, at| {
            let call = tx::load::bind(db, db.values().at(at).unwrap()).unwrap();
            [issue(db, cx, call, BUDGET)]
        });
    }
}

fn run<B: Backend>(diag: bool) {
    labyrinth::run::<B>(diag);
    kmeans::run::<B>(diag);
}

fn main() {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => run::<SsStm>(false),
        [arg] if arg == "diag" => run::<SsStmWithCounters>(true),
        _ => panic!("usage: transactions [diag]"),
    }
}
