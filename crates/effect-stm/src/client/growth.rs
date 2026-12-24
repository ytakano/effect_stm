//! Direct execution for growable shared stores.

use super::ExecutionError;
use stm::{
    Notify,
    containers::Report,
    segmented::{GrowthPolicy, UserReport, WaitGrowStep},
};
use stm_alloc::{MANAGEMENT_READS, MANAGEMENT_WRITES};

type Manager = stm_alloc::Manager<crate::__DefaultBackend>;

// Only a completed request with a shortage can trigger management. Return
// None when the same inputs should be resubmitted, even if a concurrent
// free made publication unnecessary.
fn step<'a, S, H, T>(
    owner: &'a S,
    notify: &'a H,
    manager: &mut Manager,
    remaining: &mut GrowthPolicy,
    report: Report<T>,
) -> Result<Option<T>, ExecutionError<S::Failure<'a>>>
where
    H: Notify,
    S: WaitGrowStep<H, Manager<MANAGEMENT_READS, MANAGEMENT_WRITES> = Manager>,
{
    let Some(shortage) = report.shortage() else {
        return report.result.map(Some).map_err(Into::into);
    };
    if remaining.max_resubmissions == 0 {
        return Err(ExecutionError::GrowthLimit);
    }
    let step = owner.wait_grow_once::<MANAGEMENT_READS, MANAGEMENT_WRITES>(
        notify,
        shortage,
        manager,
        remaining.max_additions > 0,
    );
    if step.result.map_err(ExecutionError::Growth)? {
        remaining.max_additions -= 1;
    }
    remaining.max_resubmissions -= 1;
    Ok(None)
}

pub fn grow<'a, S, H, T>(
    owner: &'a S,
    notify: &'a H,
    manager: &mut Manager,
    mut growth: GrowthPolicy,
    mut request: impl FnMut() -> Report<T>,
) -> Result<T, ExecutionError<S::Failure<'a>>>
where
    H: Notify,
    S: WaitGrowStep<H, Manager<MANAGEMENT_READS, MANAGEMENT_WRITES> = Manager>,
{
    loop {
        if let Some(value) = step(owner, notify, manager, &mut growth, request())? {
            return Ok(value);
        }
    }
}

#[cfg(feature = "std")]
use stm::{WaitPolicy, WaitReport, retry};

#[cfg(feature = "std")]
type Registry = stm::WaitRegistry<stm_host::HostWait, 0>;

// The next wait starts with a growth resubmission. Its condition budget
// must still account for all earlier rechecks and wakes in this call.
#[cfg(feature = "std")]
fn after_wait<T, F>(
    wait: &mut WaitPolicy,
    report: WaitReport<Report<T>>,
) -> Result<Report<T>, ExecutionError<F>> {
    *wait = WaitPolicy::max_resubmissions(wait.limit() - report.stats.resubmissions);
    super::wait_result(report)
}

#[cfg(feature = "std")]
pub fn wait_grow<'a, S, T>(
    owner: &'a S,
    registry: &'a Registry,
    manager: &mut Manager,
    mut growth: GrowthPolicy,
    mut wait: WaitPolicy,
    mut request: impl FnMut() -> retry::Request<Report<T>>,
) -> Result<T, ExecutionError<S::Failure<'a>>>
where
    S: WaitGrowStep<Registry, Manager<MANAGEMENT_READS, MANAGEMENT_WRITES> = Manager>,
{
    loop {
        let report = retry::run_wait(registry, wait, &mut request);
        let user = after_wait(&mut wait, report)?;
        if let Some(value) = step(owner, registry, manager, &mut growth, user)? {
            return Ok(value);
        }
    }
}

#[cfg(feature = "std")]
pub async fn wait_grow_async<'a, S, T>(
    owner: &'a S,
    registry: &'a Registry,
    manager: &mut Manager,
    mut growth: GrowthPolicy,
    mut wait: WaitPolicy,
    mut request: impl FnMut() -> retry::Request<Report<T>>,
) -> Result<T, ExecutionError<S::Failure<'a>>>
where
    S: WaitGrowStep<Registry, Manager<MANAGEMENT_READS, MANAGEMENT_WRITES> = Manager>,
{
    use core::{future::poll_fn, task::Poll};
    loop {
        let report = retry::run_async(registry, wait, &mut request).await;
        let user = after_wait(&mut wait, report)?;
        if let Some(value) = step(owner, registry, manager, &mut growth, user)? {
            return Ok(value);
        }
        // At most one management pass per poll. No registration, attempt,
        // or pending reservation survives the yield.
        let mut yielded = false;
        poll_fn(|cx| {
            if core::mem::replace(&mut yielded, true) {
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
    }
}
