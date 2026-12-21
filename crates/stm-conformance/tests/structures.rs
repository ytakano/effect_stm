#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/structures.rs");
}

#[path = "sequential/inspect.rs"]
mod inspect;
#[path = "oracle/pool.rs"]
pub mod pool_oracle;

use crate::images::structures::{self, Context};
use inspect::Inspect;
use pool_oracle::{Allocator, Strategy, for_managers};
use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};

const N: usize = 18;
type Image = [u32; N];

fn g01_field_references(tx: &stm_compiler::Transaction) {
    use stm_ir::{Error::TypeMismatch, Expression::Field, Instruction::Let, Program, Value};

    let program = &tx.program;
    let policy = program.pool_policy();
    let original = || Program {
        arguments: program.arguments().to_vec(),
        instructions: program.instructions().to_vec(),
    };
    let verify =
        |p: Program| p.verify_values(policy, program.result_type(), program.values().clone());
    let verified = verify(original()).unwrap();
    assert_eq!(verified.program_hash(), program.program_hash());

    let (pc, dst, pool, reference, link) = program
        .instructions()
        .iter()
        .enumerate()
        .find_map(|(pc, &op)| match op {
            Let(dst, Field(pool, reference, link)) => Some((pc, dst, pool, reference, link)),
            _ => None,
        })
        .expect("each structure operation accesses a node field");
    let reject = |case, forged: Program| {
        let error = verify(forged).unwrap_err();
        assert_eq!(error.pc, Some(pc), "{} {policy:?} {case}", tx.name);
        assert_eq!(error.reason, TypeMismatch, "{} {policy:?} {case}", tx.name);
        println!(
            "G01 {} {policy:?} {case} pc={pc} {:?}",
            tx.name, error.reason
        );
    };

    // The bits can encode a live node in either shape, but a scalar is
    // never a reference, even when the number and generation would fit.
    let mut scalar = original();
    scalar.instructions[pc] = Let(dst, Field(pool, Value::Constant(9), link));
    reject("scalar", scalar);

    let mut foreign = original();
    let other = foreign.arguments.len();
    foreign.arguments.push(stm_ir::Argument::Arena(4));
    foreign.instructions[pc] = Let(dst, Field(other, reference, None));
    reject("foreign-arena", foreign);

    let mut duplicate = original();
    duplicate.arguments.push(duplicate.arguments[pool]);
    assert_eq!(
        verify(duplicate).unwrap_err().reason,
        stm_ir::Error::InvalidArgument
    );
}

#[test]
fn expansion_with_policy_steps_and_private_registers() {
    use stm_compiler::{PoolPolicy, Selection};
    let source = include_str!("../../stm-workloads/src/structures.rs");
    let invocation: syn::Macro = syn::parse_str(source).unwrap();
    for policy in [
        Selection::Exact(PoolPolicy::FreeList),
        Selection::Exact(PoolPolicy::Bitmap),
        Selection::Exact(PoolPolicy::HierarchicalBitmap),
        Selection::WorkerLists,
    ] {
        let module = stm_compiler::compile_for(invocation.tokens.clone(), policy).unwrap();
        assert_eq!(module.transactions.len(), 8);
        for tx in module.transactions {
            g01_field_references(&tx);
            let program = tx.program;
            let length = program.expanded_len();
            let registers = program.registers().len();
            let k = program.longest_path();
            let r = program.effects().read_bound();
            let w = program.effects().write_bound();
            assert!(k <= length && length <= 256);
            assert!(registers <= 64);
            assert!(r <= N as u32 && w <= N as u32);
            println!(
                "{} {:?} instructions={length} registers={registers} K={k} R={r} W={w} hash={:016x}",
                tx.name,
                program.pool_policy(),
                program.program_hash()
            );
        }
    }
}

fn checked<B: Backend>(
    before: Image,
    report: Report<u32>,
    expected: Result<u32, Error>,
    unchanged: bool,
) -> Image {
    assert_eq!(report.result, expected, "{}", B::ID);
    assert_eq!((report.attempts, report.conflicts), (1, 0));
    let after = Inspect::<B>::snapshot();
    if expected.is_err() || unchanged {
        assert_eq!(after, before, "{}", B::ID);
    }
    after
}

#[derive(Clone, Copy)]
enum Linear {
    Push(u32),
    Pop,
    Enqueue(u32),
    Dequeue,
    Prepend(u32),
    Erase(u32),
}

