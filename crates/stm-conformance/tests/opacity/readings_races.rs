use super::*;
use stm_workloads::readings::{Context, Reading, Stm, connect, follow, observe, replace};

const EMPTY: Reading = Reading { id: 0, value: 0 };
const OLD: Reading = Reading { id: 1, value: 10 };
const NEW: Reading = Reading { id: 2, value: 20 };

#[test]
fn mixed_readings_fail_while_live_and_after_abort() {
    use Event::*;
    let initial = [0, 1, 10, 0, 0, 0, 0];
    let final_store = [0, 2, 20, 0, 0, 0, 0];
    for id in [1, 2] {
        for value in [10, 20] {
            // Either complete pair is legal while the writer awaits commit.
            let mut trace = vec![
                (0, Begin),
                (0, Began(Ok(()))),
                (0, Read(1)),
                (0, ReadOut(Ok(1))),
                (0, Read(2)),
                (0, ReadOut(Ok(10))),
                (0, Write(1, 2)),
                (0, Wrote(Ok(()))),
                (0, Write(2, 20)),
                (0, Wrote(Ok(()))),
                (0, Commit),
                (1, Begin),
                (1, Began(Ok(()))),
                (1, Read(1)),
                (1, ReadOut(Ok(id))),
                (1, Read(2)),
                (1, ReadOut(Ok(value))),
            ];
            let expected = (value != 10 * id).then_some(trace.len());
            assert_eq!(history::failure(initial, &trace, None), expected);
            trace.extend([(1, Abort), (1, Aborted), (0, Committed(Ok(())))]);
            assert_eq!(
                history::failure(initial, &trace, Some(final_store)),
                expected
            );
        }
    }
}

// Pause after following link 0 -> 1 and logging an advance of the root.
// A concurrent redirect to node 0 invalidates the original link read.
fn redirect<B: Backend>(exclusive: bool) {
    let db = Stm::<Observed<B>, 7>::with_typed_arena::<2, 1, Reading>(0).unwrap();
    let arena = || db.typed_arena().unwrap();
    let mut reader = Context::<_, 4, 2>::new();
    let mut writer = Context::<_, 4, 2>::new();
    let policy = Policy::max_attempts(2).unwrap();
    let set = |end| connect::bind(&db, arena(), 0, end).unwrap();
    let put = |x| replace::bind(&db, arena(), x).unwrap();
    assert_eq!(put(OLD).run(&mut writer, policy).result, Ok(EMPTY));
    assert_eq!(set(1).run(&mut writer, policy).result, Ok(EMPTY));

    let (walk, change) = thread::scope(|s| {
        let (gate, port) = Gate::new();
        let worker = s.spawn(|| {
            port.run(|| {
                follow::bind(&db, arena(), true)
                    .unwrap()
                    .run(&mut reader, policy)
            })
        });
        let mut reads = Vec::new();
        loop {
            match gate.next() {
                Event::ReadOut(Ok(v)) => reads.push(v),
                Event::Write(0, 2) => {
                    assert_eq!(gate.next(), Event::Wrote(Ok(())));
                    break;
                }
                e => assert!(!e.terminal(), "missed pending root change: {e:?}"),
            }
        }
        assert_eq!(reads, [1, 2]);
        let change = set(0).run(&mut writer, policy);
        drop(gate);
        (worker.join().unwrap(), change)
    });
    assert_eq!(
        walk,
        Report {
            result: Ok(if exclusive { EMPTY } else { OLD }),
            attempts: if exclusive { 1 } else { 2 },
            conflicts: u32::from(!exclusive),
        }
    );
    let (root, link) = if exclusive {
        assert_eq!(
            change,
            Report {
                result: Err(Error::RetryLimit {
                    last: ConflictReason::Begin
                }),
                attempts: 2,
                conflicts: 2,
            }
        );
        (2, 2)
    } else {
        assert_eq!(
            change,
            Report {
                result: Ok(OLD),
                attempts: 1,
                conflicts: 0
            }
        );
        (1, 1)
    };
    assert_eq!(put(NEW).run(&mut writer, policy).result, Ok(OLD));
    assert_eq!(put(OLD).run(&mut reader, policy).result, Ok(NEW));
    assert_eq!(db.into_values(), [root, 1, 10, link, 0, 0, 0]);
}

#[test]
fn follow_retries_with_the_new_link_and_discards_the_old_root_write() {
    redirect::<Global<Recorder>>(true);
    redirect::<ModelTl2<Recorder>>(false);
    redirect::<ModelNorec<Recorder>>(false);
}

const ATTEMPTS: u32 = 3;

fn check(report: Report<Reading>) -> Option<Reading> {
    assert!((1..=ATTEMPTS).contains(&report.attempts));
    match report.result {
        Ok(x) => {
            assert_eq!(report.conflicts, report.attempts - 1);
            assert!(matches!(x, OLD | NEW), "mixed result: {x:?}");
            Some(x)
        }
        Err(Error::RetryLimit { .. }) => {
            assert_eq!((report.attempts, report.conflicts), (ATTEMPTS, ATTEMPTS));
            None
        }
        Err(e) => panic!("unexpected reading error: {e:?}"),
    }
}

fn concurrent<B: Backend>() {
    let db = Stm::<B, 7>::with_typed_arena::<2, 1, Reading>(0).unwrap();
    let mut reader = Context::<_, 2, 0>::new();
    let mut writer = Context::<_, 2, 2>::new();
    let policy = Policy::max_attempts(ATTEMPTS).unwrap();
    let put = |x| replace::bind(&db, db.typed_arena().unwrap(), x).unwrap();
    let get = |split| observe::bind(&db, db.typed_arena().unwrap(), 0, split).unwrap();
    assert_eq!(put(OLD).run(&mut writer, policy).result, Ok(EMPTY));

    let start = std::sync::Barrier::new(2);
    let last = thread::scope(|s| {
        let worker = s.spawn(|| {
            start.wait();
            let mut last = OLD;
            for _ in 0..5000 {
                let next = if last == OLD { NEW } else { OLD };
                if let Some(previous) = check(put(next).run(&mut writer, policy)) {
                    assert_eq!(previous, last);
                    last = next;
                }
            }
            last
        });
        start.wait();
        for i in 0..5000 {
            check(get(i % 2 == 0).run(&mut reader, policy));
        }
        worker.join().unwrap()
    });
    // No fairness assumption. Both read paths must also succeed uncontended.
    for split in [false, true] {
        assert_eq!(check(get(split).run(&mut reader, policy)), Some(last));
    }
    assert_eq!(db.into_values(), [0, last.id, last.value, 0, 0, 0, 0]);
}

#[test]
fn replace_and_both_read_paths_without_an_observer() {
    concurrent::<GlobalLock>();
    concurrent::<Tl2>();
    concurrent::<Norec>();
}
