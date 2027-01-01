//! Exercise retained loops in both generated budget paths and the interpreter.
#![forbid(unsafe_code)]

mod probe;

use stm::{Fault, Policy, containers::Failure};
use stm_backends::SsStm;
use stm_reference::containers::{Failure as ModelFailure, Model, Observer, Value, Value::U32};

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fixture! {
    pub mod chain {
        pub shared {
            prev: [u32; 6] = [0, 0, 1, 2, 3, 5],
            trace: [u32; 4] = [99; 4],
            visits: u32 = 0,
            degree: [u32; 6] = [0, 0, 1, 2, 3, 4],
            sites: [u32; 18] = [0, 0, 0, 0, 0, 0, 7, 0, 0, 1, 7, 0, 7, 2, 7, 0, 0, 0],
        }
        pub transaction find_ancestor(end: u32, distance: u32) -> u32 {
            local { cursor: u32 = end }
            for i in 0..bounded(distance, 32768) {
                if cursor == 0 { break; }
                cursor = read(prev[cursor]);
            }
            cursor
        }
        pub transaction walk(end: u32, n: u32, stop: u32, early: u32, cancel: bool) -> u32 {
            local { cursor: u32 = end }
            write(visits, end);
            for i in 0..bounded(n, 4) {
                write(trace[i], cursor);
                if i == stop { break; }
                if i == early { return cursor; }
                cursor = read(prev[cursor]);
            }
            write(visits, end + cursor);
            if cancel { abort(11); }
            cursor
        }
        fn count(row: u32) -> u32 {
            write(visits, read(visits) + 1);
            read(degree[row])
        }
        pub transaction neighbors(end: u32, needle: u32) -> u32 {
            local { cursor: u32 = end, pos: u32 = end }
            for i in 0..bounded(4, 4) {
                let base = cursor * 3;
                pos = base;
                for j in 0..bounded(count(cursor), 3) {
                    if read(sites[pos]) == needle { break; }
                    pos = base + j + 1;
                }
                write(trace[i], pos);
                cursor = read(prev[cursor]);
            }
            cursor
        }
        pub transaction view(i: u32) -> u32 {
            if i == 4 { return read(visits); }
            read(trace[i])
        }
        fn scan(start: u32, stop: u32) -> u32 {
            local { v: u32 = start }
            for j in 0..bounded(2, 2) {
                write(trace[start + j], v);
                let saved = or_else({
                    write(trace[start + j], 99);
                    retry();
                }, { read(trace[start + j]) });
                if j == stop { break; }
                if saved == 3 { return 10; }
                v = saved + 1;
            }
            v
        }
        pub transaction restore(stop: u32, accept: bool) -> u32 {
            local { total: u32 = 0 }
            or_else({
                for i in 0..bounded(2, 2) {
                    total = total + scan(i * 2, stop);
                }
                check(accept);
                total
            }, { read(trace[0]) })
        }
        pub transaction mixed(n: u32) -> u32 {
            local { x: u32 = 0, y: u32 = 0, z: u32 = 0, w: u32 = 0 }
            for i in 0..2 {
                y = x;
                for j in 0..bounded(n, 2) {
                    if j == i { break; }
                    y = y + 1;
                }
                x = y;
            }
            z = x;
            for k in 0..bounded(n, 2) {
                w = z;
                for l in 0..2 { w = w + k + l; }
                if k == 1 { break; }
                z = w;
            }
            z
        }
        pub transaction sum(end: u32) -> u32 {
            local { cursor: u32 = end }
            for i in 0..bounded(4, 4) {
                if cursor == 0 { break; }
                write(visits, read(visits) + cursor);
                cursor = read(prev[cursor]);
            }
            cursor
        }
    }
}

fn policy(budget: u32) -> Policy {
    Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(budget)
}

const PREV: [u32; 6] = [0, 0, 1, 2, 3, 5];
const DEGREE: [u32; 6] = [0, 0, 1, 2, 3, 4];
const SITES: [u32; 18] = [0, 0, 0, 0, 0, 0, 7, 0, 0, 1, 7, 0, 7, 2, 7, 0, 0, 0];

fn model(module: &stm_compiler::containers::Module) -> Model<'_> {
    Model::new(&module.store)
        .with_initial(vec![
            PREV.map(U32).to_vec(),
            vec![U32(99); 4],
            vec![U32(0)],
            DEGREE.map(U32).to_vec(),
            SITES.map(U32).to_vec(),
        ])
        .unwrap()
}

