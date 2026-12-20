//! Check observed SPI histories and public results under the same serial order.
use super::*;
use crate::catalog_calls::{run_list, run_tree};
use crate::catalog_oracle::{Kind, Model};
use crate::catalog_races::Race;
use crate::fixture::{Fixture, from_snapshot};
use crate::pool_oracle::{Scheme, Strategy, for_managers};
use stm_workloads::chains::{Context, Reading, Stm};

#[derive(Debug, Clone, Copy)]
pub(super) struct Catalog(&'static str, Scheme, Race);

macro_rules! cases {
    ($($name:literal => $list:expr, $tree:expr);+ $(;)?) => {
        &[$(
            Catalog(concat!($name, "prepend-duplicate"), $list, Race::PrependDuplicate),
            Catalog(concat!($name, "splice"), $list, Race::Splice),
            Catalog(concat!($name, "list-bound"), $list, Race::ListBound),
            Catalog(concat!($name, "successor"), $tree, Race::Successor),
            Catalog(concat!($name, "tree-bound"), $tree, Race::TreeBound),
            Catalog(concat!($name, "tree-duplicate"), $tree, Race::TreeDuplicate),
        )+]
    };
}

pub(super) const CASES: &[Catalog] = cases!(
    "catalog-list-" => Scheme::List, Scheme::List;
    "catalog-bitmap-" => Scheme::Bitmap, Scheme::Bitmap;
    "catalog-hierarchy-" => Scheme::Hierarchy, Scheme::Hierarchy;
    "catalog-worker-" => Scheme::Workers(4), Scheme::Workers(3);
);

impl Catalog {
    fn model(self) -> Model {
        let (kind, items, _) = self.2.inputs();
        Model::seeded(kind, self.1, items)
    }
}

impl Scenario<22> for Catalog {
    fn name(self) -> &'static str {
        self.0
    }

    fn initial(self) -> [u32; 22] {
        self.model().cells()
    }

    fn max_ops(self) -> usize {
        // Allocation counts include all head probes and zero writes.
        // A null reference saves one state read on each link access.
        let (alloc_list, alloc_tree, free) = match self.1 {
            Scheme::List => (8, 9, 5),
            Scheme::Bitmap | Scheme::Hierarchy => (7, 8, 4),
            Scheme::Workers(_) => (11, 11, 5),
        };
        // Read root and id (2+2), then link and id per hop (3+2).
        // Unlink by reading the next link and updating the predecessor.
        let middle = 4 + 5 + 3 + 4 + free;
        match self.2 {
            Race::PrependDuplicate => middle.max(alloc_list + 2 + 4 + 4 + 2),
            Race::Splice => middle + 5,
            Race::ListBound => middle + 5 - 2,
            // Root and children, whole read/write, null link, release.
            Race::Successor => 4 + 6 + 3 + 4 + 3 + free,
            // After removal: root, empty link, allocation, payload and link.
            Race::TreeBound | Race::TreeDuplicate => 4 + 2 + alloc_tree + 4 + 4,
        }
    }

    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 22]) {
        let (kind, _, ops) = self.2.inputs();
        let policy = Policy::max_attempts(1).unwrap();
        macro_rules! invoke {
            ($l:literal, $d:literal, $call:ident) => {
                for_managers!($l, |M| {
                    if self.1 == M::SCHEME {
                        let db = from_snapshot(self.initial(), || {
                            Stm::<Fixture<B>, 22>::with_typed_pool::<$l, $d, Reading, M>(0).unwrap()
                        });
                        let reports = drive(&|id| {
                            let mut cx = Context::<_, 22, 22>::new();
                            $call!(db, id, ops[id], cx, policy)
                        });
                        return (reports, db.into_values());
                    }
                })
            };
        }
        match kind {
            Kind::List => invoke!(4, 1, run_list),
            Kind::Tree => invoke!(3, 2, run_tree),
        }
        unreachable!("unknown manager")
    }

    fn valid(self, run: &Run<22>) -> bool {
        let (_, _, ops) = self.2.inputs();
        serial(self.initial(), run, |order| {
            let mut model = self.model();
            for id in order {
                let expected = if run.reports[id].conflicts == 0 {
                    model.apply(id, ops[id])
                } else {
                    Ok(0)
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
            }
            if model.cells() != run.values {
                return false;
            }
            model.check(&run.values);
            true
        })
    }
}