fn linear<B: Backend>(steps: &[(Linear, Result<u32, Error>, &[u32])]) {
    use Linear::*;
    let policy = Policy::max_attempts(3).unwrap();
    for_managers!(4, |M| {
        let db =
            structures::Image::<Inspect<B>, N>::pool::<4, crate::images::structures::ListNode, M>(
                0,
            )
            .unwrap();
        let audit = Allocator::<4, 1>::new(M::SCHEME);
        let mut cx = Context::<_, N, N>::new();
        for (worker, &(op, expected, order)) in steps.iter().enumerate() {
            let before = Inspect::<B>::snapshot();
            let p = db.pool_for_worker(worker);
            let report = match op {
                Push(x) => structures::push::bind(&db, p, x)
                    .unwrap()
                    .run(&mut cx, policy),
                Pop => structures::pop::bind(&db, p).unwrap().run(&mut cx, policy),
                Enqueue(x) => structures::enqueue::bind(&db, p, x)
                    .unwrap()
                    .run(&mut cx, policy),
                Dequeue => structures::dequeue::bind(&db, p)
                    .unwrap()
                    .run(&mut cx, policy),
                Prepend(x) => structures::prepend::bind(&db, p, x)
                    .unwrap()
                    .run(&mut cx, policy),
                Erase(x) => structures::erase::bind(&db, p, x)
                    .unwrap()
                    .run(&mut cx, policy),
            };
            let absent = matches!(op, Erase(_)) && expected == Ok(0);
            let cells = checked::<B>(before, report, expected, absent);
            audit.audit(&cells, 0);
            let mut current = cells[0];
            let mut tail = 0;
            for &x in order {
                assert_ne!(current, 0);
                let start = 2 + 3 * ((current & 7) as usize - 1);
                assert_eq!(cells[start + 1], x);
                if matches!(op, Enqueue(_) | Dequeue) {
                    tail = current;
                }
                current = cells[start + 2];
            }
            assert_eq!(current, 0);
            assert_eq!(cells[1], tail);
        }
    });
}

fn stacks_queues_and_lists<B: Backend>() {
    use Error::{Aborted, WouldBlock};
    use Linear::*;
    linear::<B>(&[
        (Pop, Err(WouldBlock), &[]),
        (Push(0), Ok(1), &[0]),
        (Push(1), Ok(1), &[1, 0]),
        (Push(2), Ok(1), &[2, 1, 0]),
        (Push(3), Ok(1), &[3, 2, 1, 0]),
        (Push(4), Err(WouldBlock), &[3, 2, 1, 0]),
        (Pop, Ok(3), &[2, 1, 0]),
        (Push(4), Ok(1), &[4, 2, 1, 0]),
        (Pop, Ok(4), &[2, 1, 0]),
        (Pop, Ok(2), &[1, 0]),
        (Pop, Ok(1), &[0]),
        (Pop, Ok(0), &[]),
        (Pop, Err(WouldBlock), &[]),
    ]);
    linear::<B>(&[
        (Dequeue, Err(WouldBlock), &[]),
        (Enqueue(0), Ok(1), &[0]),
        (Enqueue(1), Ok(1), &[0, 1]),
        (Enqueue(2), Ok(1), &[0, 1, 2]),
        (Enqueue(3), Ok(1), &[0, 1, 2, 3]),
        (Enqueue(4), Err(WouldBlock), &[0, 1, 2, 3]),
        (Dequeue, Ok(0), &[1, 2, 3]),
        (Enqueue(4), Ok(1), &[1, 2, 3, 4]),
        (Dequeue, Ok(1), &[2, 3, 4]),
        (Dequeue, Ok(2), &[3, 4]),
        (Dequeue, Ok(3), &[4]),
        (Dequeue, Ok(4), &[]),
        (Dequeue, Err(WouldBlock), &[]),
        (Enqueue(u32::MAX), Ok(1), &[u32::MAX]),
        (Dequeue, Ok(u32::MAX), &[]),
    ]);
    linear::<B>(&[
        (Erase(7), Ok(0), &[]),
        (Prepend(5), Ok(1), &[5]),
        (Prepend(7), Ok(1), &[7, 5]),
        (Prepend(5), Ok(1), &[5, 7, 5]),
        (Prepend(9), Ok(1), &[9, 5, 7, 5]),
        (Prepend(2), Err(WouldBlock), &[9, 5, 7, 5]),
        (Erase(5), Ok(1), &[9, 7, 5]),
        (Erase(0), Ok(0), &[9, 7, 5]),
        (Prepend(8), Ok(1), &[8, 9, 7, 5]),
        (Erase(5), Err(Aborted(3)), &[8, 9, 7, 5]),
        (Erase(0), Err(Aborted(3)), &[8, 9, 7, 5]),
        (Erase(7), Ok(1), &[8, 9, 5]),
        (Erase(5), Ok(1), &[8, 9]),
        (Erase(8), Ok(1), &[9]),
        (Erase(9), Ok(1), &[]),
    ]);
}

