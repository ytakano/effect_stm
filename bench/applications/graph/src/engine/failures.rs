//! Inject conflicts inside the real generated retry loop after writes
//! have entered the SS-STM log. Keep the original backend's cleanup.
use super::{
    small::{forest, social},
    *,
};
use effect_stm::spi::{Attempt, ConflictReason};

struct Conflict<const COUNT: u32>;
struct Guard<T> {
    tx: T,
    reject: bool,
    writes: u32,
}

impl<const COUNT: u32> Backend for Conflict<COUNT> {
    const ID: &'static str = "graph-fault-test";
    type Store<const N: usize> = <SsStm as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = (<SsStm as Backend>::Scratch<R, W>, u32);
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Guard<<SsStm as Backend>::Tx<'a, N, R, W>>;
    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        SsStm::init(initial)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        SsStm::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        (SsStm::scratch(), COUNT)
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        let reject = scratch.1 > 0;
        scratch.1 = scratch.1.saturating_sub(1);
        Ok(Guard {
            tx: SsStm::begin(store, &mut scratch.0)?,
            reject,
            writes: 0,
        })
    }
}

impl<T: Attempt> Attempt for Guard<T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.tx.read(slot)
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.tx.write(slot, value)?;
        self.writes += 1;
        if self.reject && self.writes == 2 {
            Err(Fault::Conflict(ConflictReason::WriteLock))
        } else {
            Ok(())
        }
    }
    fn commit(self) -> Result<(), Fault> {
        self.tx.commit()
    }
    fn abort(self) {
        self.tx.abort();
    }
}

fn social_store<B: Backend>() -> social::Stm<B> {
    let mut initial = social::Initial {
        opinion: [0; 64],
        low: [0; 64],
        high: [0; 64],
        forward: [0; 128],
        reverse: [0; 128],
    };
    initial.opinion[1] = 1;
    initial.high[0] = 1;
    initial.forward[0] = 1;
    initial.reverse[0] = 65536;
    social::Stm::<B>::with_initial(initial).unwrap()
}

#[test]
fn retry_same_rewire_without_redrawing() {
    let store = social_store::<Conflict<1>>();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(social::step::K);
    let mut cx = social::Context::<Conflict<1>>::new();
    let r = social::step::bind(&store, 0, 0, 1, 2, true, 0, 1)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!((r.result, r.attempts, r.conflicts), (Ok(3), 2, 1));
    let v = store.into_values();
    assert_eq!([v.low[0], v.high[0]], [0, 2]);
    assert_eq!([v.forward[0], v.reverse[0]], [0, 0]);
    assert_eq!([v.forward[1], v.reverse[1]], [2, 131072]);
}

#[test]
fn retry_limit_discards_partial_rewire_and_releases_scratch() {
    let store = social_store::<Conflict<8>>();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(social::step::K);
    let mut cx = social::Context::<Conflict<8>>::new();
    let r = social::step::bind(&store, 0, 0, 1, 2, true, 0, 1)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!((r.attempts, r.conflicts), (8, 8));
    assert!(matches!(
        r.result,
        Err(Failure::RetryLimit {
            last: ConflictReason::WriteLock
        })
    ));
    let r = social::step::bind(&store, 0, 0, 1, 2, false, 0, 1)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!((r.result, r.attempts), (Ok(2), 1));
    let v = store.into_values();
    assert_eq!([v.low[0], v.high[0]], [0, 1]);
    assert_eq!([v.forward[0], v.reverse[0]], [1, 65536]);
    assert_eq!([v.forward[1], v.reverse[1]], [0, 0]);
    assert_eq!(v.opinion[0], 1);
}

#[test]
fn attachment_can_reuse_both_positions_after_failed_attempts() {
    let init = forest::Initial {
        parent: [0; 64],
        left: [0; 64],
        right: [0; 64],
        site: [0; 64],
    };
    let store = forest::Stm::<Conflict<8>>::with_initial(init).unwrap();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(forest::step::K);
    let mut cx = forest::Context::<Conflict<8>>::new();
    let r = forest::step::bind(&store, 1, 0, 1, 1, true)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!((r.attempts, r.conflicts), (8, 8));
    assert!(matches!(r.result, Err(Failure::RetryLimit { .. })));
    let r = forest::step::bind(&store, 1, 0, 0, 1, true)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!((r.result, r.attempts), (Ok(4), 1));
    let v = store.into_values();
    assert_eq!(
        [v.left[0], v.right[0], v.parent[1], v.site[1]],
        [2, 0, 1, 0]
    );
}
