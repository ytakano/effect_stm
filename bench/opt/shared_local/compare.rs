//! Run the same read-only transactions before and after migration.
#![forbid(unsafe_code)]

mod probe;

use probe::{Probe, TRACE};
use stm::Policy;

include!("fixtures.inc");

#[test]
fn compare() {
    macro_rules! exercise {
        ($m:ident, $tx:ident, $field:ident, $words:expr, $cases:expr, $($arg:ident),+) => {{
            use $m::$tx as tx;
            let db = $m::Stm::<Probe>::new().unwrap();
            let mut cx = $m::Context::<Probe>::new();
            println!("case {} {:?}", stringify!($tx),
                (tx::K, $words, tx::READ_BOUND, tx::WRITE_BOUND, size_of_val(&cx)));
            for ($($arg,)+) in $cases {
                let call = tx::bind(&db, $($arg),+).unwrap();
                for budget in (0..=tx::K.min(256)).chain([tx::K-1,tx::K,tx::K+1]) {
                    let p = Policy::max_attempts(1).unwrap().with_instruction_budget(budget);
                    for metered in [false, true] {
                        TRACE.set(Some(Vec::new()));
                        let report = if metered {
                            call.run_metered(&mut cx, p)
                        } else {
                            call.run(&mut cx, p)
                        };
                        println!("case {:?} {budget} {metered} {:?} {:?}", ($($arg,)+),
                            report.result, TRACE.take().unwrap());
                    }
                }
            }
            println!("case cells {:?}", db.into_values().$field);
        }};
    }
    exercise!(
        chain,
        walk,
        prev,
        0,
        [(4, 0), (4, 1), (4, 32768), (4, 32769), (6, 1), (4, 2)],
        end,
        limit
    );
    exercise!(sum, total, values, 0, [(0,), (1,), (8,), (9,), (4,)], n);
    exercise!(
        bfs,
        traverse,
        edges,
        bfs::LOCAL_WORDS,
        [(0,), (3,), (4,), (32,), (1,)],
        start
    );
}
