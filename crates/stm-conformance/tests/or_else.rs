//! Fixed-length choices, including both generated budget paths and failures.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;
#[path = "or_else/logged.rs"]
mod logged;
#[path = "or_else/oracle.rs"]
mod oracle;

use logged::{Event, Logged};
use stm::{Backend, BranchWrites, ConflictReason, Fault, Policy, containers::Failure};
use stm_compiler::containers::{Module, compile};
use stm_reference::containers::Value;

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fixture! {
    pub mod choices {
        pub shared {
            a: bool, b: u32, c: u32, d: u32,
            x: u32, y: u32, z: u32, total: u32,
        }
        pub transaction short() -> u32 {
            or_else({ check(read(a)); 1 }, { read(d) })
        }
        pub transaction long() -> u32 {
            or_else({ check(read(a)); read(b) + read(c) }, { read(d) })
        }
        pub transaction choose(input: u32, right: bool, finish: u32) -> u32 {
            local { selected:u32=input }
            let base = read(b) + selected;
            write(x, base);
            let v = or_else({
                selected = 20;
                write(x, selected);
                write(y, 30);
                check(read(a));
                read(c) + read(x)
            }, {
                if selected != input { abort(91); }
                let next = read(x) + read(d);
                write(z, next);
                check(right);
                read(z)
            });
            write(total, read(total) + v);
            if finish == 1 { retry(); }
            if finish == 2 { abort(v); }
            v + finish
        }
        pub transaction conditional(prefix: bool) -> u32 {
            if prefix { write(x, 10); }
            or_else({
                write(x, 20);
                write(y, 30);
                retry();
            }, {
                write(z, read(x));
                read(z)
            })
        }
        fn helper(wait: bool, value: u32) -> u32 {
            if wait { retry(); }
            return value;
        }
        pub transaction nested(inner: bool, outer: bool) -> u32 {
            write(x, 10);
            let v = or_else({
                write(y, 11);
                let n = or_else({
                    write(x, read(b));
                    retry();
                }, {
                    write(x, read(c));
                    check(inner);
                    read(x)
                });
                helper(outer, n) + 1
            }, { read(x) });
            or_else({ check(read(a)); v }, { v + read(d) })
        }
        pub transaction terminal(fail: bool) -> u32 {
            or_else({
                write(x, read(b));
                if fail { abort(17); }
                retry();
            }, {
                write(y, read(c));
                retry();
            });
        }
        pub transaction errors(left: bool, divisor: u32) -> u32 {
            or_else({
                write(x, 10);
                check(left);
                read(b) / divisor
            }, {
                write(y, 20);
                abort(19);
            })
        }
        pub transaction dependencies(mode: u32) -> u32 {
            if mode == 0 { read(b); }
            write(x, 10);
            or_else({
                if mode == 1 { read(c); }
                if mode == 3 { read(d); }
                read(x);
                retry();
            }, {
                if mode == 2 { read(b); }
                if mode == 3 { read(d); }
                read(x);
                retry();
            })
        }
    }
}

use choices::{CELLS, Context, READ_BOUND, Stm, WRITE_BOUND};
type Image = [u32; CELLS];

fn initial(a: bool) -> Image {
    [u32::from(a), 3, 5, 17, 2, 11, 0, 4]
}

fn store<B: Backend>(ready: bool) -> Stm<B> {
    let [_, b, c, d, x, y, z, total] = initial(ready);
    Stm::with_initial(choices::Initial {
        a: ready,
        b,
        c,
        d,
        x,
        y,
        z,
        total,
    })
    .unwrap()
}

fn image<B: Backend>(db: Stm<B>) -> Image {
    let choices::Values {
        a,
        b,
        c,
        d,
        x,
        y,
        z,
        total,
    } = db.into_values();
    [u32::from(a), b, c, d, x, y, z, total]
}

fn policy(k: u32) -> Policy {
    Policy::max_attempts(2).unwrap().with_instruction_budget(k)
}

macro_rules! execute {
    ($call:expr, $cx:expr, $policy:expr, $metered:expr) => {{
        let call = $call.unwrap();
        if $metered {
            call.run_metered($cx, $policy)
        } else {
            call.run($cx, $policy)
        }
    }};
}

fn compare<B: Backend, const R: usize, const W: usize>(
    module: &Module,
    name: &str,
    ready: bool,
    input: &[Value],
    k: u32,
    run: impl Fn(&Stm<B>, &mut Context<B, R, W>, Policy, bool) -> stm::containers::Report<u32>,
) -> oracle::Expected {
    let mut cx = Context::<B, R, W>::new();
    let full = oracle::run(module, name, ready, input, k, (R, W));
    for budget in 0..=k {
        let expected = oracle::run(module, name, ready, input, budget, (R, W));
        for metered in [false, true] {
            let db = store::<B>(ready);
            let (report, events) = logged::capture(|| run(&db, &mut cx, policy(budget), metered));
            let details = (B::ID, name, ready, input, budget, metered, R, W);
            assert_eq!(
                (report.attempts, report.conflicts, report.shortage),
                (1, 0, None)
            );
            assert_eq!(report.result, expected.result, "{details:?}");
            assert_eq!(image(db), expected.cells, "{details:?}");
            if B::ID == Logged::ID {
                assert_eq!(events, expected.events, "{details:?}");
            }
        }
    }
    full
}

