//! Shared fixed-trace replay. Addresses and transaction boundaries come from
//! the capture, but values are synthetic and cannot steer the control flow.
#![forbid(unsafe_code)]

use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    sync::{Condvar, Mutex, OnceLock},
    thread,
    time::Instant,
};
use stm_backends::TrialSs;
use stm_bench_clock::{
    Calibration, Monitor, Trace as ClockTrace, check_cores, check_traces, raw_ns,
};
use stm_spi::{Attempt, AttemptOutcome, Backend, Fault};

const N: usize = 1 << 19;
const R: usize = 1024;
const W: usize = 256;
const MAX_BYTES: usize = 256 << 20;
const ATTEMPTS: u32 = 8;
const RESUBMITS: u32 = 16_384;

const WRITE: u32 = 1 << 31;
// Two in-memory flags for checking reads in the initial, concurrent lap.
const MUST_BE_TAG: u32 = 1 << 30;
const MUST_BE_ZERO: u32 = 1 << 29;

#[derive(Clone, Copy)]
struct Op(u32);

impl Op {
    fn slot(self) -> usize {
        (self.0 & !(WRITE | MUST_BE_TAG | MUST_BE_ZERO)) as usize
    }

    fn tag(self) -> u32 {
        self.slot() as u32 + 1
    }

    fn check(self, value: u32) -> Result<(), Fault> {
        if (value == 0 && self.0 & MUST_BE_TAG == 0)
            || (value == self.tag() && self.0 & MUST_BE_ZERO == 0)
        {
            Ok(())
        } else {
            Err(Fault::Aborted(self.slot() as u32))
        }
    }
}

struct Transaction {
    site: u32,
    ops: Vec<Op>,
}

struct Work {
    phases: Vec<Vec<Transaction>>,
    checksum: u64,
    count: usize,
}

struct Trace {
    work: Vec<Work>,
    expected: Vec<u32>,
}

fn parse(bytes: &[u8], rounds: usize) -> Result<Trace, String> {
    let (words, tail) = bytes.as_chunks::<4>();
    if bytes.len() > MAX_BYTES || !tail.is_empty() || !bytes.starts_with(b"SGR1") {
        return Err("invalid SGR1 file".into());
    }
    let mut words = words[1..].iter().copied().map(u32::from_le_bytes);
    let [workers, phases, slots, count] =
        std::array::from_fn(|_| words.next().unwrap_or_default() as usize);
    if !(1..=7).contains(&workers)
        || !(1..=2).contains(&phases)
        || !(1..=N).contains(&slots)
        || !(1..=2_000_000).contains(&count)
        || count > words.len() / 4
        || !(1..=1_000_000).contains(&rounds)
        || rounds > 25_000_000 / count
    {
        return Err("invalid trace dimensions or rounds".into());
    }
    let mut work: Vec<_> = (0..workers)
        .map(|_| Work {
            phases: (0..phases).map(|_| Vec::new()).collect(),
            checksum: 0,
            count: 0,
        })
        .collect();
    let mut expected = vec![0; slots];
    // Generation numbers count distinct log entries without clearing N slots per transaction.
    let mut seen = vec![(0, 0); slots];
    let mut writers = vec![[0u8; 2]; slots];
    let mut last_phase = vec![0; workers];
    for id in 1..=count as u32 {
        let phase = words.next().ok_or("missing phase")? as usize;
        let worker = words.next().ok_or("missing worker")? as usize;
        let site = words.next().ok_or("missing site")?;
        let len = words.next().ok_or("missing length")? as usize;
        if worker >= workers
            || phase >= phases
            || phase < last_phase[worker]
            || len > 65_536
            || len > words.len()
        {
            return Err(format!("invalid transaction {id}"));
        }
        last_phase[worker] = phase;
        let mut ops = Vec::with_capacity(len);
        let (mut reads, mut writes) = (0, 0);
        for raw in words.by_ref().take(len) {
            let slot = (raw & !WRITE) as usize;
            let (read, written) = seen.get_mut(slot).ok_or("slot out of bounds")?;
            let op = Op(raw);
            if raw & WRITE != 0 {
                if *written != id {
                    writes += 1;
                    *written = id;
                }
                expected[slot] = op.tag();
                writers[slot][phase] |= 1 << worker;
            } else if *written != id && *read != id {
                reads += 1;
                *read = id;
            }
            if reads > R || writes > W {
                return Err(format!(
                    "log capacity exceeded at transaction {id}, site {site}"
                ));
            }
            ops.push(op);
        }
        work[worker].phases[phase].push(Transaction { site, ops });
        work[worker].count += 1;
    }
    if words.next().is_some() {
        return Err("trailing data".into());
    }
    // Once every write has run, the state and all read results are independent of scheduling.
    let mut prior = vec![0u8; slots];
    for (id, worker) in work.iter_mut().enumerate() {
        if worker.count == 0 {
            return Err("worker without transactions".into());
        }
        let me = 1u8 << id;
        for (phase, transactions) in worker.phases.iter_mut().enumerate() {
            for op in transactions.iter_mut().flat_map(|tx| &mut tx.ops) {
                let slot = op.slot();
                if op.0 & WRITE != 0 {
                    prior[slot] |= me;
                    continue;
                }
                // Only another worker in this phase can race a first write.
                // Earlier phases and this worker's preceding writes are visible.
                if prior[slot] & me != 0 || (phase == 1 && writers[slot][0] != 0) {
                    op.0 |= MUST_BE_TAG;
                } else if writers[slot][phase] & !me == 0 {
                    op.0 |= MUST_BE_ZERO;
                }
                worker.checksum += u64::from(expected[slot]);
            }
        }
    }
    Ok(Trace { work, expected })
}

