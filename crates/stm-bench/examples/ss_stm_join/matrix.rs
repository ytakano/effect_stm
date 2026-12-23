//! Compare direct execution, uniform delay and K3 on both bank DSLs.
use super::{
    ACTIVE, DIRECT, Event, INITIAL, Method, Mode, NORMAL, Request, Role, Selector, Stats,
    UNIFORM_SPIN, Workload, execute, verify_turns,
};
use std::ffi::OsString;
use stm::{Backend, Error, Policy, Report, containers::Failure};
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, SsStmDouble, Tl2, TwoPlsf};
use stm_workloads::{bank, explicit::bank as explicit};

#[derive(Clone, Copy)]
pub(super) enum Api {
    Shared,
    Explicit,
}

const N: usize = 1024;
const HOT: usize = 768;
const STRIDE: usize = 32;
const Q: usize = 2048;
const BACKENDS: [&str; 8] = [
    "ss",
    "global",
    "tl2",
    "norec",
    "dctl",
    "dcotl",
    "2plsf",
    "multiverse",
];
const MODES: [Method; 3] = [
    NORMAL,
    UNIFORM_SPIN,
    Method::new("uniform_keep3", Mode::Keep3, true),
];
const OFFSETS: [usize; 24] = [
    0, 1, 23, 2, 22, 3, 21, 4, 20, 5, 19, 6, 18, 7, 17, 8, 16, 9, 15, 10, 14, 11, 13, 12,
];
const _: () = assert!(7 * Q < INITIAL as usize && 18 * STRIDE <= HOT && HOT + 3 * STRIDE < N);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Load {
    Read8,
    Private,
    Hot,
    Striped,
    Mixed,
    Transfer,
}

const LOADS: [(Load, &str); 6] = [
    (Load::Read8, "read8"),
    (Load::Private, "private"),
    (Load::Hot, "hot"),
    (Load::Striped, "striped"),
    (Load::Mixed, "mixed"),
    (Load::Transfer, "transfer"),
];

fn initial() -> [u32; N] {
    let mut image = [INITIAL; N];
    for i in 1..8 {
        image[HOT + i] += i as u32;
    }
    image
}

// Zero denotes read8. All updates have a positive amount, and only a
// transfer uses a source distinct from its destination.
fn inputs(load: Load, workers: usize, round: usize, q: usize) -> Vec<Vec<Request>> {
    assert!((1..=18).contains(&workers) && (1..=Q).contains(&q));
    (0..workers)
        .map(|id| {
            let to = match load {
                Load::Private => STRIDE * id,
                Load::Striped => HOT + STRIDE * (id % 4),
                _ => HOT,
            };
            let from = if load == Load::Transfer {
                STRIDE * id
            } else {
                to
            };
            (0..q)
                .map(|i| {
                    let amount = match load {
                        Load::Read8 => 0,
                        Load::Mixed if i % 4 != 3 => 0,
                        Load::Transfer => 1 + ((5 * i + 3 * id + round) % 7) as u32,
                        _ => 1,
                    };
                    Request { from, to, amount }
                })
                .collect()
        })
        .collect()
}

impl<B: Backend> Workload for bank::Stm<B> {
    type Context = bank::Context<B, 8, 8>;
    const CELLS: usize = N;

    fn context() -> Self::Context {
        bank::Context::new()
    }

    fn read_only(r: Request) -> bool {
        r.amount == 0
    }

    fn eligible(first: &Report<u32>, limit: u32) -> bool {
        limit > 1 && matches!(first.result, Err(Error::RetryLimit { .. }))
    }

    fn single(&self, cx: &mut Self::Context, r: Request, attempts: u32) -> Report<u32> {
        let policy = Policy::max_attempts(attempts).unwrap();
        let to = r.to as u32;
        let report = if Self::read_only(r) {
            bank::read8::bind(
                self,
                to,
                to + 1,
                to + 2,
                to + 3,
                to + 4,
                to + 5,
                to + 6,
                to + 7,
            )
            .unwrap()
            .run(cx, policy)
        } else if r.from == r.to {
            bank::increment::bind(self, to).unwrap().run(cx, policy)
        } else {
            bank::transfer::bind(self, r.from as u32, to, r.amount)
                .unwrap()
                .run(cx, policy)
        };
        Report {
            result: report.result.map_err(|err| match err {
                Failure::RetryLimit { last } => Error::RetryLimit { last },
                other => panic!("unexpected bank failure: {other:?}"),
            }),
            attempts: report.attempts,
            conflicts: report.conflicts,
        }
    }

