//! Bridge between the benchmark's stable input image and the shared DSL.
//! Initialization and extraction both run outside the measurement interval.
use crate::input::{HEAD, N, RING_LEN, TAIL};

use anyhow::{Result, ensure};
use stm_workloads::measured::{nodes, ring};

pub(super) fn ring(values: [u32; N]) -> Result<ring::Initial> {
    Ok(ring::Initial {
        queue: values[..RING_LEN].try_into().unwrap(),
        head: values[HEAD],
        tail: values[TAIL],
        padding: values[TAIL + 1..].try_into().unwrap(),
    })
}

pub(super) fn ring_image(layout: ring::Values) -> [u32; N] {
    let mut values = [0; N];
    values[..RING_LEN].copy_from_slice(&layout.queue);
    values[HEAD] = layout.head;
    values[TAIL] = layout.tail;
    values[TAIL + 1..].copy_from_slice(&layout.padding);
    values
}

const LIST_WORDS: usize = 1 + 32 * 2;

pub(super) fn list(values: [u32; N]) -> Result<nodes::Initial> {
    // Zero is null. Even links unreachable from the root must be valid.
    for slot in (0..LIST_WORDS).step_by(2) {
        ensure!(values[slot] <= 32, "invalid list link at slot {slot}");
    }
    Ok(nodes::Initial {
        root: values[0],
        nodes: std::array::from_fn(|i| nodes::ListNode {
            value: values[1 + 2 * i],
            next: values[2 + 2 * i],
        }),
        padding: values[LIST_WORDS..].try_into().unwrap(),
    })
}

pub(super) fn list_image(layout: nodes::Values) -> [u32; N] {
    let mut values = [0; N];
    values[0] = layout.root;
    for (i, node) in layout.nodes.into_iter().enumerate() {
        values[1 + 2 * i] = node.value;
        values[2 + 2 * i] = node.next;
    }
    values[LIST_WORDS..].copy_from_slice(&layout.padding);
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measure::Benchmark;
    use stm::{Backend, Fault, Policy};
    use stm_backends::GlobalLock;

    fn image() -> [u32; N] {
        let mut values = std::array::from_fn(|i| u32::MAX - i as u32);
        values[HEAD] = 0;
        values[TAIL] = 1;
        values[0] = 32;
        for i in 0..32 {
            values[2 + 2 * i] = i as u32;
        }
        values
    }

    // Verify the actual physical order handed to the backend, independently
    // of the generated code that decodes it at the end of a run.
    struct Checked;
    impl Backend for Checked {
        const ID: &'static str = GlobalLock::ID;
        type Store<const L: usize> = <GlobalLock as Backend>::Store<L>;
        type Scratch<const R: usize, const W: usize> = <GlobalLock as Backend>::Scratch<R, W>;
        type Tx<'a, const L: usize, const R: usize, const W: usize> =
            <GlobalLock as Backend>::Tx<'a, L, R, W>;

        fn init<const L: usize>(values: [u32; L]) -> Self::Store<L> {
            assert_eq!(values.as_slice(), image());
            GlobalLock::init(values)
        }
        fn into_values<const L: usize>(store: Self::Store<L>) -> [u32; L] {
            GlobalLock::into_values(store)
        }
        fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
            GlobalLock::scratch()
        }
        fn begin<'a, const L: usize, const R: usize, const W: usize>(
            store: &'a Self::Store<L>,
            scratch: &'a mut Self::Scratch<R, W>,
        ) -> Result<Self::Tx<'a, L, R, W>, Fault> {
            GlobalLock::begin(store, scratch)
        }
    }

    #[test]
    fn store_offsets_and_full_padding_survive_updates() {
        let policy = Policy::max_attempts(1).unwrap();
        let db = ring::Stm::<Checked>::init(image()).unwrap();
        let call = ring::enqueue::bind(&db, 42).unwrap();
        assert_eq!(
            call.run(&mut ring::Context::<_, 2, 2>::new(), policy)
                .result,
            Ok(1)
        );
        let mut expected = image();
        expected[1] = 42;
        expected[TAIL] = 2;
        assert_eq!(db.into_image(), expected);

        let db = nodes::Stm::<Checked>::init(image()).unwrap();
        let call = nodes::swap_front::bind(&db).unwrap();
        assert_eq!(
            call.run(&mut nodes::Context::<_, 3, 3>::new(), policy)
                .result,
            Ok(1)
        );
        let mut expected = image();
        expected[0] = 31;
        expected[62] = 32;
        expected[64] = 30;
        assert_eq!(db.into_image(), expected);
    }

    #[test]
    fn invalid_list_references_never_reach_the_backend() {
        for i in (0..LIST_WORDS).step_by(2) {
            let mut values = image();
            values[0] = 0;
            values[i] = 33;
            assert!(nodes::Stm::<Checked>::init(values).is_err());
        }
    }

    #[test]
    fn padding_preserves_instruction_and_access_bounds() {
        macro_rules! check {
            ($module:ident, $tx:ident) => {{
                use stm_workloads::$module::$tx as shared;
                use $module::$tx as measured;
                assert_eq!(measured::K, shared::K);
                assert_eq!(measured::READ_BOUND, shared::READ_BOUND);
                assert_eq!(measured::WRITE_BOUND, shared::WRITE_BOUND);
            }};
        }
        check!(ring, enqueue);
        check!(ring, dequeue);
        check!(nodes, contains8);
        check!(nodes, swap_front);
    }
}
