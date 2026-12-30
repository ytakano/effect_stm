use super::*;

fn sample(cpu: u32, raw: u64, offset: u64) -> Bracket {
    let ticks = raw + offset;
    Bracket {
        before: Stamp {
            ticks: ticks - 5,
            aux: cpu,
        },
        raw,
        after: Stamp {
            ticks: ticks + 5,
            aux: cpu,
        },
    }
}

fn calibration(cpu: u32, offset: u64) -> Calibration {
    let points = std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            sample(
                cpu,
                SECOND + i as u64 * CALIBRATION_MS * MILLION + j as u64 * 20_000,
                offset,
            )
        })
    });
    Calibration::fit(
        cpu as usize,
        Config::default(),
        Capabilities {
            aux: cpu,
            tsc: true,
            rdtscp: true,
            invariant_tsc: true,
            hypervisor: false,
            nominal_hz: Some(SECOND),
            resolution_ns: 1,
        },
        points,
    )
    .unwrap()
}

fn trace(c: &Calibration, offset: u64, duration: u64) -> Trace {
    let start = sample(c.capabilities.aux, SECOND * 2, offset);
    let finish = sample(c.capabilities.aux, SECOND * 2 + duration, offset);
    Trace {
        cpu: c.cpu,
        anchor: c.anchor(),
        config: c.config,
        hz: c.hz,
        accepted: 2,
        batch: None,
        fault: None,
        inspections: vec![
            Inspection {
                request: 0,
                phase: Phase::Start,
                sample: start,
            },
            Inspection {
                request: 64,
                phase: Phase::Finish,
                sample: finish,
            },
        ],
    }
}

fn rejects(result: Result<()>, expected: &str) {
    let message = format!("{:#}", result.unwrap_err());
    assert!(message.contains(expected), "{message}");
}

#[test]
fn elapsed_replays_exact_ticks_inside_brackets() {
    let c = calibration(0, 0);
    let t = trace(&c, 0, MILLION);
    let start = SECOND * 2 + 5;
    let end = start + MILLION - 10;
    t.check_elapsed([start, end], end - start).unwrap();
    for pair in [
        [start - 1, end - 1],
        [start + 1, end + 1],
        [end, start],
        [start, start],
    ] {
        rejects(t.check_elapsed(pair, end - start), "control interval");
    }
    rejects(
        t.check_elapsed([start, end], end - start + 1),
        "elapsed time",
    );
}

#[test]
fn batch_is_bounded_by_accepted_inspections_and_contains_periodic_reads() {
    let c = calibration(1, 0);
    let mut t = trace(&c, 0, 200 * MILLION);
    rejects(t.batch().map(drop), "uncheckable:");
    let first = t.inspections[0].sample.raw;
    let last = t.inspections[1].sample.raw;
    let middle = first + 101 * MILLION;
    let mut wide = sample(1, first - MILLION, 0);
    wide.after.ticks += 20_000;
    t.inspections.insert(
        0,
        Inspection {
            sample: wide,
            ..t.inspections[0]
        },
    );
    t.inspections.insert(
        2,
        Inspection {
            phase: Phase::Periodic,
            request: 32,
            sample: sample(1, middle, 0),
        },
    );
    t.accepted += 1;
    for pair in [(first, last), (first, middle), (middle, last)] {
        t.set_batch(pair.0, pair.1);
        assert_eq!(t.batch().unwrap(), pair);
        t.check(&c, 64).unwrap();
    }
    for (start, end) in [
        (first - 1, last),
        (first, last + 1),
        (middle, middle),
        (last, first),
        (middle + 1, last),
        (first, middle - 1),
    ] {
        t.set_batch(start, end);
        rejects(t.check(&c, 64), "reference:");
    }
    t.inspections.pop();
    rejects(t.batch().map(drop), "uncheckable:");
}

#[test]
fn rounded_checked_scaling() {
    assert_eq!(scaled(1, 1, 2), Some(1));
    assert_eq!(scaled(1, 1, 3), Some(0));
    assert_eq!(scaled(u64::MAX, u64::MAX, u64::MAX), Some(u64::MAX));
    assert_eq!(scaled(u64::MAX, SECOND, SECOND - 1), None);
    assert_eq!(scaled(1, SECOND, 0), None);
}

