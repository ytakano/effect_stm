//! Single-worker shift and paired-update probes. Diagnostic runs have no timer.
#![forbid(unsafe_code)]

use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy, dispatch::Report};
use stm_backends::{
    SS_ADAPTIVE, SS_INDEX, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_RANGE, SS_REREAD,
    SS_SELECTIVE, SS_STATIC, SsStm, SsStmWithCounters,
};

fn run<B: Backend, const N: usize, const R: usize, const W: usize>(
    name: &str,
    n: usize,
    initial: [u32; N],
    requests: u32,
    diag: bool,
    mut call: impl FnMut(&tx::Stm<B, N>, &mut tx::Context<B, R, W>, u32) -> Report<u32>,
) {
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
    let mut cx = tx::Context::<B, R, W>::new();
    if !diag {
        let warm = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
        for r in 0..64 {
            black_box(call(&warm, &mut cx, r).result.unwrap());
        }
    }
    let count = if diag { 1 } else { requests };
    let mut checksum = 0u64;
    let start = (!diag).then(Instant::now);
    for r in 0..count {
        let report = call(&db, &mut cx, r);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        checksum += u64::from(report.result.unwrap());
    }
    let metrics = if let Some(t) = start {
        let elapsed = t.elapsed().as_nanos();
        format!(r#""elapsed_ns":{elapsed}"#)
    } else {
        let d = cx.scan_details().unwrap();
        let stats = cx.take_counters().unwrap();
        assert_eq!(stats.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(
            stats.validations,
            Some(d.revalidate.calls + d.finalize.calls)
        );
        format!(
            r#""slot_first":{},"slot_hits":{},"slot":{},"position_hits":{},"rereads":{},"pending":{},"link":{},"revalidate":{},"revalidate_calls":{},"finalize":{},"loop_prepared":{},"loop_extensions":{},"prefetched":{},"cas_attempts":{},"scanned_entries":{}"#,
            d.slot_first,
            d.slot_hits,
            d.slot.entries,
            d.position_hits,
            d.rereads,
            d.pending.entries,
            d.link.entries,
            d.revalidate.entries,
            d.revalidate.calls,
            d.finalize.entries,
            d.loop_prepared,
            d.loop_extensions,
            d.prefetched,
            stats.cas_attempts.unwrap(),
            d.scanned_entries()
        )
    };
    let values = db.into_values();
    println!(
        r#"{{"case":"{name}","n":{n},"stop":{n},"reads":{R},"writes":{W},"ordered":{SS_ORDERED},"position":{SS_POSITION},"static":{SS_STATIC},"adaptive":{SS_ADAPTIVE},"loop_prefetch":{SS_LOOP_PREFETCH},"range":{SS_RANGE},"reread":{SS_REREAD},"selective":{SS_SELECTIVE},"index":"{SS_INDEX}","requests":{count},"checksum":{checksum},"cells":{values:?},{metrics}}}"#
    );
}

fn policy(k: u32) -> Policy {
    Policy::max_attempts(8).unwrap().with_instruction_budget(k)
}

fn updates<B: Backend>(diag: bool) {
    for name in [
        "ascending",
        "descending",
        "shuffled",
        "duplicate",
        "reverse",
        "reverse-duplicate",
    ] {
        let mut values = [0; 128];
        for i in 0..64 {
            values[i] = i as u32 + 1;
            values[64 + i] = match name {
                "descending" => 63 - i,
                "duplicate" | "reverse-duplicate" => i % 32,
                _ => i,
            } as u32;
        }
        if name == "shuffled" {
            let mut state = 12345u32;
            for i in (1..64).rev() {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                values.swap(64 + i, 64 + (state >> 16) as usize % (i + 1));
            }
        }
        let reverse = name.starts_with("reverse");
        let p = policy(if reverse {
            tx::reverse::K
        } else {
            tx::update::K
        });
        run::<B, 128, 128, 64>(name, 64, values, 3000, diag, |db, cx, _| {
            let data = db.values().slice(0).unwrap();
            let keys = db.values().slice(64).unwrap();
            if reverse {
                black_box(tx::reverse::bind(db, keys, data, 64).unwrap()).run(cx, p)
            } else {
                black_box(tx::update::bind(db, keys, data, 64).unwrap()).run(cx, p)
            }
        });
    }
}

// Generate fixed iteration counts and exact write capacities on both sides of W=16.
macro_rules! probes {
    ($(($insert:ident, $delete:ident, $m:tt, $last:tt, $len:tt)),+) => {
        stm::stm_module! {
            pub mod tx {
                $(
                    pub transaction $insert(a: Array<$len, u32>, value: u32) -> u32 {
                        let mut sum = 0;
                        for j in 0..$m {
                            let i = $last - j;
                            let item = read(a[i]);
                            write(a[i+1], item);
                            sum = sum + item;
                        }
                        write(a[64], value);
                        sum
                    }
                    pub transaction $delete(a: Array<$len, u32>, value: u32) -> u32 {
                        let mut sum = 0;
                        for j in 0..$m {
                            let i = 64 + j;
                            let item = read(a[i+1]);
                            write(a[i], item);
                            sum = sum + item;
                        }
                        write(a[$last+1], value);
                        sum
                    }
                )+
                pub transaction update(keys: Array<64, u32>, data: Array<64, u32>, n: u32) -> u32 {
                    let mut first = 0;
                    for i in 0..bounded(n, 64) {
                        let key = read(keys[i]);
                        first = first + read(data[key]);
                    }
                    let mut total = first;
                    for i in 0..bounded(n, 64) {
                        let key = read(keys[i]);
                        let value = read(data[key]);
                        write(data[key], value + 1);
                        total = total + value;
                    }
                    total
                }
                pub transaction reverse(keys: Array<64, u32>, data: Array<64, u32>, n: u32) -> u32 {
                    let mut first = 0;
                    for i in 0..bounded(n, 64) {
                        let key = read(keys[i]);
                        first = first + read(data[key]);
                    }
                    let mut total = first;
                    for i in 0..bounded(n, 64) {
                        let key = read(keys[63-i]);
                        let value = read(data[key]);
                        write(data[key], value + 1);
                        total = total + value;
                    }
                    total
                }
            }
        }

        fn all<B: Backend>(diag: bool) {
            $(
                let count = 12_000_000 / ($m * $m);
                let initial: [u32; $len] = std::array::from_fn(|i| i as u32 + 1);
                let mut spare = initial;
                spare[$len-1] = 0;
                let p = policy(tx::$insert::K);
                run::<B, $len, $m, { $m+1 }>("insert", $m, spare, count, diag, |db, cx, r| {
                    let a = db.values().slice(0).unwrap();
                    black_box(tx::$insert::bind(db, a, 999+r).unwrap()).run(cx, p)
                });
                let p = policy(tx::$delete::K);
                run::<B, $len, $m, { $m+1 }>("delete", $m, initial, count, diag, |db, cx, r| {
                    let a = db.values().slice(0).unwrap();
                    black_box(tx::$delete::bind(db, a, 999+r).unwrap()).run(cx, p)
                });
            )+
            updates::<B>(diag);
        }
    };
}

probes!(
    (insert8, delete8, 8, 71, 73),
    (insert14, delete14, 14, 77, 79),
    (insert15, delete15, 15, 78, 80),
    (insert64, delete64, 64, 127, 129),
    (insert216, delete216, 216, 279, 281)
);

fn main() {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => all::<SsStm>(false),
        [arg] if arg == "diag" => all::<SsStmWithCounters>(true),
        _ => panic!("usage: weak [diag]"),
    }
}