#[test]
fn distance_checks_the_limit_and_reuses_the_body_up_to_the_last_iteration() {
    use chain::*;
    assert_eq!(find_ancestor::K, 2 + 32768 * 7);
    // Shared bounds are capped by the complete fixed store.
    assert_eq!(
        (find_ancestor::READ_BOUND, find_ancestor::WRITE_BOUND),
        (CELLS as u32, 0)
    );
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm>::new();
    for (end, n) in [
        (4, 0),
        (4, 1),
        (4, 3),
        (4, 32768),
        (5, 32768),
        (5, 32769),
        (6, 1),
    ] {
        let expected = if n > 32768 || end >= 6 {
            Err(Failure::Stm(Fault::OutOfBounds))
        } else {
            Ok((0..n).fold(end, |cursor, _| PREV[cursor as usize]))
        };
        let call = find_ancestor::bind(&db, end, n).unwrap();
        let budget = policy(find_ancestor::K);
        assert_eq!(call.run(&mut cx, budget).result, expected);
        assert_eq!(call.run_metered(&mut cx, budget).result, expected);
    }
    // A cycle at node 5 reaches the full budget, including the return.
    let cycle = find_ancestor::bind(&db, 5, 32768).unwrap();
    assert_eq!(
        cycle.run(&mut cx, policy(find_ancestor::K - 1)).result,
        Err(Failure::Stm(Fault::Budget))
    );
    assert_eq!(cycle.run(&mut cx, policy(find_ancestor::K)).result, Ok(5));
}

#[derive(Default)]
struct Meter(u32);

impl Observer for Meter {
    fn tick(&mut self) -> Result<(), ModelFailure> {
        self.0 += 1;
        Ok(())
    }

    fn operation(
        &mut self,
        _: &stm_ir::containers::Store,
        _: stm_ir::containers::Operation,
        _: &[&Value],
        _: &Result<Value, ModelFailure>,
    ) -> Result<(), ModelFailure> {
        // All shared operations in this fixture touch one u32. The
        // interpreter charges the call, the observer charges the word.
        self.tick()
    }
}

#[test]
fn break_keeps_a_prefix_return_skips_the_suffix_and_abort_discards_both() {
    use chain::*;
    use stm_reference::containers::Value::Bool;
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let walk = &module.transactions[1];
    let view = &module.transactions[3];
    assert_eq!(walk.program_hash(&module.store), walk::PROGRAM_HASH);
    let mut cx = Context::<SsStm>::new();
    for (n, stop, early, cancel) in [
        (0, 4, 4, false),
        (1, 4, 4, false),
        (4, 4, 4, false),
        (5, 4, 4, false),
        (4, 0, 4, false),
        (4, 2, 4, false),
        (4, 3, 4, false),
        (4, 4, 0, false),
        (4, 4, 2, false),
        (4, 4, 3, false),
        (4, 2, 4, true),
        (4, 4, 4, true),
    ] {
        let mut cursor = 4;
        let mut trace = [99; 4];
        let mut returned = false;
        let mut visits = cursor;
        let expected = if n > 4 {
            visits = 0;
            Err(Fault::OutOfBounds)
        } else {
            for i in 0..n {
                trace[i as usize] = cursor;
                if i == stop {
                    break;
                }
                if i == early {
                    returned = true;
                    break;
                }
                cursor = PREV[cursor as usize];
            }
            if !returned {
                visits += cursor;
            }
            if cancel && !returned {
                trace = [99; 4];
                visits = 0;
                Err(Fault::Aborted(11))
            } else {
                Ok(cursor)
            }
        };
        let mut reference = model(&module);
        let mut meter = Meter::default();
        let args = [U32(4), U32(n), U32(stop), U32(early), Bool(cancel)];
        assert_eq!(
            reference.run_observed(&walk.args, &walk.code, &args, &mut meter),
            expected.map(U32).map_err(ModelFailure::Stm)
        );
        assert!(meter.0 <= walk::K);
        for (i, value) in trace.into_iter().chain([visits]).enumerate() {
            assert_eq!(
                reference.run(&view.args, &view.code, &[U32(i as u32)]),
                Ok(U32(value))
            );
        }
        for budget in [walk::K, meter.0, meter.0 - 1] {
            let db = Stm::<SsStm>::new().unwrap();
            let call = walk::bind(&db, 4, n, stop, early, cancel).unwrap();
            let result = call.run(&mut cx, policy(budget)).result;
            let values = db.into_values();
            if budget < meter.0 {
                assert_eq!(result, Err(Failure::Stm(Fault::Budget)));
                assert_eq!((values.trace, values.visits), ([99; 4], 0));
            } else {
                assert_eq!(result, expected.map_err(Failure::Stm));
                assert_eq!((values.trace, values.visits), (trace, visits));
            }
        }
    }
}

