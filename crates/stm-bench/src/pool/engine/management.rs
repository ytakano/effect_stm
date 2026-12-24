use super::*;
pub(super) fn prepare_trim<B: SegmentedBackend, M: SegmentedPolicy, const N: usize>(
    db: &Db<B, M, N>,
    op: Op,
    attempts: u32,
) -> Result<()>
where
    Db<B, M, N>: Driver<B>,
{
    let mut manager = Grow::<B>::new(
        stm::Policy::max_attempts(attempts)
            .unwrap()
            .with_instruction_budget(GROW_K),
    )
    .unwrap();
    let r = execute(
        db,
        &mut Cx::<B>::new(),
        0,
        Call::Request(0, op),
        attempts,
        None,
    );
    let shortage = r.result.expect_err("three segments full");
    let right = db
        .reserve(shortage, &mut manager)
        .result
        .map_err(|e| anyhow!("{e:?}"))?
        .context("missing reservation")?;
    let prepared = right.prepare(&mut manager).map_err(|e| anyhow!("{e:?}"))?;
    prepared
        .publish(&mut manager)
        .result
        .map_err(|e| anyhow!("{e:?}"))
}

const PEEK_LIMIT: u32 = 1_000_000;
const RECLAIM_LIMIT: u32 = 1024;
#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Reader {
    success: u32,
    failed: u32,
    attempts: u32,
    new_id_reads: u32,
    interval_ns: [i64; 2],
    overlap: bool,
    capped: bool,
}

#[derive(Default)]
struct Window {
    start: OnceLock<Instant>,
    stop: AtomicBool,
}

