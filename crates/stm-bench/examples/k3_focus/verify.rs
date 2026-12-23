//! Validate every completion, then compute the output fields outside timing.
use super::{Error, Event, HOT, INITIAL, Load, Mode, Request, Role, initial, source};
use std::collections::HashMap;
use stm_k3::{BatchLayout, MAX_TURNS, WIDTH};

#[derive(Default)]
pub(super) struct Stats {
    pub successes: usize,
    pub exhausted: usize,
    pub attempts: u64,
    pub updates: usize,
    pub update_ok: usize,
    pub active: usize,
    pub leaders: usize,
    pub joined: usize,
    pub ns: u128,
    pub percentiles: [Option<u128>; 3],
    pub worker_ok: Vec<usize>,
    pub worker_update_ok: Vec<usize>,
}

pub(super) fn p99(mut values: Vec<u128>) -> Option<u128> {
    let n = values.len();
    // One-based nearest rank ceil(99n/100) = n - floor(n/100).
    (n != 0).then(|| *values.select_nth_unstable(n - n / 100 - 1).1)
}

// Failed increments preserve the last successful receipt, even across turns.
pub(super) fn verify_member(
    expected: impl IntoIterator<Item = usize>,
    member: Option<(impl IntoIterator<Item = usize>, Option<u32>)>,
    last: &mut Option<u32>,
) {
    let (prefix, increment) = member.expect("missing follower");
    assert!(
        prefix.into_iter().eq(expected),
        "inconsistent admission prefix"
    );
    if let Some(value) = increment {
        assert!(
            last.is_none_or(|previous| previous < value),
            "out-of-order delegated increment"
        );
        *last = Some(value);
    }
}

pub(super) fn verify_batch(
    ids: impl ExactSizeIterator<Item = usize>,
    leader: usize,
    workers: usize,
) {
    let width = BatchLayout::new(workers).unwrap().width();
    assert!((2..=width).contains(&ids.len()));
    let mut seen = [0; WIDTH];
    for (position, id) in ids.enumerate() {
        assert!(id < workers && !seen[..position].contains(&id));
        seen[position] = id;
    }
    assert_eq!(seen[0], leader);
}

fn verify_turns(logs: &[Vec<Event>], increments: bool, stats: &mut Stats) {
    let p = logs.len();
    let width = BatchLayout::new(p).unwrap().width();
    // Store only pairs that actually delegated. Pop followers in admission order.
    let mut members = HashMap::<_, Vec<_>>::new();
    for (id, events) in logs.iter().enumerate() {
        for event in events.iter().rev() {
            if let Role::Member(prefix) = event.role {
                let mut ids = prefix.ids();
                assert!((2..=width).contains(&ids.len()));
                let leader = ids.next().unwrap();
                assert!(leader < p && leader != id);
                assert_eq!(ids.last(), Some(id));
                members.entry((leader, id)).or_default().push(event);
                stats.joined += 1;
            }
        }
    }
    // The two workers must also agree on the order when roles alternate.
    let mut owners = HashMap::<_, Vec<_>>::new();
    for (id, events) in logs.iter().enumerate() {
        for event in events {
            let turns = match event.role {
                Role::Solo => continue,
                Role::Member(prefix) => {
                    let leader = prefix.ids().next().unwrap();
                    owners.entry((id, leader)).or_default().push(leader);
                    continue;
                }
                Role::Leader(turns) => turns,
            };
            stats.leaders += 1;
            let mut last = event.report.result.ok();
            let mut count = 0;
            for batch in turns.batches() {
                count += 1;
                verify_batch(batch.ids(), id, p);
                for (position, peer) in batch.ids().skip(1).enumerate() {
                    owners.entry((id, peer)).or_default().push(id);
                    let member = members
                        .get_mut(&(id, peer))
                        .and_then(Vec::pop)
                        .map(|event| {
                            let Role::Member(prefix) = event.role else {
                                unreachable!()
                            };
                            let increment = if increments {
                                event.report.result.ok()
                            } else {
                                None
                            };
                            (prefix.ids(), increment)
                        });
                    verify_member(batch.ids().take(position + 2), member, &mut last);
                }
            }
            assert!((1..=MAX_TURNS).contains(&count));
        }
    }
    for (&(id, peer), order) in &owners {
        assert_eq!(owners.get(&(peer, id)), Some(order));
    }
    assert!(members.values().all(Vec::is_empty));
}