#[test]
fn neighbor_search_restarts_the_inner_index_local_and_count_on_each_node() {
    use chain::*;
    // Per node, count, degree and predecessor cost three reads, plus
    // three sites. The helper and the trace each write one word.
    assert_eq!((neighbors::READ_BOUND, neighbors::WRITE_BOUND), (24, 8));
    assert_eq!(neighbors::K, 3 + 4 * (21 + 3 * 9));
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let neighbors = &module.transactions[2];
    let view = &module.transactions[3];
    let mut cx = Context::<SsStm>::new();
    for needle in [1, 2, 7, 99] {
        let mut cursor = 4;
        let mut trace = [99; 4];
        for found in &mut trace {
            let start = cursor * 3;
            let end = start + DEGREE[cursor] as usize;
            *found = (start..end).find(|&j| SITES[j] == needle).unwrap_or(end) as u32;
            cursor = PREV[cursor] as usize;
        }
        let mut reference = model(&module);
        assert_eq!(
            reference.run(&neighbors.args, &neighbors.code, &[U32(4), U32(needle)]),
            Ok(U32(0))
        );
        for (i, value) in trace.into_iter().chain([4]).enumerate() {
            assert_eq!(
                reference.run(&view.args, &view.code, &[U32(i as u32)]),
                Ok(U32(value))
            );
        }
        for metered in [false, true] {
            let db = Stm::<SsStm>::new().unwrap();
            let budget = policy(neighbors::K);
            // Node 5 has too many neighbors. Its count helper has already
            // staged a write, which must be discarded before the next call.
            assert_eq!(
                neighbors::bind(&db, 5, needle)
                    .unwrap()
                    .run(&mut cx, budget)
                    .result,
                Err(Failure::Stm(Fault::OutOfBounds))
            );
            let call = neighbors::bind(&db, 4, needle).unwrap();
            let report = if metered {
                call.run_metered(&mut cx, budget)
            } else {
                call.run(&mut cx, budget)
            };
            assert_eq!(report.result, Ok(0));
            let values = db.into_values();
            assert_eq!((values.trace, values.visits), (trace, 4));
        }
    }
}

#[test]
fn nested_savepoints_include_writes_from_both_loops_and_helper_returns_are_local() {
    use chain::*;
    use stm_reference::containers::Value::Bool;
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let restore = &module.transactions[4];
    assert_eq!(restore.branch_writes, [0, 4]);
    let mut cx = Context::<SsStm>::new();
    for (stop, accept, result, trace) in [
        (0, true, 2, [0, 99, 2, 99]),
        (1, true, 4, [0, 1, 2, 3]),
        (2, true, 12, [0, 1, 2, 3]),
        (2, false, 99, [99; 4]),
    ] {
        let mut reference = model(&module);
        let mut meter = Meter::default();
        let args = [U32(stop), Bool(accept)];
        assert_eq!(
            reference.run_observed(&restore.args, &restore.code, &args, &mut meter),
            Ok(U32(result))
        );
        assert!(meter.0 <= restore::K);
        let db = Stm::<SsStm>::new().unwrap();
        let call = restore::bind(&db, stop, accept).unwrap();
        assert_eq!(
            call.run(&mut cx, policy(meter.0 - 1)).result,
            Err(Failure::Stm(Fault::Budget))
        );
        assert_eq!(
            call.run_metered(&mut cx, policy(meter.0)).result,
            Ok(result)
        );
        assert_eq!(db.into_values().trace, trace);
    }
}

#[test]
fn fixed_and_bounded_loops_nest_in_either_order() {
    use chain::*;
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm>::new();
    for (n, expected) in [(0, 0), (1, 2), (2, 2)] {
        let call = mixed::bind(&db, n).unwrap();
        assert_eq!(call.run(&mut cx, policy(mixed::K)).result, Ok(expected));
    }
}

#[test]
fn conflicts_restart_the_cursor_and_discard_the_running_sum() {
    use chain::*;
    use probe::{Event, Probe, TRACE};
    // Each fresh worker fails begin, the second write of the first body
    // execution, then the first commit. The fourth attempt can publish.
    type B = Probe<1, true, true>;
    let policy = Policy::max_attempts(4)
        .unwrap()
        .with_instruction_budget(sum::K);
    for metered in [false, true] {
        let db = Stm::<B>::new().unwrap();
        let mut cx = Context::<B>::new();
        TRACE.set(Some(Vec::new()));
        let call = sum::bind(&db, 4).unwrap();
        let report = if metered {
            call.run_metered(&mut cx, policy)
        } else {
            call.run(&mut cx, policy)
        };
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Ok(0), 4, 3)
        );
        let writes: Vec<_> = TRACE
            .take()
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                Event::Write(_, v) => Some(Ok(v)),
                Event::WriteConflict(_, v) => Some(Err(v)),
                _ => None,
            })
            .collect();
        assert_eq!(
            writes,
            [
                Ok(4),
                Err(7),
                Ok(4),
                Ok(7),
                Ok(9),
                Ok(10),
                Ok(4),
                Ok(7),
                Ok(9),
                Ok(10),
            ]
        );
        let again = sum::bind(&db, 2).unwrap().run(&mut cx, policy);
        assert_eq!((again.result, again.attempts), (Ok(0), 1));
        assert_eq!(db.into_values().visits, 13);
    }
}