fn read<B: SegmentedBackend>(
    db: &impl Driver<B>,
    worker: usize,
    attempts: u32,
    window: &Window,
    ready: mpsc::Sender<()>,
    op: Op,
) -> Result<(Reader, (Instant, Instant))> {
    let mut candidate = None;
    let mut reader = Reader::default();
    let mut cx = Cx::<B>::new();
    for i in 0..PEEK_LIMIT {
        if window.stop.load(SeqCst) {
            break;
        }
        let begin = Instant::now();
        let r = execute(db, &mut cx, worker, Call::Peek, attempts, None);
        let end = Instant::now();
        if i == 0 {
            ready.send(())?;
        }
        reader.attempts += r.attempts;
        match r.result {
            Ok(191) if reader.new_id_reads == 0 => reader.success += 1,
            Ok(id) if op == Op::Push(id) => {
                reader.success += 1;
                reader.new_id_reads += 1;
            }
            Err(SegmentedError::Stm(stm::Error::RetryLimit { .. })) => reader.failed += 1,
            other => bail!("unexpected peek {other:?}"),
        }
        // Keep the last interval preceding publication of the start time,
        // then the first interval extending past it. Later calls cannot
        // overlap if this candidate already begins after the manager exits.
        if candidate
            .is_none_or(|(_, prior_end)| window.start.get().is_none_or(|start| prior_end <= *start))
        {
            candidate = Some((begin, end));
        }
    }
    reader.capped = reader.success + reader.failed == PEEK_LIMIT;
    Ok((reader, candidate.context("reader never started")?))
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Success,
    Exhausted,
    RetryLimit,
    Allocation,
    Removed,
    Retired,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Phase {
    status: Status,
    ns: u64,
    attempts: u32,
    conflicts: u32,
    commit_ns: Option<u64>,
    switch_ns: Option<u64>,
    diagnostic: Option<Vec<diagnostic::Attempt>>,
}
impl Phase {
    fn new(
        origin: Instant,
        t: Instant,
        end: Instant,
        status: Status,
        attempts: u32,
        conflicts: u32,
    ) -> Self {
        #[cfg(feature = "diagnostic")]
        let (commit_ns, switch_ns) = {
            let times = stm_host::take_pool_timestamps();
            (
                times.commit.map(|v| ns(origin, v)),
                times.switch.map(|v| ns(origin, v)),
            )
        };
        #[cfg(not(feature = "diagnostic"))]
        let (commit_ns, switch_ns) = {
            let _ = origin;
            (None, None)
        };
        Self {
            status,
            ns: ns(t, end),
            attempts,
            conflicts,
            commit_ns,
            switch_ns,
            diagnostic: None,
        }
    }
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Phases {
    initial: Option<Phase>,
    reserve: Option<Phase>,
    prepare: Option<Phase>,
    publish: Option<Phase>,
    resubmit: Option<Phase>,
    cancel: Option<Phase>,
    trim: Option<Phase>,
    window_ns: u64,
    release_ns: Option<u64>,
    wait_ns: Option<u64>,
    retired_bytes: u64,
    reclaims: u32,
    cleanup_cancel: bool,
    cleanup_reclaim: bool,
    readers: Vec<Reader>,
    overlap: bool,
}
macro_rules! observe {
    ($cx:expr,$report:expr,$push:expr) => {{
        #[cfg(feature = "diagnostic")]
        diagnostic::end($cx.take_counters(), $report.attempts, $push)?;
    }};
}
fn user(r: &Report, op: Op) -> Result<Status> {
    match r.result {
        Ok(id) if op == Op::Push(id) => Ok(Status::Success),
        Err(SegmentedError::PoolExhausted { required: 1, .. }) => Ok(Status::Exhausted),
        Err(SegmentedError::Stm(stm::Error::RetryLimit { .. })) => Ok(Status::RetryLimit),
        _ => bail!("unexpected push {r:?}"),
    }
}
fn failure(e: GrowthError) -> Result<Status> {
    match e {
        GrowthError::Stm(stm::Error::RetryLimit { .. }) => Ok(Status::RetryLimit),
        _ => bail!("unexpected management failure {e:?}"),
    }
}
struct Run<'a> {
    phases: Phases,
    ready: &'a Window,
    attempts: u32,
    elapsed: u64,
}
impl Run<'_> {
    fn start(&self) -> Instant {
        let start = Instant::now();
        self.ready.start.set(start).unwrap();
        start
    }

    fn grow<'a, B: SegmentedBackend, M: SegmentedPolicy, const N: usize>(
        &mut self,
        db: &'a Db<B, M, N>,
        manager: &mut Grow<B>,
        op: Op,
    ) -> Result<Option<stm_host::Cancellation<'a, Db<B, M, N>>>>
    where
        Db<B, M, N>: Driver<B>,
    {
        let mut cx = Cx::<B>::new();
        let start = self.start();
        let r = execute(db, &mut cx, 0, Call::Request(0, op), self.attempts, None);
        let end = Instant::now();
        self.elapsed = ns(start, end);
        observe!(cx, r, true);
        self.phases.initial = Some(Phase::new(
            start,
            start,
            end,
            user(&r, op)?,
            r.attempts,
            r.conflicts,
        ));
        let Err(shortage @ SegmentedError::PoolExhausted { .. }) = r.result else {
            return Ok(None);
        };
        let t = Instant::now();
        let r = db.reserve(shortage, manager);
        let end = Instant::now();
        self.elapsed = ns(start, end);
        observe!(manager, r, false);
        let status = match &r.result {
            Ok(Some(_)) => Status::Success,
            Ok(None) => bail!("no shortage"),
            Err(e) => failure(*e)?,
        };
        self.phases.reserve = Some(Phase::new(start, t, end, status, r.attempts, r.conflicts));
        let Ok(Some(right)) = r.result else {
            return Ok(None);
        };
        let t = Instant::now();
        let r = right.prepare(manager);
        let end = Instant::now();
        self.elapsed = ns(start, end);
        let prepared = match r {
            Ok(p) => {
                self.phases.prepare = Some(Phase::new(start, t, end, Status::Success, 0, 0));
                p
            }
            Err(cancel) => {
                ensure!(
                    cancel.cause == stm_host::CancelCause::Allocation,
                    "initialization mismatch"
                );
                observe!(manager, cancel, false);
                self.phases.prepare = Some(Phase::new(
                    start,
                    t,
                    end,
                    Status::Allocation,
                    cancel.attempts,
                    cancel.conflicts,
                ));
                return Ok(cancel.result.err().map(|e| e.pending));
            }
        };
        let t = Instant::now();
        let r = prepared.publish(manager);
        let end = Instant::now();
        self.elapsed = ns(start, end);
        observe!(manager, r, false);
        let status = match &r.result {
            Ok(()) => Status::Success,
            Err(e) => failure(e.error)?,
        };
        self.phases.publish = Some(Phase::new(start, t, end, status, r.attempts, r.conflicts));
        if let Err(e) = r.result {
            let t = Instant::now();
            let cancel = e.prepared.cancel(manager);
            let end = Instant::now();
            self.elapsed = ns(start, end);
            observe!(manager, cancel, false);
            let status = match &cancel.result {
                Ok(()) => Status::Success,
                Err(e) => failure(e.error)?,
            };
            self.phases.cancel = Some(Phase::new(
                start,
                t,
                end,
                status,
                cancel.attempts,
                cancel.conflicts,
            ));
            return Ok(cancel.result.err().map(|e| e.pending));
        }
        let t = Instant::now();
        let r = execute(db, &mut cx, 0, Call::Request(0, op), self.attempts, None);
        let end = Instant::now();
        self.elapsed = ns(start, end);
        observe!(cx, r, true);
        self.phases.resubmit = Some(Phase::new(
            start,
            t,
            end,
            user(&r, op)?,
            r.attempts,
            r.conflicts,
        ));
        Ok(None)
    }
    fn trim<B: SegmentedBackend, M: SegmentedPolicy, const N: usize>(
        &mut self,
        db: &Db<B, M, N>,
        manager: &mut Trim<B>,
    ) -> Result<()> {
        let start = self.start();
        let report = db.try_trim(manager, stm_host::Spare::None);
        let response = Instant::now();
        self.elapsed = ns(start, response);
        observe!(manager, report, false);
        let status = match report.result {
            Ok(TrimOutcome::Removed { id: 3, .. }) => Status::Removed,
            Ok(TrimOutcome::Retired { id: 3, bytes }) => {
                self.phases.retired_bytes = bytes;
                Status::Retired
            }
            Err(e) => failure(e)?,
            _ => bail!("unexpected trim {report:?}"),
        };
        let mut release = if status == Status::Removed {
            Some(response)
        } else {
            None
        };
        if status == Status::Retired {
            for i in 1..=RECLAIM_LIMIT {
                self.phases.reclaims = i;
                match db.try_reclaim() {
                    Ok(Some(TrimOutcome::Removed { id: 3, bytes }))
                        if bytes == self.phases.retired_bytes =>
                    {
                        release = Some(Instant::now());
                        break;
                    }
                    Err(GrowthError::InProgress) => {}
                    other => bail!("unexpected reclaim {other:?}"),
                }
            }
            self.phases.cleanup_reclaim = release.is_none();
            self.phases.window_ns = ns(start, release.unwrap_or_else(Instant::now));
        }
        #[cfg(feature = "diagnostic")]
        let (commit_ns, switch_ns) = {
            let times = stm_host::take_pool_timestamps();
            ensure!(
                release.is_some() == times.release.is_some(),
                "invalid release timestamp"
            );
            release = times.release;
            (
                times.commit.map(|t| ns(start, t)),
                times.switch.map(|t| ns(start, t)),
            )
        };
        #[cfg(not(feature = "diagnostic"))]
        let (commit_ns, switch_ns) = (None, None);
        self.phases.trim = Some(Phase {
            status,
            ns: self.elapsed,
            attempts: report.attempts,
            conflicts: report.conflicts,
            commit_ns,
            switch_ns,
            diagnostic: None,
        });
        self.phases.release_ns = release.map(|t| ns(start, t));
        self.phases.wait_ns = release.map(|t| ns(response, t));
        Ok(())
    }
}

