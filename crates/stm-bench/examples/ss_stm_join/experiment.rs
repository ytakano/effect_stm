//! Throughput trials for transfers with private debit cells and shared credits.
use super::{CELLS, Gate, Mode, Request, Role, Workload, database, gate::Group};
use std::{
    sync::{Barrier, Mutex},
    thread,
    time::Instant,
};
use stm::{ConflictReason, Error, Report};

#[path = "matrix.rs"]
mod matrix;

const INITIAL: u32 = 100_000;
const REQUESTS: usize = 6144;
const DIRECT: usize = 32;
const ACTIVE: usize = 128;
const LOADS: [&str; 4] = ["hot", "reject", "pairs", "overflow"];
const HEADROOM: u32 = 900_000;
const OVERFLOW_AMOUNT: u32 = 1_000_000;
const _: () = assert!(7 * REQUESTS * 18 < HEADROOM as usize && HEADROOM < OVERFLOW_AMOUNT);

#[derive(Clone, Copy)]
struct Method {
    name: &'static str,
    mode: Mode,
    uniform: bool,
}

impl Method {
    const fn new(name: &'static str, mode: Mode, uniform: bool) -> Self {
        Self {
            name,
            mode,
            uniform,
        }
    }
}

const NORMAL: Method = Method::new("direct", Mode::Direct, false);
const SPLIT: Method = Method::new("split", Mode::Split, false);
const SPIN: Method = Method::new("spin", Mode::Spin, false);
const DELEGATE: Method = Method::new("delegate", Mode::Delegate, false);
const FUSE: Method = Method::new("fuse", Mode::Fuse, false);
const LATE: Method = Method::new("late", Mode::Late, false);
const HYBRID: Method = Method::new("hybrid", Mode::Hybrid, false);
const UNIFORM_SPIN: Method = Method::new("uniform_spin", Mode::Spin, true);
const UNIFORM_DELEGATE: Method = Method::new("uniform_delegate", Mode::Delegate, true);
const UNIFORM_FUSE: Method = Method::new("uniform_fuse", Mode::Fuse, true);
const UNIFORM_LATE: Method = Method::new("uniform_late", Mode::Late, true);
const UNIFORM_HYBRID: Method = Method::new("uniform_hybrid", Mode::Hybrid, true);

const METHODS: [Method; 8] = [
    NORMAL,
    SPLIT,
    DELEGATE,
    FUSE,
    UNIFORM_DELEGATE,
    UNIFORM_FUSE,
    SPIN,
    UNIFORM_SPIN,
];

const LATE_METHODS: [Method; 8] = [
    NORMAL,
    UNIFORM_SPIN,
    DELEGATE,
    FUSE,
    LATE,
    UNIFORM_DELEGATE,
    UNIFORM_FUSE,
    UNIFORM_LATE,
];

const HYBRID_METHODS: [Method; 8] = [
    NORMAL,
    UNIFORM_SPIN,
    DELEGATE,
    LATE,
    HYBRID,
    UNIFORM_DELEGATE,
    UNIFORM_LATE,
    UNIFORM_HYBRID,
];

const WIDTH_METHODS: [Method; 8] = [
    NORMAL,
    UNIFORM_SPIN,
    UNIFORM_DELEGATE,
    Method::new("uniform_w2", Mode::W2, true),
    Method::new("uniform_w4", Mode::W4, true),
    Method::new("uniform_w8", Mode::W8, true),
    Method::new("w4", Mode::W4, false),
    Method::new("w8", Mode::W8, false),
];

const RETAIN_METHODS: [Method; 8] = [
    NORMAL,
    UNIFORM_SPIN,
    UNIFORM_DELEGATE,
    Method::new("uniform_w8", Mode::W8, true),
    Method::new("uniform_keep2", Mode::Keep2, true),
    Method::new("uniform_keep3", Mode::Keep3, true),
    Method::new("keep2", Mode::Keep2, false),
    Method::new("keep3", Mode::Keep3, false),
];