#[test]
fn fit_checks_separate_interval_nominal_rate_and_saved_estimate() {
    let mut c = calibration(1, 0);
    c.check().unwrap();
    c.bursts[4][0].after.ticks += 5_000;
    c.bursts[4][0].before.ticks += 5_000;
    rejects(c.check(), "TSC elapsed");
    let mut c = calibration(1, 0);
    c.capabilities.nominal_hz = Some(SECOND * 2);
    rejects(c.check(), "nominal");
    let mut c = calibration(1, 0);
    c.hz += 1;
    rejects(c.check(), "altered");
}

#[test]
fn short_row_and_boundary_evidence() {
    let c = calibration(1, 0);
    let mut t = trace(&c, 0, 100);
    t.check(&c, 64).unwrap();
    rejects(t.check(&c, 65), "premature finish");
    t.inspections.pop();
    rejects(t.check(&c, 64), "missing boundary");
    t.fault = Some((32, Fault::Capacity));
    rejects(t.check(&c, 64), "Capacity");
}

#[test]
fn gap_and_width_limits_are_inclusive() {
    let c = calibration(1, 0);
    let limit = c.config.interval_ms * 2 * MILLION;
    trace(&c, 0, limit).check(&c, 64).unwrap();
    rejects(trace(&c, 0, limit + 1).check(&c, 64), "uncovered");
    let mut t = trace(&c, 0, MILLION);
    let s = &mut t.inspections[0].sample;
    s.after.ticks = s.before.ticks + c.config.max_width_ns;
    t.check(&c, 64).unwrap();
    t.inspections[0].sample.after.ticks += 1;
    rejects(t.check(&c, 64), "retry mismatch");
}

#[test]
fn width_retry_retains_all_attempts_and_checks_cpu_and_rollback_first() {
    let c = calibration(1, 0);
    let mut t = trace(&c, 0, MILLION);
    for attempt in 1..=MAX_READS {
        let mut retry = t.inspections[0];
        retry.sample.raw -= MILLION;
        retry.sample.before.ticks = retry.sample.raw - 10_000;
        retry.sample.after.ticks = retry.sample.raw + 10_000;
        t.inspections.insert(0, retry);
        if attempt < MAX_READS {
            t.check(&c, 64).unwrap();
        }
    }
    rejects(t.check(&c, 64), "retries exhausted");
    t.inspections[1].sample.after.aux = 2;
    rejects(t.check(&c, 64), "CPU migration");
    t.inspections[1].sample.after.aux = 1;
    t.inspections[1].sample.before.ticks -= MILLION;
    rejects(t.check(&c, 64), "TSC rollback");
}

#[test]
fn stopped_and_reversed_reference_rejected() {
    let c = calibration(1, 0);
    for raw in [0, 2 * SECOND - 1, 2 * SECOND] {
        let mut t = trace(&c, 0, MILLION);
        t.inspections[1].sample.raw = raw;
        rejects(t.check(&c, 64), "reference:");
    }
}

#[test]
fn jump_limit_includes_resolution_rounding_and_both_half_widths() {
    let c = calibration(1, 0);
    let mut t = trace(&c, 0, MILLION);
    // 500 fixed + 2 resolution + 1 rounding + 2*5 half-width + 100 ppm.
    t.inspections[1].sample = sample(1, 2 * SECOND + MILLION, 613);
    t.check(&c, 64).unwrap();
    t.inspections[1].sample = sample(1, 2 * SECOND + MILLION, 614);
    rejects(t.check(&c, 64), "tolerance 613");
}

#[test]
fn drift_across_multiple_passable_adjacent_windows_is_rejected() {
    let c = calibration(1, 0);
    let mut t = trace(&c, 0, 200 * MILLION);
    t.accepted += 1;
    t.inspections.insert(
        1,
        Inspection {
            request: 32,
            phase: Phase::Periodic,
            sample: sample(1, SECOND * 2 + 100 * MILLION, 10_400),
        },
    );
    t.inspections[2].sample = sample(1, SECOND * 2 + 200 * MILLION, 20_800);
    for pair in t.inspections.windows(2) {
        c.compare(pair[0].sample, pair[1].sample).unwrap();
    }
    rejects(t.check(&c, 64), "tolerance 20513");
}