pub(super) fn measure<B: SegmentedBackend, M: SegmentedPolicy + Send + Sync, const N: usize>(
    job: Job<'_>,
    db: &Db<B, M, N>,
    op: Op,
) -> Result<Sample>
where
    Db<B, M, N>: Driver<B>,
{
    let c = &job.group.condition;
    let policy = stm::Policy::max_attempts(c.attempts).unwrap();
    let mut grow = Grow::<B>::new(policy.with_instruction_budget(GROW_K)).unwrap();
    let mut trim =
        Db::<B, M, N>::trim_manager::<532, 261>(policy.with_instruction_budget(TRIM_K), 4)
            .map_err(|e| anyhow!("{e:?}"))?;
    let window = Window::default();
    let mut run = Run {
        phases: Phases::default(),
        ready: &window,
        attempts: c.attempts,
        elapsed: 0,
    };
    let (ready, wait) = mpsc::channel();
    #[cfg(feature = "diagnostic")]
    {
        stm_host::take_pool_timestamps();
        diagnostic::begin(0, layout(job.policy), 5 * c.attempts as usize);
    }
    let pending = thread::scope(|scope| -> Result<_> {
        let mut handles = Vec::new();
        for (i, &cpu) in job.cpus.iter().enumerate().skip(1) {
            let ready = ready.clone();
            let window = &window;
            handles.push(thread::Builder::new().stack_size(STACK).spawn_scoped(
                scope,
                move || {
                    pin(cpu)?;
                    read(db, i, c.attempts, window, ready, op)
                },
            )?);
        }
        drop(ready);
        for _ in 0..handles.len() {
            wait.recv()?;
        }
        let pending = match c.kind {
            Kind::Grow => run.grow(db, &mut grow, op),
            Kind::Trim => run.trim(db, &mut trim).map(|_| None),
            Kind::Steady => unreachable!(),
        };
        window.stop.store(true, SeqCst);
        let start = *window.start.get().context("manager start")?;
        let p = &mut run.phases;
        p.window_ns = p.window_ns.max(run.elapsed);
        for handle in handles {
            let (mut r, (begin, end)) = handle.join().map_err(|_| anyhow!("reader panic"))??;
            let offset = |t| ns(start, t) as i64 - ns(t, start) as i64;
            r.interval_ns = [offset(begin), offset(end)];
            r.overlap = intersects(r.interval_ns, p.window_ns);
            p.readers.push(r);
        }
        pending
    })?;
    let p = &mut run.phases;
    #[cfg(feature = "diagnostic")]
    {
        let mut records = diagnostic::take().into_iter();
        for phase in [
            &mut p.initial,
            &mut p.reserve,
            &mut p.prepare,
            &mut p.publish,
            &mut p.cancel,
            &mut p.resubmit,
            &mut p.trim,
        ]
        .into_iter()
        .flatten()
        {
            phase.diagnostic = Some(records.by_ref().take(phase.attempts as usize).collect());
        }
        ensure!(records.len() == 0, "extra management attempts");
    }
    if let Some(right) = pending {
        ensure!(
            right.resume(&mut grow).result.is_ok(),
            "cleanup cancel failed"
        );
        p.cleanup_cancel = true;
    }
    if p.cleanup_reclaim {
        ensure!(
            matches!(
                db.try_reclaim(),
                Ok(Some(TrimOutcome::Removed { id: 3, .. }))
            ),
            "cleanup reclaim failed"
        );
    }
    p.overlap = overlap(&p.readers);
    let trimmed = p
        .trim
        .as_ref()
        .is_some_and(|t| matches!(t.status, Status::Removed | Status::Retired));
    let success = trimmed
        || p.resubmit
            .as_ref()
            .is_some_and(|t| t.status == Status::Success);
    Ok(Sample {
        success,
        ns: run.elapsed,
        released: trimmed.then_some(!p.cleanup_reclaim),
        phases: json!(p),
        state: Value::Null,
    })
}

