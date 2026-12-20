//! Only the worker loop between the gate and its finish timestamp is timed.
use crate::{
    input::{Group, N, Operation, R, STRIDE, W, Workload},
    placement::{Environment, pin},
    verify::Trial,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{RwLock, mpsc},
    thread,
    time::Instant,
};
use stm::{Backend, ConflictReason, Error, Policy, Report};
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_workloads::bank;

type Offsets = fn(usize) -> Option<(usize, Option<usize>)>;
type Conflicts = fn(Workload) -> &'static [ConflictReason];
pub struct Registration {
    pub id: &'static str,
    pub config: &'static str,
    pub terminal_conflicts: Conflicts,
    pub update_only_conflicts: &'static [ConflictReason],
    offsets: Offsets,
    pub measure: fn(&Trial<'_>, Policy) -> Result<Measurement>,
}

fn registration<B: Backend>(
    offsets: Offsets,
    config: &'static str,
    terminal_conflicts: Conflicts,
    update_only_conflicts: &'static [ConflictReason],
) -> Registration {
    Registration {
        id: B::ID,
        config,
        terminal_conflicts,
        update_only_conflicts,
        offsets,
        measure: measure::<B>,
    }
}

pub fn lookup(id: &str) -> Result<Registration> {
    use ConflictReason::*;
    [
        registration::<GlobalLock>(
            GlobalLock::cell_offsets::<N>,
            "1 strong begin CAS, no revalidation",
            |_| &[Begin],
            &[],
        ),
        registration::<Tl2>(
            Tl2::cell_offsets::<N>,
            concat!(
                "u32 clock (max 2^31-1), versioned locks in slot order, ",
                "at most 1 strong CAS per lock and 1 for clock, 1 validation after reservation",
            ),
            |workload| match workload {
                Workload::Read8 => &[],
                // Private writers share only the clock. Hot writers must
                // already hold the same cell lock to reserve the clock.
                Workload::PrivateInc => &[ClockReservation],
                Workload::HotInc => &[Read, WriteLock, Validation],
                Workload::Transfer | Workload::Mixed => {
                    &[Read, WriteLock, ClockReservation, Validation]
                }
            },
            &[WriteLock, ClockReservation, Validation],
        ),
        registration::<Dctl>(
            Dctl::cell_offsets::<N>,
            concat!(
                "u32 clock (MAX reserved for readers), 1 CAS per lock in slot order, ",
                "1 validation, at most 1 clock CAS on conflict, nonrecycled scratch IDs",
            ),
            |workload| match workload {
                Workload::Read8 | Workload::PrivateInc => &[],
                // Every updating workload locks its entire read set.
                // Stale reads fail the strict lock check before validation.
                Workload::HotInc | Workload::Transfer | Workload::Mixed => &[Read, WriteLock],
            },
            &[WriteLock],
        ),
        registration::<Dcotl>(
            Dcotl::cell_offsets::<N>,
            concat!(
                "u32 clock (MAX reserved for readers), 1 CAS per lock in slot order, ",
                "blind overwrites, 1 validation of prior stamps, at most 1 clock CAS on conflict, ",
                "nonrecycled scratch IDs",
            ),
            |workload| match workload {
                Workload::Read8 | Workload::PrivateInc => &[],
                Workload::HotInc | Workload::Transfer | Workload::Mixed => {
                    &[Read, WriteLock, Validation]
                }
            },
            &[WriteLock, Validation],
        ),
        registration::<TwoPlsf>(
            TwoPlsf::cell_offsets::<N>,
            concat!(
                "32 active slots, up to 4 admission CAS, 2 first-conflict priority CAS, ",
                "1 lock attempt plus 4 polls, fresh priority on retry",
            ),
            |workload| match workload {
                Workload::Read8 | Workload::PrivateInc => &[Begin],
                Workload::HotInc | Workload::Transfer | Workload::Mixed => {
                    &[Begin, Read, WriteLock]
                }
            },
            &[WriteLock],
        ),
        registration::<Multiverse>(
            Multiverse::cell_offsets::<N>,
            concat!(
                "even u32 sequence starts at 2, after conflict up to 8 reader slot CAS, ",
                "2 historical values per cell, 1 strong CAS per update",
            ),
            |workload| match workload {
                Workload::Read8 => &[],
                // Even disjoint writes share the same sequence. A reader
                // only validates its transition to writing on an update.
                _ => &[Begin, Read, WriteLock, Validation],
            },
            &[WriteLock, Validation],
        ),
        registration::<Norec>(
            Norec::cell_offsets::<N>,
            concat!(
                "u32 sequence (max 2^32-2), at most 1 revalidation per shared read ",
                "and 1 per update, at most 2 strong CAS per update",
            ),
            |workload| match workload {
                Workload::Read8 => &[],
                // Every hot update increments the observed cell. A lost
                // first CAS cannot pass validation to reach the second.
                Workload::HotInc => &[Begin, Read, Validation],
                Workload::PrivateInc | Workload::Transfer | Workload::Mixed => {
                    &[Begin, Read, WriteLock, Validation]
                }
            },
            // A NOrec reader can lose a revalidation race.
            &[WriteLock],
        ),
    ]
    .into_iter()
    .find(|r| r.id == id)
    .context("unregistered backend")
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    base: usize,
    addresses: Vec<(usize, Option<usize>)>,
}

impl Registration {
    pub fn layout(&self, group: Group, base: usize, line: usize) -> Result<Layout> {
        ensure!(
            base > 0 && base.is_multiple_of(4) && line.is_power_of_two() && line >= 4,
            "invalid cache geometry"
        );
        let mut addresses = vec![];
        let mut owners = BTreeMap::new();
        if group.workload == Workload::PrivateInc {
            for worker in 0..group.workers {
                let (value, endpoint) =
                    (self.offsets)(worker * STRIDE).context("no private cell")?;
                let address = |offset| base.checked_add(offset).context("address overflow");
                let value = address(value)?;
                let endpoint = endpoint.map(address).transpose()?;
                // The endpoints span every metadata word for this cell,
                // including historical values on intervening cache lines.
                let other = endpoint.unwrap_or(value);
                for index in value.min(other) / line..=value.max(other) / line {
                    ensure!(
                        owners.insert(index, worker).is_none_or(|old| old == worker),
                        "workers share a cache line"
                    );
                }
                addresses.push((value, endpoint));
            }
        }
        Ok(Layout { base, addresses })
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub worker: usize,
    pub cpu: usize,
    pub successes: Vec<u64>,
    pub values: Vec<Option<u32>>,
    pub attempts: Vec<u32>,
    pub conflicts: Vec<u32>,
    pub errors: BTreeMap<String, u64>,
    pub last_conflicts: BTreeMap<String, u64>,
    pub commits: u64,
    pub retry_limit: u64,
    pub longest_retry_limit_streak: u64,
}

struct Output {
    cpu: usize,
    reports: Vec<Report<u32>>,
    successes: Vec<u64>,
}

impl Output {
    fn new(cpu: usize, count: usize) -> Self {
        Self {
            cpu,
            reports: (0..count)
                .map(|_| Report {
                    result: Err(Error::InvalidMaxAttempts),
                    attempts: 0,
                    conflicts: 0,
                })
                .collect(),
            successes: vec![0; count.div_ceil(64)],
        }
    }

