#![forbid(unsafe_code)]
mod effect;
use std::{sync::Barrier, thread, time::Instant};

const FLOWS: usize = 8192;
const PARTS: usize = 16;
const FULL: u32 = (1 << PARTS) - 1;
struct Stats {
    ms: f64,
    conflicts: u64,
    grouped: u64,
}
fn measure<F: FnMut(usize, u32) -> (u32, u32, bool)>(
    workers: usize,
    packets: &[(usize, u32)],
    make: impl Fn(usize) -> F + Sync,
) -> Stats {
    let mixed = packets[0].1 != 0;
    let data: Vec<_> = (0..=FLOWS)
        .map(|i| {
            let mut s = [b'x'; 128];
            if i % 10 == 0 {
                s[70..74].copy_from_slice(b"test");
            }
            s
        })
        .collect();
    let ready = &Barrier::new(workers + 1);
    let start = &Barrier::new(workers + 1);
    let make = &make;
    let data = &data;
    let (t, rows) = thread::scope(|s| {
        let threads: Vec<_> = (0..workers)
            .map(|id| {
                s.spawn(move || {
                    let mut tx = make(id);
                    let mut log = vec![(0u32, 0u32, false); packets.len() / workers];
                    let mut conflicts = 0u64;
                    let mut grouped = 0u64;
                    ready.wait();
                    start.wait();
                    for slot in &mut log {
                        let (n, c, g) = tx(0, 0);
                        conflicts += u64::from(c);
                        grouped += u64::from(g);
                        let (flow, bit) = packets[n as usize - 1];
                        let (flags, hit) = if mixed {
                            let (flags, c, g) = tx(flow, bit);
                            conflicts += u64::from(c);
                            grouped += u64::from(g);
                            (
                                flags,
                                flags == FULL && data[flow].windows(4).any(|w| w == b"test"),
                            )
                        } else {
                            (0, false)
                        };
                        *slot = (n, flags, hit);
                    }
                    (Instant::now(), log, conflicts, grouped)
                })
            })
            .collect();
        ready.wait();
        let t = Instant::now();
        start.wait();
        (
            t,
            threads
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>(),
        )
    });
    let ms = rows
        .iter()
        .map(|r| r.0)
        .max()
        .unwrap()
        .duration_since(t)
        .as_secs_f64()
        * 1000.;
    let mut seen = vec![false; packets.len()];
    let mut states = vec![[0u32; PARTS]; FLOWS + 1];
    let (mut conflicts, mut grouped) = (0, 0);
    for (_, log, c, g) in rows {
        conflicts += c;
        grouped += g;
        for (n, flags, hit) in log {
            let i = n as usize - 1;
            assert!(!std::mem::replace(&mut seen[i], true));
            if mixed {
                let (flow, bit) = packets[i];
                assert_ne!(flags & bit, 0);
                let rank = flags.count_ones() as usize - 1;
                assert_eq!(states[flow][rank], 0);
                states[flow][rank] = flags;
                assert_eq!(hit, flags == FULL && flow % 10 == 0);
            }
        }
    }
    assert!(seen.iter().all(|&b| b));
    if mixed {
        for row in &states[1..] {
            assert_eq!(row[PARTS - 1], FULL);
            assert!(row.windows(2).all(|w| w[0] & w[1] == w[0]));
        }
    }
    Stats {
        ms,
        conflicts,
        grouped,
    }
}

fn main() {
    println!("round,workers,mixed,name,ms,mpps,conflicts,grouped");
    for r in 0..=9 {
        let mut seed = r as u64 + 19;
        let mut input: Vec<_> = (1..=FLOWS)
            .flat_map(|f| (0..PARTS).map(move |j| (f, 1u32 << j)))
            .collect();
        for i in (1..input.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            input.swap(i, seed as usize % (i + 1));
        }
        for &workers in &[1, 4, 8, 16] {
            for mixed in [true, false] {
                let queue = vec![(0, 0); input.len()];
                let packets = if mixed { &input } else { &queue };
                let a = effect::run(workers, packets);
                println!(
                    "{r},{workers},{mixed},cell-multi,{:.6},{:.6},{},{}",
                    a.ms,
                    input.len() as f64 / a.ms / 1000.,
                    a.conflicts,
                    a.grouped
                );
            }
        }
    }
}
