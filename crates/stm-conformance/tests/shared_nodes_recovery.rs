//! Check whole-store rollback, including the private free list and generations.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;
#[path = "or_else_wait/image.rs"]
mod image;
#[path = "or_else/logged.rs"]
mod logged;

use image::Mirror;
use logged::{Event, Logged};
use stm::{Backend, BranchWrites, ConflictReason, Fault, Policy, containers::Failure};
use stm_reference::containers::{Failure as Error, Model, Value};

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fixture! {
    pub mod graph {
        pub struct Node { value: u32, next: Ref<Node> }
        pub shared { nodes: Pool<Node, 3>, root: Ref<nodes> }

        pub transaction seed() -> u32 {
            let a = alloc(nodes);
            let b = alloc(nodes);
            write(nodes[a], Node { value: 7, next: b });
            write(nodes[b].value, 42);
            write(root, a);
            42
        }
        pub transaction observe() -> u32 {
            let a = read(root);
            let b = read(nodes[a].next);
            read(nodes[b].value)
        }
        pub transaction reserve() -> bool {
            is_null(alloc(nodes))
        }
        pub transaction empty() -> bool {
            is_null(read(root))
        }
        fn recycle(p: Ref<nodes>) -> u32 {
            free(nodes, p);
            let next = alloc(nodes);
            if same_ref(next, p) { abort(90); }
            91
        }
        pub transaction exercise(mode: u32) -> u32 {
            let a = read(root);
            let snapshot = read(nodes[a]);
            let b = snapshot.next;
            write(nodes[a].value, 12);
            if mode == 0 { free(nodes, null(nodes)); return 0; }
            if mode == 1 { return read(nodes[null(nodes)].value); }
            if mode == 2 {
                return or_else({ free(nodes, b); 0 }, { 1 });
            }
            write(nodes[a].next, null(nodes));
            if mode == 3 { write(nodes[b].value, recycle(b)); return 3; }
            free(nodes, b);
            if mode == 4 { free(nodes, b); return 4; }
            let d = alloc(nodes);
            if same_ref(b, d) { abort(92); }
            if mode == 5 { write(root, b); return 5; }
            if mode == 6 { return read(nodes[b].value); }
            if mode == 7 { write(nodes[b].value, 99); return 7; }
            if mode == 8 { write(nodes[a], snapshot); return 8; }
            if mode == 9 { write(nodes[a].next, b); return 9; }
            write(nodes[a].next, d);
            if mode == 10 { retry(); }
            if mode == 11 { abort(93); }
            read(nodes[d].value)
        }
        pub transaction choose(ready: bool) -> u32 {
            local { cursor: Ref<nodes> = null(nodes) }
            let a = read(root);
            let b = read(nodes[a].next);
            cursor = b;
            write(nodes[a].value, 8);
            or_else({
                write(nodes[a].value, 9);
                write(nodes[a].next, null(nodes));
                free(nodes, b);
                cursor = alloc(nodes);
                write(root, cursor);
                retry();
            }, {
                if !same_ref(cursor, b) { abort(94); }
                let value = read(nodes[cursor].value);
                let c = alloc(nodes);
                write(nodes[b].next, c);
                check(ready);
                value + read(nodes[a].value)
            })
        }
    }
}

use graph::{CELLS, Context, READ_BOUND, Stm, WRITE_BOUND};

// Head, three (state, count/next-free, value, link) slots, root.
// Three slots require two index bits. Generation one gives IDs 5, 6, 7.
const EMPTY: [u32; CELLS] = [1, 0, 2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0];
const SEEDED: [u32; CELLS] = [3, 3, 1, 7, 6, 3, 1, 42, 0, 0, 0, 0, 0, 5];
const REUSED: [u32; CELLS] = [3, 3, 1, 12, 10, 5, 1, 0, 0, 0, 0, 0, 0, 5];
const CHOSEN: [u32; CELLS] = [0, 3, 1, 8, 6, 3, 1, 42, 7, 3, 1, 0, 0, 5];

fn policy(attempts: u32) -> Policy {
    Policy::max_attempts(attempts)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn seeded<B: Backend>(cx: &mut Context<Mirror<B>>) -> Stm<Mirror<B>> {
    let db = Stm::new().unwrap();
    let result = graph::seed::bind(&db).unwrap().run(cx, policy(1));
    assert_eq!(result.result, Ok(42));
    db
}

fn image<B: Backend>(db: Stm<Mirror<B>>) -> Vec<u32> {
    db.into_values();
    image::take()
}

fn observed<B: Backend>(db: &Stm<Mirror<B>>, cx: &mut Context<Mirror<B>>) -> u32 {
    graph::observe::bind(db)
        .unwrap()
        .run(cx, policy(1))
        .result
        .unwrap()
}

fn reference(name: &str, input: Value, expected: Result<u32, Failure>, observed: u32) {
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&module.store);
    let mut run = |name: &str, args: &[Value]| {
        let tx = module
            .transactions
            .iter()
            .find(|tx| tx.name == name)
            .unwrap();
        model.run(&tx.args, &tx.code, args)
    };
    assert_eq!(run("seed", &[]), Ok(Value::U32(42)));
    assert_eq!(
        run(name, &[input]),
        expected.map(Value::U32).map_err(|e| match e {
            Failure::Stm(f) => Error::Stm(f),
            Failure::StillReferenced => Error::StillReferenced,
            _ => panic!("unexpected fixture outcome {e:?}"),
        })
    );
    assert_eq!(run("observe", &[]), Ok(Value::U32(observed)));
}

