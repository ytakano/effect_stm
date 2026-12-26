use super::*;

const FIXED_KEYS: u32 = 2048;
const GROW_KEYS: u32 = 128;
const WAIT_CALLS: u32 = 512;
const APPENDS: u32 = 128;

fn key(seed: u32, id: u32, index: u32, spread: bool) -> u32 {
    if spread {
        (id * 7 + index * (2 * seed + 1) + seed) % 16
    } else {
        seed % 16
    }
}

fn producer(id: u32, workers: u32, index: u32) -> bool {
    if workers % 2 == 1 && id == workers - 1 {
        index.is_multiple_of(2)
    } else {
        id.is_multiple_of(2)
    }
}

fn check_keys(
    mut replies: Vec<(u32, u32)>,
    keys: impl Iterator<Item = (u32, [u32; 4])>,
    workers: u32,
    calls: u32,
    seed: u32,
    spread: bool,
) -> Result<()> {
    let mut counts = [0; 16];
    for id in 0..workers {
        for i in 0..calls {
            counts[key(seed, id, i, spread) as usize] += 1;
        }
    }
    let mut n = 0;
    for (k, words) in keys {
        ensure!(n == k && [counts[k as usize]; 4] == words);
        n += 1;
    }
    ensure!(n == 16);
    replies.sort_unstable();
    ensure!(
        replies
            .into_iter()
            .eq((0..16).flat_map(|k| (1..=counts[k as usize]).map(move |v| (k, v))))
    );
    Ok(())
}

fn check_queue(replies: Vec<(u32, u32)>, workers: u32, seed: u32) -> Result<()> {
    let mut sent = vec![];
    let mut received = vec![];
    for (i, (expected, actual)) in replies.into_iter().enumerate() {
        let id = i as u32 / WAIT_CALLS;
        let j = i as u32 % WAIT_CALLS;
        if producer(id, workers, j) {
            ensure!(expected == seed * 8192 + i as u32 && actual == expected);
            sent.push(expected);
        } else {
            received.push(actual);
        }
    }
    // One producer and one consumer preserve a directly observable order.
    // With concurrent consumers we can only check conservation here.
    if workers != 2 {
        received.sort_unstable();
    }
    ensure!(sent == received && sent.len() == (workers * WAIT_CALLS / 2) as usize);
    Ok(())
}

macro_rules! fresh {
    ($backend:ty, $module:ident) => {{
        let b = $module::Stm::<$backend>::hosted(Host);
        let budget = b.maximum_bytes().unwrap();
        b.budget(budget).new().unwrap()
    }};
}

// Growable counters and wait queues start with storage so that extension
// is measured only by the append case.
macro_rules! store {
    ($backend:ty, fixed_keys) => {
        fixed_keys::Stm::<$backend>::with_initial(fixed_keys::Initial {
            keys: [fixed_keys::Record {
                a: 0,
                b: 0,
                c: 0,
                d: 0,
            }; 16],
        })
        .unwrap()
    };
    ($backend:ty, grow_keys) => {{
        let db = fresh!($backend, grow_keys);
        let mut manager = Manager::<$backend>::new(policy(128)).unwrap();
        let mut cx = grow_keys::Context::<$backend>::new();
        for k in 0..16 {
            let run = run_with_growth(
                grow_keys::add::bind(&db, k).unwrap(),
                &mut cx,
                policy(ATTEMPTS),
                &mut manager,
                GROW,
            );
            assert!(matches!(run.status, GrowthStatus::Complete));
            assert_eq!(run.user.result, Ok(true));
        }
        db
    }};
    ($backend:ty, fixed_queue) => {
        fixed_queue::Stm::<$backend>::with_initial(fixed_queue::Initial {
            data: [fixed_queue::Record {
                a: 0,
                b: 0,
                c: 0,
                d: 0,
            }; 8],
            head: 0,
            count: 0,
        })
        .unwrap()
    };
    ($backend:ty, grow_queue) => {{
        let db = fresh!($backend, grow_queue);
        let mut manager = Manager::<$backend>::new(policy(128)).unwrap();
        let mut cx = grow_queue::Context::<$backend>::new();
        for push in [true, false] {
            let call = grow_queue::exchange::bind(&db, push, 1).unwrap();
            let run = run_with_growth(call, &mut cx, policy(ATTEMPTS), &mut manager, GROW);
            assert!(matches!(run.status, GrowthStatus::Complete));
            assert_eq!(run.user.result, Ok(1));
        }
        db
    }};
}

