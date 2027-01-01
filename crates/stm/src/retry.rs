//! Condition waiting between complete, independently bounded STM requests.

use crate::{
    Attempt, AttemptLog, Fault, NoWait, Notify, Policy, Report, SegmentedError, WaitError,
    WaitHandle, WaitRegistry, segmented::UserReport,
};
use core::future::{Future, poll_fn};
use core::task::{Poll, Waker};
use stm_spi::{ParkPort, WaitPort, WakerPort};

mod access;
mod segmented;
pub use access::{Access, Buckets, MAX_BUCKETS};
pub use segmented::SegmentWatch;

pub type ResumeResult<T> = Result<Option<T>, crate::RebaseError>;

/// Limit on fresh requests after the initial request, including the
/// mandatory recheck immediately after registration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitPolicy {
    limit: u32,
}

impl WaitPolicy {
    /// Zero permits only the initial request.
    pub const fn max_resubmissions(limit: u32) -> Self {
        Self { limit }
    }

    /// Maximum number of fresh requests, excluding the initial submission.
    pub const fn limit(self) -> u32 {
        self.limit
    }

    /// Upper bound on calls to begin across every request.
    pub const fn attempt_bound(self, policy: Policy) -> u64 {
        (self.limit as u64 + 1) * policy.max_attempts as u64
    }
}

/// Counts across the entire wait, including the last request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WaitStats {
    pub attempts: u64,
    pub conflicts: u64,
    /// Requests ended by retry or a failed check.
    pub retries: u64,
    pub resubmissions: u32,
    /// Pending returns or synchronous handoffs to park_if_armed. An early
    /// notification can complete a handoff without an OS context switch.
    pub suspensions: u64,
    /// Resumptions, including spurious wakes and interrupted park calls.
    pub wakes: u64,
    /// Resumptions with no notification or terminal event.
    pub spurious: u64,
    /// An unbounded diagnostic counter would have exceeded u64::MAX.
    pub saturated: bool,
}

fn increment(count: &mut u64, saturated: &mut bool) {
    if *count == u64::MAX {
        *saturated = true;
    } else {
        *count += 1;
    }
}

/// The original request report and any failure of the wait protocol.
/// A transaction error is retained in the last report even when waiting
/// itself completed normally.
#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub struct WaitReport<T> {
    /// Absent only when admission failed before the initial request.
    pub last: Option<T>,
    pub error: Option<WaitError>,
    pub stats: WaitStats,
}

/// One completed request. Only an explicit condition wait sets retry.
/// Ordinary stores keep the original compact retry flag.
pub struct Request<T, D = Access> {
    pub report: T,
    pub retry: Option<D>,
}

impl<T> UserReport for Report<T> {
    fn counts(&self) -> (u32, u32) {
        (self.attempts, self.conflicts)
    }

    fn shortage(&self) -> Option<SegmentedError> {
        None
    }
}

/// Generated ordinary calls check admission before their first attempt.
pub trait Admission {
    /// Keep dependency logs unless the hook explicitly opts out.
    fn record_reads(&self) -> bool {
        true
    }
    type Dependency;
    fn closed(&self) -> bool;
}

/// Only generated executors use this interface with live attempts.
pub trait Watch<A: Attempt>: Admission {
    fn reads(&self, tx: &A) -> usize;
    fn dependency(&self, tx: &A, initial: usize) -> Self::Dependency;
    fn commit(&self, tx: A) -> Result<(), Fault>;

    /// Preserve write notifications even if the read-only hint is wrong.
    #[inline]
    fn commit_read_only(&self, tx: A) -> Result<(), Fault> {
        self.commit(tx)
    }
}

impl Admission for NoWait {
    fn record_reads(&self) -> bool {
        false
    }
    type Dependency = bool;

    #[inline]
    fn closed(&self) -> bool {
        false
    }
}

impl<A: Attempt> Watch<A> for NoWait {
    #[inline]
    fn reads(&self, _: &A) -> usize {
        0
    }

    #[inline]
    fn dependency(&self, _: &A, _: usize) -> bool {
        false
    }

    #[inline]
    fn commit(&self, tx: A) -> Result<(), Fault> {
        tx.commit()
    }

    #[inline]
    fn commit_read_only(&self, tx: A) -> Result<(), Fault> {
        tx.commit_read_only()
    }
}

