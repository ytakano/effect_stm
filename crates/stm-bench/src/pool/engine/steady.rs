use super::*;
pub(super) type Raw = (Report, Option<u64>);

pub(super) fn measure<B: SegmentedBackend>(
    job: Job<'_>,
    db: &(impl Driver<B> + Sync),
    warm: bool,
) -> Result<Vec<Worker>> {
    let c = &job.group.condition;
    let start = OnceLock::new();
    let (ready, wait) = mpsc::channel();
    let mode = job.group.mode;
    let workers = thread::scope(|scope| -> Result<Vec<_>> {
        let mut handles = Vec::new();
        for (worker, (&cpu, ops)) in job.cpus.iter().zip(job.inputs).enumerate() {
            let ready = ready.clone();
            let start = &start;
            let ops = if warm {
                &ops[..ops.len().min(32)]
            } else {
                &ops[..]
            };
            let handle = thread::Builder::new().stack_size(STACK).spawn_scoped(
                scope,
                move || -> Result<_> {
                    let affinity = pin(cpu);
                    let mut cx = Cx::<B>::new();
                    let mut raw = Vec::<Raw>::with_capacity(ops.len());
                    raw.resize_with(ops.len(), || {
                        (
                            Report {
                                result: Ok(0),
                                attempts: 0,
                                conflicts: 0,
                            },
                            None,
                        )
                    });
                    std::hint::black_box(&mut raw);
                    raw.clear();
                    #[cfg(feature = "diagnostic")]
                    diagnostic::begin(worker, layout(job.policy), ops.len() * c.attempts as usize);
                    ready.send(())?;
                    drop(ready);
                    let begin = *start.wait();
                    affinity?;
                    for &op in ops {
                        let mut duration = (mode == Mode::Latency).then_some(0);
                        let report = execute(
                            db,
                            &mut cx,
                            worker,
                            Call::Request(worker, op),
                            c.attempts,
                            duration.as_mut(),
                        );

                        #[cfg(feature = "diagnostic")]
                        diagnostic::end(
                            cx.take_counters(),
                            report.attempts,
                            matches!(op, Op::Push(_)),
                        )?;
                        raw.push((report, duration));
                    }
                    let elapsed_ns = ns(begin, Instant::now());
                    #[cfg(feature = "diagnostic")]
                    let attempts = diagnostic::take();
                    #[cfg(not(feature = "diagnostic"))]
                    let attempts = vec![];
                    Ok((elapsed_ns, raw, attempts))
                },
            );
            match handle {
                Ok(h) => handles.push(h),
                Err(e) => {
                    let _ = start.set(Instant::now());
                    return Err(e.into());
                }
            }
        }
        drop(ready);
        for _ in 0..handles.len() {
            if let Err(e) = wait.recv() {
                let _ = start.set(Instant::now());
                return Err(e.into());
            }
        }
        start.set(Instant::now()).unwrap();
        handles
            .into_iter()
            .map(|h| h.join().map_err(|_| anyhow!("worker panic"))?)
            .collect()
    })?;
    workers
        .into_iter()
        .map(|(elapsed_ns, raw, attempts)| convert(elapsed_ns, &raw, attempts))
        .collect()
}

pub(super) fn convert(
    elapsed_ns: u64,
    raw: &[Raw],
    attempts: Vec<diagnostic::Attempt>,
) -> Result<Worker> {
    let mut offset = 0;
    let mut outcomes = Vec::with_capacity(raw.len());
    for (r, ns) in raw {
        let terminal = match r.result {
            Ok(_) => Terminal::Success,
            Err(SegmentedError::PoolExhausted { required: 1, .. }) => Terminal::Exhausted,
            Err(SegmentedError::Stm(stm::Error::WouldBlock)) => Terminal::WouldBlock,
            Err(SegmentedError::Stm(stm::Error::RetryLimit { .. })) => Terminal::RetryLimit,
            Err(e) => bail!("unexpected response {e:?}"),
        };
        let diagnostic = if attempts.is_empty() {
            Vec::new()
        } else {
            let next = offset + r.attempts as usize;
            let a = attempts
                .get(offset..next)
                .context("missing diagnostic attempts")?;
            offset = next;
            a.to_vec()
        };
        outcomes.push(Outcome {
            terminal,
            id: r.result.ok(),
            attempts: r.attempts,
            conflicts: r.conflicts,
            ns: *ns,
            diagnostic,
        });
    }
    ensure!(offset == attempts.len(), "extra diagnostic attempts");
    Ok(Worker {
        elapsed_ns,
        outcomes,
    })
}