macro_rules! finish_keys {
    ($db:expr,fixed_keys) => {
        $db.into_values()
            .keys
            .into_iter()
            .enumerate()
            .map(|(k, v)| (k as u32, [v.a, v.b, v.c, v.d]))
    };
    ($db:expr,grow_keys) => {
        $db.into_values()
            .unwrap()
            .keys()
            .map(|(k, v)| (k, [v.a, v.b, v.c, v.d]))
    };
}

macro_rules! finish_queue {
    ($db:expr,fixed_queue) => {
        ensure!($db.into_values().count == 0)
    };
    ($db:expr,grow_queue) => {
        ensure!($db.into_values().unwrap().data().len() == 0)
    };
}

fn runtime<S: stm::dispatch::AsyncStore>(db: S, workers: usize) -> AsyncRuntime<S, HostWait, 0> {
    AsyncRuntime::builder(db)
        .max_attempts(ATTEMPTS)
        .instruction_budget(u32::MAX)
        .max_delegates(workers)
        .build()
        .unwrap()
}

macro_rules! counters {
    ($case:expr, $row:expr, $module:ident, $backend:ty, $count:expr) => {{
        let workers = $case.clocks.len();
        let delegated = $row.app.contains("delegate");
        let spread = $row.app.ends_with("spread");
        measure(
            $case,
            $row,
            || runtime(store!($backend, $module), workers),
            |rt, w, barrier| {
                let mut cx = $module::Context::<$backend>::new();
                let mut issuer = delegated.then(|| rt.worker().unwrap());
                let mut replies = Vec::with_capacity($count as usize);
                barrier.wait();
                let start = raw_ns();
                for i in 0..$count {
                    let k = key($case.seed, w.id, i, spread);
                    let stamp = w.start();
                    let mut retry = 0;
                    let v = loop {
                        let call = $module::increment::bind(rt.store(), k).unwrap();
                        let s = &mut w.stats;
                        let value = if let Some(issuer) = &mut issuer {
                            let (report, r) = drive(issuer.run_report_async(call)).unwrap();
                            role(s, r);
                            attempt(s, report.attempts, report.conflicts);
                            completed(s, report.result)
                        } else {
                            let report = call.run(&mut cx, policy(ATTEMPTS)).into_dispatch();
                            attempt(s, report.attempts, report.conflicts);
                            completed(s, report.result)
                        };
                        if let Some(v) = value {
                            break v;
                        }
                        backoff(w.id * 4096 + i, retry);
                        retry += 1;
                    };
                    w.end(stamp);
                    replies.push((k, v));
                }
                Done {
                    start,
                    end: raw_ns(),
                    replies,
                }
            },
            |rt, replies| {
                check_keys(
                    replies,
                    finish_keys!(rt.into_store(), $module),
                    workers as u32,
                    $count,
                    $case.seed,
                    spread,
                )
            },
        )
    }};
}

macro_rules! wait {
    ($case:expr, $row:expr, $module:ident, $backend:ty) => {{
        let workers = $case.clocks.len();
        let delegated = $row.app.ends_with("delegate");
        let asynchronous = $row.app.contains("async");
        measure(
            $case,
            $row,
            || {
                let db = store!($backend, $module)
                    .with_waiters(HostWait::with_capacity(workers).unwrap());
                runtime(db, workers)
            },
            |rt, w, barrier| {
                let mut cx = $module::Context::<$backend>::new();
                let mut issuer = delegated.then(|| rt.worker().unwrap());
                let mut replies = Vec::with_capacity(WAIT_CALLS as usize);
                barrier.wait();
                let start = raw_ns();
                drive(async {
                    for i in 0..WAIT_CALLS {
                        let push = producer(w.id, workers as u32, i);
                        let token = $case.seed * 8192 + w.id * WAIT_CALLS + i;
                        let stamp = w.start();
                        let mut retry = 0;
                        let v = loop {
                            let call = $module::exchange::bind(rt.store(), push, token).unwrap();
                            let s = &mut w.stats;
                            let value = if let Some(issuer) = &mut issuer {
                                let request = issuer.run_async(call, WAIT);
                                let result = if asynchronous {
                                    request.await
                                } else {
                                    drive(request)
                                };
                                let ((report, r), full) = wait_stats(s, result.unwrap());
                                role(s, r);
                                after_wait(s, report.result, full)
                            } else {
                                let result = if asynchronous {
                                    call.run_async(&mut cx, policy(ATTEMPTS), WAIT).await
                                } else {
                                    call.run_wait(&mut cx, policy(ATTEMPTS), WAIT)
                                };
                                let (report, full) = wait_stats(s, result);
                                after_wait(s, report.into_dispatch().result, full)
                            };
                            if let Some(v) = value {
                                break v;
                            }
                            backoff(token, retry);
                            retry += 1;
                        };
                        w.end(stamp);
                        replies.push((token, v));
                    }
                });
                Done {
                    start,
                    end: raw_ns(),
                    replies,
                }
            },
            |rt, replies| {
                finish_queue!(rt.into_store(), $module);
                check_queue(replies, workers as u32, $case.seed)
            },
        )
    }};
}

