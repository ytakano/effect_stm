// The original DSL and a list of input slices are supplied by sensitivity.py.
use stm_backends::SS_PICK;

fn run<B: Backend>(keys: &[u32], requests: u32, timed: bool) -> (u64, u128, tx::Context<B, N, M>) {
    let n = keys.len();
    assert!((1..=M).contains(&n));
    let mut values = [0; N + M];
    for (i, slot) in values[..M].iter_mut().enumerate() {
        *slot = (i + 1) as u32;
    }
    values[M..M + n].copy_from_slice(keys);
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(values)).unwrap();
    let mut cx = tx::Context::<B, N, M>::new();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(tx::update::K);
    let mut checksum = 0u64;
    let start = timed.then(Instant::now);
    for _ in 0..requests {
        let request = tx::update::bind(
            &db,
            db.values().slice(M).unwrap(),
            db.values().slice(0).unwrap(),
            n as u32,
            M as u32,
        )
        .unwrap();
        let report = black_box(request).run(&mut cx, policy);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        checksum += u64::from(report.result.unwrap());
    }
    let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
    // Interpret both passes outside the timer, including repeated destinations.
    let mut sum = 0u64;
    for _ in 0..requests {
        for &key in keys {
            sum += u64::from(values[key as usize]);
        }
        for &key in keys {
            sum += u64::from(values[key as usize]);
            values[key as usize] += 1;
        }
    }
    assert_eq!(db.into_values(), values);
    assert_eq!(checksum, sum);
    (checksum, elapsed, cx)
}

fn main() {
    let diagnostic = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "diag" => true,
        _ => panic!("usage: sensitivity [diag]"),
    };
    for &(case, keys) in CASES {
        let m = keys.len();
        let (requests, checksum, metrics) = if diagnostic {
            let (checksum, _, mut cx) = run::<SsStmWithCounters>(keys, 1, false);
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
            (1, checksum, metrics)
        } else {
            run::<SsStm>(keys, 256, false);
            let (checksum, elapsed, _) = run::<SsStm>(keys, REQUESTS, true);
            (REQUESTS, checksum, format!(r#""elapsed_ns":{elapsed}"#))
        };
        println!(
            r#"{{"case":"{case}","m":{m},"pick":{SS_PICK},"compact":{SS_COMPACT},"ordered":{SS_ORDERED},"position":{SS_POSITION},"loop_prefetch":{SS_LOOP_PREFETCH},"requests":{requests},"checksum":{checksum},{metrics}}}"#
        );
    }
}