pub(super) fn verify(job: Job<'_>, row: &Row) -> Result<()> {
    check(job, row, None)
}

// The comparison runner validates clock faults separately, retaining the
// original trace and all request outcomes even for an invalid time interval.
pub(super) fn check(job: Job<'_>, row: &Row, masks: Option<&[Vec<bool>]>) -> Result<()> {
    let c = &job.group.condition;
    let mode = job.group.mode;
    ensure!(
        row.samples.is_empty() && row.workers.len() == c.requests.len(),
        "steady counts"
    );
    ensure!(
        (masks.is_some() || row.elapsed_ns > 0)
            && Some(row.elapsed_ns) == row.workers.iter().map(|w| w.elapsed_ns).max(),
        "elapsed time"
    );
    image::initial(job, &row.state)?;
    let mut stacks = image::stacks(c);
    let mut pushes = 0;
    for (i, (w, ops)) in row.workers.iter().zip(job.inputs).enumerate() {
        ensure!(
            w.outcomes.len() == ops.len() && (masks.is_some() || w.elapsed_ns > 0),
            "worker samples"
        );
        let stack = &mut stacks[i];
        let mut latency = 0u128;
        let mut free = c.initial_free;
        for (index, (o, &op)) in w.outcomes.iter().zip(ops).enumerate() {
            let success = o.terminal == Terminal::Success;
            let retry = o.terminal == Terminal::RetryLimit;
            ensure!(
                (1..=c.attempts).contains(&o.attempts)
                    && (!retry || o.attempts == c.attempts)
                    && o.conflicts == o.attempts - u32::from(!retry)
                    && o.id.is_some() == success
                    && o.ns.is_some() == masks.map_or(mode == Mode::Latency, |m| m[i][index]),
                "invalid request counts"
            );
            latency += u128::from(o.ns.unwrap_or(0));
            if mode == Mode::Diagnostic {
                diagnostic::validate(o, job.policy, op, &job.group.backend)?;
            } else {
                ensure!(o.diagnostic.is_empty(), "unexpected diagnostics");
            }
            let solo = row.workers.len() == 1;
            if solo {
                ensure!(
                    !retry
                        && o.conflicts == 0
                        && ((o.terminal == Terminal::Exhausted)
                            == (free == 0 && matches!(op, Op::Push(_)))),
                    "solo conflict or unexpected exhaustion"
                );
                if index == 0 && mode == Mode::Diagnostic && job.policy == Policy::WorkerFreeList {
                    ensure!(
                        o.diagnostic[0].local_shortage == Some(true)
                            && o.diagnostic[0].other_list == Some(true),
                        "missing solo fallback"
                    );
                }
            }
            match (op, o.terminal) {
                (Op::Push(id), Terminal::Success) => {
                    ensure!(o.id == Some(id), "push ID");
                    stack.push(id);
                    pushes += 1;
                    if solo {
                        free -= 1;
                    }
                }
                (Op::Pop, Terminal::Success) => {
                    ensure!(stack.pop() == o.id, "pop order");
                    if solo {
                        free += 1;
                    }
                }
                (Op::Pop, Terminal::WouldBlock) if stack.is_empty() => {}
                (Op::Push(_), Terminal::Exhausted) | (_, Terminal::RetryLimit) => {}
                _ => bail!("unexpected operation outcome"),
            }
        }
        ensure!(
            masks.is_some() || latency <= u128::from(w.elapsed_ns),
            "latency exceeds elapsed time"
        );
    }
    let words = image::terminal(job, &row.state["final"], &stacks, 4, pushes)?;
    ensure!(
        words[header::TABLE_GENERATION] == 0
            && words[header::EPOCH] == 0
            && words[header::USED_BYTES] as u64 == row.resources["bytes_by_segments"][4],
        "unexpected management activity"
    );
    Ok(())
}
