//! Host delegation support for generated workers.

use super::{ExecutionError, SetupError, wait_result};
use crate::{
    __DefaultBackend, __WORKER_ATTEMPTS, WaitPolicy,
    alloc::{MANAGEMENT_READS, MANAGEMENT_WRITES, Manager},
    containers,
    delegation::{AsyncGrowthStatus, AsyncRuntime, AsyncWorker},
    dispatch::{AsyncCall, AsyncStore, AsyncWaitStore, GrowableError, SharedError},
    host::HostWait,
    segmented::{AsyncGrowthStore, GrowthPolicy},
};
use core::{
    pin::pin,
    task::{Context, Poll, Waker},
};
use std::{
    sync::{Arc, Condvar, Mutex, PoisonError},
    task::Wake,
};

pub type Runtime<S> = AsyncRuntime<S, HostWait, 0>;
pub type Issuer<'a, S> = AsyncWorker<'a, S, HostWait, 0>;

pub fn runtime<S: AsyncStore>(
    store: S,
    capacity: usize,
    budget: u32,
) -> Result<Runtime<S>, SetupError> {
    Ok(AsyncRuntime::builder(store)
        .max_attempts(__WORKER_ATTEMPTS)
        .max_delegates(capacity)
        .instruction_budget(budget)
        .build()?)
}

pub fn run<S, C>(issuer: &mut Issuer<'_, S>, call: C) -> Result<C::Output, ExecutionError>
where
    S: AsyncStore<Failure = SharedError>,
    C: AsyncCall<S>,
{
    let (report, _) = block_on(issuer.run_report_async(call))?;
    report.result.map_err(Into::into)
}

pub async fn wait<S, C>(
    issuer: &mut Issuer<'_, S>,
    call: C,
    policy: WaitPolicy,
) -> Result<C::Output, ExecutionError>
where
    S: AsyncWaitStore<HostWait, 0, Failure = SharedError>,
    C: AsyncCall<S>,
{
    let (report, _) = wait_result(issuer.run_async(call, policy).await?)?;
    report.result.map_err(Into::into)
}

// A plain store has no condition registry. Only an authenticated shortage
// authorizes the issuer to grow and bind the same transaction inputs again.
pub fn grow<'a, S, C, H>(
    issuer: &mut Issuer<'a, S>,
    store: &'a S,
    mut bind: impl FnMut() -> containers::Result<C>,
    manager: &mut Manager<__DefaultBackend>,
    growth: GrowthPolicy,
) -> Result<C::Output, ExecutionError<S::GrowthFailure<'a>>>
where
    S: AsyncGrowthStore<
            Shortage = H,
            Failure = GrowableError<H>,
            Manager<MANAGEMENT_READS, MANAGEMENT_WRITES> = Manager<__DefaultBackend>,
        >,
    C: AsyncCall<S>,
{
    let mut additions = 0;
    for resubmissions in 0..=growth.max_resubmissions {
        let (report, _) = block_on(issuer.run_report_async(bind()?))?;
        let shortage = match report.result {
            Ok(value) => return Ok(value),
            Err(GrowableError::Shared(error)) => return Err(error.into()),
            Err(GrowableError::PoolExhausted(shortage)) => shortage,
        };
        if resubmissions == growth.max_resubmissions {
            break;
        }
        let step = store.grow_once::<MANAGEMENT_READS, MANAGEMENT_WRITES>(
            shortage,
            manager,
            additions < growth.max_additions,
        );
        additions += u32::from(step.result.map_err(ExecutionError::Growth)?);
    }
    Err(ExecutionError::GrowthLimit)
}

pub async fn wait_grow<'a, S, C, H>(
    issuer: &mut Issuer<'a, S>,
    call: C,
    manager: &mut Manager<__DefaultBackend>,
    growth: GrowthPolicy,
    policy: WaitPolicy,
) -> Result<C::Output, ExecutionError<S::GrowthFailure<'a>>>
where
    S: AsyncWaitStore<HostWait, 0>
        + AsyncGrowthStore<
            Shortage = H,
            Failure = GrowableError<H>,
            Manager<MANAGEMENT_READS, MANAGEMENT_WRITES> = Manager<__DefaultBackend>,
        >,
    H: Copy + Send + Into<crate::SegmentedError>,
    C: AsyncCall<S>,
{
    let run = issuer
        .run_with_growth_async::<_, HostWait, 0, MANAGEMENT_READS, MANAGEMENT_WRITES, _>(
            call, manager, growth, policy,
        )
        .await?;
    match run.status {
        AsyncGrowthStatus::Failure(error) => return Err(ExecutionError::Growth(error)),
        AsyncGrowthStatus::ResubmissionLimit => return Err(ExecutionError::GrowthLimit),
        AsyncGrowthStatus::Complete => {}
    }
    let (report, _) = wait_result(run.user)?;
    report.result.map_err(|error| match error {
        GrowableError::Shared(error) => error.into(),
        GrowableError::PoolExhausted(_) => containers::Failure::PoolExhausted.into(),
    })
}

#[derive(Default)]
struct Signal {
    notified: Mutex<bool>,
    ready: Condvar,
}

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        *self.notified.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.ready.notify_one();
    }
}

pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    // Most requests finish immediately. Always poll again with the real
    // waker before sleeping, including after a wake during the first poll.
    if let Poll::Ready(value) = future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        return value;
    }
    let signal = Arc::new(Signal::default());
    let waker = Waker::from(signal.clone());
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        // Coalesce early notifications. No lock is held while polling.
        let notified = signal
            .notified
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *signal
            .ready
            .wait_while(notified, |ready| !*ready)
            .unwrap_or_else(PoisonError::into_inner) = false;
    }
}