#[test]
fn static_cpu_offset_cancels_but_a_shift_between_rows_is_rejected() {
    let c = [calibration(1, 0), calibration(2, 1_000_000)];
    let mut traces = [trace(&c[0], 0, MILLION), trace(&c[1], 1_000_000, MILLION)];
    check_traces(&c, &traces).unwrap();
    traces[1] = trace(&c[1], 1_010_000, MILLION);
    traces[1].check(&c[1], 64).unwrap();
    rejects(check_traces(&c, &traces), "offset changed");
    rejects(check_cores(&[c[0].clone(), c[0].clone()]), "duplicate");
    rejects(check_traces(&c, &traces[..1]), "missing CPU");
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires a pinned Linux/x86-64 thread with user RDTSCP enabled"]
fn pinned_cpu_read_pair_and_periodic_monitor() {
    // SAFETY: sched_getcpu has no arguments.
    let cpu = usize::try_from(unsafe { libc::sched_getcpu() }).unwrap();
    let c = Calibration::measure(
        cpu,
        Config {
            interval_ms: 10,
            ..Default::default()
        },
    )
    .unwrap();
    let mut monitor = Monitor::new(&c).unwrap();
    monitor.start();
    let a = monitor.stamp();
    let b = monitor.stamp();
    assert!(monitor.elapsed_ns(a, b) < MILLION);
    std::thread::sleep(std::time::Duration::from_millis(12));
    monitor.poll(32);
    monitor.finish(64);
    let trace = monitor.into_trace();
    assert!(trace.inspections.len() >= 3);
    trace.check(&c, 64).unwrap();
}

#[test]
fn replay_does_not_trust_unsupported_cpu_features_or_invalid_config() {
    let mut c = calibration(1, 0);
    c.capabilities.rdtscp = false;
    rejects(c.check(), "RDTSCP");
    c.capabilities.rdtscp = true;
    c.capabilities.hypervisor = true;
    rejects(c.check(), "hypervisor");
    c.capabilities.hypervisor = false;
    c.capabilities.invariant_tsc = false;
    rejects(c.check(), "invariant");
    c.capabilities.invariant_tsc = true;
    c.config.interval_ms = u64::MAX;
    rejects(c.check(), "interval");
}

#[test]
fn calibration_uses_narrowest_read_but_checks_discarded_reads() {
    let mut c = calibration(1, 0);
    c.bursts[0][0].after.ticks += 11_000;
    c.check().unwrap();
    c.bursts[0][0].after.aux = 2;
    rejects(c.check(), "migration");
}

#[test]
fn periodic_capacity_and_missing_check_are_detected() {
    let c = calibration(1, 0);
    let period = c.config.interval_ms * MILLION;
    let mut t = trace(&c, 0, period * (MAX_POINTS as u64 - 1));
    let finish = t.inspections.pop().unwrap();
    for index in 1..MAX_POINTS - 1 {
        t.inspections.push(Inspection {
            request: index,
            phase: Phase::Periodic,
            sample: sample(1, 2 * SECOND + period * index as u64 + 10 * index as u64, 0),
        });
    }
    t.inspections.push(Inspection {
        request: MAX_POINTS,
        ..finish
    });
    t.accepted = MAX_POINTS;
    t.check(&c, MAX_POINTS).unwrap();
    let mut missing = t.clone();
    missing.inspections.remove(MAX_POINTS - 2);
    rejects(missing.check(&c, MAX_POINTS), "missing inspection");
    t.inspections.push(Inspection {
        request: MAX_POINTS,
        ..finish
    });
    t.accepted += 1;
    rejects(t.check(&c, MAX_POINTS), "capacity");
}

#[test]
fn invalid_monitor_capacity_is_rejected_before_opening_a_reader() {
    let c = calibration(1, 0);
    for n in [0, 1, MAX_POINTS + 1, usize::MAX] {
        rejects(Monitor::with_points(&c, n).map(drop), "capacity");
    }
}