const ROTATION: [usize; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
// Round i + 4 reverses round i. Every ordered pair is adjacent once.
const BALANCED: [usize; 8] = [0, 1, 7, 2, 6, 3, 5, 4];

fn initial(workers: usize, load: &str) -> [u32; CELLS] {
    let mut image = [INITIAL; CELLS];
    if load == "overflow" {
        image[..workers].fill(2_000_000);
        image[31] = u32::MAX - HEADROOM;
    }
    image
}

fn inputs(workers: usize, load: &str, round: usize, q: usize) -> Vec<Vec<Request>> {
    assert!((1..=18).contains(&workers) && (1..=REQUESTS).contains(&q));
    (0..workers)
        .map(|id| {
            let to = match load {
                "hot" | "reject" | "overflow" => 31,
                "pairs" => 18 + id / 2,
                _ => unreachable!(),
            };
            (0..q)
                .map(|i| {
                    // Regular debits can never exhaust a source. The injected
                    // rejection cannot succeed even if all earlier requests failed.
                    let amount = match (load, i % 7) {
                        ("reject", 6) => INITIAL + 1,
                        ("overflow", 6) => OVERFLOW_AMOUNT,
                        _ => 1 + ((5 * i + 3 * id + round) % 7) as u32,
                    };
                    Request {
                        from: id,
                        to,
                        amount,
                    }
                })
                .collect()
        })
        .collect()
}

struct Event {
    report: Report<u32>,
    role: Role,
    active: bool,
}

#[derive(Default)]
struct Selector {
    active: bool,
    high: bool,
    quiet: bool,
}

impl Selector {
    fn observe(&mut self, window: &[Event]) {
        let conflicts: u32 = window.iter().map(|e| e.report.conflicts).sum();
        if self.active {
            let grouped = window.iter().filter(|e| e.role != Role::Solo).count();
            let quiet = grouped < 32 && conflicts < 32;
            if quiet && self.quiet {
                *self = Self::default();
            } else {
                self.quiet = quiet;
            }
        } else {
            let high = conflicts >= 64;
            if high
                && (self.high
                    || window
                        .iter()
                        .filter(|e| {
                            matches!(e.report.result, Err(Error::RetryLimit { .. }))
                                || (e.report.result.is_ok() && e.report.conflicts >= 8)
                        })
                        .count()
                        >= 8)
            {
                self.active = true;
                self.high = false;
            } else {
                self.high = high;
            }
        }
    }
}

#[derive(Default)]
struct Stats {
    successes: usize,
    aborted: usize,
    exhausted: usize,
    worst: usize,
    attempts: u64,
    physical_attempts: u64,
    active: usize,
    leaders: usize,
    arithmetic: usize,
    partial: usize,
    exhausted_pairs: usize,
    fallbacks: usize,
    joined: usize,
    max_width: usize,
    full_groups: usize,
    groups4: usize,
    groups8: usize,
    retained: usize,
    extra_groups: usize,
    extra_joined: usize,
    max_turns: usize,
}

impl Stats {
    fn group(&mut self, size: usize, width: usize) {
        assert!((2..=width).contains(&size));
        self.leaders += 1;
        self.max_turns = self.max_turns.max(1);
        self.max_width = self.max_width.max(size);
        self.full_groups += usize::from(size == width);
        self.groups4 += usize::from(size >= 4);
        self.groups8 += usize::from(size >= 8);
    }
}

fn verify_turns(
    input: &[Vec<Request>],
    logs: &[Vec<Event>],
    mode: Mode,
    stats: &mut Stats,
    check_increments: bool,
) {
    let p = input.len();
    // A worker can rejoin the same leader only after consuming its reply.
    // Reverse the per-peer lists so the earliest pending prefix pops first.
    let mut members: Vec<Vec<&Event>> = vec![Vec::new(); p * p];
    for (id, events) in logs.iter().enumerate() {
        for event in events.iter().rev() {
            match event.role {
                Role::Solo | Role::Retained(_) => {}
                Role::Member(prefix) => {
                    assert!((2..=8).contains(&prefix.len()));
                    let mut ids = prefix.ids();
                    let leader = ids.next().unwrap();
                    assert!(leader < p && leader != id);
                    assert_eq!(ids.last(), Some(id));
                    assert_eq!(input[leader][0].to, input[id][0].to);
                    members[leader * p + id].push(event);
                    stats.joined += 1;
                }
                _ => panic!("unexpected retained group role"),
            }
        }
    }
    // Include both directions in one timeline per peer. A pair cannot
    // exchange roles until the preceding delegated request has returned.
    let mut leaders = vec![Vec::new(); p * p];
    for (leader, events) in logs.iter().enumerate() {
        for event in events {
            let turns = match event.role {
                Role::Retained(turns) => turns,
                Role::Member(prefix) => {
                    let other = prefix.ids().next().unwrap();
                    leaders[leader * p + other].push(other);
                    continue;
                }
                _ => continue,
            };
            // The leader runs its own update first. Other workers may
            // interleave, but each later successful increment must advance.
            let mut last = event.report.result.ok();
            let mut count = 0;
            for mut mask in turns.masks() {
                count += 1;
                let size = mask.count_ones() as usize;
                assert!((1..=7).contains(&size));
                assert!(mask >> p == 0 && mask & (1 << leader) == 0);
                if count == 1 {
                    stats.group(size + 1, 8);
                } else {
                    stats.extra_groups += 1;
                    stats.extra_joined += size;
                }
                let mut order = [None; 7];
                while mask != 0 {
                    let peer = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    leaders[leader * p + peer].push(leader);
                    let member = members[leader * p + peer].pop().expect("missing member");
                    let Role::Member(prefix) = member.role else {
                        unreachable!()
                    };
                    let slot = &mut order[prefix.len() - 2];
                    assert!(
                        slot.replace((peer, prefix, member.report.result.ok()))
                            .is_none()
                    );
                }
                let mut expected = Group::start(leader);
                for entry in &order[..size] {
                    let (peer, prefix, value) = entry.expect("missing admission position");
                    expected = expected.append(peer);
                    assert_eq!(prefix, expected);
                    if check_increments && let Some(value) = value {
                        assert!(
                            last.is_none_or(|previous| previous < value),
                            "out-of-order delegated increment"
                        );
                        last = Some(value);
                    }
                }
            }
            assert!((1..=mode.turns()).contains(&count));
            stats.retained += usize::from(count > 1);
            stats.max_turns = stats.max_turns.max(count);
        }
        for other in 0..leader {
            assert_eq!(leaders[leader * p + other], leaders[other * p + leader]);
        }
    }
    assert!(members.iter().all(Vec::is_empty));
}

// For a fixed pair of worker IDs, matching calls have the same order on
// both sides: neither endpoint can enter the next match before its reply.
#[derive(Debug, Eq, PartialEq)]
struct Match {
    prefix: Group,
    fused: Option<(u32, u32, Option<ConflictReason>)>,
    result: Result<u32, Error>,
}

fn verify(
    input: &[Vec<Request>],
    logs: &[Vec<Event>],
    method: Method,
    limit: u32,
    mut expected: [u32; CELLS],
    actual: [u32; CELLS],
) -> Stats {
    let p = input.len();
    assert_eq!(logs.len(), p);
    let mut matched: Vec<Vec<Match>> = (0..p * p).map(|_| Vec::new()).collect();
    let mut stats = Stats::default();
    for (id, events) in logs.iter().enumerate() {
        let mut lost = 0;
        for (i, e) in events.iter().enumerate() {
            let r = input[id][i];
            assert_eq!(r.from, id);
            assert!((p..CELLS).contains(&r.to));
            assert_eq!(r.to, input[id][0].to);
            let report = &e.report;
            assert!((1..=limit).contains(&report.attempts));
            let insufficient = expected[id] < r.amount;
            // The headroom bound makes overflow independent of the order
            // of successful credits across different workers.
            let credit = expected[r.to].checked_add(r.amount);
            assert_eq!(credit.is_none(), r.amount == OVERFLOW_AMOUNT);
            if credit.is_none() {
                assert!(!insufficient);
                assert!(matches!(
                    report.result,
                    Err(Error::Arithmetic | Error::RetryLimit { .. })
                ));
            }
            assert_eq!(
                insufficient,
                matches!(report.result, Err(Error::Aborted(2)))
            );
            let failure = match report.result {
                Ok(left) => {
                    expected[id] -= r.amount;
                    expected[r.to] = credit.unwrap();
                    assert_eq!(left, expected[id]);
                    stats.successes += 1;
                    None
                }
                Err(Error::Aborted(2)) => {
                    // The private debit is read before the contended credit.
                    assert_eq!((report.attempts, e.role), (1, Role::Solo));
                    stats.aborted += 1;
                    None
                }
                Err(Error::Arithmetic) => {
                    assert!(credit.is_none());
                    stats.arithmetic += 1;
                    None
                }
                Err(Error::RetryLimit { last }) => {
                    assert!(matches!(
                        last,
                        ConflictReason::Validation
                            | ConflictReason::Read
                            | ConflictReason::WriteLock
                    ));
                    assert_eq!(report.attempts, limit);
                    lost += 1;
                    Some(last)
                }
                Err(err) => panic!("unexpected transfer error {err:?}"),
            };
            assert_eq!(
                report.conflicts,
                report.attempts - u32::from(failure.is_none())
            );
            stats.attempts += u64::from(report.attempts);
            stats.active += usize::from(e.active);
            if !method.uniform {
                assert_eq!(e.active, method.mode != Mode::Direct);
            }
            stats.physical_attempts += u64::from(report.attempts);
            if e.role == Role::Solo {
                continue;
            }
            assert!(e.active && report.attempts >= 2);
            if method.mode.turns() > 1 {
                continue;
            }
            if let Some(width) = method.mode.width() {
                // Expand only during verification. The measured log keeps
                // one word for the entire group or the accepted prefix.
                let mut record = |other: usize, prefix: Group| {
                    assert!(other < p && other != id);
                    assert_eq!(input[other][0].to, r.to);
                    matched[id * p + other].push(Match {
                        prefix,
                        fused: None,
                        result: report.result,
                    });
                };
                match e.role {
                    Role::Group(group) => {
                        stats.group(group.len(), width);
                        let mut ids = group.ids();
                        assert_eq!(ids.next(), Some(id));
                        let mut seen = 1usize << id;
                        let mut prefix = Group::start(id);
                        for peer in ids {
                            assert!(peer < p && seen & (1 << peer) == 0);
                            seen |= 1 << peer;
                            prefix = prefix.append(peer);
                            record(peer, prefix);
                        }
                    }
                    Role::Member(prefix) => {
                        assert!((2..=width).contains(&prefix.len()));
                        let mut ids = prefix.ids();
                        let leader = ids.next().unwrap();
                        assert_eq!(ids.last(), Some(id));
                        stats.joined += 1;
                        record(leader, prefix);
                    }
                    _ => panic!("unexpected group role"),
                }
                continue;
            }
            let (leader, other) = match e.role {
                Role::Leader(peer) => {
                    stats.group(2, 2);
                    (id, peer)
                }
                Role::Joined(leader) => {
                    stats.joined += 1;
                    (leader, leader)
                }
                _ => panic!("unexpected pair role"),
            };
            assert!(method.mode == Mode::Delegate || method.mode.fuses());
            assert!(other < p && id != other);
            assert_eq!(input[other][0].to, r.to);
            // Distinct private sources and a shared public destination
            // guarantee that every matched Hybrid pair tried fusion once.
            let hybrid = method.mode == Mode::Hybrid;
            let fallback = hybrid && report.attempts > 2;
            if hybrid && !fallback && limit > 2 {
                assert!(failure.is_none());
            }
            if method.mode.fuses() && matches!(e.role, Role::Joined(_)) {
                // Charge each shared attempt only to the leader.
                stats.physical_attempts -= if hybrid {
                    1
                } else {
                    u64::from(report.attempts - 1)
                };
            }
            matched[id * p + other].push(Match {
                prefix: Group::start(leader),
                fused: (method.mode.fuses() && !fallback).then_some((
                    report.attempts,
                    report.conflicts,
                    failure,
                )),
                result: report.result,
            });
        }
        stats.exhausted += lost;
        stats.worst = stats.worst.max(lost);
        for other in 0..id {
            let left = &matched[id * p + other];
            let right = &matched[other * p + id];
            assert_eq!(left.len(), right.len());
            for (a, b) in left.iter().zip(right) {
                assert_eq!(a.prefix, b.prefix);
                if method.mode.width().is_some() {
                    continue;
                }
                // After fallback both peers must have reached a third
                // attempt, but their final counts and reasons may differ.
                assert_eq!(a.fused, b.fused);
                if method.mode == Mode::Hybrid && a.fused.is_none() {
                    stats.fallbacks += 1;
                }
                match (a.result, b.result) {
                    (Ok(_), Err(Error::Arithmetic)) | (Err(Error::Arithmetic), Ok(_)) => {
                        stats.partial += 1;
                    }
                    (Err(Error::RetryLimit { .. }), Err(Error::RetryLimit { .. })) => {
                        stats.exhausted_pairs += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    if method.mode.turns() > 1 {
        verify_turns(input, logs, method.mode, &mut stats, false);
    }
    assert_eq!(actual, expected);
    assert_eq!(
        stats.successes + stats.aborted + stats.exhausted + stats.arithmetic,
        p * logs[0].len()
    );
    stats
}

struct Finish<'a>(&'a Barrier);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.wait();
    }
}

fn measure(
    input: &[Vec<Request>],
    method: Method,
    limit: u32,
    q: usize,
    load: &str,
) -> (Stats, u128) {
    let image = initial(input.len(), load);
    let db = database(image);
    let (logs, ns) = execute(&db, input, method, limit, q);
    let stats = verify(input, &logs, method, limit, image, db.into_values());
    (stats, ns)
}

fn execute<D: Workload>(
    db: &D,
    input: &[Vec<Request>],
    method: Method,
    limit: u32,
    q: usize,
) -> (Vec<Vec<Event>>, u128) {
    let gate = Gate::new(input.len(), D::CELLS);
    let mut logs: Vec<Vec<Event>> = input
        .iter()
        .map(|requests| {
            assert!(q <= requests.len());
            (0..q)
                .map(|_| Event {
                    report: Report {
                        result: Err(Error::Budget),
                        attempts: 0,
                        conflicts: 0,
                    },
                    role: Role::Solo,
                    active: false,
                })
                .collect()
        })
        .collect();
    let barrier = &Barrier::new(input.len() + 1);
    let launch = &Mutex::new(());
    let ns = thread::scope(|scope| {
        // Poison the launch mutex on spawn failure before any worker can
        // enter the barrier. All buffers and contexts are ready at release.
        let launching = launch.lock().unwrap();
        let gate = &gate;
        let handles: Vec<_> = logs
            .iter_mut()
            .enumerate()
            .map(|(id, log)| {
                let mut cx = D::context();
                let requests = &input[id];
                scope.spawn(move || {
                    let mut selector = Selector::default();
                    drop(launch.lock().unwrap());
                    barrier.wait();
                    barrier.wait();
                    let _finish = Finish(barrier);
                    let mut start = 0;
                    while start < q {
                        let (mode, width) = if !method.uniform {
                            (method.mode, q)
                        } else if selector.active {
                            (method.mode, ACTIVE)
                        } else {
                            (Mode::Direct, DIRECT)
                        };
                        let end = (start + width).min(q);
                        for (event, &r) in log[start..end].iter_mut().zip(&requests[start..end]) {
                            let (report, role) = gate.run(db, &mut cx, id, r, mode, limit);
                            *event = Event {
                                report,
                                role,
                                active: mode != Mode::Direct,
                            };
                        }
                        if method.uniform && end - start == width {
                            selector.observe(&log[start..end]);
                        }
                        start = end;
                    }
                    Instant::now()
                })
            })
            .collect();
        drop(launching);
        barrier.wait();
        let start = Instant::now();
        barrier.wait();
        barrier.wait();
        let end = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .max()
            .unwrap();
        end.duration_since(start).as_nanos()
    });
    (logs, ns)
}

pub(super) fn run() -> Result<(), &'static str> {
    enum Columns {
        Pair,
        Hybrid,
        Width,
        Retain,
    }
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    match first.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--matrix") => return matrix::run(matrix::Api::Shared, args),
        Some("--matrix-explicit") => return matrix::run(matrix::Api::Explicit, args),
        _ => {}
    }
    let (methods, offsets, columns) = match (first, args.next()) {
        (None, None) => (METHODS, ROTATION, Columns::Pair),
        (Some(arg), None) if arg == "--late" => (LATE_METHODS, ROTATION, Columns::Pair),
        (Some(arg), None) if arg == "--hybrid" => (HYBRID_METHODS, BALANCED, Columns::Hybrid),
        (Some(arg), None) if arg == "--width" => (WIDTH_METHODS, BALANCED, Columns::Width),
        (Some(arg), None) if arg == "--retain" => (RETAIN_METHODS, BALANCED, Columns::Retain),
        _ => {
            return Err(
                "usage: ss_stm_join [--late | --hybrid | --width | --retain | --matrix LAUNCH | --matrix-explicit LAUNCH]",
            );
        }
    };
    if matches!(columns, Columns::Width | Columns::Retain) && usize::BITS < 64 {
        return Err("--width and --retain require a 64-bit host");
    }
    let extra = match columns {
        Columns::Pair => "partial,exhausted_pairs",
        Columns::Hybrid => "partial,exhausted_pairs,fallbacks",
        Columns::Width => "joined,max_width,full_groups,groups4,groups8",
        Columns::Retain => "joined,retained,extra_groups,extra_joined,max_turns",
    };
    println!(
        "round,limit,workers,load,mode,requests,successes,aborted,exhausted,worst,attempts,physical_attempts,active,leaders,ns,arithmetic,{extra}"
    );
    for limit in [8, 16] {
        for p in [2, 8, 18] {
            for load in LOADS {
                for round in 0..methods.len() {
                    let input = inputs(p, load, round, REQUESTS);
                    for j in offsets {
                        let method = methods[(round + j) % methods.len()];
                        measure(&input, method, limit, 512, load);
                        let (stats, ns) = measure(&input, method, limit, REQUESTS, load);
                        let Stats {
                            successes,
                            aborted,
                            exhausted,
                            worst,
                            attempts,
                            physical_attempts,
                            active,
                            leaders,
                            arithmetic,
                            partial,
                            exhausted_pairs,
                            fallbacks,
                            joined,
                            max_width,
                            full_groups,
                            groups4,
                            groups8,
                            retained,
                            extra_groups,
                            extra_joined,
                            max_turns,
                        } = stats;
                        let name = method.name;
                        let requests = p * REQUESTS;
                        let row = format_args!(
                            "{round},{limit},{p},{load},{name},{requests},{successes},{aborted},{exhausted},{worst},{attempts},{physical_attempts},{active},{leaders},{ns},{arithmetic}"
                        );
                        match columns {
                            Columns::Pair => println!("{row},{partial},{exhausted_pairs}"),
                            Columns::Hybrid => {
                                println!("{row},{partial},{exhausted_pairs},{fallbacks}")
                            }
                            Columns::Width => println!(
                                "{row},{joined},{max_width},{full_groups},{groups4},{groups8}"
                            ),
                            Columns::Retain => println!(
                                "{row},{joined},{retained},{extra_groups},{extra_joined},{max_turns}"
                            ),
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(conflicts: u32) -> Event {
        Event {
            report: Report {
                attempts: conflicts + 1,
                conflicts,
                result: Ok(42),
            },
            role: Role::Solo,
            active: false,
        }
    }

    #[test]
    fn balanced_schedule_distributes_positions_precedence_and_neighbors() {
        let mut positions = [[0; 8]; 8];
        let mut before = [[0; 8]; 8];
        let mut neighbors = [[0; 8]; 8];
        for round in 0..8 {
            let order = BALANCED.map(|offset| (round + offset) % 8);
            for (pos, &a) in order.iter().enumerate() {
                positions[a][pos] += 1;
                for &b in &order[pos + 1..] {
                    before[a][b] += 1;
                }
                if let Some(&b) = order.get(pos + 1) {
                    neighbors[a][b] += 1;
                }
            }
        }
        assert_eq!(positions, [[1; 8]; 8]);
        for a in 0..8 {
            for b in 0..8 {
                if a != b {
                    assert_eq!((before[a][b], neighbors[a][b]), (4, 1));
                }
            }
        }
    }

    #[test]
    fn uniform_needs_pressure_or_two_high_windows_and_two_quiet_windows_to_leave() {
        let mut selector = Selector::default();
        let mut direct = std::array::from_fn::<_, DIRECT, _>(|_| event(2));
        selector.observe(&direct);
        assert!(!selector.active);
        selector.observe(&direct);
        assert!(selector.active);
        let mut active = std::array::from_fn::<_, ACTIVE, _>(|_| event(0));
        selector.observe(&active);
        assert!(selector.active);
        for e in &mut active[..32] {
            e.role = Role::Joined(1);
        }
        selector.observe(&active);
        for e in &mut active[..32] {
            e.role = Role::Solo;
        }
        selector.observe(&active);
        assert!(selector.active);
        selector.observe(&active);
        assert!(!selector.active);

        for (i, e) in direct.iter_mut().enumerate() {
            *e = event(if i < 8 { 8 } else { 0 });
        }
        direct[0].report.result = Err(Error::RetryLimit {
            last: ConflictReason::Read,
        });
        direct[0].report.attempts = 16;
        direct[0].report.conflicts = 16;
        selector.observe(&direct);
        assert!(selector.active);
    }

    #[test]
    fn paired_outcomes_are_counted_once_in_both_directions() {
        let image = initial(2, "overflow");
        let mut actual = image;
        actual[0] -= 3;
        actual[1] -= 5;
        actual[31] += 8;
        let requests = [[3, OVERFLOW_AMOUNT, 1], [OVERFLOW_AMOUNT, 5, 1]];
        let input: Vec<_> = requests
            .into_iter()
            .enumerate()
            .map(|(id, amounts)| {
                amounts
                    .into_iter()
                    .map(|amount| Request {
                        from: id,
                        to: 31,
                        amount,
                    })
                    .collect()
            })
            .collect();
        let exhausted = Err(Error::RetryLimit {
            last: ConflictReason::WriteLock,
        });
        let results = [
            [Ok(actual[0]), Err(Error::Arithmetic), exhausted],
            [Err(Error::Arithmetic), Ok(actual[1]), exhausted],
        ];
        let mut logs: Vec<_> = results
            .into_iter()
            .enumerate()
            .map(|(id, row)| {
                row.into_iter()
                    .enumerate()
                    .map(|(i, result)| Event {
                        role: if i % 2 == id {
                            Role::Leader(1 - id)
                        } else {
                            Role::Joined(1 - id)
                        },
                        active: true,
                        report: Report {
                            result,
                            attempts: 2,
                            conflicts: if i == 2 { 2 } else { 1 },
                        },
                    })
                    .collect()
            })
            .collect();
        for method in LATE_METHODS
            .into_iter()
            .chain([HYBRID, UNIFORM_HYBRID])
            .filter(|m| m.mode == Mode::Delegate || m.mode.fuses())
        {
            let stats = verify(&input, &logs, method, 2, image, actual);
            assert_eq!(
                stats.physical_attempts,
                if method.mode == Mode::Delegate { 12 } else { 9 }
            );
            assert_eq!(
                (stats.arithmetic, stats.partial, stats.exhausted_pairs),
                (2, 2, 1)
            );
            assert_eq!((stats.leaders, stats.exhausted), (3, 2));
            assert_eq!(stats.fallbacks, 0);
        }

        // First pair commits together. The next two fall back, with
        // unequal retry counts in one and different final reasons in the other.
        for (id, events) in logs.iter_mut().enumerate() {
            events[1].report.attempts = 3 + id as u32;
            events[1].report.conflicts = 2 + id as u32;
            events[2].report.attempts = 4;
            events[2].report.conflicts = 4;
        }
        logs[1][2].report.result = Err(Error::RetryLimit {
            last: ConflictReason::Read,
        });
        for method in [HYBRID, UNIFORM_HYBRID] {
            let stats = verify(&input, &logs, method, 4, image, actual);
            assert_eq!((stats.attempts, stats.physical_attempts), (19, 16));
            assert_eq!((stats.leaders, stats.fallbacks), (3, 2));
            assert_eq!((stats.partial, stats.exhausted_pairs), (2, 1));
        }
        // An unmatched switch must not be mistaken for two independent runs.
        logs[0][1].report.attempts = 2;
        logs[0][1].report.conflicts = 1;
        assert!(
            std::panic::catch_unwind(|| verify(&input, &logs, HYBRID, 4, image, actual)).is_err()
        );
    }

    #[test]
    fn width_counts_groups_and_checks_every_follower_prefix() {
        let input = inputs(8, "hot", 0, 1);
        let image = initial(8, "hot");
        for (width, count) in [(2, 2), (4, 3), (4, 4), (8, 4), (8, 8)] {
            let method = WIDTH_METHODS
                .into_iter()
                .find(|m| m.mode.width() == Some(width))
                .unwrap();
            let mut actual = image;
            let mut prefix = Group::start(0);
            let mut logs = Vec::new();
            for (id, requests) in input.iter().enumerate() {
                let r = requests[0];
                actual[id] -= r.amount;
                actual[r.to] += r.amount;
                let mut e = event(u32::from(id < count));
                e.report.result = Ok(actual[id]);
                e.active = id < count;
                if id != 0 && id < count {
                    prefix = prefix.append(id);
                    e.role = Role::Member(prefix);
                }
                logs.push(vec![e]);
            }
            logs[0][0].role = Role::Group(prefix);
            let stats = verify(&input, &logs, method, 8, image, actual);
            assert_eq!(
                (stats.leaders, stats.joined, stats.max_width),
                (1, count - 1, count)
            );
            assert_eq!(stats.full_groups, usize::from(count == width));
            assert_eq!(stats.groups4, usize::from(count >= 4));
            assert_eq!(stats.groups8, usize::from(count >= 8));
            assert_eq!(stats.physical_attempts, stats.attempts);
            if count >= 4 {
                // Same endpoints, different admission order.
                logs[3][0].role = Role::Member(Group::start(0).append(2).append(1).append(3));
                assert!(
                    std::panic::catch_unwind(|| verify(&input, &logs, method, 8, image, actual))
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn retained_turns_rebuild_successive_orders_and_detect_missing_members() {
        use super::super::gate::Turns;
        let input = inputs(3, "hot", 0, 3);
        let image = initial(3, "hot");
        let mut actual = image;
        let mut logs: Vec<Vec<Event>> = input
            .iter()
            .enumerate()
            .map(|(id, requests)| {
                requests
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        actual[id] -= r.amount;
                        actual[r.to] += r.amount;
                        let mut e = event(u32::from(id != 0 || i == 0));
                        e.report.result = Ok(actual[id]);
                        e.active = true;
                        e
                    })
                    .collect()
            })
            .collect();
        let mut turns = Turns::default();
        for (i, order) in [[1, 2], [2, 1], [1, 2]].into_iter().enumerate() {
            turns.record(i, 0b110);
            let mut prefix = Group::start(0);
            for id in order {
                prefix = prefix.append(id);
                logs[id][i].role = Role::Member(prefix);
            }
        }
        logs[0][0].role = Role::Retained(turns);
        let method = Method::new("keep3", Mode::Keep3, false);
        let stats = verify(&input, &logs, method, 8, image, actual);
        assert_eq!((stats.leaders, stats.retained, stats.max_turns), (1, 1, 3));
        assert_eq!(
            (stats.joined, stats.extra_groups, stats.extra_joined),
            (6, 2, 4)
        );
        logs[2][1].role = Role::Solo;
        assert!(
            std::panic::catch_unwind(|| verify(&input, &logs, method, 8, image, actual)).is_err()
        );
    }

    #[test]
    fn retained_peers_must_agree_on_who_led_first() {
        use super::super::gate::Turns;
        let input = inputs(2, "hot", 0, 2);
        let mut logs: Vec<Vec<Event>> = (0..2)
            .map(|id| {
                (0..2)
                    .map(|leader| {
                        let mut e = event(1);
                        e.active = true;
                        e.role = if id == leader {
                            let mut turns = Turns::default();
                            turns.record(0, 1 << (1 - id));
                            Role::Retained(turns)
                        } else {
                            Role::Member(Group::start(leader).append(id))
                        };
                        e
                    })
                    .collect()
            })
            .collect();
        let mut stats = Stats::default();
        verify_turns(&input, &logs, Mode::Keep2, &mut stats, false);
        assert_eq!((stats.leaders, stats.joined), (2, 2));

        // Both workers now claim to have led first, even though all
        // individual follower prefixes still match the leader masks.
        logs[1].swap(0, 1);
        assert!(
            std::panic::catch_unwind(|| {
                verify_turns(&input, &logs, Mode::Keep2, &mut Stats::default(), false);
            })
            .is_err()
        );
    }

    #[test]
    fn concurrent_trials_verify_all_modes_and_expected_rejections() {
        let q = 384;
        for load in LOADS {
            let input = inputs(4, load, 2, q);
            for method in METHODS
                .into_iter()
                .chain([LATE, UNIFORM_LATE, HYBRID, UNIFORM_HYBRID])
                .chain(
                    WIDTH_METHODS
                        .into_iter()
                        .filter(|m| m.mode.width().is_some()),
                )
                .chain(RETAIN_METHODS.into_iter().filter(|m| m.mode.turns() > 1))
            {
                let (stats, _) = measure(&input, method, 8, q, load);
                let rejected = if load == "reject" { 4 * (q / 7) } else { 0 };
                assert_eq!(stats.aborted, rejected);
                let overflows = if load == "overflow" { 4 * (q / 7) } else { 0 };
                assert!(
                    stats.arithmetic <= overflows
                        && overflows <= stats.arithmetic + stats.exhausted
                );
                assert!(stats.partial <= stats.arithmetic);
                assert!(stats.partial + stats.exhausted_pairs <= stats.leaders);
                assert!(stats.retained <= stats.leaders);
                assert!(stats.extra_groups <= (method.mode.turns() - 1) * stats.retained);
                assert!(stats.extra_groups <= stats.extra_joined);
                assert!(stats.extra_joined + stats.leaders <= stats.joined);
                assert!(stats.max_turns <= method.mode.turns());
                assert_eq!(stats.max_turns == 0, stats.leaders == 0);
                if matches!(method.mode, Mode::Direct | Mode::Split | Mode::Spin) {
                    assert_eq!(stats.leaders, 0);
                }
                if method.mode == Mode::Hybrid {
                    assert!(
                        stats.exhausted_pairs <= stats.fallbacks
                            && stats.fallbacks <= stats.leaders
                    );
                    assert_eq!(
                        stats.physical_attempts + stats.leaders as u64,
                        stats.attempts
                    );
                } else {
                    assert_eq!(stats.fallbacks, 0);
                }
                if method.mode.fuses() {
                    assert!(stats.physical_attempts + stats.leaders as u64 <= stats.attempts);
                } else {
                    assert_eq!(stats.physical_attempts, stats.attempts);
                }
            }
        }
    }
}