pub(super) fn verify<const LATENCY: bool, const CELLS: usize>(
    input: &[Vec<Request>],
    logs: &[Vec<Event>],
    load: Load,
    mode: Mode,
    limit: u32,
    actual: [u32; CELLS],
    ns: u128,
) -> Stats {
    assert_eq!(logs.len(), input.len());
    let q = input[0].len();
    let mut stats = Stats {
        ns,
        ..Stats::default()
    };
    let mut timings = [Vec::new(), Vec::new(), Vec::new()];
    let mut expected = initial::<CELLS>();
    let immutable = expected[HOT + 1..HOT + 8].iter().sum::<u32>();
    let mut seen = if load == Load::Transfer {
        Vec::new()
    } else {
        let count = actual[HOT].checked_sub(INITIAL).unwrap() as usize;
        assert!(count <= q * logs.len());
        vec![false; count]
    };

    for (id, events) in logs.iter().enumerate() {
        assert_eq!((events.len(), input[id].len()), (q, q));
        let mut previous = INITIAL;
        let mut selector = mode.selector();
        let mut ok = 0;
        let mut update_ok = 0;
        for (&request, event) in input[id].iter().zip(events) {
            let report = &event.report;
            let update = request != Request::Read;
            assert_eq!(request.write_bound() > 0, update);
            assert_eq!(
                matches!(request, Request::Transfer { .. }),
                load == Load::Transfer
            );
            assert_eq!(
                event.enabled,
                selector.as_ref().is_some_and(stm_k3::Selector::enabled)
            );
            if let Some(selector) = &mut selector {
                selector.observe(request.write_bound(), report, event.role);
            }
            if event.role != Role::Solo {
                assert!(event.enabled && update && report.attempts >= 2);
            }
            stats.active += usize::from(event.enabled && update);
            stats.updates += usize::from(update);
            assert!((1..=limit).contains(&report.attempts));
            stats.attempts += u64::from(report.attempts);
            if LATENCY {
                let elapsed = event.elapsed.as_nanos();
                assert!(elapsed <= ns);
                timings[0].push(elapsed);
                if report.result.is_ok() {
                    timings[1].push(elapsed);
                }
                if update {
                    timings[2].push(elapsed);
                }
            } else {
                assert!(event.elapsed.is_zero());
            }
            let value = match report.result {
                Ok(value) => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    ok += 1;
                    update_ok += usize::from(update);
                    value
                }
                Err(Error::RetryLimit { .. }) => {
                    assert_eq!((report.attempts, report.conflicts), (limit, limit));
                    stats.exhausted += 1;
                    continue;
                }
                Err(err) => panic!("unexpected bank failure: {err:?}"),
            };
            match request {
                Request::Read => {
                    let observed = value.checked_sub(immutable).unwrap();
                    assert!((previous..=actual[HOT]).contains(&observed));
                    previous = observed;
                }
                Request::Increment => {
                    assert!(value > previous);
                    previous = value;
                    let flag = &mut seen[(value - INITIAL - 1) as usize];
                    assert!(!*flag, "duplicate increment receipt");
                    *flag = true;
                    expected[HOT] += 1;
                }
                Request::Transfer { from, amount } => {
                    assert_eq!(from, source(id));
                    assert!((1..=7).contains(&amount));
                    expected[from] -= amount;
                    expected[HOT] += amount;
                    assert_eq!(value, expected[from]);
                }
            }
        }
        stats.worker_ok.push(ok);
        stats.worker_update_ok.push(update_ok);
    }
    stats.successes = stats.worker_ok.iter().sum();
    stats.update_ok = stats.worker_update_ok.iter().sum();
    assert_eq!(stats.successes + stats.exhausted, logs.len() * q);
    assert!(seen.iter().all(|&flag| flag));
    assert_eq!(actual, expected);
    if mode == Mode::Ratio && matches!(load, Load::Mix50 | Load::Mix75 | Load::Mix87) {
        assert_eq!(stats.active, 0);
    }
    verify_turns(logs, load != Load::Transfer, &mut stats);
    stats.percentiles = timings.map(p99);
    stats
}
