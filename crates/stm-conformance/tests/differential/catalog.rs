//! Exercise the same concrete typed reservations as the sequential model.
use super::*;
use crate::catalog_calls::{run_list, run_tree};
use crate::catalog_oracle::{CASES, Item, Kind, Model, Op, Op::*};
use stm_reference::Scalar::U32;
use stm_workloads::chains::{self, Context, Reading, Stm};

macro_rules! runner {
    ($m:ty, $len:literal, $links:literal, $run:ident, $add:ident, $delete:ident) => {
        fn check<const R: usize, const W: usize>(
            initial: [u32; 22],
            op: Op,
            expected: Result<u32, Fault>,
        ) -> Trace<22, u32> {
            let pool = vec![Input::Pool { base: 0, worker: 0 }];
            let mut d = match op {
                Prepend(_) | Insert(_) => pool_definition!(chains::$add, $m, pool),
                Erase(_) | Remove(_) => pool_definition!(chains::$delete, $m, pool),
            };
            let arg = match op {
                Prepend((key, value)) | Insert((key, value)) => Input::Struct {
                    id: d.program().type_id("Reading").unwrap(),
                    fields: vec![U32(key), U32(value)],
                },
                Erase(key) | Remove(key) => Scalar(key),
            };
            d.inputs.push(arg);
            exercise::<R, W, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, _>::with_typed_pool::<$len, $links, Reading, $m>(0)
                            .unwrap()
                    });
                    let mut cx = Context::<_, R, W>::new();
                    let report = $run!(db, 0, op, cx, policy);
                    (report, db.into_values())
                },
                expected,
            )
        }
    };
}

fn check_cases(
    shape: Kind,
    scheme: Scheme,
    run: impl Fn([u32; 22], Op, Result<u32, Fault>) -> Trace<22, u32>,
) {
    for &(kind, items, op) in CASES {
        if shape != kind {
            continue;
        }
        let mut model = Model::seeded(kind, scheme, items);
        let initial = model.cells();
        let expected = model.apply(0, op).map_err(|e| match e {
            stm::Error::Aborted(code) => Fault::Aborted(code),
            stm::Error::WouldBlock => Fault::WouldBlock,
            other => panic!("unexpected model error {other:?}"),
        });
        let trace = run(initial, op, expected);
        model.check(&trace.cells);
        let events = &trace.attempts[0].events;
        if expected != Ok(1) {
            assert!(!events.iter().any(|e| matches!(e, Event::Write(..))));
            if matches!(op, Insert(_)) {
                // No lookup of the free head/bitmap, even on a full tree.
                assert!(!events.iter().any(|e| matches!(e, Event::Read(17.., _))));
            }
        }
        check_payload_reads(items, op, events);
    }
}

// Filter out status, link and allocator accesses. Only the two-child
// deletion should read a payload word other than the search keys.
fn check_payload_reads(items: &[Item], op: Op, events: &[Event]) {
    let (stride, end) = match op {
        Prepend(_) | Erase(_) => (4, 18),
        Insert(_) | Remove(_) => (5, 17),
    };
    let reads: Vec<_> = events
        .iter()
        .filter_map(|e| match *e {
            Event::Read(i, Ok(x)) if (2..end).contains(&i) && matches!((i - 2) % stride, 1 | 2) => {
                Some(((i - 2) % stride, x))
            }
            _ => None,
        })
        .collect();
    let mut expected = vec![];
    match op {
        Prepend(_) => (),
        Erase(key) => {
            for &(id, _) in items.iter().rev().take(3) {
                expected.push((1, id));
                if key == id {
                    break;
                }
            }
        }
        Insert((key, _)) | Remove(key) => {
            if let Some((&(pivot, _), children)) = items.split_first() {
                expected.push((1, pivot));
                if key != pivot {
                    if let Some(&(id, _)) = children
                        .iter()
                        .find(|&&(id, _)| (id < pivot) == (key < pivot))
                    {
                        expected.push((1, id));
                    }
                } else if matches!(op, Remove(_)) && children.len() == 2 {
                    let &(id, value) = children.iter().max().unwrap();
                    expected.extend([(1, id), (2, value)]);
                    // All seeded trees allocate the first slot for the root.
                    assert!(events.windows(2).any(
                        |w| w == [Event::Write(3, id, Ok(())), Event::Write(4, value, Ok(())),]
                    ));
                }
            }
        }
    }
    assert_eq!(reads, expected, "{items:?} {op:?}");
}

#[test]
fn g02_g04_list_search_and_unlink() {
    for_managers!(4, |M| {
        runner!(M, 4, 1, run_list, prepend, erase);
        check_cases(Kind::List, M::SCHEME, check::<22, 22>);
        let initial = Model::seeded(Kind::List, M::SCHEME, &[(2, 20), (1, 10), (3, 30)]).cells();
        let add = check::<22, 2>(initial, Prepend((1, 11)), Err(Fault::WriteFull));
        assert_eq!(add.attempts[0].writes.len(), 2);
        let write = check::<22, 1>(initial, Erase(1), Err(Fault::WriteFull));
        assert_eq!(write.attempts[0].writes.len(), 1);
        let read = check::<8, 22>(initial, Erase(1), Err(Fault::ReadFull));
        assert!(!read.attempts[0].writes.is_empty());
    });
}

#[test]
fn g02_g04_tree_search_and_successor() {
    for_managers!(3, |M| {
        runner!(M, 3, 2, run_tree, insert, remove);
        check_cases(Kind::Tree, M::SCHEME, check::<22, 22>);
        let full = Model::seeded(Kind::Tree, M::SCHEME, &[(2, 20), (1, 10), (3, 30)]).cells();
        let write = check::<22, 1>(full, Remove(2), Err(Fault::WriteFull));
        assert_eq!(write.attempts[0].writes, BTreeMap::from([(3, 3)]));
        let read = check::<9, 22>(full, Remove(2), Err(Fault::ReadFull));
        assert_eq!(read.attempts[0].writes[&4], 30);
        let root = Model::seeded(Kind::Tree, M::SCHEME, &[(2, 20)]).cells();
        let write = check::<22, 2>(root, Insert((1, 10)), Err(Fault::WriteFull));
        assert_eq!(write.attempts[0].writes.len(), 2);
        check::<3, 22>(root, Insert((1, 10)), Err(Fault::ReadFull));
    });
}