    fn pair(
        &self,
        _: &mut Self::Context,
        _: Mode,
        _: Request,
        _: Request,
        _: u32,
    ) -> [Report<u32>; 2] {
        unreachable!("matrix runs never fuse requests")
    }
}

impl<B: Backend> Workload for explicit::Stm<B, N> {
    type Context = explicit::Context<B, 8, 8>;
    const CELLS: usize = N;

    fn context() -> Self::Context {
        explicit::Context::new()
    }

    fn read_only(r: Request) -> bool {
        bank::Stm::<B>::read_only(r)
    }

    fn eligible(first: &Report<u32>, limit: u32) -> bool {
        bank::Stm::<B>::eligible(first, limit)
    }

    fn single(&self, cx: &mut Self::Context, r: Request, attempts: u32) -> Report<u32> {
        let policy = Policy::max_attempts(attempts).unwrap();
        let to = r.to;
        let var = |i| self.values().at(i).unwrap();
        if Self::read_only(r) {
            explicit::read8::bind(
                self,
                var(to),
                var(to + 1),
                var(to + 2),
                var(to + 3),
                var(to + 4),
                var(to + 5),
                var(to + 6),
                var(to + 7),
            )
            .unwrap()
            .run(cx, policy)
        } else if r.from == r.to {
            explicit::increment::bind(self, var(to))
                .unwrap()
                .run(cx, policy)
        } else {
            explicit::transfer::bind(self, var(r.from), var(to), r.amount)
                .unwrap()
                .run(cx, policy)
        }
    }

    fn pair(
        &self,
        _: &mut Self::Context,
        _: Mode,
        _: Request,
        _: Request,
        _: u32,
    ) -> [Report<u32>; 2] {
        unreachable!("matrix runs never fuse requests")
    }
}

#[derive(Default)]
struct Totals {
    stats: Stats,
    updates: usize,
    update_ok: usize,
}

fn verify_windows(events: &[Event], method: Method) {
    let mut selector = Selector::default();
    let mut start = 0;
    while start < events.len() {
        let width = if selector.active { ACTIVE } else { DIRECT };
        let end = (start + width).min(events.len());
        let window = &events[start..end];
        assert!(window.iter().all(|e| e.active == selector.active));
        if method.uniform && window.len() == width {
            selector.observe(window);
        }
        start = end;
    }
}

fn verify(
    input: &[Vec<Request>],
    logs: &[Vec<Event>],
    load: Load,
    method: Method,
    limit: u32,
    actual: [u32; N],
) -> Totals {
    let mut totals = Totals::default();
    let stats = &mut totals.stats;
    let mut expected = initial();
    let immutable: u32 = expected[HOT + 1..HOT + 8].iter().sum();
    let q = logs[0].len();
    assert_eq!(logs.len(), input.len());
    // One flag per possible increment receipt on each updated cell.
    let mut seen: Vec<Vec<bool>> = vec![Vec::new(); N];
    if load != Load::Transfer && load != Load::Read8 {
        for requests in input {
            let target = requests[0].to;
            let count = actual[target].checked_sub(INITIAL).unwrap() as usize;
            assert!(count <= input.len() * q);
            seen[target].resize(count, false);
        }
    }
    for (id, events) in logs.iter().enumerate() {
        assert_eq!(events.len(), q);
        verify_windows(events, method);
        let mut lost = 0;
        let mut previous = INITIAL;
        for (i, e) in events.iter().enumerate() {
            let r = input[id][i];
            assert_eq!(r.to, input[id][0].to);
            let update = load != Load::Read8 && (load != Load::Mixed || i % 4 == 3);
            assert_eq!(r.amount != 0, update);
            totals.updates += usize::from(update);
            stats.active += usize::from(e.active);
            let report = &e.report;
            assert!((1..=limit).contains(&report.attempts));
            if e.role != Role::Solo {
                assert!(update && method.mode == Mode::Keep3 && e.active && report.attempts >= 2);
            }
            stats.attempts += u64::from(report.attempts);
            let value = match report.result {
                Ok(value) => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    stats.successes += 1;
                    totals.update_ok += usize::from(update);
                    value
                }
                Err(Error::RetryLimit { .. }) => {
                    assert_eq!((report.attempts, report.conflicts), (limit, limit));
                    lost += 1;
                    continue;
                }
                Err(err) => panic!("unexpected matrix error: {err:?}"),
            };
            if !update {
                let observed = value.checked_sub(immutable).unwrap();
                assert!((previous..=actual[HOT]).contains(&observed));
                previous = observed;
            } else if load == Load::Transfer {
                assert_eq!((r.from, r.to), (STRIDE * id, HOT));
                assert!((1..=7).contains(&r.amount));
                expected[r.from] -= r.amount;
                expected[r.to] += r.amount;
                assert_eq!(value, expected[r.from]);
            } else {
                assert!(value > previous);
                previous = value;
                let bit = &mut seen[r.to][(value - INITIAL - 1) as usize];
                assert!(!*bit, "duplicate increment receipt");
                *bit = true;
                expected[r.to] += 1;
            }
        }
        stats.exhausted += lost;
        stats.worst = stats.worst.max(lost);
    }
    assert!(seen.iter().flatten().all(|&bit| bit));
    assert_eq!(actual, expected);
    assert_eq!(stats.successes + stats.exhausted, q * input.len());
    if method.mode == Mode::Keep3 {
        verify_turns(
            input,
            logs,
            method.mode,
            stats,
            !matches!(load, Load::Transfer | Load::Read8),
        );
    }
    totals
}