fn exercise<B: Backend>(mode: u32, expected: Result<u32, Failure>)
where
    for<'a> B::Tx<'a, CELLS, READ_BOUND, WRITE_BOUND>: BranchWrites,
{
    let mut cx = Context::<Mirror<B>>::new();
    for metered in [false, true] {
        let db = seeded(&mut cx);
        let call = graph::exercise::bind(&db, mode).unwrap();
        let report = if metered {
            call.run_metered(&mut cx, policy(2))
        } else {
            call.run(&mut cx, policy(2))
        };
        assert_eq!(
            (report.attempts, report.conflicts, report.result),
            (1, 0, expected),
            "{} mode={mode}",
            B::ID
        );
        assert_eq!(observed(&db, &mut cx), expected.unwrap_or(42));
        assert_eq!(image(db), if expected.is_ok() { REUSED } else { SEEDED });
    }
}

#[test]
fn invalid_references_retries_and_aborts_restore_every_cell_and_release_the_worker() {
    for mode in 0..=12 {
        let expected = match mode {
            2 => Err(Failure::StillReferenced),
            10 => Err(Failure::Stm(Fault::WouldBlock)),
            11 => Err(Failure::Stm(Fault::Aborted(93))),
            12 => Ok(0),
            _ => Err(Failure::Stm(Fault::InvalidRef)),
        };
        reference(
            "exercise",
            Value::U32(mode),
            expected,
            expected.unwrap_or(42),
        );
        backends::for_backends!(fixed B => exercise::<B>(mode, expected));
    }
}

fn choice<B: Backend>(ready: bool, expected: Result<u32, Failure>)
where
    for<'a> B::Tx<'a, CELLS, READ_BOUND, WRITE_BOUND>: BranchWrites,
{
    let mut cx = Context::<Mirror<B>>::new();
    let db = seeded(&mut cx);
    let (report, events) = logged::capture(|| {
        graph::choose::bind(&db, ready)
            .unwrap()
            .run(&mut cx, policy(2))
    });
    assert_eq!(
        (report.attempts, report.conflicts, report.result),
        (1, 0, expected)
    );
    assert_eq!(observed(&db, &mut cx), 42);
    assert_eq!(image(db), if ready { CHOSEN } else { SEEDED });
    if B::ID == Logged::ID {
        assert!(events.contains(&Event::Restore(1)));
        let Some(Event::Commit(reads, _) | Event::Abort(reads, _)) = events.last() else {
            panic!("missing terminal event")
        };
        // The old B count is read only on the left, C's state only on the right.
        assert!(reads.contains(&6) && reads.contains(&9));
    }
}

#[test]
fn alternatives_restore_the_cursor_and_graph_but_keep_both_read_sets() {
    for ready in [true, false] {
        let expected = if ready {
            Ok(50)
        } else {
            Err(Failure::Stm(Fault::WouldBlock))
        };
        reference("choose", Value::Bool(ready), expected, 42);
        choice::<Logged>(ready, expected);
        backends::for_backends!(fixed B => choice::<B>(ready, expected));
    }
}

#[test]
fn conflicts_at_every_cell_access_and_commit_restart_the_complete_choice() {
    let mut cx = Context::<Mirror<Logged>>::new();
    let db = seeded(&mut cx);
    let (success, expected) = logged::capture(|| {
        graph::choose::bind(&db, true)
            .unwrap()
            .run(&mut cx, policy(1))
    });
    assert_eq!(success.result, Ok(50));
    assert_eq!(image(db), CHOSEN);
    for (i, event) in expected.iter().enumerate() {
        let reason = match event {
            Event::Begin => ConflictReason::Begin,
            Event::Read(..) => ConflictReason::Read,
            Event::Write(..) => ConflictReason::WriteLock,
            Event::Commit(..) => ConflictReason::Validation,
            _ => continue,
        };
        for limit in [1, 2] {
            for metered in [false, true] {
                let db = seeded(&mut cx);
                let call = graph::choose::bind(&db, true).unwrap();
                let (report, trace) = logged::run(Some(i), || {
                    if metered {
                        call.run_metered(&mut cx, policy(limit))
                    } else {
                        call.run(&mut cx, policy(limit))
                    }
                });
                assert_eq!(
                    (
                        report.attempts,
                        report.conflicts,
                        report.reasons[reason as usize]
                    ),
                    (limit, 1, 1)
                );
                assert_eq!(&trace[..=i], &expected[..=i]);
                let mut rest = &trace[i + 1..];
                if matches!(event, Event::Read(..) | Event::Write(..)) {
                    assert!(matches!(rest.first(), Some(Event::Abort(..))));
                    rest = &rest[1..];
                }
                assert_eq!(observed(&db, &mut cx), 42);
                if limit == 1 {
                    assert_eq!(report.result, Err(Failure::RetryLimit { last: reason }));
                    assert!(rest.is_empty());
                    assert_eq!(image(db), SEEDED);
                } else {
                    assert_eq!(report.result, Ok(50));
                    assert_eq!(rest, expected);
                    assert_eq!(image(db), CHOSEN);
                }
            }
        }
    }
}

