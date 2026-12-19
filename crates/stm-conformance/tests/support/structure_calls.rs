//! Dispatch only outside transactions, with concrete reservation types. The
//! sequential and concurrent tests use the same eight public entry points.
macro_rules! run_chain {
    ($db:expr, $worker:expr, $op:expr, $context:expr, $policy:expr) => {{
        use stm_workloads::structures::*;
        use $crate::structure_oracle::Op::*;
        let db = &$db;
        let p = db.pool_for_worker($worker).unwrap();
        match $op {
            Push(x) => push::bind(db, p, x).unwrap().run(&mut $context, $policy),
            Pop => pop::bind(db, p).unwrap().run(&mut $context, $policy),
            Enqueue(x) => enqueue::bind(db, p, x).unwrap().run(&mut $context, $policy),
            Dequeue => dequeue::bind(db, p).unwrap().run(&mut $context, $policy),
            Prepend(x) => prepend::bind(db, p, x).unwrap().run(&mut $context, $policy),
            Erase(x) => erase::bind(db, p, x).unwrap().run(&mut $context, $policy),
            other => unreachable!("unexpected chain operation {other:?}"),
        }
    }};
}

macro_rules! run_tree {
    ($db:expr, $worker:expr, $op:expr, $context:expr, $policy:expr) => {{
        use stm_workloads::structures::*;
        use $crate::structure_oracle::Op::*;
        let db = &$db;
        let p = db.pool_for_worker($worker).unwrap();
        match $op {
            Insert(x) => insert::bind(db, p, x).unwrap().run(&mut $context, $policy),
            Remove(x) => remove::bind(db, p, x).unwrap().run(&mut $context, $policy),
            other => unreachable!("unexpected tree operation {other:?}"),
        }
    }};
}

pub(crate) use {run_chain, run_tree};