impl<P: WaitPort<Q>, const Q: usize> Admission for WaitRegistry<P, Q> {
    type Dependency = Access;

    #[inline]
    fn closed(&self) -> bool {
        self.is_closed()
    }
}

impl<P: WaitPort<Q>, const Q: usize, A: AttemptLog> Watch<A> for WaitRegistry<P, Q> {
    #[inline]
    fn reads(&self, tx: &A) -> usize {
        tx.read_count()
    }

    #[inline]
    fn dependency(&self, tx: &A, initial: usize) -> Access {
        Access::reads(tx, initial, self.bucket_count())
    }

    #[inline]
    fn commit(&self, tx: A) -> Result<(), Fault> {
        let writes = Access::writes(&tx, self.bucket_count());
        tx.commit()?;
        // Commit consumed the attempt and released the STM resources.
        self.notify_writes(writes);
        Ok(())
    }

    #[inline]
    fn commit_read_only(&self, tx: A) -> Result<(), Fault> {
        if tx.write_count() == 0 {
            tx.commit_read_only()
        } else {
            // A stale hint must still deliver the final write set on success.
            self.commit(tx)
        }
    }
}

impl<H: Admission + ?Sized> Admission for &H {
    fn record_reads(&self) -> bool {
        H::record_reads(self)
    }
    type Dependency = H::Dependency;

    #[inline]
    fn closed(&self) -> bool {
        H::closed(self)
    }
}

impl<A: Attempt, H: Watch<A> + ?Sized> Watch<A> for &H {
    #[inline]
    fn reads(&self, tx: &A) -> usize {
        H::reads(self, tx)
    }

    #[inline]
    fn dependency(&self, tx: &A, initial: usize) -> Self::Dependency {
        H::dependency(self, tx, initial)
    }

    #[inline]
    fn commit(&self, tx: A) -> Result<(), Fault> {
        H::commit(self, tx)
    }

    #[inline]
    fn commit_read_only(&self, tx: A) -> Result<(), Fault> {
        H::commit_read_only(self, tx)
    }
}

/// An event-loop call is either complete or owns one live registration.
#[must_use = "dropping a pending call cancels its registration"]
pub enum WaitPoll<'a, P: WaitPort<Q>, const Q: usize, F, T> {
    Ready(WaitReport<T>),
    Pending(WaitPending<'a, P, Q, F, T>),
}

/// A suspended call retains the bound inputs and the exclusive context
/// borrow. Dropping it releases its slot without submitting another request.
#[must_use = "dropping a pending call cancels its registration"]
pub struct WaitPending<'a, P: WaitPort<Q>, const Q: usize, F, T> {
    registration: WaitHandle<'a, P, Q>,
    request: F,
    wait: WaitPolicy,
    report: WaitReport<T>,
}

impl<T: UserReport> WaitReport<T> {
    // Keep dependencies only if another complete request may be submitted.
    fn record(&mut self, request: Request<T>, wait: WaitPolicy) -> Option<Access> {
        let (attempts, conflicts) = request.report.counts();
        // At most 2^32 requests, each with at most 2^32 - 1 attempts.
        self.stats.attempts += u64::from(attempts);
        self.stats.conflicts += u64::from(conflicts);
        if self.last.is_some() {
            self.stats.resubmissions += 1;
        }
        self.last = Some(request.report);
        let dependency = request.retry?;
        self.stats.retries += 1;
        if dependency == Access::Empty {
            self.error = Some(WaitError::EmptyReadSet);
        } else if self.stats.resubmissions == wait.limit {
            self.error = Some(WaitError::ResubmissionLimit);
        }
        self.error.is_none().then_some(dependency)
    }

    fn stop(mut self, error: WaitError) -> Self {
        self.error = Some(error);
        self
    }
}

/// Start a generated request. The closure owns the binding and borrows
/// idle scratch between calls. Every returned request has finished cleanup.
pub fn poll<'a, P: WaitPort<Q>, const Q: usize, F: FnMut() -> Request<T>, T: UserReport>(
    registry: &'a WaitRegistry<P, Q>,
    wait: WaitPolicy,
    request: F,
) -> WaitPoll<'a, P, Q, F, T> {
    start(registry, wait, request, || registry.register(), None)
}

