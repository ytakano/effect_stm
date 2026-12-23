//! Short, unpinned SS-STM comparison for one hot cell and immutable inputs.
#![forbid(unsafe_code)]

use std::{
    sync::{
        Barrier, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::Instant,
};
use stm::{Backend, Error, Policy, Report};
use stm_backends::{SsStm, SsStmLate};

#[path = "ss_stm_paths/dynamic.rs"]
mod dynamic;
#[path = "ss_stm_paths/hierarchy.rs"]
mod hierarchy;
#[path = "ss_stm_paths/switch.rs"]
mod switch;

const N: usize = 1024;
const HOT: usize = 512;
const ATTEMPTS: u32 = 8;
const REQUESTS: usize = 50_000;
const LIMIT: u32 = 65520;

stm::stm_module! {
    pub mod batch {
        // The old hot value lets the host replay the entire successful chain.
        pub struct Receipt { before: u32, x: u32 }

        pub transaction first(
            a0: Var<u32>, a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
            a4: Var<u32>, a5: Var<u32>, a6: Var<u32>, a7: Var<u32>,
            a8: Var<u32>, a9: Var<u32>, a10: Var<u32>, a11: Var<u32>,
            a12: Var<u32>, a13: Var<u32>, a14: Var<u32>, a15: Var<u32>,
            salt: u32, limit: u32
        ) -> Receipt {
            let before = read(a0);
            let x = (salt + before + read(a1) + read(a2) + read(a3)
                + read(a4) + read(a5) + read(a6) + read(a7)
                + read(a8) + read(a9) + read(a10) + read(a11)
                + read(a12) + read(a13) + read(a14) + read(a15)) % 65521;
            if x > limit { abort(1); }
            write(a0, before + (1 + (x & 1)));
            Receipt { before, x }
        }

        pub transaction reordered(
            a0: Var<u32>, a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
            a4: Var<u32>, a5: Var<u32>, a6: Var<u32>, a7: Var<u32>,
            a8: Var<u32>, a9: Var<u32>, a10: Var<u32>, a11: Var<u32>,
            a12: Var<u32>, a13: Var<u32>, a14: Var<u32>, a15: Var<u32>,
            salt: u32, limit: u32
        ) -> Receipt {
            let sum = salt + read(a1) + read(a2) + read(a3)
                + read(a4) + read(a5) + read(a6) + read(a7)
                + read(a8) + read(a9) + read(a10) + read(a11)
                + read(a12) + read(a13) + read(a14) + read(a15);
            let before = read(a0);
            let x = (sum + before) % 65521;
            if x > limit { abort(1); }
            write(a0, before + (1 + (x & 1)));
            Receipt { before, x }
        }

        pub transaction prepare(
            a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
            a4: Var<u32>, a5: Var<u32>, a6: Var<u32>, a7: Var<u32>,
            a8: Var<u32>, a9: Var<u32>, a10: Var<u32>, a11: Var<u32>,
            a12: Var<u32>, a13: Var<u32>, a14: Var<u32>, a15: Var<u32>,
            salt: u32
        ) -> u32 {
            salt + read(a1) + read(a2) + read(a3)
                + read(a4) + read(a5) + read(a6) + read(a7)
                + read(a8) + read(a9) + read(a10) + read(a11)
                + read(a12) + read(a13) + read(a14) + read(a15)
        }

        pub transaction update(a0: Var<u32>, sum: u32, limit: u32) -> Receipt {
            let before = read(a0);
            let x = (sum + before) % 65521;
            if x > limit { abort(1); }
            write(a0, before + (1 + (x & 1)));
            Receipt { before, x }
        }

        pub struct Combined { before: u32, x: u32, middle: u32, y: u32 }

        // Only valid as a substitute for two independent requests on the
        // benchmark domain, where neither step can reject or overflow.
        pub transaction combine(a0: Var<u32>, left: u32, right: u32, limit: u32) -> Combined {
            let before = read(a0);
            let x = (left + before) % 65521;
            if x > limit { abort(1); }
            let middle = before + (1 + (x & 1));
            let y = (right + middle) % 65521;
            if y > limit { abort(1); }
            write(a0, middle + (1 + (y & 1)));
            Combined { before, x, middle, y }
        }

        // Specialize the wide path to LIMIT = 65520: every remainder passes.
        fn step(before: u32, sum: u32) -> u32 {
            let x = (sum + before) % 65521;
            before + (1 + (x & 1))
        }

        // Return the starting value only after publishing the whole batch.
        pub transaction combine_many(
            a0: Var<u32>, count: u32,
            s0: u32, s1: u32, s2: u32, s3: u32,
            s4: u32, s5: u32, s6: u32, s7: u32
        ) -> u32 {
            let before = read(a0);
            if count < 2 { abort(2); }
            if count > 8 { abort(2); }
            let v1 = step(before, s0);
            let v2 = step(v1, s1);
            if count == 2 { write(a0, v2); return before; }
            let v3 = step(v2, s2);
            if count == 3 { write(a0, v3); return before; }
            let v4 = step(v3, s3);
            if count == 4 { write(a0, v4); return before; }
            let v5 = step(v4, s4);
            if count == 5 { write(a0, v5); return before; }
            let v6 = step(v5, s5);
            if count == 6 { write(a0, v6); return before; }
            let v7 = step(v6, s6);
            if count == 7 { write(a0, v7); return before; }
            let v8 = step(v7, s7);
            write(a0, v8);
            before
        }
    }
}

type Outcome = Report<batch::Receipt>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Path {
    First,
    Reordered,
    Late,
    Repeat,
    Split,
    Relay,
    Pair,
}

const PATHS: [(Path, &str); 7] = [
    (Path::First, "first"),
    (Path::Reordered, "reordered"),
    (Path::Late, "late"),
    (Path::Repeat, "repeat"),
    (Path::Split, "split"),
    (Path::Relay, "relay"),
    (Path::Pair, "pair"),
];

// Only one outstanding request per worker. The two sides own their channel
// endpoints, so a panic on either side disconnects its peer before the barrier.
enum Role {
    Solo,
    Leader(Receiver<u32>, SyncSender<Outcome>),
    Partner(SyncSender<u32>, Receiver<Outcome>),
}

fn roles(path: Path, workers: usize) -> Vec<Role> {
    if workers == 1 || !matches!(path, Path::Relay | Path::Pair) {
        return (0..workers).map(|_| Role::Solo).collect();
    }
    assert!(workers.is_multiple_of(2));
    (0..workers / 2)
        .flat_map(|_| {
            let (sum_tx, sum_rx) = mpsc::sync_channel(1);
            let (out_tx, out_rx) = mpsc::sync_channel(1);
            [Role::Leader(sum_rx, out_tx), Role::Partner(sum_tx, out_rx)]
        })
        .collect()
}

// Scheduling and handoff time are part of the measurement. A stalled peer
// can delay its partner indefinitely, independently of the STM attempt bound.
fn receive<T>(rx: &Receiver<T>) -> T {
    loop {
        for _ in 0..64 {
            match rx.try_recv() {
                Ok(value) => return value,
                Err(mpsc::TryRecvError::Disconnected) => panic!("peer disconnected"),
                Err(mpsc::TryRecvError::Empty) => std::hint::spin_loop(),
            }
        }
        thread::yield_now();
    }
}

fn unpack(report: Report<batch::Combined>) -> (Outcome, Outcome) {
    let receipt = |result| Report {
        result,
        attempts: report.attempts,
        conflicts: report.conflicts,
    };
    let left = receipt(report.result.map(|v| batch::Receipt {
        before: v.before,
        x: v.x,
    }));
    let right = receipt(report.result.map(|v| batch::Receipt {
        before: v.middle,
        x: v.y,
    }));
    (left, right)
}

struct Worker {
    slots: [usize; 16],
    salts: Vec<u32>,
    reports: Vec<Outcome>,
    cold_attempts: u64,
}

impl Worker {
    fn new(worker: usize, round: usize, requests: usize) -> Self {
        // Skip the entire block containing HOT. No transaction writes a
        // private slot. Without this invariant the split paths are invalid.
        let base = (worker + 1 + usize::from(worker >= 7)) * 64;
        assert!(base != HOT && base + 15 < N);
        let slots = std::array::from_fn(|i| if i == 0 { HOT } else { base + i });
        Self::with_slots(worker, round, requests, slots)
    }

    fn with_slots(worker: usize, round: usize, requests: usize, slots: [usize; 16]) -> Self {
        Self {
            slots,
            salts: (0..requests)
                .map(|i| ((1031 * i + 271 * round + 37 * worker) % 65521) as u32)
                .collect(),
            reports: (0..requests)
                .map(|_| Report {
                    result: Err(Error::OutOfBounds),
                    attempts: 0,
                    conflicts: 0,
                })
                .collect(),
            cold_attempts: 0,
        }
    }

    fn execute<B: Backend>(
        &mut self,
        db: &batch::Stm<B, N>,
        cx: &mut batch::Context<B, 16, 16>,
        path: Path,
        role: Role,
    ) -> Instant {
        self.execute_range(db, cx, path, &role, 0..self.salts.len());
        Instant::now()
    }

    fn execute_range<B: Backend>(
        &mut self,
        db: &batch::Stm<B, N>,
        cx: &mut batch::Context<B, 16, 16>,
        path: Path,
        role: &Role,
        range: std::ops::Range<usize>,
    ) {
        self.execute_range_with_limit(db, cx, path, role, range, ATTEMPTS);
    }

    fn execute_range_with_limit<B: Backend>(
        &mut self,
        db: &batch::Stm<B, N>,
        cx: &mut batch::Context<B, 16, 16>,
        path: Path,
        role: &Role,
        range: std::ops::Range<usize>,
        attempts: u32,
    ) {
        let policy = Policy::max_attempts(attempts).unwrap();
        let once = Policy::max_attempts(1).unwrap();
        let at = |i| db.values().at(self.slots[i]).unwrap();
        for (&salt, report) in self.salts[range.clone()]
            .iter()
            .zip(&mut self.reports[range])
        {
            macro_rules! bind {
                ($tx:ident $(, $head:expr)? ; $($tail:expr),+) => {
                    batch::$tx::bind(db, $($head,)? at(1), at(2), at(3), at(4), at(5),
                        at(6), at(7), at(8), at(9), at(10), at(11), at(12), at(13), at(14),
                        at(15), $($tail),+).unwrap()
                };
            }
            *report = match path {
                Path::First => bind!(first, at(0); salt, LIMIT).run(cx, policy),
                Path::Reordered | Path::Late => {
                    bind!(reordered, at(0); salt, LIMIT).run(cx, policy)
                }
                _ => {
                    let mut prepare = |cx: &mut batch::Context<B, 16, 16>| {
                        let cold = bind!(prepare; salt).run(cx, once);
                        self.cold_attempts += u64::from(cold.attempts);
                        cold.result.unwrap()
                    };
                    let mut sum = prepare(cx);
                    let update = |s| batch::update::bind(db, at(0), s, LIMIT).unwrap();
                    match role {
                        Role::Solo => {
                            // Hold hot rebinding and retry accounting fixed.
                            // Only Repeat recomputes the immutable sum.
                            let mut prior = 0;
                            loop {
                                let mut hot = update(sum).run(cx, once);
                                if matches!(hot.result, Err(Error::RetryLimit { .. }))
                                    && prior + 1 < attempts
                                {
                                    prior += 1;
                                    if path == Path::Repeat {
                                        sum = prepare(cx);
                                    }
                                    continue;
                                }
                                hot.attempts += prior;
                                hot.conflicts += prior;
                                break hot;
                            }
                        }
                        Role::Partner(tx, rx) => {
                            tx.send(sum).unwrap();
                            receive(rx)
                        }
                        Role::Leader(rx, tx) => {
                            let other = receive(rx);
                            let (left, right) = if path == Path::Pair {
                                unpack(
                                    batch::combine::bind(db, at(0), sum, other, LIMIT)
                                        .unwrap()
                                        .run(cx, policy),
                                )
                            } else {
                                (update(sum).run(cx, policy), update(other).run(cx, policy))
                            };
                            tx.send(right).unwrap();
                            left
                        }
                    }
                }
            };
        }
    }
}

#[derive(Default)]
struct Stats {
    successes: usize,
    exhausted: usize,
    cold_attempts: u64,
    hot_attempts: u64,
    hot_commits: usize,
    // Each non-first receipt adds one link, even in a wider batch.
    pair_requests: usize,
    pairs: usize,
    worst_worker_exhausted: usize,
}

fn verify(
    team: &[Worker],
    expected: [u32; N],
    actual: [u32; N],
    predecessor: impl Fn(usize, usize) -> Option<(usize, usize)>,
) -> Stats {
    verify_with_limit(team, expected, actual, ATTEMPTS, predecessor)
}

fn verify_with_limit(
    team: &[Worker],
    mut expected: [u32; N],
    actual: [u32; N],
    attempts: u32,
    predecessor: impl Fn(usize, usize) -> Option<(usize, usize)>,
) -> Stats {
    let requests = team.len() * team[0].salts.len();
    let mut stats = Stats::default();
    // Every successful operation advances HOT by one or two. Indexing by the
    // old value reconstructs the chain without sorting or logging timestamps.
    let mut lengths = [0usize; N];
    for worker in team {
        lengths[worker.slots[0]] += worker.salts.len();
    }
    let mut steps = lengths.map(|count| vec![0u32; 2 * count]);
    let mut committed = [0usize; N];
    for (id, worker) in team.iter().enumerate() {
        let hot = worker.slots[0];
        assert_eq!(expected[hot], 0);
        assert!(worker.slots[1..].iter().all(|&i| lengths[i] == 0));
        let cold: u32 = worker.slots[1..].iter().map(|&i| expected[i]).sum();
        let mut previous = None;
        let mut failures = 0;
        stats.cold_attempts += worker.cold_attempts;
        for (i, report) in worker.reports.iter().enumerate() {
            assert!((1..=attempts).contains(&report.attempts));
            // A partial last group can have a single writer even while
            // workers updating other destinations contend with each other.
            if lengths[hot] == worker.salts.len() {
                assert!(
                    report.attempts == 1 && report.conflicts == 0 && report.result.is_ok(),
                    "uncontended update failed or retried: worker {id}, request {i}"
                );
            }
            if let Some((other, index)) = predecessor(id, i) {
                assert_ne!(id, other);
                assert_eq!(team[other].slots[0], hot);
                stats.pair_requests += 1;
                let prior = &team[other].reports[index];
                assert_eq!(prior.attempts, report.attempts);
                match (&prior.result, &report.result) {
                    (Ok(a), Ok(b)) => {
                        assert_eq!(b.before, a.before + 1 + (a.x & 1));
                        stats.pairs += 1;
                    }
                    (Err(a), Err(b)) => assert_eq!(a, b),
                    _ => panic!("partial batch"),
                }
            } else {
                stats.hot_attempts += u64::from(report.attempts);
                stats.hot_commits += usize::from(report.result.is_ok());
            }
            match &report.result {
                Ok(r) => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    assert!(previous.is_none_or(|last| last < r.before));
                    previous = Some(r.before);
                    assert_eq!(r.x, (worker.salts[i] + r.before + cold) % 65521);
                    committed[hot] += 1;
                    let step = &mut steps[hot][r.before as usize];
                    assert_eq!(*step, 0);
                    *step = 1 + (r.x & 1);
                    stats.successes += 1;
                }
                Err(Error::RetryLimit { .. }) => {
                    assert!(team.len() > 1);
                    assert_eq!(report.attempts, attempts);
                    assert_eq!(report.conflicts, attempts);
                    failures += 1;
                }
                Err(e) => panic!("unexpected error: {e:?}"),
            }
        }
        stats.exhausted += failures;
        stats.worst_worker_exhausted = stats.worst_worker_exhausted.max(failures);
    }
    assert_eq!(stats.successes + stats.exhausted, requests);
    assert_eq!(stats.successes, stats.hot_commits + stats.pairs);
    for (hot, count) in committed.into_iter().enumerate() {
        for _ in 0..count {
            let step = steps[hot][expected[hot] as usize];
            assert_ne!(step, 0);
            expected[hot] += step;
        }
    }
    assert_eq!(actual, expected);
    stats
}