    fn stats(self, worker: usize) -> Worker {
        let mut stats = Worker {
            worker,
            cpu: self.cpu,
            successes: self.successes,
            values: vec![],
            attempts: vec![],
            conflicts: vec![],
            errors: BTreeMap::new(),
            last_conflicts: BTreeMap::new(),
            commits: 0,
            retry_limit: 0,
            longest_retry_limit_streak: 0,
        };
        let mut streak = 0;
        for report in self.reports {
            stats.attempts.push(report.attempts);
            stats.conflicts.push(report.conflicts);
            stats.values.push(report.result.ok());
            match report.result {
                Ok(_) => {
                    stats.commits += 1;
                    streak = 0;
                }
                Err(Error::RetryLimit { last }) => {
                    stats.retry_limit += 1;
                    streak += 1;
                    stats.longest_retry_limit_streak = stats.longest_retry_limit_streak.max(streak);
                    *stats.last_conflicts.entry(format!("{last:?}")).or_default() += 1;
                }
                Err(error) => {
                    streak = 0;
                    *stats.errors.entry(format!("{error:?}")).or_default() += 1;
                }
            }
        }
        stats
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    pub backend: String,
    pub run_id: String,
    pub input_hash: String,
    pub build_id: String,
    pub environment_id: String,
    pub elapsed_ns: u64,
    pub layout: Layout,
    pub workers: Vec<Worker>,
    pub final_cells: Vec<u32>,
}

impl Measurement {
    pub fn check_layout(
        &self,
        registration: &Registration,
        group: Group,
        env: &Environment,
    ) -> Result<()> {
        ensure!(
            self.layout == registration.layout(group, self.layout.base, env.line_bytes)?,
            "inconsistent private layout"
        );
        Ok(())
    }
}

// Keep a named monomorphized entry for release disassembly. Each arm binds
// the fixed request once. No lookup, allocation, or random generation here.
#[inline(never)]
fn execute<B: Backend>(
    db: &bank::Stm<B, N>,
    cx: &mut bank::Context<B, R, W>,
    policy: Policy,
    requests: &[Operation],
    out: &mut Output,
) {
    let cell = |slot| db.tvar(slot).expect("validated input");
    for (i, &request) in requests.iter().enumerate() {
        let report = match request {
            Operation::Increment(slot) => bank::increment::bind(db, cell(slot))
                .expect("same store")
                .run(cx, policy),
            Operation::Transfer(from, to, amount) => {
                bank::transfer::bind(db, cell(from), cell(to), amount)
                    .expect("same store")
                    .run(cx, policy)
            }
            Operation::Read8(slots) => {
                let [a, b, c, d, e, f, g, h] = slots.map(cell);
                bank::read8::bind(db, a, b, c, d, e, f, g, h)
                    .expect("same store")
                    .run(cx, policy)
            }
        };
        out.successes[i / 64] |= u64::from(report.result.is_ok()) << (i % 64);
        out.reports[i] = report;
    }
}

fn measure<B: Backend>(trial: &Trial<'_>, policy: Policy) -> Result<Measurement> {
    let input = trial.input;
    let env = &trial.manifest.environment;
    env.pin_control()?;
    let db = bank::Stm::<B, N>::new(input.initial.as_slice().try_into()?);
    // The first field of repr(C) Stm is B::Store. Keep this place borrowed
    // through the last worker and consume it only after all joins.
    let layout =
        trial
            .backend
            .layout(trial.group, std::ptr::from_ref(&db).addr(), env.line_bytes)?;
    let gate = RwLock::new(false);
    let (elapsed_ns, outputs) = thread::scope(|scope| -> Result<_> {
        let mut start = gate.write().unwrap();
        let (tx, ready) = mpsc::channel();
        let mut threads = Vec::new();
        for stream in &input.streams {
            let tx = tx.clone();
            let db = &db;
            let gate = &gate;
            let cpu = env.cpus[stream.worker].id;
            threads.push(
                thread::Builder::new().spawn_scoped(scope, move || -> Result<_> {
                    let cpu = pin(cpu)?;
                    let mut cx = bank::Context::<B, R, W>::new();
                    let mut output = Output::new(cpu, stream.requests.len());
                    tx.send(())?;
                    drop(tx);
                    if !*gate.read().unwrap() {
                        anyhow::bail!("start cancelled");
                    }
                    execute(db, &mut cx, policy, &stream.requests, &mut output);
                    Ok((Instant::now(), output))
                })?,
            );
        }
        drop(tx);
        let all_ready = ready.into_iter().count() == threads.len();
        let mut outputs = Vec::with_capacity(threads.len());
        *start = all_ready;
        let t0 = Instant::now();
        drop(start);
        let mut last = t0;
        for handle in threads {
            let (done, output) = handle
                .join()
                .map_err(|_| anyhow::anyhow!("worker panicked"))??;
            last = last.max(done);
            outputs.push(output);
        }
        Ok((u64::try_from(last.duration_since(t0).as_nanos())?, outputs))
    })?;
    Ok(Measurement {
        // Record the type that actually ran, independently of the
        // requested registration, after the last worker has finished.
        backend: B::ID.to_owned(),
        run_id: trial.id(),
        input_hash: trial.input_hash.to_owned(),
        build_id: trial.manifest.build_id.clone(),
        environment_id: trial.manifest.environment_id.clone(),
        elapsed_ns,
        layout,
        workers: outputs
            .into_iter()
            .enumerate()
            .map(|(i, out)| out.stats(i))
            .collect(),
        final_cells: db.into_values().into(),
    })
}

#[test]
fn pool_failures_are_distinct_terminal_reasons() {
    let mut output = Output::new(0, 3);
    for (index, error) in [
        Error::InvalidRef,
        Error::GenerationExhausted,
        Error::InvalidRef,
    ]
    .into_iter()
    .enumerate()
    {
        output.reports[index] = Report {
            result: Err(error),
            attempts: 1,
            conflicts: 0,
        };
    }
    let stats = output.stats(0);
    assert_eq!(
        stats.errors,
        BTreeMap::from([
            (String::from("InvalidRef"), 2),
            (String::from("GenerationExhausted"), 1)
        ])
    );
    assert_eq!((stats.commits, stats.retry_limit), (0, 0));
    assert!(stats.last_conflicts.is_empty());
    assert_eq!(stats.attempts, [1, 1, 1]);
    assert_eq!(stats.conflicts, [0, 0, 0]);
    assert_eq!(stats.values, [None; 3]);
}

#[test]
fn an_unreserved_store_preserves_the_measured_backend_layout() {
    fn check<B: Backend>() {
        assert_eq!(size_of::<bank::Stm<B, N>>(), size_of::<B::Store<N>>());
        assert_eq!(align_of::<bank::Stm<B, N>>(), align_of::<B::Store<N>>());
    }
    check::<GlobalLock>();
    check::<Tl2>();
    check::<Norec>();
    check::<Dctl>();
    check::<Dcotl>();
    check::<TwoPlsf>();
    check::<Multiverse>();
}

#[test]
fn private_multiverse_layout_checks_the_last_history_word() {
    let backend = lookup(Multiverse::ID).unwrap();
    let group = Group {
        workload: Workload::PrivateInc,
        workers: 2,
        seed: 11,
        rotation: 0,
    };
    let (first, last) = Multiverse::cell_offsets::<N>(0).unwrap();
    let line = Multiverse::cell_offsets::<N>(STRIDE).unwrap().0 - first;
    let aligned = 2 * line - first;
    let layout = backend.layout(group, aligned, line).unwrap();
    assert_eq!(
        layout.addresses[0],
        (aligned + first, last.map(|offset| aligned + offset))
    );
    // Every value word is still on its own line, but the tail of the
    // first cell now shares a line with the second worker's value.
    assert!(backend.layout(group, aligned - 4, line).is_err());
}
