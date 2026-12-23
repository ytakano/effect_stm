//! The dispatch table operates on already checked inputs. Its scheduling
//! keys use fixed physical offsets even across alternative execution paths.
#![forbid(unsafe_code)]

use stm::{
    Error, Policy,
    dispatch::{BoundCall, Report, SharedError, Store},
};
use stm_backends::SsStm;
use stm_host::HostWaitPort;

fn execute<S: Store<Failure = SharedError>, C: BoundCall<S>>(
    store: S,
    cx: &mut S::Context,
    call: C,
    keys: [usize; 3],
) -> Report<C::Output, SharedError> {
    let input = call.prepare(&store).unwrap();
    assert_eq!(input.keys, keys);
    let policy = Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    store.run(cx, input.request, policy).map(C::decode)
}

const UNUSED: usize = usize::MAX;

stm::stm_module! {
    pub mod candidates {
        pub struct Request { id: u64, ready: bool }
        pub enum Reply { Left, Right }
        pub shared {
            first: u32 = 0,
            record: Request = Request { id: 0u64, ready: false },
            slots: [u32; 2] = [0, 0],
            other: u32 = 0,
            last: u32 = 0,
        }
        fn helper(n: u32) -> bool {
            write(other, n);
            true
        }
        pub transaction dispatch(side: Reply, input: Request) -> Request {
            write(first, 1);
            write(record.ready, true);
            let n = match side {
                Reply::Left => { write(other, 11); 11 },
                Reply::Right => { write(last, 22); 22 },
            };
            write(slots[0], n);
            write(record.ready, input.ready);
            read(record)
        }
        pub transaction choose(left: bool) -> u32 {
            if left { write(first, 9); }
            or_else({
                write(record.ready, false);
                check(left);
                1
            }, {
                helper(44);
                read(other)
            })
        }
        pub transaction indexed(i: u32) -> u32 {
            write(slots[i], 17);
            read(slots[i])
        }
        pub transaction inspect() -> Request { read(record) }
    }
}

#[test]
fn typed_fields_and_alternative_arms_use_last_distinct_physical_destinations() {
    use candidates::*;
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = (&db).context();
    assert_eq!((&db).key_count(), 8);
    let input = Request {
        id: u64::MAX,
        ready: true,
    };
    for side in [Reply::Left, Reply::Right] {
        let call = dispatch::bind(&db, side, input).unwrap();
        let result = execute(&db, &mut cx, call, [6, 7, 3]);
        assert_eq!(result.result, Ok(Request { id: 0, ready: true }));
    }
    let call = choose::bind(&db, false).unwrap();
    assert_eq!(execute(&db, &mut cx, call, [0, 3, 6]).result, Ok(44));
    let call = inspect::bind(&db).unwrap();
    assert_eq!(call.prepare(&&db).unwrap().write_bound, 0);
    let result = execute(&db, &mut cx, inspect::bind(&db).unwrap(), [UNUSED; 3]);
    assert_eq!(result.result, Ok(Request { id: 0, ready: true }));
    let state = db.into_values();
    assert_eq!(
        (state.first, state.slots, state.other, state.last),
        (1, [22, 0], 44, 22)
    );
}

#[test]
fn array_base_requires_no_index_evaluation_and_foreign_replay_is_rejected() {
    use candidates::*;
    let db = Stm::<SsStm>::new().unwrap();
    let other = Stm::<SsStm>::new().unwrap();
    let mut cx = (&db).context();
    let bind = |i| indexed::bind(&db, i).unwrap();
    assert_eq!(bind(0).prepare(&&other).err(), Some(Error::ForeignStore));
    let request = bind(0).prepare(&&db).unwrap().request;
    let rejected = (&other).run(&mut cx, request, Policy::max_attempts(2).unwrap());
    assert_eq!(
        rejected.result.err(),
        Some(SharedError::Stm(Error::ForeignStore))
    );
    assert_eq!((rejected.attempts, rejected.conflicts), (0, 0));
    for (i, expected) in [(u32::MAX, Err(Error::OutOfBounds)), (1, Ok(17))] {
        let report = execute(&db, &mut cx, bind(i), [4, UNUSED, UNUSED]);
        assert_eq!(report.result, expected.map_err(SharedError::Stm));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
    }
    assert_eq!(db.into_values().slots, [0, 17]);
    assert_eq!(other.into_values().slots, [0, 0]);
}

#[test]
fn fixed_queues_use_both_headers_and_preserve_port_admission() {
    use stm_workloads::dispatch::*;
    let db = Stm::<SsStm>::new()
        .unwrap()
        .with_waiters::<1, _>(HostWaitPort::new());
    let mut cx = (&db).context();
    let enqueue = || enqueue::bind(&db, 42).unwrap();
    let empty = execute(&db, &mut cx, move_job::bind(&db).unwrap(), [0, 6, UNUSED]);
    assert_eq!(
        empty.result,
        Err(SharedError::Container(stm::containers::Failure::Empty))
    );
    assert_eq!((empty.attempts, empty.conflicts), (1, 0));
    assert_eq!(
        execute(&db, &mut cx, enqueue(), [0, UNUSED, UNUSED]).result,
        Ok(1)
    );
    let move_item = move_job::bind(&db).unwrap();
    assert_eq!(
        execute(&db, &mut cx, move_item, [0, 6, UNUSED]).result,
        Ok(1)
    );
    db.close_waiters();
    let report = execute(&db, &mut cx, enqueue(), [0, UNUSED, UNUSED]);
    assert_eq!(report.result, Err(SharedError::Stm(Error::WouldBlock)));
    assert_eq!(report.attempts, 0);
    let state = db.into_values();
    assert!(state.incoming().next().is_none());
    assert!(state.outgoing().eq([42]));
}