fn start<'a, P: WaitPort<Q>, const Q: usize, F: FnMut() -> Request<T>, T: UserReport>(
    registry: &'a WaitRegistry<P, Q>,
    wait: WaitPolicy,
    mut request: F,
    register: impl FnOnce() -> Result<WaitHandle<'a, P, Q>, WaitError>,
    defer: Option<&Waker>,
) -> WaitPoll<'a, P, Q, F, T> {
    let mut report = WaitReport {
        last: None,
        error: None,
        stats: WaitStats::default(),
    };
    if registry.closed() {
        return WaitPoll::Ready(report.stop(WaitError::Maintenance));
    }
    if report.record(request(), wait).is_none() {
        return WaitPoll::Ready(report);
    }
    let registration = match register() {
        Ok(handle) => handle,
        Err(error) => return WaitPoll::Ready(report.stop(error)),
    };
    WaitPending {
        registration,
        request,
        wait,
        report,
    }
    .recheck(defer)
}

impl<'a, P: WaitPort<Q>, const Q: usize, F: FnMut() -> Request<T>, T: UserReport>
    WaitPending<'a, P, Q, F, T>
{
    /// Borrow the current registration, for example to route a wake.
    pub fn registration(&self) -> &WaitHandle<'a, P, Q> {
        &self.registration
    }

    pub fn stats(&self) -> &WaitStats {
        &self.report.stats
    }

    /// Release the registration and return the last completed report.
    pub fn cancel(self) -> WaitReport<T> {
        let reason = self
            .registration
            .is_armed()
            .err()
            .unwrap_or(WaitError::Cancelled);
        self.report.stop(reason)
    }

    /// Check a wake. A spurious wake leaves the request budget untouched.
    pub fn resume(self) -> WaitPoll<'a, P, Q, F, T> {
        self.resume_inner(Ok(()), None)
    }

    fn resume_inner(
        mut self,
        wake: Result<(), WaitError>,
        defer: Option<&Waker>,
    ) -> WaitPoll<'a, P, Q, F, T> {
        let stats = &mut self.report.stats;
        increment(&mut stats.wakes, &mut stats.saturated);
        match wake.and_then(|()| self.registration.is_armed()) {
            Err(error) => WaitPoll::Ready(self.report.stop(error)),
            Ok(true) => {
                increment(&mut stats.spurious, &mut stats.saturated);
                self.suspend()
            }
            Ok(false) => match self.registration.rearm() {
                Err(error) => WaitPoll::Ready(self.report.stop(error)),
                Ok(()) => self.recheck(defer),
            },
        }
    }

    fn suspend(mut self) -> WaitPoll<'a, P, Q, F, T> {
        let stats = &mut self.report.stats;
        increment(&mut stats.suspensions, &mut stats.saturated);
        WaitPoll::Pending(self)
    }

    // Every entry follows a successful register or rearm, which checked
    // maintenance and interruption. Recheck even if the bit was just cleared.
    fn recheck(mut self, defer: Option<&Waker>) -> WaitPoll<'a, P, Q, F, T> {
        loop {
            let Some(reads) = self.report.record((self.request)(), self.wait) else {
                // A verified shortage can lead to growth and another request.
                // Check for interruption before dropping its registration.
                if self.report.error.is_none()
                    && self
                        .report
                        .last
                        .as_ref()
                        .and_then(UserReport::shortage)
                        .is_some()
                {
                    self.report.error = self.registration.is_armed().err();
                }
                return WaitPoll::Ready(self.report);
            };
            self.registration.publish(reads);
            match self.registration.is_armed() {
                Err(error) => return WaitPoll::Ready(self.report.stop(error)),
                Ok(true) => return self.suspend(),
                Ok(false) => {
                    if let Some(waker) = defer {
                        // One resubmission per Future poll. Keep the bit clear
                        // so the next poll recognizes the pending notification.
                        waker.wake_by_ref();
                        return self.suspend();
                    }
                    if let Err(error) = self.registration.rearm() {
                        return WaitPoll::Ready(self.report.stop(error));
                    }
                }
            }
        }
    }
}