#[derive(Default)]
struct Counts {
    successful: u64,
    attempts: u64,
    conflicts: u64,
    limits: u64,
    checksum: u64,
}

trait Engine: Sync + Sized {
    type Scratch;
    fn new(values: &[u32]) -> Self;
    fn check(self, expected: &[u32]) -> bool;
    fn scratch() -> Self::Scratch;

    // A returned conflict means that the entire eight-attempt call hit its limit.
    fn call<const CHECK: bool>(
        &self,
        scratch: &mut Self::Scratch,
        ops: &[Op],
        counts: &mut Counts,
    ) -> Result<u64, Fault>;
}

// The checked warmup saves each changed slot once. All subsequent writes to
// that slot in the transaction use the same tag. The timed loop has no undo log.
impl Engine for Mutex<Vec<u32>> {
    type Scratch = ();
    fn new(values: &[u32]) -> Self {
        Mutex::new(values.to_vec())
    }
    fn check(self, expected: &[u32]) -> bool {
        self.into_inner().is_ok_and(|cells| cells == expected)
    }
    fn scratch() {}
    fn call<const CHECK: bool>(
        &self,
        _: &mut (),
        ops: &[Op],
        _: &mut Counts,
    ) -> Result<u64, Fault> {
        let mut cells = self.lock().map_err(|_| Fault::Aborted(u32::MAX))?;
        let mut sum = 0;
        let mut undo = [(0, 0); W];
        let mut changed = 0;
        for &op in ops {
            if op.0 & WRITE != 0 {
                if CHECK && cells[op.slot()] != op.tag() {
                    // The parser bounds distinct writes before acquiring the lock.
                    undo[changed] = (op.slot(), cells[op.slot()]);
                    changed += 1;
                }
                cells[op.slot()] = op.tag();
            } else {
                let value = cells[op.slot()];
                if CHECK && let Err(fault) = op.check(value) {
                    for &(slot, old) in &undo[..changed] {
                        cells[slot] = old;
                    }
                    return Err(fault);
                }
                sum += u64::from(value);
            }
        }
        Ok(sum)
    }
}

struct Stm<B: Backend, const SIZE: usize>(B::Store<SIZE>);

fn body<const CHECK: bool>(tx: &mut impl Attempt, ops: &[Op]) -> Result<u64, Fault> {
    let mut sum = 0;
    for &op in ops {
        if op.0 & WRITE != 0 {
            tx.write(op.slot(), op.tag())?;
        } else {
            let value = tx.read(op.slot())?;
            if CHECK {
                op.check(value)?;
            }
            sum += u64::from(value);
        }
    }
    Ok(sum)
}

impl<B: Backend, const SIZE: usize> Engine for Stm<B, SIZE> {
    type Scratch = B::Scratch<R, W>;

    fn new(values: &[u32]) -> Self {
        let mut initial = [0; SIZE];
        initial[..values.len()].copy_from_slice(values);
        Self(B::init(initial))
    }

    fn check(self, expected: &[u32]) -> bool {
        let cells = B::into_values(self.0);
        &cells[..expected.len()] == expected && cells[expected.len()..].iter().all(|&v| v == 0)
    }

    fn scratch() -> Self::Scratch {
        B::scratch()
    }

    fn call<const CHECK: bool>(
        &self,
        scratch: &mut Self::Scratch,
        ops: &[Op],
        counts: &mut Counts,
    ) -> Result<u64, Fault> {
        // Keep the SPI completion and retry hooks in the same order as finish_with_backoff.
        for attempt in 1..=ATTEMPTS {
            counts.attempts += 1;
            let outcome = match B::begin(&self.0, scratch) {
                Ok(mut tx) => match body::<CHECK>(&mut tx, ops) {
                    Ok(sum) => tx.commit().map(|()| sum),
                    Err(fault) => {
                        tx.abort();
                        Err(fault)
                    }
                },
                Err(fault) => Err(fault),
            };
            match outcome {
                Ok(_) => B::record_attempt(scratch, AttemptOutcome::Committed),
                Err(Fault::Conflict(reason)) => {
                    counts.conflicts += 1;
                    B::record_attempt(scratch, AttemptOutcome::Conflict(reason));
                    if attempt < ATTEMPTS {
                        B::retry_backoff(scratch, reason, attempt);
                        continue;
                    }
                }
                Err(_) => B::record_attempt(scratch, AttemptOutcome::Aborted),
            }
            return outcome;
        }
        unreachable!()
    }
}