struct Finish<'a>(&'a Barrier);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.wait();
    }
}

fn run<B: Backend>(path: Path, workers: usize, round: usize, q: usize) -> (Stats, u128) {
    // Bound both additions and per-cell version use, including warm-up.
    assert!((1..=8).contains(&workers) && (1..=REQUESTS).contains(&q));
    let initial = std::array::from_fn(|i| if i == HOT { 0 } else { (i % 31 + 1) as u32 });
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let mut team: Vec<_> = (0..workers).map(|w| Worker::new(w, round, q)).collect();
    let elapsed = timed::<B, _>(&mut team, roles(path, workers), |worker, cx, role| {
        worker.execute(&db, cx, path, role)
    });
    let stats = verify(&team, initial, db.into_values(), |id, i| {
        (path == Path::Pair && id % 2 == 1).then(|| (id - 1, i))
    });
    let requests = workers * q;
    let preparations = match path {
        Path::First | Path::Reordered | Path::Late => 0,
        Path::Repeat => stats.hot_attempts,
        _ => requests as u64,
    };
    assert_eq!(stats.cold_attempts, preparations);
    (stats, elapsed)
}

fn timed<B: Backend, T: Send>(
    team: &mut [Worker],
    inputs: Vec<T>,
    execute: impl Fn(&mut Worker, &mut batch::Context<B, 16, 16>, T) -> Instant + Sync,
) -> u128 {
    let workers = team.len();
    assert_eq!(workers, inputs.len());
    let execute = &execute;
    let phase = &Barrier::new(workers + 1);
    let launch = &Mutex::new(());
    thread::scope(|scope| {
        // Poison the launch lock if spawning fails, before anyone enters
        // the barrier. Prepare contexts and all buffers before releasing it.
        let launching = launch.lock().unwrap();
        let handles: Vec<_> = team
            .iter_mut()
            .zip(inputs)
            .map(|(worker, input)| {
                let mut cx = batch::Context::<B, 16, 16>::new();
                scope.spawn(move || {
                    drop(launch.lock().unwrap());
                    phase.wait();
                    phase.wait();
                    let _finish = Finish(phase);
                    execute(worker, &mut cx, input)
                })
            })
            .collect();
        drop(launching);
        phase.wait();
        let start = Instant::now();
        phase.wait();
        phase.wait();
        let end = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .max()
            .unwrap();
        end.duration_since(start).as_nanos()
    })
}

