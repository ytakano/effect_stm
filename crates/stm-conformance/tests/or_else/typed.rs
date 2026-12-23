use super::{Backend, BranchWrites, Failure, Module, Value, backends, compile, policy};
use stm_reference::containers::{Failure as RefError, Model};

fixture! {
    pub mod jobs {
        pub enum Job { Wait, Take { id: u64 } }
        pub shared {
            latest: Job = Job::Wait,
            queue: Queue<u32, 1>,
        }
        fn take(job: Job) -> Job {
            match job {
                Job::Wait => { retry(); }
                Job::Take { id } => { return Job::Take { id: id + 1u64 }; }
            }
        }
        pub transaction select(job: Job, seed: u64) -> u64 {
            write(latest, Job::Take { id: seed });
            let selected = or_else({
                write(latest, Job::Take { id: 12u64 });
                take(job)
            }, {
                read(latest)
            });
            match selected {
                Job::Wait => { abort(1); }
                Job::Take { id } => { id }
            }
        }
        pub transaction invalid(full: bool) -> u32 {
            or_else({
                if full {
                    queue.push_back(11);
                    queue.push_back(12);
                }
                queue.pop_front()
            }, { 99 })
        }
        pub transaction reuse() -> u32 {
            or_else({
                queue.push_back(7);
                retry();
            }, {
                queue.push_back(13);
                queue.peek_front()
            })
        }
        pub transaction matched(job: Job) -> u64 {
            or_else({
                let value = match job {
                    Job::Take { id } => {
                        write(latest, Job::Take { id: id });
                        let saved = or_else({
                            write(latest, Job::Wait);
                            retry();
                        }, { read(latest) });
                        match saved {
                            Job::Wait => { abort(2); }
                            Job::Take { id: n } => { n }
                        }
                    }
                    Job::Wait => { or_else({ retry(); }, { 1u64 }) }
                };
                check(value != 0u64);
                value + 1u64
            }, { 42u64 })
        }
    }
}

use jobs::{CELLS, Context, Job, READ_BOUND, Stm, WRITE_BOUND};

fn job(j: Job) -> Value {
    let (tag, fields) = match j {
        Job::Wait => (0, vec![]),
        Job::Take { id } => (1, vec![Value::U64(id)]),
    };
    Value::Enum { id: 0, tag, fields }
}

fn typed<B: Backend>(module: &Module)
where
    for<'a> B::Tx<'a, CELLS, READ_BOUND, WRITE_BOUND>: BranchWrites,
{
    let mut cx = Context::<B>::new();
    for metered in [false, true] {
        for input in [Job::Wait, Job::Take { id: 1 << 48 }] {
            let mut model = Model::new(&module.store)
                .with_initial(vec![vec![job(Job::Wait)]])
                .unwrap();
            let db = Stm::<B>::new().unwrap();
            let seed = 0x1122_3344_5566_7788;
            let tx = &module.transactions[0];
            let result = model.run(&tx.args, &tx.code, &[job(input), Value::U64(seed)]);
            let report = execute!(
                jobs::select::bind(&db, input, seed),
                &mut cx,
                policy(jobs::select::K),
                metered
            );
            assert_eq!(report.attempts, 1);
            assert_eq!(report.result.map(Value::U64).unwrap(), result.unwrap());
            for (full, reference, expected) in [
                (false, RefError::Empty, Failure::Empty),
                (true, RefError::Full, Failure::Full),
            ] {
                let tx = &module.transactions[1];
                assert_eq!(
                    model.run(&tx.args, &tx.code, &[Value::Bool(full)]),
                    Err(reference)
                );
                let report = execute!(
                    jobs::invalid::bind(&db, full),
                    &mut cx,
                    policy(jobs::invalid::K),
                    metered
                );
                assert_eq!((report.attempts, report.result), (1, Err(expected)));
            }
            let tx = &module.transactions[2];
            assert_eq!(model.run(&tx.args, &tx.code, &[]), Ok(Value::U32(13)));
            let report = execute!(
                jobs::reuse::bind(&db),
                &mut cx,
                policy(jobs::reuse::K),
                metered
            );
            assert_eq!((report.attempts, report.result), (1, Ok(13)));
            let values = db.into_values();
            let id = if input == Job::Wait { seed } else { 12 };
            assert_eq!(values.latest, Job::Take { id });
            assert!(values.queue().eq([13]));
        }
    }
}

#[test]
fn multiword_overwrites_helper_return_and_collection_errors() {
    let module = compile(SOURCE.parse().unwrap()).unwrap();
    backends::for_backends!(B => typed::<B>(&module));
}

#[test]
fn match_yields_to_the_check_and_uses_the_selected_arms_save_size() {
    use super::logged::{Event, Logged, capture};
    let module = compile(SOURCE.parse().unwrap()).unwrap();
    let tx = &module.transactions[3];
    // TIR visits Wait first by tag, even though Take appears first in the DSL.
    assert_eq!(tx.branch_writes, [0, 0, 3]);
    let mut cx = Context::<Logged>::new();
    for metered in [false, true] {
        for (input, expected, latest, prefix) in [
            (Job::Wait, 2, Job::Wait, 0),
            (Job::Take { id: 0 }, 42, Job::Wait, 3),
            (Job::Take { id: 9 }, 10, Job::Take { id: 9 }, 3),
        ] {
            let db = Stm::<Logged>::new().unwrap();
            let (report, events) = capture(|| {
                execute!(
                    jobs::matched::bind(&db, input),
                    &mut cx,
                    policy(jobs::matched::K),
                    metered
                )
            });
            assert_eq!((report.attempts, report.result), (1, Ok(expected)));
            let saves: Vec<_> = events
                .into_iter()
                .filter(|e| matches!(e, Event::Save(..)))
                .collect();
            assert_eq!(saves, [Event::Save(0, 0), Event::Save(prefix, prefix)]);
            assert_eq!(db.into_values().latest, latest);
        }
    }
}
