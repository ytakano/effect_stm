//! Exercise the same typed inputs with and without an SPI observer.
use super::*;
use crate::catalog_calls::{run_list, run_tree};
use crate::catalog_oracle::{Item, Kind, Kind::*, Model, Op, Op::*};
use crate::pool_oracle::{Strategy, for_managers};
use stm_workloads::chains::{Context, Reading, Stm};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Race {
    PrependDuplicate,
    Splice,
    ListBound,
    Successor,
    TreeBound,
    TreeDuplicate,
}

impl Race {
    pub(crate) fn inputs(self) -> (Kind, &'static [Item], [Op; 2]) {
        const LIST: &[Item] = &[(1, 10), (2, 20), (3, 30), (4, 40)];
        const TREE: &[Item] = &[(2, 20), (1, 10), (3, 30)];
        match self {
            Self::PrependDuplicate => (List, &LIST[..3], [Prepend((2, 29)), Erase(2)]),
            Self::Splice => (List, LIST, [Erase(2), Erase(3)]),
            Self::ListBound => (List, LIST, [Erase(1), Erase(4)]),
            Self::Successor => (Tree, TREE, [Remove(2), Remove(3)]),
            Self::TreeBound => (Tree, TREE, [Insert((4, 40)), Remove(3)]),
            Self::TreeDuplicate => (Tree, TREE, [Insert((3, 39)), Remove(3)]),
        }
    }
}