fn main() {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => {}
        [flag, rest @ ..] if flag == "--hierarchy" => return hierarchy::run(rest),
        [flag, rest @ ..] if flag == "--scale" => return dynamic::width::scale::run(rest),
        [flag] if flag == "--switch" => return switch::run(),
        [flag] if flag == "--dynamic" => return dynamic::run(),
        [flag] if flag == "--width" => return dynamic::width::run(),
        [flag] if flag == "--bitmap" => return dynamic::width::bitmap::run::<false>(),
        [flag] if flag == "--bitmap-counts" => return dynamic::width::bitmap::run::<true>(),
        _ => panic!(
            "usage: ss_stm_paths [--switch | --dynamic | --width | --bitmap | --bitmap-counts | --scale P | --hierarchy MODE]"
        ),
    }
    println!(
        "round,workers,variant,requests,successes,exhausted,cold_attempts,hot_attempts,hot_commits,pairs,worst_worker_exhausted,elapsed_ns"
    );
    for workers in [1, 4, 8] {
        for round in 0..PATHS.len() {
            let mut order = PATHS;
            order.rotate_left(round);
            for (path, name) in order {
                let measure = if path == Path::Late {
                    run::<SsStmLate>
                } else {
                    run::<SsStm>
                };
                measure(path, workers, round, 2000);
                let (s, ns) = measure(path, workers, round, REQUESTS);
                println!(
                    "{round},{workers},{name},{},{},{},{},{},{},{},{},{ns}",
                    workers * REQUESTS,
                    s.successes,
                    s.exhausted,
                    s.cold_attempts,
                    s.hot_attempts,
                    s.hot_commits,
                    s.pairs,
                    s.worst_worker_exhausted
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm::{ConflictReason, Fault};

    // Fail the first 15 starts per context, then delegate to the real backend.
    // This separates both shorter limits from a success on attempt 16.
    pub(super) struct Contended;

    impl Backend for Contended {
        const ID: &'static str = "contended";
        type Store<const N: usize> = <SsStm as Backend>::Store<N>;
        type Scratch<const R: usize, const W: usize> = (u32, <SsStm as Backend>::Scratch<R, W>);
        type Tx<'a, const N: usize, const R: usize, const W: usize> =
            <SsStm as Backend>::Tx<'a, N, R, W>;

        fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
            SsStm::init(initial)
        }

        fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
            SsStm::into_values(store)
        }

        fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
            (15, SsStm::scratch())
        }

        fn begin<'a, const N: usize, const R: usize, const W: usize>(
            store: &'a Self::Store<N>,
            scratch: &'a mut Self::Scratch<R, W>,
        ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
            if scratch.0 > 0 {
                scratch.0 -= 1;
                return Err(Fault::Conflict(ConflictReason::Begin));
            }
            SsStm::begin(store, &mut scratch.1)
        }
    }

    #[test]
    fn direct_execution_and_verification_agree_on_the_attempt_limit() {
        for attempts in [4, 8, 16] {
            let db = batch::Stm::<Contended>::with_layout(batch::Layout::fixed([0; N])).unwrap();
            let mut team = [Worker::new(0, 0, 1), Worker::new(1, 0, 1)];
            for worker in &mut team {
                worker.execute_range_with_limit(
                    &db,
                    &mut batch::Context::new(),
                    Path::First,
                    &Role::Solo,
                    0..1,
                    attempts,
                );
                assert_eq!(worker.reports[0].attempts, attempts);
            }
            let actual = db.into_values();
            let check = |limit| verify_with_limit(&team, [0; N], actual, limit, |_, _| None);
            let stats = check(attempts);
            assert_eq!(stats.successes, if attempts == 16 { 2 } else { 0 });
            assert_eq!(stats.exhausted, 2 - stats.successes);
            // Reject premature exhaustion and successes beyond the configured limit.
            let wrong = if attempts == 16 { 8 } else { 16 };
            assert!(std::panic::catch_unwind(|| check(wrong)).is_err());
        }
    }

    #[test]
    #[should_panic(expected = "uncontended update failed or retried: worker 2")]
    fn rejects_spurious_retry_in_a_singleton_tail_group() {
        let mut team: Vec<_> = (0..3).map(|id| Worker::new(id, 0, 1)).collect();
        team[2].slots[0] = HOT + 64;
        let mut actual = [0; N];
        for worker in &mut team {
            let hot = worker.slots[0];
            let before = actual[hot];
            let x = before + worker.salts[0];
            worker.reports[0] = Report {
                result: Ok(batch::Receipt { before, x }),
                attempts: 2,
                conflicts: 1,
            };
            actual[hot] += 1 + (x & 1);
        }
        verify(&team, [0; N], actual, |_, _| None);
    }

    #[test]
    fn every_path_matches_the_serial_model() {
        for (path, _) in PATHS {
            for workers in [1, 4] {
                let measure = if path == Path::Late {
                    run::<SsStmLate>
                } else {
                    run::<SsStm>
                };
                let (stats, _) = measure(path, workers, 3, 128);
                assert!(stats.successes > 0);
                if path == Path::Pair && workers > 1 {
                    assert_eq!(stats.pairs * 2, stats.successes);
                } else {
                    assert_eq!(stats.pairs, 0);
                }
            }
        }
    }

    #[test]
    fn panicking_leader_disconnects_the_waiting_partner() {
        let mut pair = roles(Path::Pair, 2);
        let Role::Partner(tx, rx) = pair.pop().unwrap() else {
            unreachable!()
        };
        tx.send(0).unwrap();
        let leader = pair.pop().unwrap();
        let handle = thread::spawn(move || {
            let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([1; N])).unwrap();
            let mut worker = Worker::new(0, 0, 1);
            // Force a preparation failure outside the measured input domain.
            worker.salts[0] = u32::MAX;
            worker.execute(&db, &mut batch::Context::new(), Path::Pair, leader)
        });
        assert!(handle.join().is_err());
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn second_failure_does_not_publish_first_and_context_is_reusable() {
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([10])).unwrap();
        let hot = || db.values().at(0).unwrap();
        let mut cx = batch::Context::<SsStm, 16, 16>::new();
        let policy = Policy::max_attempts(ATTEMPTS).unwrap();
        for (sum, limit, error) in [
            (0, 10, Error::Aborted(1)),
            (u32::MAX, LIMIT, Error::Arithmetic),
        ] {
            let report = batch::combine::bind(&db, hot(), 0, sum, limit)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(report.attempts, 1);
            assert_eq!(report.conflicts, 0);
            let (a, b) = unpack(report);
            assert_eq!(a.result, Err(error));
            assert_eq!(b.result, Err(error));
        }
        let report = batch::combine::bind(&db, hot(), 0, 0, LIMIT)
            .unwrap()
            .run(&mut cx, policy);
        let (a, b) = unpack(report);
        assert_eq!(a.result.unwrap(), batch::Receipt { before: 10, x: 10 });
        assert_eq!(b.result.unwrap(), batch::Receipt { before: 11, x: 11 });
        assert_eq!(db.into_values(), [13]);
    }

    #[test]
    fn rejected_update_preserves_hot_value_for_next_request() {
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([10])).unwrap();
        let hot = || db.values().at(0).unwrap();
        let mut cx = batch::Context::<SsStm, 16, 16>::new();
        let once = Policy::max_attempts(1).unwrap();
        let rejected = batch::update::bind(&db, hot(), 3, 12)
            .unwrap()
            .run(&mut cx, once);
        assert_eq!(rejected.result, Err(Error::Aborted(1)));
        let accepted = batch::update::bind(&db, hot(), 3, 13)
            .unwrap()
            .run(&mut cx, once);
        assert_eq!(
            accepted.result.unwrap(),
            batch::Receipt { before: 10, x: 13 }
        );
        assert_eq!(db.into_values(), [12]);
    }
}