// STAMP-style exponential delay with SplitMix64 jitter, outside call latency.
fn backoff(worker: usize, calls: u64, retry: u32) {
    let mut z = ((worker as u64) << 32 ^ calls).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let spins = 1 << retry.min(10);
    for _ in 0..spins + ((z ^ (z >> 31)) & (spins - 1)) {
        std::hint::spin_loop();
    }
}

// A failed spawn, affinity error, worker panic or replay error must release
// peers already at the next phase. None is a permanently broken barrier.
struct Gate {
    workers: usize,
    state: Mutex<Option<(usize, usize)>>,
    changed: Condvar,
    raw_start: OnceLock<u64>,
}

impl Gate {
    fn new(workers: usize) -> Self {
        Self {
            workers,
            state: Mutex::new(Some((0, 0))),
            changed: Condvar::new(),
            raw_start: OnceLock::new(),
        }
    }

    fn wait(&self, arm: bool) -> bool {
        if self.workers == 1 && !arm {
            return true;
        }
        let mut state = self.state.lock().unwrap();
        let Some((generation, arrived)) = *state else {
            return false;
        };
        if arrived + 1 == self.workers {
            if arm {
                // All monitors have taken their first inspection. Publish a
                // common RAW start before any worker starts its Instant timer.
                self.raw_start.get_or_init(raw_ns);
            }
            *state = Some((generation + 1, 0));
            self.changed.notify_all();
        } else {
            *state = Some((generation, arrived + 1));
            while state.is_some_and(|(g, _)| g == generation) {
                state = self.changed.wait(state).unwrap();
            }
        }
        state.is_some()
    }
}

struct Participant<'a> {
    gate: &'a Gate,
    finished: bool,
}

impl Drop for Participant<'_> {
    fn drop(&mut self) {
        if !self.finished {
            *self.gate.state.lock().unwrap() = None;
            self.gate.changed.notify_all();
        }
    }
}

fn pin(cpu: usize) -> Result<(), String> {
    let mut set = CpuSet::new();
    set.set(cpu);
    sched_setaffinity(None, &set).map_err(|e| format!("cannot pin CPU {cpu}: {e}"))?;
    if sched_getaffinity(None) != Ok(set) || sched_getcpu() != cpu {
        return Err(format!("affinity mismatch on CPU {cpu}"));
    }
    Ok(())
}

struct Report {
    start: Instant,
    end: Instant,
    counts: Counts,
    samples: Vec<u64>,
    trace: Option<ClockTrace>,
}

fn request<E: Engine, const CHECK: bool, const ALL: bool>(
    db: &E,
    scratch: &mut E::Scratch,
    worker: usize,
    tx: &Transaction,
    counts: &mut Counts,
    samples: &mut Vec<u64>,
    clock: &mut Option<Monitor>,
) -> Result<(), String> {
    for retry in 0..=RESUBMITS {
        let result = if ALL {
            let clock = clock.as_mut().ok_or("missing TSC monitor")?;
            if samples.len() == samples.capacity() {
                return Err("latency storage exhausted".into());
            }
            let start = clock.stamp();
            let result = db.call::<CHECK>(scratch, &tx.ops, counts);
            let end = clock.stamp();
            samples.push(clock.elapsed_ns(start, end));
            if samples.len().is_multiple_of(64) {
                clock.poll(samples.len());
            }
            result
        } else {
            db.call::<CHECK>(scratch, &tx.ops, counts)
        };
        match result {
            Ok(sum) => {
                counts.successful += 1;
                counts.checksum = counts.checksum.wrapping_add(sum);
                return Ok(());
            }
            Err(Fault::Conflict(_)) if retry < RESUBMITS => {
                counts.limits += 1;
                backoff(worker, counts.successful + counts.limits, retry + 1);
            }
            Err(fault) => return Err(format!("worker {worker}, site {}: {fault:?}", tx.site)),
        }
    }
    unreachable!()
}