fn intersects([begin, end]: [i64; 2], window_ns: u64) -> bool {
    begin < end && end > 0 && i128::from(begin) < i128::from(window_ns)
}
fn overlap(readers: &[Reader]) -> bool {
    !readers.is_empty() && readers.iter().all(|r| r.overlap && !r.capped)
}

fn check_timing(job: Job<'_>, p: &Phases, s: &Sample) -> Result<()> {
    let c = &job.group.condition;
    let diag = job.group.mode == Mode::Diagnostic;
    ensure!(
        p.readers.len() == c.readers
            && p.overlap == overlap(&p.readers)
            && if p.reclaims == 0 {
                p.window_ns == s.ns
            } else {
                p.window_ns >= p.release_ns.unwrap_or(s.ns)
            },
        "reader count or overlap"
    );
    for r in &p.readers {
        let count = r
            .success
            .checked_add(r.failed)
            .context("peek count overflow")?;
        ensure!(
            (1..=PEEK_LIMIT).contains(&count)
                && r.new_id_reads <= r.success
                && (r.new_id_reads == 0 || (c.kind == Kind::Grow && s.success))
                && r.interval_ns[0] <= r.interval_ns[1]
                && r.overlap == intersects(r.interval_ns, p.window_ns)
                && (!r.overlap || count >= 2)
                && r.capped == (count == PEEK_LIMIT)
                && (r.success + r.failed * c.attempts..=count * c.attempts).contains(&r.attempts),
            "reader outcomes"
        );
    }
    let mut time = 0u128;
    let mut last_commit = 0;
    for (phase, management, switch, prep) in [
        (&p.initial, false, false, false),
        (&p.reserve, true, false, false),
        (&p.prepare, true, false, true),
        (&p.publish, true, true, false),
        (&p.cancel, true, false, false),
        (&p.resubmit, false, false, false),
        (&p.trim, true, true, false),
    ] {
        let Some(v) = phase else { continue };
        time += u128::from(v.ns);

        let allocation_cancel = prep && v.status == Status::Allocation;
        let tx = !prep || allocation_cancel;
        let limit = v.status == Status::RetryLimit || (allocation_cancel && p.cleanup_cancel);
        let committed = tx && !limit && v.status != Status::Exhausted;
        ensure!(
            (if tx { 1 } else { 0 }..=c.attempts).contains(&v.attempts)
                && (tx || v.attempts == 0)
                && (!limit || v.attempts == c.attempts)
                && v.conflicts == v.attempts - u32::from(tx && !limit),
            "management phase counts"
        );
        ensure!(
            v.diagnostic.is_some() == diag
                && v.commit_ns.is_some() == (diag && management && committed)
                && v.switch_ns.is_some() == (diag && switch && committed),
            "unexpected management observations"
        );
        if let Some(stamp) = v.commit_ns {
            ensure!((last_commit..=s.ns).contains(&stamp), "commit time");
            last_commit = v.switch_ns.unwrap_or(stamp);
            ensure!((stamp..=s.ns).contains(&last_commit), "publication time");
        }
        if let Some(records) = &v.diagnostic {
            ensure!(
                records.len() == v.attempts as usize,
                "missing management diagnostic attempts"
            );
            for (i, a) in records.iter().enumerate() {
                ensure!(
                    a.committed == (committed && i + 1 == records.len())
                        && a.conflict.is_some() == (i < v.conflicts as usize),
                    "management attempt outcome"
                );
            }
        }
    }
    ensure!(
        time <= u128::from(s.ns),
        "management phases exceed total latency"
    );
    Ok(())
}

