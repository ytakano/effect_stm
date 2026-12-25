use effect_stm::{delegation::AsyncRuntime, dispatch::AsyncStore, spi::SegmentedBackend};
use std::{
    hint::black_box,
    pin::pin,
    task::{Context, Poll, Waker},
};

type Scratch<B> = <B as Backend>::Scratch<{ ledger::READ_BOUND }, { ledger::WRITE_BOUND }>;

fn layout<S: AsyncStore>(db: S, direct: usize, waiting: usize, delegated: usize)
where
    S::Backend: SegmentedBackend,
{
    let (initial, segment, max, manager) = budget::<S::Backend>();
    let runtime = AsyncRuntime::builder(db)
        .max_attempts(3)
        .max_delegates(2)
        .instruction_budget(ledger::append::K)
        .build()
        .unwrap();
    println!(
        "{},{},{},{},{},{},{},{},{initial},{segment},{max},{direct},{waiting},{delegated},{},{}",
        S::Backend::ID,
        ledger::READ_BOUND,
        ledger::WRITE_BOUND,
        size_of::<S>(),
        size_of::<S::Context>(),
        size_of::<Scratch<S::Backend>>(),
        manager,
        size_of_val(&runtime),
        runtime.worker_bytes(),
        runtime.allocated_bytes()
    );
}

#[inline(never)]
fn warm() {
    black_box(&mut [0u8; 1024 * 1024]);
}

#[inline(never)]
fn marker() {
    black_box(());
}

// Run each measured operation in its own frame. Return slots and live
// caller locals are above the marker and accounted for by the layout row.
#[inline(never)]
fn phase<T>(f: impl FnOnce() -> T) -> T {
    black_box(f)()
}

#[cfg(feature = "opt-out")]
macro_rules! builder {
    () => {
        ledger::builder().without_version_groups()
    };
}

#[cfg(not(feature = "opt-out"))]
macro_rules! builder {
    () => {
        ledger::builder()
    };
}

fn main() {
    warm();
    marker();
    let db = phase(|| builder!().build().unwrap());
    marker();
    let direct = {
        let mut w = phase(|| worker!(db));
        marker();
        let first = phase(|| w.append(black_box(57)).unwrap());
        marker();
        let last = phase(|| w.snapshot().unwrap());
        marker();
        let second = phase(|| w.append(black_box(92)).unwrap());
        marker();
        assert_eq!((first, last, second), (1, 57, 2));
        size_of_val(&w)
    };
    let waiting = builder!().waiters(1).build().unwrap();
    let mut reader = worker!(waiting);
    let mut writer = worker!(waiting);
    let mut cx = Context::from_waker(Waker::noop());
    let mut pending = pin!(reader.wait_async().available());
    marker();
    let blocked = phase(|| pending.as_mut().poll(&mut cx));
    marker();
    assert!(blocked.is_pending());
    assert!(
        effect_stm::dispatch::AsyncWaitStore::registry(&waiting)
            .port()
            .ticket(0)
            .is_some()
    );
    assert_eq!(writer.append(99).unwrap(), 1);
    marker();
    let ready = phase(|| pending.as_mut().poll(&mut cx));
    marker();
    assert!(matches!(ready, Poll::Ready(Ok(99))));

    let delegated = builder!().delegation(2).build().unwrap();
    marker();
    let mut issuer = phase(|| delegated.worker().unwrap());
    marker();
    let count = phase(|| issuer.append(black_box(102)).unwrap());
    marker();
    assert_eq!(count, 1);
    layout(db, direct, size_of_val(&writer), size_of_val(&issuer));
}
