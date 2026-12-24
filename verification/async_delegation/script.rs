//! Test-only backend shared by the two executor adapters.
use super::GlobalLock;
use effect_stm::{Backend, ConflictReason, Fault};
use std::{
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    time::{Duration, Instant},
};

pub const LIMIT: Duration = Duration::from_secs(10);
// Force participation without depending on CPU count or incidental contention.
// The leader pauses at the beginning of its retry, before acquiring any lock.
pub struct Script;
pub static OPEN: AtomicBool = AtomicBool::new(false);
pub static RELEASE: AtomicBool = AtomicBool::new(false);
impl Backend for Script {
    const ID: &'static str = "async-test";
    type Store<const N: usize> = <GlobalLock as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = (<GlobalLock as Backend>::Scratch<R, W>, usize);
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        <GlobalLock as Backend>::Tx<'a, N, R, W>;
    fn init<const N: usize>(values: [u32; N]) -> Self::Store<N> {
        GlobalLock::init(values)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        GlobalLock::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        (GlobalLock::scratch(), 0)
    }
    fn last_conflict_slot<const R: usize, const W: usize>(
        _: &Self::Scratch<R, W>,
    ) -> Option<usize> {
        Some(0)
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        cx.1 += 1;
        if matches!(cx.1, 1..=64 | 89) {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        if cx.1 == 90 && !OPEN.swap(true, SeqCst) {
            let start = Instant::now();
            while !RELEASE.load(SeqCst) {
                assert!(start.elapsed() < LIMIT);
                std::thread::yield_now();
            }
        }
        GlobalLock::begin(store, &mut cx.0)
    }
}