fn check_grow(p: &Phases, s: &Sample) -> Result<(usize, u32)> {
    use Status::*;
    let initial = p.initial.as_ref().context("initial push missing")?;
    let ok = |phase: &Option<Phase>| phase.as_ref().is_some_and(|v| v.status == Success);
    ensure!(
        matches!(initial.status, RetryLimit | Exhausted)
            && p.reserve.is_some() == (initial.status == Exhausted)
            && p.prepare.is_some() == ok(&p.reserve)
            && p.publish.is_some() == ok(&p.prepare)
            && p.resubmit.is_some() == ok(&p.publish)
            && p.cancel.is_some() == (p.publish.is_some() && !ok(&p.publish))
            && p.trim.is_none()
            && s.success == ok(&p.resubmit),
        "growth state machine"
    );
    for phase in [&p.reserve, &p.publish, &p.cancel, &p.resubmit]
        .into_iter()
        .flatten()
    {
        ensure!(
            matches!(phase.status, Success | RetryLimit),
            "growth terminal"
        );
    }
    if let Some(prepare) = &p.prepare {
        ensure!(
            matches!(prepare.status, Success | Allocation),
            "prepare terminal"
        );
    }
    let pending = p.cancel.as_ref().is_some_and(|v| v.status == RetryLimit)
        || p.prepare
            .as_ref()
            .is_some_and(|v| v.status == Allocation && v.attempts == v.conflicts);
    ensure!(
        p.cleanup_cancel == pending
            && !p.cleanup_reclaim
            && p.reclaims == 0
            && p.retired_bytes == 0
            && s.released.is_none()
            && p.release_ns.is_none()
            && p.wait_ns.is_none(),
        "unexpected growth cleanup"
    );
    Ok((3 + usize::from(ok(&p.publish)), u32::from(ok(&p.reserve))))
}

fn check_trim(p: &Phases, s: &Sample, segment_bytes: u64) -> Result<(usize, u32)> {
    use Status::*;
    let trim = p.trim.as_ref().context("trim missing")?;
    ensure!(
        [
            &p.initial,
            &p.reserve,
            &p.prepare,
            &p.publish,
            &p.cancel,
            &p.resubmit
        ]
        .iter()
        .all(|v| v.is_none())
            && matches!(trim.status, RetryLimit | Retired | Removed)
            && s.success == (trim.status != RetryLimit)
            && s.ns == trim.ns
            && !p.cleanup_cancel,
        "trim state machine"
    );
    let retired = trim.status == Retired;
    ensure!(
        p.retired_bytes == if retired { segment_bytes } else { 0 }
            && (if retired {
                (1..=RECLAIM_LIMIT).contains(&p.reclaims)
            } else {
                p.reclaims == 0
            })
            && (!p.cleanup_reclaim || p.reclaims == RECLAIM_LIMIT)
            && s.released == s.success.then_some(!p.cleanup_reclaim)
            && p.release_ns.is_some() == (s.released == Some(true))
            && p.wait_ns == p.release_ns.map(|r| r.saturating_sub(s.ns)),
        "invalid retirement measurements"
    );
    if let Some(r) = p.release_ns {
        ensure!(
            if retired {
                r >= s.ns
            } else {
                r <= s.ns && r >= trim.switch_ns.unwrap_or(0)
            },
            "invalid release time"
        );
    }
    Ok((4 - usize::from(s.success), 1))
}

