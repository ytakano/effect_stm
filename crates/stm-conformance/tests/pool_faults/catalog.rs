//! Interrupt every mutating list and tree path on each real backend.
use super::chain_faults::store;
use super::*;
use crate::catalog_calls::{run_list, run_tree};
use crate::catalog_oracle::{CASES, Kind, Model, Op::*};
use crate::pool_oracle::Scheme;
use stm_workloads::chains::{self, Context};

fn interruptions<B: Backend>() {
    macro_rules! exercise {
        ($kind:ident, $l:literal, $d:literal, $run:ident, $add:ident, $delete:ident) => {
            for_managers!($l, |M| {
                let mut paths = [0; 2];
                for &(kind, items, op) in CASES {
                    if kind != Kind::$kind {
                        continue;
                    }
                    let mut model = Model::seeded(kind, M::SCHEME, items);
                    let before = model.cells();
                    if model.apply(0, op) != Ok(1) {
                        assert_eq!(model.cells(), before);
                        continue;
                    }
                    let after = model.cells();
                    assert_ne!(before, after);
                    let k = match op {
                        Prepend(_) | Insert(_) => {
                            paths[0] += 1;
                            chains::$add::Bounds::<M>::K
                        }
                        Erase(_) | Remove(_) => {
                            paths[1] += 1;
                            chains::$delete::Bounds::<M>::K
                        }
                    };
                    interrupt(before, after, Ok(1), k, &|policy| {
                        let db = store::<B, M, $l, $d, _>(before);
                        let mut cx = Context::<_, 22, 22>::new();
                        let report = $run!(db, 0, op, cx, policy);
                        let writes = after_write::observed();
                        let cells = Inspect::<B>::snapshot();
                        if report.result.is_err() {
                            let recovery = $run!(db, 0, op, cx, Policy::max_attempts(1).unwrap());
                            assert_eq!(recovery, once(Ok(1)));
                        }
                        let recovered = db.into_values();
                        model.check(&recovered);
                        Trial {
                            report,
                            writes,
                            cells,
                            recovered,
                        }
                    });
                }
                assert!(paths.into_iter().all(|n| n != 0));
            });
        };
    }
    exercise!(List, 4, 1, run_list, prepend, erase);
    exercise!(Tree, 3, 2, run_tree, insert, remove);
}

#[test]
fn every_buffered_write_is_discardable_and_retriable() {
    interruptions::<GlobalLock>();
    interruptions::<Tl2>();
    interruptions::<Norec>();
}

fn limits<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    macro_rules! cut {
        (List, $m:ty, $($case:tt)*) => {
            cut!(@run List, $m, 4, 1, run_list, $($case)*)
        };
        (Tree, $m:ty, $($case:tt)*) => {
            cut!(@run Tree, $m, 3, 2, run_tree, $($case)*)
        };
        (@run $kind:ident, $m:ty, $l:literal, $d:literal, $run:ident, $items:expr,
         $op:expr, ($r:literal, $w:literal), $error:ident, $writes:expr, $probe:expr) => {{
            let mut model = Model::seeded(Kind::$kind, <$m>::SCHEME, $items);
            let before = model.cells();
            let db = store::<B, $m, $l, $d, _>(before);
            let mut small = Context::<_, $r, $w>::new();
            after_write::arm(None);
            let failed = $run!(db, 0, $op, small, policy);
            assert_eq!(failed, once(Err(Error::$error)));
            assert_eq!(after_write::observed(), $writes);
            assert_eq!(Inspect::<B>::snapshot(), before);

            // A shorter path fits the same logs on the same store. Then
            // complete the original operation with sufficient capacity.
            let probe = $run!(db, 0, $probe, small, policy);
            assert_eq!(probe, once(Ok(model.apply(0, $probe).unwrap())));
            model.check(&Inspect::<B>::snapshot());
            let mut ample = Context::<_, 22, 22>::new();
            assert_eq!($run!(db, 0, $op, ample, policy), once(Ok(1)));
            assert_eq!(model.apply(0, $op), Ok(1));
            model.check(&db.into_values());
        }};
    }
    for_managers!(4, |M| {
        // The first list entry has id 3. The last has id 1. Unlink it
        // through slot 9, then mark its state in slot 2 before reading the
        // free-space metadata.
        let items = &[(1, 10), (2, 20), (3, 30)];
        cut!(List, M, items, Erase(1), (22, 1), WriteFull, [9], Erase(9));
        cut!(
            List,
            M,
            items,
            Erase(1),
            (10, 22),
            ReadFull,
            [9, 2],
            Erase(3)
        );
    });
    for_managers!(3, |M| {
        let root = &[(2, 20)];
        let tree = &[(2, 20), (1, 10), (3, 30)];
        let duplicate = Insert((2, 99));
        // Worker zero's first head is empty after inserting the root.
        let manager = if matches!(M::SCHEME, Scheme::Workers(_)) {
            18
        } else {
            17
        };
        cut!(
            Tree,
            M,
            root,
            Insert((1, 10)),
            (22, 1),
            WriteFull,
            [manager],
            duplicate
        );
        cut!(
            Tree,
            M,
            root,
            Insert((1, 10)),
            (4, 22),
            ReadFull,
            [],
            duplicate
        );
        // Stop between reading the two successor fields, between writing
        // them, and after unlinking and retiring the right leaf. Even the
        // last failure must leave the old root and both children intact.
        cut!(Tree, M, tree, Remove(2), (8, 22), ReadFull, [], duplicate);
        cut!(Tree, M, tree, Remove(2), (22, 1), WriteFull, [3], Remove(9));
        cut!(
            Tree,
            M,
            tree,
            Remove(2),
            (9, 22),
            ReadFull,
            [3, 4, 6, 12],
            duplicate
        );
    });
}

#[test]
fn real_log_limits_preserve_both_fields_links_and_free_space() {
    limits::<GlobalLock>();
    limits::<Tl2>();
    limits::<Norec>();
}