fn measure<B: Backend>(
    api: Api,
    input: &[Vec<Request>],
    load: Load,
    method: Method,
    limit: u32,
    q: usize,
) -> (Totals, u128) {
    // Choose the generated API outside the timed worker loop.
    let (logs, ns, actual) = match api {
        Api::Shared => {
            let db = bank::Stm::<B>::with_initial(bank::Initial { values: initial() }).unwrap();
            let (logs, ns) = execute(&db, input, method, limit, q);
            (logs, ns, db.into_values().values)
        }
        Api::Explicit => {
            let db = explicit::Stm::<B>::with_layout(explicit::Layout::fixed(initial())).unwrap();
            let (logs, ns) = execute(&db, input, method, limit, q);
            (logs, ns, db.into_values())
        }
    };
    (verify(input, &logs, load, method, limit, actual), ns)
}

fn dispatch(
    api: Api,
    backend: usize,
    input: &[Vec<Request>],
    load: Load,
    method: Method,
    limit: u32,
    q: usize,
) -> (Totals, u128) {
    match backend {
        0 => measure::<SsStmDouble>(api, input, load, method, limit, q),
        1 => measure::<GlobalLock>(api, input, load, method, limit, q),
        2 => measure::<Tl2>(api, input, load, method, limit, q),
        3 => measure::<Norec>(api, input, load, method, limit, q),
        4 => measure::<Dctl>(api, input, load, method, limit, q),
        5 => measure::<Dcotl>(api, input, load, method, limit, q),
        6 => measure::<TwoPlsf>(api, input, load, method, limit, q),
        7 => measure::<Multiverse>(api, input, load, method, limit, q),
        _ => unreachable!(),
    }
}

fn order(launch: usize, round: usize) -> [usize; 24] {
    OFFSETS.map(|j| (4 * launch + round + j) % 24)
}

fn parse_launch(mut args: impl Iterator<Item = OsString>) -> Result<usize, &'static str> {
    const USAGE: &str = "usage: ss_stm_join (--matrix | --matrix-explicit) LAUNCH (0..5)";
    let arg = args.next().ok_or(USAGE)?;
    let launch = arg.to_str().and_then(|s| s.parse().ok()).ok_or(USAGE)?;
    if launch >= 6 || args.next().is_some() {
        return Err(USAGE);
    }
    Ok(launch)
}

