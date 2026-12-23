//! Run tiled Labyrinth with Multi-cell Double and uniform Multi-key K3.
#![forbid(unsafe_code)]
mod effect;
use std::{
    sync::{
        Barrier,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    thread,
    time::Instant,
};

const T: usize = 128;
const L: usize = 192;
const N: usize = T * L;
const WALL: u32 = u32::MAX;
const BLOCK: u64 = (1 << 3) | (1 << 59);
#[derive(Clone, Copy)]
struct Job {
    tile: usize,
    src: usize,
    dst: usize,
    owner: u32,
}
#[derive(Clone, Copy, Default)]
struct Req {
    cells: [usize; 16],
    len: u32,
    owner: u32,
    key: usize,
}
struct Stats {
    ms: f64,
    conflicts: u64,
    grouped: u64,
    reroutes: u64,
    exhausted: u64,
    capped: u64,
    routed: u64,
    length: u64,
    paths: Vec<Req>,
}
fn initial() -> [u32; N] {
    std::array::from_fn(|i| {
        if i % L >= 64 && (BLOCK >> (i % 64)) & 1 == 1 {
            WALL
        } else {
            0
        }
    })
}
fn jobs(mut seed: u64, mode: &str) -> Vec<Job> {
    let mut shuffle = |a: &mut [usize]| {
        for i in (1..a.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            a.swap(i, seed as usize % (i + 1));
        }
    };
    let mut jobs = Vec::new();
    for tile in 0..T {
        let mut left: Vec<usize> = (0..24)
            .filter(|&i| mode != "straight" || ![8, 15, 16, 23].contains(&i))
            .collect();
        shuffle(&mut left);
        let mut right = left.clone();
        if mode != "straight" {
            shuffle(&mut right);
        }
        for i in 0..if mode == "sparse" { 8 } else { 20 } {
            jobs.push(Job {
                tile,
                src: left[i] * 8,
                dst: right[i] * 8 + 7,
                owner: jobs.len() as u32 + 1,
            });
        }
    }
    jobs
}
fn search(j: Job, mut blocked: [u64; 3]) -> Result<Req, bool> {
    // Monotonic occupancy allows stale hints. The transaction checks every cell.
    let mark = |b: &mut [u64; 3], i: usize| {
        let mask = 1u64 << (i % 64);
        let free = b[i / 64] & mask == 0;
        b[i / 64] |= mask;
        free
    };
    if !mark(&mut blocked, j.src) {
        return Err(false);
    }
    let mut parent = [0u8; L];
    let mut queue = [0u8; L];
    queue[0] = j.src as u8;
    let mut tail = 1;
    for head in 0..L {
        if head == tail {
            break;
        }
        let v = queue[head] as usize;
        if v == j.dst {
            let mut r = Req {
                owner: j.owner,
                key: j.tile,
                ..Req::default()
            };
            let mut pos = v;
            loop {
                if r.len == 16 {
                    return Err(true);
                }
                r.cells[r.len as usize] = j.tile * L + pos;
                r.len += 1;
                if pos == j.src {
                    return Ok(r);
                }
                pos = parent[pos] as usize;
            }
        }
        let mut visit = |u: usize| {
            if mark(&mut blocked, u) {
                queue[tail] = u as u8;
                tail += 1;
                parent[u] = v as u8;
            }
        };
        if v % 8 < 7 {
            visit(v + 1);
        }
        if !v.is_multiple_of(8) {
            visit(v - 1);
        }
        if v % 64 < 56 {
            visit(v + 8);
        }
        if v % 64 >= 8 {
            visit(v - 8);
        }
        if v < 128 {
            visit(v + 64);
        }
        if v >= 64 {
            visit(v - 64);
        }
    }
    Err(false)
}
fn measure<F: FnMut(Req) -> (u32, u32, bool)>(
    p: usize,
    jobs: &[Job],
    make: impl Fn(usize) -> F + Sync,
) -> Stats {
    let bits: Vec<_> = (0..T)
        .map(|_| {
            [
                AtomicU64::new(0),
                AtomicU64::new(BLOCK),
                AtomicU64::new(BLOCK),
            ]
        })
        .collect();
    let next = &std::sync::atomic::AtomicUsize::new(0);
    let bits = &bits;
    let make = &make;
    let ready = &Barrier::new(p + 1);
    let start = &Barrier::new(p + 1);
    let (t, rows) = thread::scope(|s| {
        let handles: Vec<_> = (0..p)
            .map(|id| {
                s.spawn(move || {
                    let mut tx = make(id);
                    let mut paths = Vec::with_capacity(jobs.len() / p);
                    let (mut conflicts, mut grouped, mut reroutes, mut exhausted, mut capped) =
                        (0u64, 0u64, 0u64, 0u64, 0u64);
                    ready.wait();
                    start.wait();
                    // Workers take consecutive requests from the same board.
                    loop {
                        let k = next.fetch_add(1, SeqCst);
                        if k >= jobs.len() {
                            break;
                        }
                        let j = jobs[k];
                        let hint = &bits[j.tile];
                        loop {
                            let r = match search(j, std::array::from_fn(|z| hint[z].load(SeqCst))) {
                                Ok(r) => r,
                                Err(limit) => {
                                    if limit {
                                        capped += 1;
                                    } else {
                                        exhausted += 1;
                                    }
                                    break;
                                }
                            };
                            let (bad, c, g) = tx(r);
                            conflicts += u64::from(c);
                            grouped += u64::from(g);
                            if bad != 0 {
                                let i = r.cells[bad as usize - 1] % L;
                                hint[i / 64].fetch_or(1 << (i % 64), SeqCst);
                                reroutes += 1;
                                continue;
                            }
                            let mut masks = [0u64; 3];
                            for &i in &r.cells[..r.len as usize] {
                                masks[(i % L) / 64] |= 1 << (i % 64);
                            }
                            for z in 0..3 {
                                if masks[z] != 0 {
                                    hint[z].fetch_or(masks[z], SeqCst);
                                }
                            }
                            paths.push(r);
                            break;
                        }
                    }
                    (
                        Instant::now(),
                        paths,
                        conflicts,
                        grouped,
                        reroutes,
                        exhausted,
                        capped,
                    )
                })
            })
            .collect();
        ready.wait();
        let t = Instant::now();
        start.wait();
        (
            t,
            handles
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
    let mut a = Stats {
        ms,
        conflicts: 0,
        grouped: 0,
        reroutes: 0,
        exhausted: 0,
        capped: 0,
        routed: 0,
        length: 0,
        paths: Vec::new(),
    };
    for (_, paths, c, g, r, e, l) in rows {
        a.conflicts += c;
        a.grouped += g;
        a.reroutes += r;
        a.exhausted += e;
        a.capped += l;
        a.routed += paths.len() as u64;
        a.length += paths.iter().map(|p| p.len as u64).sum::<u64>();
        a.paths.extend(paths);
    }
    a
}
fn verify(input: &[Job], a: &Stats, image: &[u32; N]) {
    assert_eq!(a.routed + a.exhausted + a.capped, input.len() as u64);
    let mut seen = vec![false; input.len()];
    let mut expected = initial();
    for path in &a.paths {
        let id = path.owner as usize - 1;
        assert!(!std::mem::replace(&mut seen[id], true));
        let job = input[id];
        let b = job.tile * L;
        let route = &path.cells[..path.len as usize];
        assert_eq!(route.first(), Some(&(b + job.dst)));
        assert_eq!(route.last(), Some(&(b + job.src)));
        for &v in route {
            assert_eq!(v / L, job.tile);
            assert_eq!(expected[v], 0);
            expected[v] = path.owner;
        }
        for pair in route.windows(2) {
            let (v, u) = (pair[0], pair[1]);
            assert_eq!(
                (v % 8).abs_diff(u % 8)
                    + (v / 8 % 8).abs_diff(u / 8 % 8)
                    + (v / 64).abs_diff(u / 64),
                1
            );
        }
    }
    assert!(image == &expected);
    for (&ok, &job) in seen.iter().zip(input) {
        if ok {
            continue;
        }
        let mut masks = [0u64; 3];
        for i in 0..L {
            if image[job.tile * L + i] != 0 {
                masks[i / 64] |= 1 << (i % 64);
            }
        }
        assert!(search(job, masks).is_err());
    }
}
fn main() {
    println!(
        "round,workers,mode,name,ms,requests,routed,no_path,capped,length,reroutes,conflicts,grouped"
    );
    for r in 0..=9 {
        for mode in ["straight", "sparse", "dense"] {
            let input = jobs(r + 19, mode);
            for p in [1, 4, 8, 16] {
                let (a, image) = effect::run(p, &input);
                verify(&input, &a, &image);
                if mode == "straight" {
                    assert_eq!(a.routed, input.len() as u64);
                }
                println!(
                    "{r},{p},{mode},cell-multi,{:.6},{},{},{},{},{},{},{},{}",
                    a.ms,
                    input.len(),
                    a.routed,
                    a.exhausted,
                    a.capped,
                    a.length,
                    a.reroutes,
                    a.conflicts,
                    a.grouped
                );
            }
        }
    }
}