// A failed publication hands the reserved right back to this issuer. Never
// issue another transaction while still holding a right needed by its peers.
macro_rules! retry_growth {
    ($status:expr, $s:expr, $manager:expr, $id:expr) => {{
        match $status {
            GrowthStatus::Reserve(
                GrowthError::InProgress | GrowthError::Stm(stm::Error::RetryLimit { .. }),
            ) => (),
            GrowthStatus::Publish(mut failure) => {
                let mut i = 0;
                loop {
                    assert!(
                        i < 1024
                            && matches!(
                                failure.error,
                                GrowthError::InProgress
                                    | GrowthError::Stm(stm::Error::RetryLimit { .. })
                            ),
                        "{failure:?}"
                    );
                    backoff($id, i);
                    let next = failure.prepared.publish(&mut $manager);
                    $s.management_attempts += u64::from(next.attempts);
                    $s.management_conflicts += u64::from(next.conflicts);
                    match next.result {
                        Ok(()) => {
                            $s.additions += 1;
                            break;
                        }
                        Err(e) => failure = e,
                    }
                    i += 1;
                }
            }
            other => panic!("unexpected growth failure: {other:?}"),
        }
    }};
}

macro_rules! append {
    ($case:expr, $row:expr, $module:ident, $backend:ty) => {{
        let workers = $case.clocks.len();
        let delegated = $row.app.ends_with("delegate");
        measure(
            $case,
            $row,
            || runtime(fresh!($backend, $module), workers),
            |rt, w, barrier| {
                let mut manager = Manager::<$backend>::new(policy(128)).unwrap();
                let mut cx = $module::Context::<$backend>::new();
                let mut issuer = delegated.then(|| rt.worker().unwrap());
                let mut replies = Vec::with_capacity(APPENDS as usize);
                barrier.wait();
                let start = raw_ns();
                for i in 0..APPENDS {
                    let token = $case.seed * 8192 + w.id * APPENDS + i;
                    let stamp = w.start();
                    let mut retry = 0;
                    let v = loop {
                        let call = $module::append::bind(rt.store(), token).unwrap();
                        let s = &mut w.stats;
                        let value = if let Some(issuer) = &mut issuer {
                            let (report, r) = drive(issuer.run_report_async(call)).unwrap();
                            role(s, r);
                            attempt(s, report.attempts, report.conflicts);
                            if let Err(GrowableError::PoolExhausted(shortage)) = report.result {
                                let step = rt.store().grow_once(shortage, &mut manager, true);
                                s.management_attempts += u64::try_from(step.attempts).unwrap();
                                s.management_conflicts += u64::try_from(step.conflicts).unwrap();
                                s.resubmissions += 1;
                                match step.result {
                                    Ok(added) => {
                                        s.additions += u64::from(added);
                                        continue;
                                    }
                                    Err(status) => retry_growth!(status, s, manager, token),
                                }
                                None
                            } else {
                                completed(s, report.result)
                            }
                        } else {
                            let run = run_with_growth(
                                call,
                                &mut cx,
                                policy(ATTEMPTS),
                                &mut manager,
                                GROW,
                            );
                            s.management_attempts +=
                                u64::try_from(run.management_counts.attempts).unwrap();
                            s.management_conflicts +=
                                u64::try_from(run.management_counts.conflicts).unwrap();
                            s.attempts += u64::try_from(run.user_counts.attempts).unwrap();
                            s.conflicts += u64::try_from(run.user_counts.conflicts).unwrap();
                            s.resubmissions += u64::from(run.resubmissions);
                            s.additions += u64::from(run.additions);
                            if matches!(run.status, GrowthStatus::Complete) {
                                completed(s, run.user.into_dispatch().result)
                            } else {
                                retry_growth!(run.status, s, manager, token);
                                s.resubmissions += 1;
                                None
                            }
                        };
                        if let Some(v) = value {
                            break v;
                        }
                        backoff(token, retry);
                        retry += 1;
                    };
                    w.end(stamp);
                    replies.push((token, v));
                }
                Done {
                    start,
                    end: raw_ns(),
                    replies,
                }
            },
            |rt, mut replies| {
                let image = rt.into_store().into_values().unwrap();
                replies.sort_unstable_by_key(|&(_, v)| v);
                ensure!(image.data().len() == workers * APPENDS as usize);
                for (i, ((token, n), v)) in replies.into_iter().zip(image.data()).enumerate() {
                    ensure!(n == i as u32 + 1 && [token; 4] == [v.a, v.b, v.c, v.d]);
                }
                Ok(())
            },
        )
    }};
}