macro_rules! check {
    ($backend:ty, $m:expr, $ready:expr, $op:ident $(,$kind:ident($arg:expr))*) => {
        check!($backend, READ_BOUND, WRITE_BOUND, $m, $ready, $op $(,$kind($arg))*)
    };
    ($backend:ty, $r:expr, $w:expr, $m:expr, $ready:expr, $op:ident $(,$kind:ident($arg:expr))*) => {{
        use choices::$op as op;
        compare::<$backend, $r, $w>(
            $m, stringify!($op), $ready, &[$(Value::$kind($arg)),*], op::K,
            |db, cx, p, metered| execute!(op::bind(db, $($arg),*), cx, p, metered),
        )
    }};
}

fn matrix<B: Backend>(module: &Module)
where
    for<'a> B::Tx<'a, CELLS, READ_BOUND, WRITE_BOUND>: BranchWrites,
{
    for ready in [false, true] {
        for (finish, error) in [
            (1, Fault::WouldBlock),
            (2, Fault::Aborted(if ready { 25 } else { 27 })),
            (u32::MAX, Fault::Arithmetic),
        ] {
            let case = check!(B, module, ready, choose, U32(7), Bool(true), U32(finish));
            assert_eq!(case.result, Err(Failure::Stm(error)));
        }
        let case = check!(B, module, ready, choose, U32(7), Bool(true), U32(0));
        assert_eq!(case.result, Ok(if ready { 25 } else { 27 }));
        let case = check!(B, module, ready, conditional, Bool(ready));
        assert_eq!(case.result, Ok(if ready { 10 } else { 2 }));
        let case = check!(B, module, ready, errors, Bool(ready), U32(0));
        let error = if ready {
            Fault::Arithmetic
        } else {
            Fault::Aborted(19)
        };
        assert_eq!(case.result, Err(Failure::Stm(error)));
        let case = check!(B, module, ready, terminal, Bool(ready));
        let error = if ready {
            Fault::Aborted(17)
        } else {
            Fault::WouldBlock
        };
        assert_eq!(case.result, Err(Failure::Stm(error)));
    }
    for (inner, outer, expected) in [(false, false, 27), (true, true, 27), (true, false, 23)] {
        let case = check!(B, module, false, nested, Bool(inner), Bool(outer));
        assert_eq!(case.result, Ok(expected));
    }
    let case = check!(B, module, false, choose, U32(7), Bool(false), U32(0));
    assert_eq!(case.result, Err(Failure::Stm(Fault::WouldBlock)));
}

#[test]
fn all_budgets_match_the_interpreter_and_the_complete_store() {
    let module = compile(SOURCE.parse().unwrap()).unwrap();
    backends::for_backends!(B => matrix::<B>(&module));
    matrix::<Logged>(&module);
}

#[test]
fn exact_budgets_and_capacities_follow_the_executed_path() {
    use choices::{long, short};
    assert_eq!((short::K, short::READ_BOUND, short::WRITE_BOUND), (8, 2, 0));
    assert_eq!((long::K, long::READ_BOUND, long::WRITE_BOUND), (11, 3, 0));
    let m = compile(SOURCE.parse().unwrap()).unwrap();
    macro_rules! path {
        ($op:ident, $ready:literal, $budget:literal, $r:literal, $value:literal) => {{
            let exact = check!(Logged, $r, 0, &m, $ready, $op);
            assert_eq!(exact.result, Ok($value));
            let short = check!(Logged, { $r - 1 }, 0, &m, $ready, $op);
            assert_eq!(short.result, Err(Failure::Stm(Fault::ReadFull)));
            let db = store::<Logged>($ready);
            let mut cx = Context::<Logged>::new();
            let call = $op::bind(&db).unwrap();
            assert_eq!(
                call.run(&mut cx, policy($budget - 1)).result,
                Err(Failure::Stm(Fault::Budget))
            );
            assert_eq!(call.run(&mut cx, policy($budget)).result, Ok($value));
            assert_eq!(image(db), initial($ready));
        }};
    }
    path!(short, true, 7, 1, 1);
    path!(short, false, 8, 2, 17);
    path!(long, true, 11, 3, 8);
    path!(long, false, 8, 2, 17);

    for prefix in [false, true] {
        let full = check!(Logged, 1, 2, &m, false, conditional, Bool(prefix));
        assert_eq!(full.result, Ok(if prefix { 10 } else { 2 }));
        assert!(full.events.contains(&Event::Save(1, usize::from(prefix))));
        assert!(full.events.contains(&Event::Restore(usize::from(prefix))));
        let short = check!(Logged, 1, 1, &m, false, conditional, Bool(prefix));
        assert_eq!(short.result, Err(Failure::Stm(Fault::WriteFull)));
    }
    let short = check!(Logged, 2, 3, &m, false, choose, U32(7), Bool(true), U32(0));
    assert_eq!(short.result, Err(Failure::Stm(Fault::ReadFull)));
    assert_eq!(short.events.last(), Some(&Event::Abort(vec![1, 0], 1)));
}