#[test]
fn both_orders_reach_the_declared_bounds_and_change_the_expected_outcome() {
    fn check<B: Backend>() {
        for &case in CASES {
            let mut peak = 0;
            for first in ["0", "1"] {
                let result = run::<B, _>(case, first, None);
                assert_eq!(result.failure(case), None, "{case:?} {result:?}");
                assert!(result.reports.iter().all(|r| r.conflicts == 0));
                let expected = match (case.2, first) {
                    (Race::ListBound | Race::TreeBound, "0") => Err(Error::Aborted(3)),
                    (Race::TreeDuplicate, "0") => Ok(0),
                    _ => Ok(1),
                };
                assert_eq!(result.reports[0].result, expected);
                assert_eq!(result.reports[1].result, Ok(1));
                for id in 0..2 {
                    let ops = result
                        .events(id)
                        .filter(|e| matches!(e, Event::Read(_) | Event::Write(..)))
                        .count();
                    peak = peak.max(ops);
                }
            }
            assert_eq!(peak, case.max_ops(), "{case:?}");
            println!("{} {} reads+writes={peak}", B::ID, case.name());
        }
    }
    check::<Global<Recorder>>();
    check::<ModelTl2<Recorder>>();
    check::<ModelNorec<Recorder>>();
}

#[test]
fn mixed_successor_is_impossible_while_live_and_after_abort() {
    use Event::*;
    fn check<B: Backend>() {
        for &case in CASES.iter().filter(|c| matches!(c.2, Race::Successor)) {
            let result = run::<B, _>(case, "0", None);
            assert_eq!(result.failure(case), None);
            let initial = case.initial();
            assert_eq!(&initial[3..5], &[2, 20]);
            // Keep the actual successor move pending at commit. Start a
            // second reader with the generated search through the root id.
            // Extend that prefix with an SPI probe of the adjacent value.
            let mut trace = result
                .events(0)
                .filter(|e| !matches!(e, Atomic(_) | Committed(_)))
                .map(|e| (0, e))
                .collect::<Vec<_>>();
            assert_eq!(trace.last(), Some(&(0, Commit)));
            assert!(trace.contains(&(0, Write(3, 3))));
            assert!(trace.contains(&(0, Write(4, 30))));
            let mut reader = result.events(1).filter(|e| !matches!(e, Atomic(_)));
            for e in reader.by_ref() {
                trace.push((1, e));
                if e == Read(3) {
                    break;
                }
            }
            assert_eq!(reader.next(), Some(ReadOut(Ok(3))));
            let mut model = case.model();
            assert_eq!(model.apply(0, case.2.inputs().2[0]), Ok(1));
            let after = model.cells();
            assert_eq!(&after[3..5], &[3, 30]);
            for id in [2, 3] {
                for value in [20, 30] {
                    let mut probe = trace.clone();
                    probe.extend([(1, ReadOut(Ok(id))), (1, Read(4)), (1, ReadOut(Ok(value)))]);
                    let mixed = value != 10 * id;
                    let failure = mixed.then_some(probe.len());
                    assert_eq!(history::failure(initial, &probe, None), failure);
                    probe.extend([(1, Abort), (1, Aborted), (0, Committed(Ok(())))]);
                    assert_eq!(history::failure(initial, &probe, Some(after)), failure);
                    for first in 0..2 {
                        assert_eq!(
                            history::ordered(initial, &probe, after, first),
                            !mixed && ((first == 0) == (id == 3))
                        );
                    }
                }
            }
        }
    }
    check::<Global<Recorder>>();
    check::<ModelTl2<Recorder>>();
    check::<ModelNorec<Recorder>>();
}
