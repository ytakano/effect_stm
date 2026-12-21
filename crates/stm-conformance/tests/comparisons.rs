//! Compare nominal DSL values against independently ordered samples.
#![forbid(unsafe_code)]

use std::{cmp::Ordering, num::NonZeroU32};
use stm::{Fault, Policy, containers::Failure};
use stm_backends::GlobalLock;
use stm_reference::{
    Input, Output, Scalar, Store,
    containers::{Failure as RefFailure, Model, Value},
};

fn budget(k: u32) -> Policy {
    Policy::max_attempts(1).unwrap().with_instruction_budget(k)
}

type Flags = [bool; 6];

fn laws(len: usize, mut evaluate: impl FnMut(usize, usize) -> Flags) {
    // The caller supplies distinct values in the specification's order.
    // Store the observed relation so checking triples makes no more STM calls.
    let table = (0..len)
        .map(|i| (0..len).map(|j| evaluate(i, j)).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    for i in 0..len {
        assert!(table[i][i][0]);
        for j in 0..len {
            let [eq, ne, lt, le, gt, ge] = table[i][j];
            assert_eq!(table[i][j], [i == j, i != j, i < j, i <= j, i > j, i >= j]);
            assert_eq!(ne, !eq);
            assert!(le || ge);
            assert_eq!(eq, le && table[j][i][3]);
            assert_eq!(lt, table[j][i][4]);
            assert_eq!(gt, table[j][i][2]);
            for (ik, jk) in table[i].iter().zip(&table[j]) {
                if le && jk[3] {
                    assert!(ik[3]);
                }
                if lt && jk[2] {
                    assert!(ik[2]);
                }
            }
        }
    }
}

fn logical(id: usize, flags: Flags) -> Value {
    Value::Struct {
        id,
        fields: flags.into_iter().map(Value::Bool).collect(),
    }
}

macro_rules! flags {
    ($r:expr) => {{
        let r = $r;
        [r.eq, r.ne, r.lt, r.le, r.gt, r.ge]
    }};
}

#[path = "comparisons/order.rs"]
mod order;
#[path = "comparisons/trees.rs"]
mod trees;
#[path = "comparisons/words.rs"]
mod words;

#[path = "support/backends.rs"]
mod backends;

#[test]
fn promotion_preserves_jobs_on_budget_rejection_and_collision() {
    use stm_workloads::priority::{Context, Rank, Stm, promote, submit, take};

    fn exercise<B: stm::Backend>() {
        let db = Stm::<B>::new().unwrap();
        let mut cx = Context::<B>::new();
        let first = Rank {
            level: -1,
            ticket: 1 << 32,
        };
        let second = Rank {
            level: 1,
            ticket: 5,
        };
        for (rank, job) in [(first, 1), (second, 2)] {
            assert_eq!(
                submit::bind(&db, rank, job)
                    .unwrap()
                    .run(&mut cx, budget(submit::K))
                    .result,
                Ok(true)
            );
        }
        let mut move_to = |level, ticket, k| {
            let report = promote::bind(&db, second, level, ticket)
                .unwrap()
                .run_metered(&mut cx, budget(k));
            assert_eq!((report.attempts, report.conflicts), (1, 0));
            report.result
        };
        let blocked = Err(Failure::Stm(Fault::WouldBlock));
        assert_eq!(move_to(2, 0, promote::K), blocked);
        assert_eq!(move_to(first.level, first.ticket, promote::K), blocked);
        assert_eq!(move_to(-1, 1, 1), Err(Failure::Stm(Fault::Budget)));
        assert_eq!(move_to(-1, u32::MAX.into(), promote::K), Ok(2));
        for job in [2, 1] {
            assert_eq!(
                take::bind(&db)
                    .unwrap()
                    .run(&mut cx, budget(take::K))
                    .result,
                Ok(job)
            );
        }
        assert_eq!(db.into_values().jobs().len(), 0);
    }
    backends::for_backends!(B => exercise::<B>());
}
