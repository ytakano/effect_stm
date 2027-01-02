//! Typed entry points for callers that supply their own scheduler ports.

use super::super::{Binding, Bound, LogGrowthError, LogLimits};
use super::*;
use crate::{Backend, delegation::Delegation};

impl<D: Program<R, W>, const R: usize, const W: usize> Context<D, R, W> {
    /// Current capacities, including inline storage.
    pub fn log_capacity(&self) -> (usize, usize) {
        D::capacity(&self.inner)
    }

    /// Retained heap bytes, including both logs and their block tables.
    pub fn allocated_bytes(&mut self) -> usize {
        D::B::log_bytes::<R, W>(D::scratch(&mut self.inner))
    }

    /// Free both logs' heap storage and discard any outstanding shortage.
    pub fn release_log_blocks(&mut self) {
        D::B::release_logs::<R, W>(D::scratch(&mut self.inner));
        self.shortage = None;
    }

    /// Expand the log exhausted by the last typed submission. Use one
    /// `LogStats` and one set of limits per logical call. After success,
    /// submit the same transaction and inputs again to use the new capacity.
    /// Keep entry limits fixed while retaining blocks. To change them,
    /// first call [`Self::release_log_blocks`] between logical calls.
    /// No attempt is started here or charged until the next submission.
    pub fn grow_log(
        &mut self,
        side: LogSide,
        limits: LogLimits,
        stats: &mut LogStats,
    ) -> Result<(), LogGrowthError> {
        if self.shortage != Some(side) {
            return Err(LogGrowthError::Contract);
        }
        super::super::expand::<D, R, W>(&mut self.inner, limits, side, stats)?;
        self.shortage = None;
        Ok(())
    }

    fn prepare<C: Bound<D, R, W>>(
        &mut self,
        db: &D,
        call: C,
    ) -> Result<(Prepared<D::Args>, u32, Capacity), Error> {
        let (packet, read_bound) = call.prepare(Binding(db))?.checked(db)?;
        self.shortage = None;
        let (reads, writes) = self.log_capacity();
        let cap = (
            reads.min(read_bound as usize),
            writes.min(packet.write_bound as usize),
        );
        Ok((packet, read_bound, cap))
    }

    fn decode<C: Bound<D, R, W>>(
        &mut self,
        request: Request<Report<D::Reply>>,
        read_bound: u32,
        write_bound: u32,
        stats: &mut LogStats,
    ) -> Request<Report<C::Output>> {
        let Report {
            result,
            attempts,
            conflicts,
            reasons,
            shortage,
        } = request.report;
        if attempts != 0
            && stats.resubmissions < stats.read_growths.saturating_add(stats.write_growths)
        {
            stats.resubmissions += 1;
        }
        stats.backend = D::B::ID;
        stats.attempts = stats.attempts.saturating_add(u128::from(attempts));
        stats.conflicts = stats.conflicts.saturating_add(u128::from(conflicts));
        for (count, extra) in stats.reasons.iter_mut().zip(reasons) {
            *count = count.saturating_add(u128::from(extra));
        }
        stats.allocated_bytes = self.allocated_bytes();
        stats.peak_bytes = stats.peak_bytes.max(stats.allocated_bytes);
        // A shortage at the verified bound is a contract violation. More
        // storage would leave the cap unchanged on the next submission.
        let (reads, writes) = self.log_capacity();
        self.shortage = match result {
            Err(Failure::Stm(Fault::ReadFull)) if attempts > 0 && reads < read_bound as usize => {
                Some(LogSide::Read)
            }
            Err(Failure::Stm(Fault::WriteFull))
                if attempts > 0 && writes < write_bound as usize =>
            {
                Some(LogSide::Write)
            }
            _ => None,
        };
        Request {
            report: Report {
                result: result.map(C::decode),
                attempts,
                conflicts,
                reasons,
                shortage,
            },
            retry: request.retry,
        }
    }
}

/// Submit a generated call once on a borrowed runtime. Use a fresh
/// `LogStats::default()` for each logical call. On log exhaustion, call
/// [`Context::grow_log`] on `worker.context_mut()` before resubmitting.
/// The runtime's policy bounds all attempts within this submission.
pub fn run_sync<D: Program<R, W>, C: Bound<D, R, W>, const R: usize, const W: usize>(
    worker: &mut RuntimeWorker<'_, &Adapter<D, R, W>, impl Delegation>,
    call: C,
    mode: LogDelegation,
    stats: &mut LogStats,
) -> Result<Request<Report<C::Output>>, Error> {
    let db = *worker.store();
    let (packet, read_bound, cap) = worker.context_mut().prepare(&db.0, call)?;
    let request = issue_sync(worker, packet, cap, mode, stats);
    Ok(worker
        .context_mut()
        .decode::<C>(request, read_bound, packet.write_bound, stats))
}

/// Submit once using an owned runtime's reply port. As with [`run_sync`],
/// growth and condition rechecks belong to the issuer. A dropped future
/// can leave an accepted request running. Never replay an unknown outcome.
pub async fn run_async<
    D: Program<R, W>,
    C: Bound<D, R, W>,
    P: WakerPort<Q>,
    const Q: usize,
    const R: usize,
    const W: usize,
>(
    worker: &mut AsyncWorker<'_, Adapter<D, R, W>, P, Q, impl Delegation>,
    call: C,
    mode: LogDelegation,
    stats: &mut LogStats,
) -> Result<Request<Report<C::Output>>, AsyncError> {
    let db = &worker.domain().store().0;
    let (packet, read_bound, cap) = worker
        .context_mut()
        .prepare(db, call)
        .map_err(|_| AsyncError::ForeignStore)?;
    let request = issue(worker, packet, cap, mode, stats).await?;
    Ok(worker
        .context_mut()
        .decode::<C>(request, read_bound, packet.write_bound, stats))
}