fn reserve<const R: usize, const W: usize>(budget: u32, expected: Result<bool, Failure>) {
    let mut cx = Context::<Mirror<Logged>, R, W>::new();
    for metered in [false, true] {
        let db = Stm::new().unwrap();
        let call = graph::reserve::bind(&db).unwrap();
        let p = policy(2).with_instruction_budget(budget);
        let report = if metered {
            call.run_metered(&mut cx, p)
        } else {
            call.run(&mut cx, p)
        };
        assert_eq!(
            (report.attempts, report.conflicts, report.result),
            (1, 0, expected)
        );
        assert_eq!(
            graph::empty::bind(&db)
                .unwrap()
                .run(&mut cx, policy(1))
                .result,
            Ok(true)
        );
        let mut after = EMPTY;
        if expected.is_ok() {
            after[..3].copy_from_slice(&[2, 3, 0]);
        }
        assert_eq!(image(db), after);
    }
}

#[test]
fn exact_allocation_logs_and_budget_include_initialization_and_local_checks() {
    use graph::reserve::{K, READ_BOUND as R, WRITE_BOUND as W};
    assert_eq!((R, W, K), (3, 5, 11));
    reserve::<3, 5>(K, Ok(false));
    reserve::<2, 5>(K, Err(Failure::Stm(Fault::ReadFull)));
    reserve::<3, 4>(K, Err(Failure::Stm(Fault::WriteFull)));
    for budget in 0..K {
        reserve::<3, 5>(budget, Err(Failure::Stm(Fault::Budget)));
    }
}

#[test]
fn metered_allocation_matches_the_observed_reference_at_every_cut() {
    use stm_ir::containers::{Method, Operation, Store};
    use stm_reference::containers::Observer;

    struct Allocation {
        remaining: u32,
        accesses: Vec<Event>,
    }

    impl Observer for Allocation {
        fn tick(&mut self) -> Result<(), Error> {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(Error::Stm(Fault::Budget))?;
            Ok(())
        }

        fn operation(
            &mut self,
            _: &Store,
            op: Operation,
            _: &[&Value],
            logical: &Result<Value, Error>,
        ) -> Result<(), Error> {
            match op.method {
                Method::IsNull => return Ok(()),
                Method::Alloc => assert_eq!(
                    *logical,
                    Ok(Value::Ref {
                        pool: 0,
                        slot: 1,
                        generation: 1
                    })
                ),
                _ => panic!("unexpected reserve operation {op:?}"),
            }
            // The first allocation consumes slot 1 and leaves slot 2 at the head.
            for event in [
                Event::Read(0, 1),
                Event::Read(1, 0),
                Event::Read(2, 2),
                Event::Write(0, 2),
                Event::Write(1, 3),
                Event::Write(2, 0),
                Event::Write(3, 0),
                Event::Write(4, 0),
            ] {
                self.tick()?;
                self.accesses.push(event);
            }
            Ok(())
        }
    }

    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = module
        .transactions
        .iter()
        .find(|t| t.name == "reserve")
        .unwrap();
    let mut cx = Context::<Logged>::new();
    for budget in 0..=graph::reserve::K {
        let mut observer = Allocation {
            remaining: budget,
            accesses: Vec::new(),
        };
        let expected =
            Model::new(&module.store).run_observed(&tx.args, &tx.code, &[], &mut observer);
        let db = Stm::<Logged>::new().unwrap();
        let (report, mut events) = logged::capture(|| {
            graph::reserve::bind(&db)
                .unwrap()
                .run_metered(&mut cx, policy(1).with_instruction_budget(budget))
        });
        events.retain(|e| matches!(e, Event::Read(..) | Event::Write(..)));
        let actual = report.result.map(Value::Bool).map_err(|e| match e {
            Failure::Stm(f) => Error::Stm(f),
            _ => panic!("unexpected reserve error {e:?}"),
        });
        assert_eq!(actual, expected, "budget={budget}");
        assert_eq!(events, observer.accesses, "budget={budget}");
    }
}
