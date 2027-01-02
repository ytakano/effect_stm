//! Vary slot count and link count independently. All outgoing edges are
//! populated, so repeated decrements must observe earlier tentative writes.
use super::logged::{Event, Logged, capture};
use stm::Policy;

macro_rules! case {
    ($name:ident, $n:tt, $($edge:ident),*) => {
        stm::stm_module! {
            pub mod $name {
                pub struct Node { data: u64, $($edge:Ref<Node>,)* }
                pub shared { nodes: Pool<Node,$n>, root: Ref<nodes> }
                pub transaction setup() -> bool {
                    let a = alloc(nodes);
                    let b = alloc(nodes);
                    write(nodes[a], Node { data: 42u64, $($edge:b,)* });
                    write(root,a);
                    true
                }
                pub transaction release() -> bool {
                    let a = read(root);
                    write(root,null(nodes));
                    free(nodes,a);
                    true
                }
            }
        }
    }
}
case!(small, 3, next);
case!(large, 1000, next);
case!(four, 3, a, b, c, d);

#[test]
fn free_only_visits_the_declared_reference_fields() {
    macro_rules! counts {
        ($module:ident,$f:literal) => {{
            use $module::*;
            let p = Policy::max_attempts(1)
                .unwrap()
                .with_instruction_budget(u32::MAX);
            let db = Stm::<Logged>::new().unwrap();
            let mut cx = Context::<Logged>::new();
            setup::bind(&db).unwrap().run(&mut cx, p).result.unwrap();
            let (report, trace) = capture(|| release::bind(&db).unwrap().run_metered(&mut cx, p));
            assert_eq!(report.result, Ok(true));
            // Remove the read of the root (2 reads) and the cut (3 reads,
            // 2 writes). Check all calls, not just the unique log entries.
            let reads = trace
                .iter()
                .filter(|e| matches!(e, Event::Read(..)))
                .count()
                - 5;
            let writes = trace
                .iter()
                .filter(|e| matches!(e, Event::Write(..)))
                .count()
                - 2;
            assert_eq!((reads, writes), (3 + 3 * $f, 3 + 2 * $f));
            (
                release::K,
                release::READ_BOUND,
                release::WRITE_BOUND,
                release::TEMP_WORDS,
            )
        }};
    }
    let one = counts!(small, 1);
    assert_eq!(one, counts!(large, 1));
    let many = counts!(four, 4);
    assert_eq!((many.0 - one.0, many.1 - one.1, many.2 - one.2), (18, 9, 6));
    assert_eq!(one.3, many.3);
    println!("release (K, R, W, TEMP_WORDS): F=1 {one:?}, F=4 {many:?}");
}