fn worker<E: Engine, const CHECK: bool, const ALL: bool>(
    mut participant: Participant<'_>,
    db: &E,
    id: usize,
    work: &Work,
    rounds: usize,
    cal: &[Calibration],
) -> Result<Option<Report>, String> {
    pin(2 * (id + 1))?;
    let mut clock = if ALL {
        Some(Monitor::new(&cal[id]).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut scratch = E::scratch();
    let requested = work.count * rounds;
    let mut counts = Counts::default();
    let mut samples = if ALL {
        // Reserve extra space for limits. Never truncate, sample or grow on overflow.
        let mut buf = Vec::with_capacity(2 * requested + RESUBMITS as usize);
        buf.resize(buf.capacity(), u64::MAX);
        std::hint::black_box(&mut buf[..]);
        buf.clear();
        buf
    } else {
        Vec::new()
    };
    if let Some(clock) = &mut clock {
        if !participant.gate.wait(false) {
            return Ok(None);
        }
        clock.start();
    }
    if !participant.gate.wait(ALL) {
        return Ok(None);
    }
    let start = Instant::now();
    for lap in 0..rounds {
        for (phase, transactions) in work.phases.iter().enumerate() {
            if (lap != 0 || phase != 0) && !participant.gate.wait(false) {
                return Ok(None);
            }
            for tx in transactions {
                request::<E, CHECK, ALL>(
                    db,
                    &mut scratch,
                    id,
                    tx,
                    &mut counts,
                    &mut samples,
                    &mut clock,
                )?;
            }
        }
    }
    let end = Instant::now();
    let trace = if let Some(mut clock) = clock {
        let raw_end = raw_ns();
        clock.finish(samples.len());
        let mut trace = clock.into_trace();
        trace.set_batch(
            *participant
                .gate
                .raw_start
                .get()
                .ok_or("missing RAW start")?,
            raw_end,
        );
        Some(trace)
    } else {
        None
    };
    if counts.successful != requested as u64
        || (!CHECK && counts.checksum != work.checksum.wrapping_mul(rounds as u64))
        || (ALL && samples.len() as u64 != counts.successful + counts.limits)
    {
        return Err(format!("worker {id} replay mismatch"));
    }
    participant.finished = true;
    Ok(Some(Report {
        start,
        end,
        counts,
        samples,
        trace,
    }))
}

fn run<E: Engine, const CHECK: bool, const ALL: bool>(
    trace: &Trace,
    rounds: usize,
    cal: &[Calibration],
) -> Result<Vec<Report>, String> {
    let db = if CHECK {
        E::new(&vec![0; trace.expected.len()])
    } else {
        E::new(&trace.expected)
    };
    let gate = Gate::new(trace.work.len());
    let reports = thread::scope(|scope| {
        let mut threads = Vec::new();
        for (id, work) in trace.work.iter().enumerate() {
            let participant = Participant {
                gate: &gate,
                finished: false,
            };
            let db = &db;
            threads.push(
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        worker::<E, CHECK, ALL>(participant, db, id, work, rounds, cal)
                    })
                    .map_err(|e| e.to_string())?,
            );
        }
        let mut reports = Vec::new();
        for t in threads {
            if let Some(report) = t.join().map_err(|_| "worker panic")?? {
                reports.push(report);
            }
        }
        Ok::<_, String>(reports)
    })?;
    if reports.len() != trace.work.len() || !db.check(&trace.expected) {
        return Err("incomplete replay or final state mismatch".into());
    }
    Ok(reports)
}

fn measure<E: Engine>(
    trace: &Trace,
    rounds: usize,
    cal: &[Calibration],
) -> Result<Vec<Report>, String> {
    run::<E, true, false>(trace, 1, &[])?;
    if cal.is_empty() {
        run::<E, false, false>(trace, rounds, &[])
    } else {
        run::<E, false, true>(trace, rounds, cal)
    }
}

fn read_clock_input(input: impl Read, max: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    input
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > max as usize {
        return Err("oversized clock input".into());
    }
    Ok(bytes)
}

fn calibration(input: impl Read) -> Result<Vec<Calibration>, String> {
    let bytes = read_clock_input(input, 1 << 20)?;
    validate_calibration(serde_json::from_slice(&bytes).map_err(|e| e.to_string())?)
}

fn validate_calibration(cal: [Calibration; 7]) -> Result<Vec<Calibration>, String> {
    if cal.iter().enumerate().any(|(i, c)| c.cpu != 2 * (i + 1)) {
        return Err("wrong calibration CPU order".into());
    }
    check_cores(&cal).map_err(|e| e.to_string())?;
    Ok(cal.into())
}

fn check_clocks(cal: &[Calibration], traces: &[ClockTrace], calls: &[usize]) -> Result<(), String> {
    if traces.len() != calls.len() {
        return Err("missing clock evidence".into());
    }
    let active = cal.get(..calls.len()).ok_or("missing calibration")?;
    let mut origin = None;
    for ((trace, cal), &calls) in traces.iter().zip(active).zip(calls) {
        // check_traces cannot independently determine the expected finish count.
        trace.check(cal, calls).map_err(|e| e.to_string())?;
        let (start, _) = trace.batch().map_err(|e| e.to_string())?;
        if *origin.get_or_insert(start) != start {
            return Err("inconsistent RAW batch start".into());
        }
    }
    check_traces(active, traces).map_err(|e| e.to_string())
}

fn check_saved_clocks(input: impl Read) -> Result<(), String> {
    // Allow 64 rows of seven workers with up to 256 inspections and three
    // bracket readings per inspection, plus the common calibration.
    type Batch = ([Calibration; 7], Vec<(Vec<usize>, Vec<ClockTrace>)>);
    let bytes = read_clock_input(input, 96 << 20)?;
    let (cal, rows): Batch = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let cal = validate_calibration(cal)?;
    if !(1..=64).contains(&rows.len()) {
        return Err("invalid clock batch size".into());
    }
    for (i, (calls, traces)) in rows.iter().enumerate() {
        if !matches!(calls.len(), 1 | 3 | 5 | 7) || calls.contains(&0) {
            return Err(format!("invalid worker counts in clock row {i}"));
        }
        check_clocks(&cal, traces, calls).map_err(|e| format!("clock row {i}: {e}"))?;
    }
    Ok(())
}

