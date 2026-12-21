//! Dispatch requests to the generated typed pool API outside transactions.
macro_rules! run_list {
    ($db:expr, $worker:expr, $op:expr, $cx:expr, $policy:expr) => {{
        use crate::images::chains::{Reading, erase, prepend};
        use $crate::catalog_oracle::Op;
        let db = &$db;
        let p = db.pool_for_worker($worker);
        match $op {
            Op::Prepend((id, value)) => prepend::bind(db, p, Reading { id, value })
                .unwrap()
                .run(&mut $cx, $policy),
            Op::Erase(key) => erase::bind(db, p, key).unwrap().run(&mut $cx, $policy),
            other => unreachable!("unexpected list operation {other:?}"),
        }
    }};
}

macro_rules! run_tree {
    ($db:expr, $worker:expr, $op:expr, $cx:expr, $policy:expr) => {{
        use crate::images::chains::{Reading, insert, remove};
        use $crate::catalog_oracle::Op;
        let db = &$db;
        let p = db.pool_for_worker($worker);
        match $op {
            Op::Insert((id, value)) => insert::bind(db, p, Reading { id, value })
                .unwrap()
                .run(&mut $cx, $policy),
            Op::Remove(key) => remove::bind(db, p, key).unwrap().run(&mut $cx, $policy),
            other => unreachable!("unexpected tree operation {other:?}"),
        }
    }};
}

pub(crate) use {run_list, run_tree};