enum Tree {
    Insert(u32),
    Remove(u32),
}

fn tree<B: Backend>() {
    use Tree::*;
    let policy = Policy::max_attempts(3).unwrap();
    let slot = |edge: u32| 2 + 4 * ((edge & 3) as usize - 1);
    for_managers!(3, |M| {
        let db =
            structures::Image::<Inspect<B>, N>::pool::<3, crate::images::structures::TreeNode, M>(
                0,
            )
            .unwrap();
        let audit = Allocator::<3, 2>::new(M::SCHEME);
        let mut cx = Context::<_, N, N>::new();
        let mut worker = 0;
        let mut step = |op, expected, shape: [Option<u32>; 3]| {
            let before = Inspect::<B>::snapshot();
            let p = db.pool_for_worker(worker);
            worker += 1;
            let report = match op {
                Insert(x) => structures::insert::bind(&db, p, x)
                    .unwrap()
                    .run(&mut cx, policy),
                Remove(x) => structures::remove::bind(&db, p, x)
                    .unwrap()
                    .run(&mut cx, policy),
            };
            let cells = checked::<B>(before, report, expected, expected == Ok(0));
            audit.audit(&cells, 0);
            assert_eq!(cells[1], 0);
            let root = cells[0];
            let mut actual = [None; 3];
            if root != 0 {
                let start = slot(root);
                actual[0] = Some(cells[start + 1]);
                for i in 1..=2 {
                    let edge = cells[start + 1 + i];
                    if edge != 0 {
                        let child = slot(edge);
                        actual[i] = Some(cells[child + 1]);
                        assert_eq!(&cells[child + 2..child + 4], &[0, 0]);
                    }
                }
            }
            assert_eq!(actual, shape);
            cells
        };

        let root = [Some(9), None, None];
        let left = [Some(9), Some(0), None];
        let right = [Some(9), None, Some(u32::MAX)];
        let both = [Some(9), Some(0), Some(u32::MAX)];
        let empty = [None; 3];
        step(Remove(9), Ok(0), empty);
        step(Insert(9), Ok(1), root);
        step(Insert(0), Ok(1), left);
        step(Insert(3), Err(Error::Aborted(3)), left);
        step(Remove(3), Ok(0), left);
        step(Insert(u32::MAX), Ok(1), both);
        for key in [0, 9, u32::MAX] {
            step(Insert(key), Ok(0), both);
        }
        // Even in a full tree the height check precedes allocation.
        step(Insert(1), Err(Error::Aborted(3)), both);
        step(Remove(0), Ok(1), right);
        step(Insert(12), Err(Error::Aborted(3)), right);
        step(Remove(12), Ok(0), right);
        step(Remove(u32::MAX), Ok(1), root);
        step(Insert(0), Ok(1), left);
        let full = step(Insert(u32::MAX), Ok(1), both);
        let successor = full[slot(full[0]) + 3];
        let reduced = step(Remove(9), Ok(1), [Some(u32::MAX), Some(0), None]);
        // The root retains its identity. Only the successor is released.
        assert_eq!(reduced[0], full[0]);
        assert_eq!(reduced[slot(successor)], full[slot(successor)] - 1);
        step(Remove(u32::MAX), Ok(1), [Some(0), None, None]);
        step(Insert(9), Ok(1), [Some(0), None, Some(9)]);
        step(Remove(0), Ok(1), root);
        step(Remove(9), Ok(1), empty);
        step(Remove(9), Ok(0), empty);
    });
}

#[test]
fn order_endpoints_first_match_and_search_boundary() {
    stacks_queues_and_lists::<GlobalLock>();
    stacks_queues_and_lists::<Tl2>();
    stacks_queues_and_lists::<Norec>();
}

#[test]
fn distinct_keys_both_leaves_and_root_with_zero_one_or_two_children() {
    tree::<GlobalLock>();
    tree::<Tl2>();
    tree::<Norec>();
}