pub(super) fn run(api: Api, args: impl Iterator<Item = OsString>) -> Result<(), &'static str> {
    let launch = parse_launch(args)?;
    if usize::BITS < 64 {
        return Err("both matrix runs require a 64-bit host");
    }
    println!(
        "launch,round,limit,workers,load,backend,mode,requests,successes,exhausted,worst,attempts,active,leaders,joined,retained,extra_groups,extra_joined,max_turns,updates,update_ok,ns"
    );
    for limit in [8, 16] {
        for workers in [1, 8, 18] {
            for (load, name) in LOADS {
                for round in 0..4 {
                    let input = inputs(load, workers, round, Q);
                    for index in order(launch, round) {
                        let backend = index / 3;
                        let method = MODES[index % 3];
                        dispatch(api, backend, &input, load, method, limit, 256);
                        let (totals, ns) = dispatch(api, backend, &input, load, method, limit, Q);
                        let requests = workers * Q;
                        let backend = BACKENDS[backend];
                        let mode = method.name;
                        let Totals {
                            stats,
                            updates,
                            update_ok,
                        } = totals;
                        let Stats {
                            successes,
                            exhausted,
                            worst,
                            attempts,
                            active,
                            leaders,
                            joined,
                            retained,
                            extra_groups,
                            extra_joined,
                            max_turns,
                            ..
                        } = stats;
                        println!(
                            "{launch},{round},{limit},{workers},{name},{backend},{mode},{requests},{successes},{exhausted},{worst},{attempts},{active},{leaders},{joined},{retained},{extra_groups},{extra_joined},{max_turns},{updates},{update_ok},{ns}"
                        );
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
    use stm::ConflictReason;

    #[test]
    fn schedule_balances_every_position_and_ordered_neighbor() {
        let mut positions = [[0; 24]; 24];
        let mut neighbors = [[0; 24]; 24];
        for launch in 0..6 {
            assert_eq!(
                parse_launch([launch.to_string().into()].into_iter()),
                Ok(launch)
            );
            for round in 0..4 {
                let row = order(launch, round);
                for (i, &item) in row.iter().enumerate() {
                    positions[item][i] += 1;
                }
                for pair in row.windows(2) {
                    neighbors[pair[0]][pair[1]] += 1;
                }
            }
        }
        assert_eq!(positions, [[1; 24]; 24]);
        for (a, row) in neighbors.iter().enumerate() {
            for (b, &count) in row.iter().enumerate() {
                assert_eq!(count, i32::from(a != b));
            }
        }
        for args in [vec![], vec!["6"], vec!["-1"], vec!["0", "1"]] {
            assert!(parse_launch(args.into_iter().map(Into::into)).is_err());
        }
    }

    #[test]
    fn all_conflicts_can_delegate_updates_with_remaining_budget() {
        use ConflictReason::*;
        type Store = bank::Stm<GlobalLock>;
        for last in [Begin, Read, WriteLock, ClockReservation, Validation] {
            let report = Report {
                attempts: 1,
                conflicts: 1,
                result: Err(Error::RetryLimit { last }),
            };
            assert!(!Store::eligible(&report, 1));
            assert!(Store::eligible(&report, 2));
        }
        let input = inputs(Load::Mixed, 1, 0, 4);
        let flags: Vec<_> = input[0].iter().copied().map(Store::read_only).collect();
        assert_eq!(flags, [true, true, true, false]);
    }

    #[test]
    fn every_backend_runs_every_workload_and_mode() {
        for api in [Api::Shared, Api::Explicit] {
            check_matrix(api);
        }
    }

    fn check_matrix(api: Api) {
        let q = 96;
        for (load, _) in LOADS {
            let input = inputs(load, 4, 2, q);
            for backend in 0..BACKENDS.len() {
                for method in MODES {
                    let (totals, _) = dispatch(api, backend, &input, load, method, 8, q);
                    let stats = totals.stats;
                    let updates = match load {
                        Load::Read8 => 0,
                        Load::Mixed => q,
                        _ => 4 * q,
                    };
                    assert_eq!(totals.updates, updates);
                    assert!(totals.update_ok <= updates);
                    assert!(stats.leaders + stats.joined <= updates);
                    assert!(stats.leaders + stats.joined <= stats.active);
                    assert!(stats.attempts >= (4 * q) as u64);
                    if method.mode != Mode::Keep3
                        || matches!(load, Load::Private | Load::Read8 | Load::Striped)
                    {
                        assert_eq!((stats.joined, stats.leaders), (0, 0));
                    }
                }
            }
        }
    }

    fn success(value: u32) -> Event {
        Event {
            report: Report {
                attempts: 1,
                conflicts: 0,
                result: Ok(value),
            },
            role: Role::Solo,
            active: false,
        }
    }

    #[test]
    fn delegated_increments_follow_the_owner_then_admission_order_across_turns() {
        use crate::gate::{Group, Turns};
        let input = inputs(Load::Hot, 4, 0, DIRECT + 1);
        let mut turns = Turns::default();
        turns.record(0, 0b0110);
        turns.record(1, 0b1000);
        // Each worker has only one successful request. All permutations
        // below preserve the individual histories and global receipt set.
        let first = Group::start(0).append(2);
        let roles = [
            Role::Retained(turns),
            Role::Member(first.append(1)),
            Role::Member(first),
            Role::Member(Group::start(0).append(3)),
        ];
        let mut logs: Vec<Vec<_>> = roles
            .into_iter()
            .map(|role| {
                let mut events: Vec<_> = (0..DIRECT)
                    .map(|_| Event {
                        report: Report {
                            attempts: 8,
                            conflicts: 8,
                            result: Err(Error::RetryLimit {
                                last: ConflictReason::WriteLock,
                            }),
                        },
                        role: Role::Solo,
                        active: false,
                    })
                    .collect();
                events.push(Event {
                    report: Report {
                        attempts: 2,
                        conflicts: 1,
                        result: Ok(0),
                    },
                    role,
                    active: true,
                });
                events
            })
            .collect();
        let mut actual = initial();
        actual[HOT] += 4;
        for order in [[1, 2, 3, 4], [2, 1, 3, 4], [1, 3, 2, 4], [1, 2, 4, 3]] {
            for (id, value) in [0, 2, 1, 3].into_iter().zip(order) {
                logs[id][DIRECT].report.result = Ok(INITIAL + value);
            }
            let result =
                std::panic::catch_unwind(|| verify(&input, &logs, Load::Hot, MODES[2], 8, actual));
            assert_eq!(result.is_ok(), order == [1, 2, 3, 4]);
        }
        // A failed update does not reset the latest successful receipt.
        logs[1][DIRECT].report = Report {
            attempts: 8,
            conflicts: 8,
            result: Err(Error::RetryLimit {
                last: ConflictReason::Validation,
            }),
        };
        actual[HOT] -= 1;
        verify(&input, &logs, Load::Hot, MODES[2], 8, actual);
        logs[2][DIRECT].report.result = Ok(INITIAL + 3);
        logs[3][DIRECT].report.result = Ok(INITIAL + 2);
        assert!(
            std::panic::catch_unwind(|| verify(&input, &logs, Load::Hot, MODES[2], 8, actual))
                .is_err()
        );
    }

    #[test]
    fn duplicate_increments_and_untouched_cell_changes_are_rejected() {
        let input = inputs(Load::Hot, 2, 0, 1);
        let mut actual = initial();
        actual[HOT] += 2;
        let mut logs = vec![vec![success(INITIAL + 1)], vec![success(INITIAL + 2)]];
        verify(&input, &logs, Load::Hot, NORMAL, 8, actual);
        logs[1][0] = success(INITIAL + 1);
        assert!(
            std::panic::catch_unwind(|| verify(&input, &logs, Load::Hot, NORMAL, 8, actual))
                .is_err()
        );
        logs[1][0] = success(INITIAL + 2);
        actual[N - 1] += 1;
        assert!(
            std::panic::catch_unwind(|| verify(&input, &logs, Load::Hot, NORMAL, 8, actual))
                .is_err()
        );
    }

    #[test]
    fn mixed_reads_must_observe_the_workers_previous_update_and_respect_the_final_value() {
        let input = inputs(Load::Mixed, 1, 0, 5);
        let mut actual = initial();
        let sum = actual[HOT..HOT + 8].iter().sum::<u32>();
        actual[HOT] += 1;
        let mut logs = vec![vec![
            success(sum),
            success(sum),
            success(sum),
            success(INITIAL + 1),
            success(sum + 1),
        ]];
        verify(&input, &logs, Load::Mixed, NORMAL, 8, actual);
        for wrong in [sum, sum + 2] {
            logs[0][4] = success(wrong);
            assert!(
                std::panic::catch_unwind(|| verify(&input, &logs, Load::Mixed, NORMAL, 8, actual))
                    .is_err()
            );
        }
    }
}