/// Park only between complete requests, after the mandatory recheck.
/// The port may return spuriously or report an interruption directly.
pub fn run_wait<P: ParkPort<Q>, const Q: usize, F: FnMut() -> Request<T>, T: UserReport>(
    registry: &WaitRegistry<P, Q>,
    wait: WaitPolicy,
    request: F,
) -> WaitReport<T> {
    let mut next = poll(registry, wait, request);
    loop {
        match next {
            WaitPoll::Ready(report) => return report,
            WaitPoll::Pending(mut pending) => {
                let wake = pending.registration.park_if_armed();
                next = pending.resume_inner(wake, None);
            }
        }
    }
}

/// A lazy generated request. Retain only one binding, either unstarted or
/// suspended. Dropping the future drops any registration synchronously.
pub fn run_async<
    'a,
    P: WakerPort<Q>,
    const Q: usize,
    F: FnMut() -> Request<T> + 'a,
    T: UserReport + 'a,
>(
    registry: &'a WaitRegistry<P, Q>,
    wait: WaitPolicy,
    request: F,
) -> impl Future<Output = WaitReport<T>> + 'a {
    enum State<'a, P: WaitPort<Q>, const Q: usize, F, T> {
        Initial(F),
        Waiting(WaitPending<'a, P, Q, F, T>),
    }

    let mut state = Some(State::<P, Q, F, T>::Initial(request));
    poll_fn(move |cx| {
        let waker = cx.waker();
        let next = match state.take() {
            Some(State::Initial(request)) => start(
                registry,
                wait,
                request,
                || registry.register_waker(waker),
                Some(waker),
            ),
            Some(State::Waiting(mut pending)) => {
                pending.registration.register_waker(waker);
                pending.resume_inner(Ok(()), Some(waker))
            }
            None => panic!("condition wait polled after completion"),
        };
        match next {
            WaitPoll::Ready(report) => Poll::Ready(report),
            WaitPoll::Pending(pending) => {
                state = Some(State::Waiting(pending));
                Poll::Pending
            }
        }
    })
}

#[cfg(test)]
mod async_tests;
#[cfg(test)]
mod tests;

/// A condition registration whose recheck may itself await a delegated reply.
/// Keep the checking bit set until the executor has returned the actual reads.
#[doc(hidden)]
pub struct RetryWait<'a, P: WakerPort<Q>, const Q: usize> {
    registry: &'a WaitRegistry<P, Q>,
    handle: Option<WaitHandle<'a, P, Q>>,
}

impl<'a, P: WakerPort<Q>, const Q: usize> RetryWait<'a, P, Q> {
    pub fn new(registry: &'a WaitRegistry<P, Q>) -> Self {
        Self {
            registry,
            handle: None,
        }
    }

    /// Retire the condition registration before unrelated management work.
    pub fn finish(&mut self) -> Result<(), WaitError> {
        if let Some(handle) = self.handle.take() {
            handle.is_armed()?;
        }
        Ok(())
    }

    pub async fn recheck(
        &mut self,
        reads: Access,
        stats: &mut WaitStats,
        immediate: bool,
        poisoned: impl Fn() -> bool,
    ) -> Result<(), WaitError> {
        let mut first_poll = true;
        let registering = self.handle.is_none();
        poll_fn(|cx| {
            let first = core::mem::take(&mut first_poll);
            let waker = cx.waker();
            if first && registering {
                self.handle = Some(self.registry.register_waker(waker)?);
            }
            let handle = self
                .handle
                .as_mut()
                .expect("installed condition registration");
            if !first || !registering {
                // A delegated recheck may have migrated to another executor.
                handle.register_waker(waker);
            }
            if poisoned() {
                return Poll::Ready(Err(WaitError::Maintenance));
            }
            if !first {
                increment(&mut stats.wakes, &mut stats.saturated);
            } else if !registering {
                handle.publish(reads);
            }
            let armed = handle.is_armed()?;
            if registering {
                // A registration always requires one fresh request. Do not
                // rearm over a notification received during registration.
                if immediate || !first {
                    return Poll::Ready(Ok(()));
                }
            } else if !armed && !first {
                return Poll::Ready(handle.rearm());
            } else if !first {
                increment(&mut stats.spurious, &mut stats.saturated);
            }
            if registering || !armed {
                // The current poll already started a resubmission.
                waker.wake_by_ref();
            }
            increment(&mut stats.suspensions, &mut stats.saturated);
            Poll::Pending
        })
        .await
    }
}