fn p99(values: &mut [u64]) -> Option<u64> {
    let rank = (values.len() * 99).div_ceil(100);
    Some(*values.select_nth_unstable(rank.checked_sub(1)?).1)
}

fn summarize(
    trace: &Trace,
    rounds: usize,
    reports: Vec<Report>,
    cal: &[Calibration],
) -> Result<Value, String> {
    let first = reports.iter().map(|r| r.start).min().unwrap();
    let last = reports.iter().map(|r| r.end).max().unwrap();
    let mut total = Counts::default();
    let mut per_worker = Vec::new();
    let mut traces = Vec::new();
    let mut calls = Vec::new();
    let mut samples = Vec::new();
    for (id, r) in reports.into_iter().enumerate() {
        let c = r.counts;
        traces.extend(r.trace);
        calls.push((c.successful + c.limits) as usize);
        total.successful += c.successful;
        total.attempts += c.attempts;
        total.conflicts += c.conflicts;
        total.limits += c.limits;
        total.checksum = total.checksum.wrapping_add(c.checksum);
        samples.extend(r.samples);
        per_worker.push(json!({
            "worker":id, "cpu":2*(id+1), "requested":trace.work[id].count*rounds,
            "successful":c.successful, "calls":c.successful+c.limits, "attempts":c.attempts,
            "conflicts":c.conflicts, "limits":c.limits, "checksum":c.checksum,
            "start_ns":(r.start-first).as_nanos(), "end_ns":(r.end-first).as_nanos(),
        }));
    }
    if !cal.is_empty()
        && let Err(error) = check_clocks(cal, &traces, &calls)
    {
        // Preserve failed evidence separately without emitting a valid result row.
        println!("{}", json!({"per_worker":per_worker,"traces":traces}));
        return Err(error);
    }
    Ok(json!({
        "traces":traces, "rounds":rounds, "workers":trace.work.len(), "phases":trace.work[0].phases.len(),
        "slots":trace.expected.len(), "per_worker":per_worker,
        "requested":trace.work.iter().map(|work| work.count).sum::<usize>()*rounds,
        "successful":total.successful, "calls":total.successful+total.limits,
        "attempts":total.attempts, "conflicts":total.conflicts, "limits":total.limits,
        "checksum":total.checksum, "elapsed_ns":(last-first).as_nanos(), "p99_ns":p99(&mut samples),
    }))
}