type Call<'a, B> = &'a (dyn Fn(usize, Op, &mut Context<B, 22, 22>) -> Report<u32> + Sync + 'a);

fn first(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

// Seed through the public API. Once the workers finish, one legal order
// must explain both the reports and all cells, including retired payloads.
fn exercise<B: Backend>(race: Race, run: impl Fn(Call<'_, B>, Model) -> Vec<Model>) {
    let policy = Policy::max_attempts(2).unwrap();
    let (kind, items, _) = race.inputs();
    macro_rules! check {
        ($l:literal, $d:literal, $invoke:ident, $add:ident) => {
            for_managers!($l, |M| {
                let db = Stm::<B, 22>::with_typed_pool::<$l, $d, Reading, M>(0).unwrap();
                let call = |id, op, cx: &mut Context<B, 22, 22>| $invoke!(db, id, op, *cx, policy);
                let mut cx = Context::new();
                for (id, &item) in items.iter().enumerate() {
                    assert_eq!(call(id, $add(item), &mut cx), first(Ok(1)));
                }
                let possible = run(&call, Model::seeded(kind, M::SCHEME, items));
                let cells = db.into_values();
                let Some(model) = possible.iter().find(|m| m.cells() == cells) else {
                    panic!(
                        "{} {:?} {race:?}: {cells:?} vs {possible:?}",
                        B::ID,
                        M::SCHEME
                    );
                };
                model.check(&cells);
            })
        };
    }
    match kind {
        List => check!(4, 1, run_list, Prepend),
        Tree => check!(3, 2, run_tree, Insert),
    }
}

fn retry<B: Backend>(exclusive: bool) {
    // The full pool forces reallocation of the third physical slot.
    // Stop after its id, before reading the next link or successor value.
    for (race, id_slot, paused, remove, replace, probe) in [
        (
            Race::Splice,
            11,
            Erase(3),
            Erase(3),
            Prepend((5, 50)),
            Erase(99),
        ),
        (
            Race::Successor,
            13,
            Remove(2),
            Remove(3),
            Insert((4, 40)),
            Remove(99),
        ),
    ] {
        exercise::<Observed<B>>(race, |call, mut model| {
            let mut cx = Context::new();
            let mut other = Context::new();
            let initial = model.cells();
            let report =
                thread::scope(|s| {
                    let (gate, port) = Gate::new();
                    let handle = s.spawn(|| port.run(|| call(0, paused, &mut cx)));
                    let mut trace = Vec::new();
                    loop {
                        let e = gate.next();
                        trace.push((0, e));
                        assert!(!e.terminal(), "missed id at {id_slot}");
                        if e == Event::Read(id_slot) {
                            break;
                        }
                    }
                    loop {
                        let e = gate.next();
                        trace.push((0, e));
                        if !matches!(e, Event::Atomic(_)) {
                            assert_eq!(e, Event::ReadOut(Ok(3)));
                            break;
                        }
                    }
                    let rival = call(1, remove, &mut other);
                    if exclusive {
                        assert_eq!(
                            rival,
                            Report {
                                result: Err(Error::RetryLimit {
                                    last: ConflictReason::Begin
                                }),
                                attempts: 2,
                                conflicts: 2,
                            }
                        );
                    } else {
                        assert_eq!(rival, first(model.apply(1, remove)));
                        assert_eq!(call(1, replace, &mut other), first(model.apply(1, replace)));
                        assert_eq!(model.cells()[id_slot - 1], 5);
                    }
                    // A losing attempt must still admit its original snapshot
                    // up to and including the abort. Never include a retry in it.
                    trace.extend(gate.batch(usize::MAX).into_iter().map(|e| (0, e)));
                    if !exclusive {
                        assert_eq!(trace.last(), Some(&(0, Event::Aborted)));
                        assert!(trace.iter().any(|(_, e)| matches!(
                            e,
                            Event::ReadOut(Err(stm::Fault::Conflict(_)))
                        )));
                    }
                    assert_eq!(history::failure(initial, &trace, None), None);
                    drop(gate);
                    handle.join().unwrap()
                });
            let conflicts = u32::from(!exclusive);
            assert_eq!(
                report,
                Report {
                    result: model.apply(0, paused),
                    attempts: 1 + conflicts,
                    conflicts,
                }
            );
            if !exclusive {
                match race {
                    Race::Splice => assert_eq!(report.result, Err(Error::Aborted(3))),
                    Race::Successor => assert_eq!(&model.cells()[3..5], &[4, 40]),
                    _ => unreachable!(),
                }
            }
            for (id, context) in [&mut cx, &mut other].into_iter().enumerate() {
                assert_eq!(call(id, probe, context), first(model.apply(id, probe)));
            }
            vec![model]
        });
    }
}

#[test]
fn retry_after_reusing_a_list_node_or_tree_successor() {
    retry::<Global<Recorder>>(true);
    retry::<ModelTl2<Recorder>>(false);
    retry::<ModelNorec<Recorder>>(false);
}

fn native<B: Backend>() {
    for race in [
        Race::PrependDuplicate,
        Race::Splice,
        Race::ListBound,
        Race::Successor,
        Race::TreeBound,
        Race::TreeDuplicate,
    ] {
        let (_, _, ops) = race.inputs();
        for _ in 0..16 {
            exercise::<B>(race, |call, model| {
                let start = std::sync::Barrier::new(2);
                let work = |id| {
                    let mut cx = Context::new();
                    start.wait();
                    call(id, ops[id], &mut cx)
                };
                let reports = thread::scope(|s| {
                    let worker = s.spawn(|| work(1));
                    [work(0), worker.join().unwrap()]
                });
                let mut possible = Vec::new();
                for order in [[0, 1], [1, 0]] {
                    let mut state = model.clone();
                    if order.into_iter().all(|id| {
                        let r = &reports[id];
                        if matches!(r.result, Err(Error::RetryLimit { .. })) {
                            return (r.attempts, r.conflicts) == (2, 2);
                        }
                        (1..=2).contains(&r.attempts)
                            && r.conflicts == r.attempts - 1
                            && r.result == state.apply(id, ops[id])
                    }) {
                        possible.push(state);
                    }
                }
                assert!(!possible.is_empty(), "{race:?} {reports:?}");
                possible
            });
        }
    }
}

#[test]
fn both_structures_without_a_shared_trace() {
    native::<GlobalLock>();
    native::<Tl2>();
    native::<Norec>();
}