pub(super) fn verify(job: Job<'_>, row: &Row) -> Result<()> {
    image::initial(job, &row.state)?;
    let c = &job.group.condition;
    ensure!(
        row.workers.is_empty() && row.samples.len() == c.samples,
        "management count"
    );
    let mut total = 0u128;
    let segment_bytes = row.resources["delta"]
        .as_u64()
        .context("missing growth cost")?
        - 256;
    for (s, &op) in row.samples.iter().zip(&job.inputs[0]) {
        let p = Phases::deserialize(&s.phases)?;
        let Op::Push(id) = op else {
            bail!("management needs push")
        };
        let mut stacks = image::stacks(c);
        let added = usize::from(c.kind == Kind::Grow && s.success);
        let (k, epoch) = if c.kind == Kind::Grow {
            if s.success {
                stacks[0].push(id);
            }
            check_grow(&p, s)?
        } else {
            check_trim(&p, s, segment_bytes)?
        };
        check_timing(job, &p, s)?;
        let words = image::terminal(job, &s.state, &stacks, k, added)?;
        let used = row.resources["bytes_by_segments"][k]
            .as_u64()
            .context("missing store budget")?
            + u64::from(c.kind == Kind::Trim && s.success) * 256;
        let generation = words[header::TABLE_GENERATION];
        let expected_generation = if c.kind == Kind::Trim {
            if s.success { 2..=1 + c.attempts } else { 1..=1 }
        } else if k == 4 {
            1..=c.attempts
        } else {
            0..=0
        };
        ensure!(
            words[header::EPOCH] == epoch
                && expected_generation.contains(&generation)
                && u64::from(words[header::USED_BYTES]) == used,
            "management header"
        );
        total += u128::from(s.ns);
    }
    ensure!(total == u128::from(row.elapsed_ns), "management total");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_interval_must_intersect_the_measured_window() {
        // A reader can be descheduled between the stop flag and the call.
        for interval in [[-9, -1], [-2, 0], [40, 45], [41, 45]] {
            assert!(!intersects(interval, 40));
        }
        for interval in [[-9, 1], [1, 2], [-20, 50], [39, 44]] {
            assert!(intersects(interval, 40));
        }
    }

    #[test]
    fn replay_rejects_missing_phases_and_corrupt_images() {
        use super::super::super::POLICIES;
        for kind in [Kind::Grow, Kind::Trim] {
            let group = Group {
                condition: Condition {
                    kind,
                    initial_free: if kind == Kind::Grow { 0 } else { 64 },
                    requests: vec![],
                    readers: 0,
                    samples: 1,
                    attempts: 1,
                },
                mode: if cfg!(feature = "diagnostic") {
                    Mode::Diagnostic
                } else {
                    Mode::Latency
                },
                seed: 101,
                backend: "global-try".into(),
                writer_id_bits: None,
                policies: POLICIES,
                input_hash: String::new(),
            };
            let inputs = vec![vec![Op::Push(1000)]];
            let job = Job {
                group: &group,
                policy: Policy::WorkerFreeList,
                inputs: &inputs,
                cpus: &[],
            };
            let mut row = dispatch(job, true, None).unwrap();
            let check = |row: &Row| super::super::verify(&group, job.policy, &inputs, row);
            check(&row).unwrap();
            let mut copy = row.clone();
            copy.state["initial"][header::USED_BYTES] = json!(1);
            assert!(check(&copy).is_err());
            let mut copy = row.clone();
            copy.samples[0].state[header::ROOT] = json!(0);
            assert!(check(&copy).is_err());
            let key = if kind == Kind::Grow {
                "publish"
            } else {
                "trim"
            };
            row.samples[0].phases[key] = Value::Null;
            assert!(check(&row).is_err());
        }
    }
}