fn main() -> Result<(), String> {
    if !stm_backends::SS_ORDERED
        || stm_backends::SS_REREAD
        || stm_backends::SS_SELECTIVE
        || stm_backends::SS_LOOP_PREFETCH
        || stm_backends::SS_REUSE_MODE != "off"
        || stm_backends::SS_INDEX != "none"
    {
        return Err("expected ss-ordered without other SS experiments".into());
    }
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if let [command] = args.as_slice()
        && command == "check-clocks"
    {
        return check_saved_clocks(std::io::stdin().lock());
    }
    let [file, engine, mode, rounds] = args.as_slice() else {
        return Err("usage: read_graph FILE mutex|ordered|matched none|all ROUNDS or read_graph check-clocks".into());
    };
    let engine = engine.to_str().ok_or("invalid engine")?;
    let run = match engine {
        "mutex" => measure::<Mutex<Vec<u32>>>,
        "ordered" => measure::<Stm<TrialSs<false, false>, N>>,
        "matched" => measure::<Stm<TrialSs<true, false>, N>>,
        _ => return Err("invalid engine".into()),
    };
    let mode = mode.to_str().ok_or("invalid mode")?;
    let cal = match mode {
        "all" => calibration(std::io::stdin().lock())?,
        "none" => Vec::new(),
        _ => return Err("invalid mode".into()),
    };
    let rounds = rounds
        .to_str()
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or("invalid rounds")?;
    let mut bytes = Vec::new();
    File::open(file)
        .map_err(|e| e.to_string())?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let trace = parse(&bytes, rounds)?;
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    drop(bytes);

    // Only the controller needs a large stack for the fixed-store SPI arrays.
    let mut row = thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            run(&trace, rounds, &cal).and_then(|reports| summarize(&trace, rounds, reports, &cal))
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "controller panic")??;
    row["input_sha256"] = json!(hash);
    row["engine"] = json!(engine);
    row["mode"] = json!(mode);
    println!("{row}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm_spi::ConflictReason;

    fn decode(words: &[u32]) -> Result<Trace, String> {
        let mut bytes = b"SGR1".to_vec();
        bytes.extend(words.iter().flat_map(|w| w.to_le_bytes()));
        parse(&bytes, 1)
    }

    #[test]
    fn rejects_malformed_files_and_worker_order_inversions() {
        assert!(parse(b"SGR1x", 1).is_err());
        assert!(parse(b"xGR1", 1).is_err());
        for words in [
            &[][..],
            &[0, 1, 1, 1, 0, 0, 0, 0],
            &[8, 1, 1, 1, 0, 0, 0, 0],
            &[1, 0, 1, 1, 0, 0, 0, 0],
            &[1, 1, N as u32 + 1, 1, 0, 0, 0, 0],
            &[1, 1, 1, u32::MAX, 0, 0, 0, 0],
            &[1, 1, 1, 1, 0, 0, 0, u32::MAX],
            &[1, 1, 1, 1, 0, 0, 0, 1, MUST_BE_TAG],
            &[1, 1, 1, 1, 0, 0, 0, 1, WRITE | 1],
            &[1, 1, 1, 1, 0, 0, 0, 0, 0],
            &[1, 1, 1, 1, 0, 1, 0, 0],
            &[1, 1, 1, 1, 1, 0, 0, 0],
            &[2, 1, 1, 1, 0, 0, 0, 0],
            &[1, 2, 1, 2, 1, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert!(decode(words).is_err(), "{words:?}");
        }
    }

    #[test]
    fn counts_distinct_shared_reads_and_distinct_writes_only() {
        for (flag, cap) in [(0, R as u32), (WRITE, W as u32)] {
            let mut input = vec![1, 1, cap + 1, 1, 0, 0, 0, cap + 1];
            input.extend((0..cap).map(|i| flag | i));
            input.push(flag);
            decode(&input).unwrap();
            *input.last_mut().unwrap() |= cap;
            assert!(decode(&input).is_err());
        }
        let mut input = vec![1, 1, R as u32 + 1, 1, 0, 0, 0, R as u32 + 2, WRITE, 0];
        input.extend(1..=R as u32);
        decode(&input).unwrap();
    }

    #[test]
    fn preserves_phase_boundaries_worker_assignment_and_empty_transactions() {
        let trace = decode(&[
            2,
            2,
            3,
            4,
            0,
            1,
            4,
            1,
            1,
            0,
            0,
            3,
            0,
            0,
            1,
            5,
            2,
            WRITE | 1,
            1,
            1,
            0,
            9,
            2,
            1,
            2,
        ])
        .unwrap();
        assert_eq!(trace.expected, [0, 2, 0]);
        assert_eq!(trace.work[0].phases[0][0].ops.len(), 0);
        assert_eq!(trace.work[0].phases[1][0].site, 9);
        assert_eq!(trace.work[0].checksum, 2);
        let other = &trace.work[1];
        assert!(other.phases[1].is_empty());
        assert_eq!(
            other.phases[0].iter().map(|t| t.site).collect::<Vec<_>>(),
            [4, 5]
        );
        assert_eq!(other.checksum, 4);
        assert!(other.phases[0][1].ops[1].check(0).is_err());
        assert!(other.phases[0][0].ops[0].check(3).is_err());
        assert!(other.phases[0][0].ops[0].check(2).is_err());
        assert!(trace.work[0].phases[1][0].ops[0].check(0).is_err());
        assert!(trace.work[0].phases[1][0].ops[1].check(3).is_err());
    }

    fn uncontended<E: Engine>(attempts: u64) {
        let trace = decode(&[
            1,
            1,
            2,
            3,
            0,
            0,
            1,
            4,
            1,
            WRITE | 1,
            1,
            WRITE | 1,
            0,
            0,
            2,
            0,
            0,
            0,
            3,
            2,
            1,
            0,
        ])
        .unwrap();
        let work = &trace.work[0];
        let db = E::new(&[0, 0]);
        let mut scratch = E::scratch();
        let mut samples = Vec::new();
        for (lap, replay) in [request::<E, true, false>, request::<E, false, false>]
            .into_iter()
            .enumerate()
        {
            let mut counts = Counts::default();
            for tx in &work.phases[0] {
                replay(
                    &db,
                    &mut scratch,
                    0,
                    tx,
                    &mut counts,
                    &mut samples,
                    &mut None,
                )
                .unwrap();
            }
            assert_eq!((counts.successful, counts.attempts), (3, attempts));
            assert_eq!((counts.limits, counts.conflicts), (0, 0));
            assert_eq!(counts.checksum, if lap == 0 { 4 } else { work.checksum });
        }
        assert!(samples.is_empty());
        assert!(db.check(&trace.expected));
    }

    type Ordered = TrialSs<false, false>;

    #[test]
    fn one_worker_never_retries_and_reads_its_writes() {
        uncontended::<Mutex<Vec<u32>>>(0);
        uncontended::<Stm<Ordered, 2>>(3);
        uncontended::<Stm<TrialSs<true, false>, 2>>(3);
    }

    #[test]
    fn failed_check_aborts_without_publication_and_scratch_is_reusable() {
        type Db = Stm<Ordered, 2>;
        let db = Db::new(&[0, 0]);
        let mut scratch = Db::scratch();
        let mut counts = Counts::default();
        let tx = Transaction {
            site: 1,
            ops: vec![Op(WRITE), Op(1 | MUST_BE_TAG)],
        };
        let error = request::<_, true, false>(
            &db,
            &mut scratch,
            0,
            &tx,
            &mut counts,
            &mut Vec::new(),
            &mut None,
        )
        .unwrap_err();
        assert!(error.contains("Aborted(1)"));
        assert_eq!(
            (counts.attempts, counts.conflicts, counts.successful),
            (1, 0, 0)
        );
        assert_eq!(
            db.call::<false>(&mut scratch, &[Op(0), Op(WRITE | 1)], &mut counts),
            Ok(0)
        );
        assert!(db.check(&[0, 2]));
    }

    // Force one limit and one additional conflict without depending on scheduling.
    struct Busy;
    impl Backend for Busy {
        const ID: &'static str = "test";
        type Store<const S: usize> = <Ordered as Backend>::Store<S>;
        type Scratch<const A: usize, const B: usize> = (
            u32,
            std::cell::Cell<u32>,
            <Ordered as Backend>::Scratch<A, B>,
        );
        type Tx<'a, const S: usize, const A: usize, const B: usize> =
            <Ordered as Backend>::Tx<'a, S, A, B>;
        fn init<const S: usize>(initial: [u32; S]) -> Self::Store<S> {
            Ordered::init(initial)
        }
        fn into_values<const S: usize>(store: Self::Store<S>) -> [u32; S] {
            Ordered::into_values(store)
        }
        fn scratch<const A: usize, const B: usize>() -> Self::Scratch<A, B> {
            (0, std::cell::Cell::new(0), Ordered::scratch())
        }
        fn begin<'a, const S: usize, const A: usize, const B: usize>(
            db: &'a Self::Store<S>,
            scratch: &'a mut Self::Scratch<A, B>,
        ) -> Result<Self::Tx<'a, S, A, B>, Fault> {
            if scratch.0 < 9 {
                Err(Fault::Conflict(ConflictReason::Begin))
            } else {
                Ordered::begin(db, &mut scratch.2)
            }
        }
        fn record_attempt<const A: usize, const B: usize>(
            scratch: &mut Self::Scratch<A, B>,
            event: AttemptOutcome,
        ) {
            assert_eq!(
                event,
                if scratch.0 < 9 {
                    AttemptOutcome::Conflict(ConflictReason::Begin)
                } else {
                    AttemptOutcome::Committed
                }
            );
            scratch.0 += 1;
        }
        fn retry_backoff<const A: usize, const B: usize>(
            scratch: &Self::Scratch<A, B>,
            reason: ConflictReason,
            conflicts: u32,
        ) {
            assert_eq!(reason, ConflictReason::Begin);
            assert_eq!(conflicts, (scratch.0 - 1) % ATTEMPTS + 1);
            assert!(conflicts < ATTEMPTS);
            scratch.1.set(scratch.1.get() + 1);
        }
    }

    #[test]
    fn limit_resubmits_identical_input_and_counts_every_begin() {
        type Db = Stm<Busy, 1>;
        let db = Db::new(&[0]);
        let tx = Transaction {
            site: 1,
            ops: vec![Op(WRITE), Op(MUST_BE_TAG)],
        };
        let mut scratch = Db::scratch();
        let mut counts = Counts::default();
        request::<_, true, false>(
            &db,
            &mut scratch,
            0,
            &tx,
            &mut counts,
            &mut Vec::new(),
            &mut None,
        )
        .unwrap();
        assert_eq!(
            (counts.successful, counts.checksum, counts.limits),
            (1, 1, 1)
        );
        assert_eq!((counts.attempts, counts.conflicts, scratch.0), (10, 9, 10));
        assert_eq!(scratch.1.get(), 8);
        assert!(db.check(&[1]));
    }

    #[test]
    fn cancellation_releases_current_and_future_waiters() {
        let gate = Gate::new(2);
        let ready = std::sync::Barrier::new(2);
        thread::scope(|scope| {
            let peer = scope.spawn(|| {
                assert!(gate.wait(false));
                ready.wait();
                assert!(!gate.wait(false));
            });
            let participant = Participant {
                gate: &gate,
                finished: false,
            };
            assert!(gate.wait(false));
            ready.wait();
            drop(participant);
            peer.join().unwrap();
            assert!(!gate.wait(false));
        });
    }

    #[test]
    fn full_capacity_store_fits_controller_stack() {
        thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(|| {
                let mut expected = vec![0; N];
                expected[N - 1] = N as u32;
                let db = Stm::<Ordered, N>::new(&expected);
                assert!(db.check(&expected));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn checked_mutex_rolls_back_repeated_writes_and_remains_usable() {
        let db = Mutex::new(vec![0, 2, 0, 0]);
        let mut counts = Counts::default();
        let bad = [
            Op(WRITE),
            Op(WRITE | 1),
            Op(WRITE | 2),
            Op(WRITE),
            Op(3 | MUST_BE_TAG),
        ];
        assert_eq!(
            db.call::<true>(&mut (), &bad, &mut counts),
            Err(Fault::Aborted(3))
        );
        let good = [Op(0), Op(1), Op(2), Op(WRITE | 3), Op(MUST_BE_TAG | 3)];
        assert_eq!(db.call::<true>(&mut (), &good, &mut counts), Ok(6));
        assert!(db.check(&[0, 2, 0, 4]));
    }

    // Synthetic 1 GHz clocks make ticks and ns equal. No clock instructions,
    // CPU pinning or calibration waits are needed to exercise trace validation.
    fn clock_fixture(cpu: usize) -> (Value, ClockTrace) {
        let sample = |raw: u64| {
            json!({
                "before":{"ticks":raw-5,"aux":cpu}, "raw":raw,
                "after":{"ticks":raw+5,"aux":cpu},
            })
        };
        let bursts: Vec<Vec<_>> = (0..5)
            .map(|i| {
                (0..3)
                    .map(|j| sample(1_000_000_000 + i * 25_000_000 + j * 20_000))
                    .collect()
            })
            .collect();
        let config = stm_bench_clock::Config::default();
        let cal = json!({
            "cpu":cpu, "config":config, "hz":1_000_000_000,
            "capabilities":{
                "aux":cpu, "tsc":true, "rdtscp":true, "invariant_tsc":true,
                "hypervisor":false, "nominal_hz":1_000_000_000, "resolution_ns":1
            },
            "bursts":bursts, "slopes_hz":vec![1_000_000_000u64;4],
            "rounding":"NearestTiesUp"
        });
        let trace = serde_json::from_value(json!({
            "cpu":cpu,"config":config,"hz":1_000_000_000,"anchor":bursts[4][0],
            "inspections":[
                {"request":0,"phase":"Start","sample":sample(2_000_000_000)},
                {"request":9,"phase":"Finish","sample":sample(2_010_000_000)}
            ],
            "accepted":2,"batch":[2_000_001_000,2_009_999_000],"fault":null
        }))
        .unwrap();
        (cal, trace)
    }

    #[test]
    fn validates_active_cpu_prefix_finish_call_counts_and_common_batch() {
        let (mut input, mut evidence): (Vec<_>, Vec<_>) =
            (1..=7).map(|i| clock_fixture(2 * i)).unzip();
        let parse = |input: &[Value]| calibration(serde_json::to_vec(input).unwrap().as_slice());
        let cal = parse(&input).unwrap();
        for n in [1, 3, 5, 7] {
            check_clocks(&cal, &evidence[..n], &vec![9; n]).unwrap();
        }
        assert!(check_clocks(&cal, &evidence[..1], &[8]).is_err());
        assert!(check_clocks(&cal, &evidence[..1], &[10]).is_err());
        assert!(check_clocks(&cal, &evidence[..1], &[9, 9]).is_err());
        evidence[1].set_batch(2_000_002_000, 2_009_999_000);
        assert!(check_clocks(&cal, &evidence[..3], &[9; 3]).is_err());
        assert!(parse(&input[..6]).is_err());
        input.swap(1, 2);
        assert!(parse(&input).is_err());
        input.swap(1, 2);
        input[6]["hz"] = json!(0);
        assert!(parse(&input).is_err());
    }

    #[test]
    fn saved_batches_recheck_calibration_counts_and_clock_evidence() {
        let (cal, traces): (Vec<_>, Vec<_>) = (1..=7).map(|i| clock_fixture(2 * i)).unzip();
        let row = |n: usize| json!([vec![9; n], &traces[..n]]);
        let validate =
            |input: &Value| check_saved_clocks(serde_json::to_vec(input).unwrap().as_slice());
        let mut input = json!([cal, [row(1), row(3), row(5), row(7)]]);
        validate(&input).unwrap();
        validate(&json!([cal, vec![row(1); 64]])).unwrap();
        for rows in [json!([]), json!([row(2)]), json!(vec![row(1); 65])] {
            assert!(validate(&json!([cal, rows])).is_err());
        }
        input[1][3][1][6]["inspections"][1]["sample"]["after"]["ticks"] = json!(1);
        assert!(validate(&input).unwrap_err().contains("rollback"));
        input[1] = json!([row(1)]);
        input[1][0][0][0] = json!(10);
        assert!(validate(&input).unwrap_err().contains("finish"));
        input[1] = json!([row(1)]);
        input[0][6]["slopes_hz"][0] = json!(1);
        assert!(validate(&input).unwrap_err().contains("calibration"));
    }

    #[test]
    fn nearest_rank_percentile_includes_every_call() {
        assert_eq!(p99(&mut []), None);
        assert_eq!(p99(&mut [7]), Some(7));
        assert_eq!(p99(&mut (1..=100).rev().collect::<Vec<_>>()), Some(99));
        assert_eq!(p99(&mut (1..=101).rev().collect::<Vec<_>>()), Some(100));
    }
}
