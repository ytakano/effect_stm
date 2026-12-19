//! Tie the independent abstract operation to the same serialization used by
//! the prefix checker, including successful operations with no writes.
use super::*;
use crate::fixture::{Fixture, from_snapshot};
use crate::pool_oracle::{Scheme, Strategy, for_managers};
use crate::structure_calls::{run_chain, run_tree};
use crate::structure_oracle::{Kind, Model, Op, Op::*};
use stm_workloads::structures::{Context, Stm};

#[derive(Clone, Copy, Debug)]
pub(super) enum Race {
    PopPair,
    Empty,
    Full,
    PrependDuplicate,
    Splice,
    ListBound,
    Successor,
    TreeBound,
    TreeDuplicate,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Structure(&'static str, Scheme, Race);

macro_rules! races {
    ($($name:literal => $chain:expr, $tree:expr);+ $(;)?) => {
        &[$(
            Structure(concat!($name, "-pop-pair"), $chain, Race::PopPair),
            Structure(concat!($name, "-queue-empty"), $chain, Race::Empty),
            Structure(concat!($name, "-queue-full"), $chain, Race::Full),
            Structure(concat!($name, "-prepend-duplicate"), $chain, Race::PrependDuplicate),
            Structure(concat!($name, "-splice"), $chain, Race::Splice),
            Structure(concat!($name, "-list-bound"), $chain, Race::ListBound),
            Structure(concat!($name, "-successor"), $tree, Race::Successor),
            Structure(concat!($name, "-tree-bound"), $tree, Race::TreeBound),
            Structure(concat!($name, "-tree-duplicate"), $tree, Race::TreeDuplicate),
        )+]
    };
}

pub(super) const CASES: &[Structure] = races!(
    "list" => Scheme::List, Scheme::List;
    "bitmap" => Scheme::Bitmap, Scheme::Bitmap;
    "hierarchy" => Scheme::Hierarchy, Scheme::Hierarchy;
    "worker" => Scheme::Workers(4), Scheme::Workers(3);
);

impl Race {
    fn inputs(self) -> (Kind, &'static [u32], [Op; 2]) {
        use Kind::*;
        match self {
            Self::PopPair => (Stack, &[5, 6], [Pop, Pop]),
            Self::Empty => (Queue, &[], [Enqueue(5), Dequeue]),
            Self::Full => (Queue, &[1, 2, 3, 4], [Enqueue(5), Dequeue]),
            Self::PrependDuplicate => (List, &[1, 2, 3], [Prepend(2), Erase(2)]),
            Self::Splice => (List, &[1, 2, 3], [Erase(2), Erase(3)]),
            Self::ListBound => (List, &[1, 2, 3, 4], [Erase(1), Erase(4)]),
            Self::Successor => (Tree, &[5, 2, 8], [Remove(5), Remove(8)]),
            Self::TreeBound => (Tree, &[5, 2], [Insert(4), Remove(2)]),
            Self::TreeDuplicate => (Tree, &[5, 2], [Insert(2), Remove(2)]),
        }
    }
}

impl Structure {
    fn model(self) -> Model {
        let (kind, values, _) = self.2.inputs();
        Model::seeded(kind, self.1, values)
    }
}

impl Scenario<18> for Structure {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 18] {
        self.model().cells(0)
    }
    fn max_ops(self) -> usize {
        // Count repeated state reads, including write rechecks. Allocation
        // needs at most 10 calls, release 5, and a link read/write 3/4.
        match self.2 {
            Race::PopPair => 14,
            Race::Empty | Race::Full => 21,
            Race::PrependDuplicate | Race::Splice | Race::ListBound => 26,
            Race::Successor | Race::TreeBound | Race::TreeDuplicate => 24,
        }
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 18]) {
        let (kind, _, requests) = self.2.inputs();
        let policy = Policy::max_attempts(1).unwrap();
        macro_rules! run {
            ($len:literal, $links:literal, $call:ident) => {
                for_managers!($len, |M| {
                    if M::SCHEME == self.1 {
                        let db = from_snapshot(self.initial(), || {
                            Stm::<Fixture<B>, 18>::with_pool::<$len, $links, M>(0).unwrap()
                        });
                        let reports = drive(&|id| {
                            let mut cx = Context::<_, 18, 18>::new();
                            $call!(db, id, requests[id], cx, policy)
                        });
                        return (reports, db.into_values());
                    }
                })
            };
        }
        if kind == Kind::Tree {
            run!(3, 2, run_tree);
        } else {
            run!(4, 1, run_chain);
        }
        unreachable!("unknown manager")
    }
    fn valid(self, run: &Run<18>) -> bool {
        let requests = self.2.inputs().2;
        serial(self.initial(), run, |order| {
            let mut model = self.model();
            for id in order {
                let expected = if run.reports[id].conflicts == 0 {
                    model.apply(id, requests[id])
                } else {
                    Ok(0)
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
            }
            if run.values != model.cells(0) {
                return false;
            }
            model.check(&run.values, 0);
            true
        })
    }
}

#[test]
fn duplicate_leaf_insertion_can_commit_read_only_or_reuse_the_released_node() {
    fn check<B: Backend>(case: Structure) {
        // A one-step prefix without a branch queue runs that worker to completion.
        for (prefix, inserted) in [("0", 0), ("1", 1)] {
            let result = run::<B, _>(case, prefix, None);
            assert_eq!(result.failure(case), None);
            assert_eq!(result.reports[0].result, Ok(inserted));
            assert_eq!(result.reports[1].result, Ok(1));
            let wrote = result.events(0).any(|e| matches!(e, Event::Write(..)));
            assert_eq!(wrote, inserted == 1);
            println!("{} {} {}", B::ID, case.name(), result.choices);
        }
    }
    for_managers!(3, |M| {
        let &case = CASES
            .iter()
            .find(|c| c.1 == M::SCHEME && matches!(c.2, Race::TreeDuplicate))
            .expect("missing duplicate insertion race");
        check::<Global<Recorder>>(case);
        check::<ModelTl2<Recorder>>(case);
        check::<ModelNorec<Recorder>>(case);
    });
}
