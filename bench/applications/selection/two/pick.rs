// Appended to the original writes.rs DSL and initializers by pick.py.
use stm_backends::SS_PICK;

fn run<B: Backend>(case: &str, requests: u32, timed: bool) -> (u64, u128, tx::Context<B, N, M>) {
    let mixed = case == "mixed";
    let mut initial_values = [0; N + M];
    initial_values[..N].copy_from_slice(&initial(if mixed { "ascending" } else { case }));
    if mixed {
        initial_values[N..].copy_from_slice(&initial("duplicate")[M..]);
    }
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial_values)).unwrap();
    let mut cx = tx::Context::<B, N, M>::new();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(tx::update::K);
    let mut checksum = 0;
    let start = timed.then(Instant::now);
    for i in 0..requests {
        let offset = if mixed && i % 2 == 0 { N } else { M };
        let request = tx::update::bind(
            &db,
            db.values().slice(offset).unwrap(),
            db.values().slice(0).unwrap(),
            M as u32,
            if case == "break" { 0 } else { M as u32 },
        )
        .unwrap();
        let report = black_box(request).run(&mut cx, policy);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        checksum += u64::from(report.result.unwrap());
    }
    let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
    // Execute the same two passes sequentially, outside the measurement.
    let mut expected = initial_values;
    let mut sum = 0u64;
    for i in 0..requests {
        let offset = if mixed && i % 2 == 0 { N } else { M };
        if case != "break" {
            for &key in &expected[offset..offset + M] {
                sum += u64::from(expected[key as usize]);
            }
        }
        for j in offset..offset + M {
            let key = expected[j] as usize;
            sum += u64::from(expected[key]);
            expected[key] += 1;
        }
    }
    assert_eq!(db.into_values(), expected);
    assert_eq!(checksum, sum);
    (checksum, elapsed, cx)
}

fn main() {
    let diagnostic = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "diag" => true,
        _ => panic!("usage: pick [diag]"),
    };
    for case in [
        "ascending",
        "descending",
        "shuffled",
        "duplicate",
        "break",
        "mixed",
    ] {
        let (requests, checksum, metrics) = if diagnostic {
            let n = if case == "mixed" { 4 } else { 1 };
            let (checksum, _, mut cx) = run::<SsStmWithCounters>(case, n, false);
            let d = cx.scan_details().unwrap();
            let counts = cx.take_counters().unwrap();
            let cas = counts.cas_attempts.unwrap();
            assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
            let metrics = format!(
                r#""position_hits":{},"revalidate":{},"link":{},"pending":{},"loop_prepared":{},"prefetched":{},"cas_attempts":{cas},"slot":{},"rereads":{},"scanned_entries":{}"#,
                d.position_hits,
                d.revalidate.entries,
                d.link.entries,
                d.pending.entries,
                d.loop_prepared,
                d.prefetched,
                d.slot.entries,
                d.rereads,
                d.scanned_entries()
            );
            (n, checksum, metrics)
        } else {
            run::<SsStm>(case, 256, false);
            let (checksum, elapsed, _) = run::<SsStm>(case, REQUESTS, true);
            (REQUESTS, checksum, format!(r#""elapsed_ns":{elapsed}"#))
        };
        println!(
            r#"{{"case":"{case}","m":{M},"pick":{SS_PICK},"compact":{SS_COMPACT},"ordered":{SS_ORDERED},"position":{SS_POSITION},"loop_prefetch":{SS_LOOP_PREFETCH},"requests":{requests},"checksum":{checksum},{metrics}}}"#
        );
    }
}