#[test]
fn both_retries_keep_exactly_the_shared_dependencies() {
    let m = compile(SOURCE.parse().unwrap()).unwrap();
    for (mode, reads) in [
        (0, vec![1]),
        (1, vec![2]),
        (2, vec![1]),
        (3, vec![3]),
        (4, vec![]),
    ] {
        let case = check!(Logged, &m, false, dependencies, U32(mode));
        assert_eq!(case.result, Err(Failure::Stm(Fault::WouldBlock)));
        assert_eq!(case.events.last(), Some(&Event::Abort(reads, 1)));
    }
    let case = check!(Logged, &m, false, choose, U32(7), Bool(false), U32(0));
    assert_eq!(case.events.last(), Some(&Event::Abort(vec![1, 0, 3], 1)));
}

#[test]
fn every_conflict_restarts_from_the_prefix_and_reconsiders_the_left() {
    let module = compile(SOURCE.parse().unwrap()).unwrap();
    let mut cx = Context::<Logged>::new();
    for ready in [true, false] {
        let expected = check!(Logged, &module, ready, choose, U32(7), Bool(true), U32(0));
        for (i, event) in expected.events.iter().enumerate() {
            let reason = match event {
                Event::Begin => ConflictReason::Begin,
                Event::Read(..) => ConflictReason::Read,
                Event::Write(..) => ConflictReason::WriteLock,
                Event::Commit(..) => ConflictReason::Validation,
                _ => continue,
            };
            for metered in [false, true] {
                for limit in [1, 2] {
                    let db = store::<Logged>(ready);
                    let policy = Policy::max_attempts(limit)
                        .unwrap()
                        .with_instruction_budget(choices::choose::K);
                    let call = choices::choose::bind(&db, 7, true, 0);
                    let (report, trace) =
                        logged::run(Some(i), || execute!(call, &mut cx, policy, metered));
                    assert_eq!(
                        (
                            report.attempts,
                            report.conflicts,
                            report.reasons[reason as usize]
                        ),
                        (limit, 1, 1)
                    );
                    assert_eq!(&trace[..=i], &expected.events[..=i]);
                    let mut tail = &trace[i + 1..];
                    if matches!(reason, ConflictReason::Read | ConflictReason::WriteLock) {
                        assert!(matches!(tail[0], Event::Abort(..)));
                        tail = &tail[1..];
                    }
                    if limit == 1 {
                        assert_eq!(report.result, Err(Failure::RetryLimit { last: reason }));
                        assert!(tail.is_empty());
                        assert_eq!(image(db), initial(ready));
                    } else {
                        assert_eq!(tail, expected.events);
                        assert_eq!(report.result, expected.result);
                        assert_eq!(image(db), expected.cells);
                    }
                }
            }
        }
    }
}

#[test]
fn oversized_save_and_each_failed_restore_abort_before_reusing_the_context() {
    let module = compile(SOURCE.parse().unwrap()).unwrap();
    let case = check!(Logged, &module, false, choose, U32(7), Bool(false), U32(0));
    let mut cx = Context::<Logged>::new();
    for (i, event) in case.events.iter().enumerate() {
        if !matches!(event, Event::Save(..) | Event::Restore(_)) {
            continue;
        }
        for metered in [false, true] {
            let db = store::<Logged>(false);
            let call = choices::choose::bind(&db, 7, false, 0);
            let p = policy(choices::choose::K);
            let (report, trace) = logged::run(Some(i), || execute!(call, &mut cx, p, metered));
            assert_eq!(
                (report.attempts, report.conflicts, report.result),
                (1, 0, Err(Failure::Invalid))
            );
            assert_eq!(&trace[..=i], &case.events[..=i]);
            assert!(matches!(&trace[i + 1..], [Event::Abort(..)]));
            assert_eq!(
                choices::short::bind(&db).unwrap().run(&mut cx, p).result,
                Ok(17)
            );
            assert_eq!(image(db), initial(false));
        }
    }
}

#[path = "or_else/typed.rs"]
mod typed;