pub(in crate::measure) fn run(
    case: Case<'_>,
    app: &'static str,
    engine: &'static str,
) -> Result<Row> {
    let mut row = Row::new(case, app, engine);
    let output = &mut row;
    macro_rules! select {
        ($task:ident, $module:ident $(, $count:expr)?) => {{
            type Map=$module::__VersionGroups;
            type Identity=Separate<{Map::NODE_HEADS.len()}>;
            ensure!(!Map::FIXED.is_empty() || !Map::FAMILIES.is_empty() || !Map::NODE_HEADS.is_empty());
            match engine {
                "ss"=>$task!(case,output,$module,SsStm $(, $count)?),
                "identity"=>$task!(case,output,$module,GroupedSsStm<Identity> $(, $count)?),
                "grouped"=>$task!(case,output,$module,GroupedSsStm<Map> $(, $count)?),
                _=>unreachable!(),
            }
        }};
    }
    let grow = app.contains("-grow-");
    let calls = if app.contains("append") {
        select!(append, grow_queue)?;
        ensure!(row.stats.additions > 0);
        APPENDS
    } else if app.contains("wait") || app.contains("async") {
        if grow {
            select!(wait, grow_queue)?;
        } else {
            select!(wait, fixed_queue)?;
        }
        WAIT_CALLS
    } else if grow {
        select!(counters, grow_keys, GROW_KEYS)?;
        GROW_KEYS
    } else {
        select!(counters, fixed_keys, FIXED_KEYS)?;
        FIXED_KEYS
    };
    ensure!(row.stats.calls == row.rounds * row.workers as u64 * u64::from(calls));
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_and_even_teams_match_every_queue_reply() {
        for workers in [2, 7] {
            let mut tokens = (0..workers * WAIT_CALLS)
                .filter(|i| producer(i / WAIT_CALLS, workers, i % WAIT_CALLS))
                .map(|i| i + 8192);
            let mut replies = (0..workers * WAIT_CALLS)
                .map(|i| {
                    let token = i + 8192;
                    let returned = if producer(i / WAIT_CALLS, workers, i % WAIT_CALLS) {
                        token
                    } else {
                        tokens.next().unwrap()
                    };
                    (token, returned)
                })
                .collect::<Vec<_>>();
            assert_eq!(tokens.next(), None);
            check_queue(replies.clone(), workers, 1).unwrap();
            if workers == 2 {
                let mut reversed = replies.clone();
                reversed[WAIT_CALLS as usize..].reverse();
                assert!(check_queue(reversed, workers, 1).is_err());
            }
            replies[WAIT_CALLS as usize].1 = replies[WAIT_CALLS as usize + 1].1;
            assert!(check_queue(replies, workers, 1).is_err());
        }
    }

    #[test]
    fn counter_audit_catches_duplicate_replies_and_torn_records() {
        let mut image = [[0; 4]; 16];
        let mut replies = Vec::new();
        for id in 0..7 {
            for i in 0..128 {
                let k = key(1, id, i, true);
                let words = &mut image[k as usize];
                *words = [words[0] + 1; 4];
                replies.push((k, words[0]));
            }
        }
        let audit =
            |image: [[u32; 4]; 16], replies| check_keys(replies, (0..).zip(image), 7, 128, 1, true);
        audit(image, replies.clone()).unwrap();
        let mut torn = image;
        torn[5][2] += 1;
        assert!(audit(torn, replies.clone()).is_err());
        replies[17] = replies[1];
        assert!(audit(image, replies).is_err());
    }

    #[test]
    fn measured_layouts_have_real_groups() {
        assert!(!fixed_keys::__VersionGroups::FAMILIES.is_empty());
        assert!(!fixed_queue::__VersionGroups::FAMILIES.is_empty());
        for heads in [
            grow_keys::__VersionGroups::NODE_HEADS,
            grow_queue::__VersionGroups::NODE_HEADS,
        ] {
            assert!(heads.iter().enumerate().any(|(i, &h)| h < i));
        }
    }
}
