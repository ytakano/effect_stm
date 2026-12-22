use super::*;
use rustix::thread::{CpuSet, sched_getaffinity};

fn job(workload: Workload) -> Job {
    let set = sched_getaffinity(None).unwrap();
    let cpu = (0..CpuSet::MAX_CPU).find(|&n| set.is_set(n)).unwrap();
    Job {
        backend: "global-try".into(),
        bits: 32,
        store: "segmented".into(),
        workload,
        mode: if cfg!(feature = "diagnostic") {
            Mode::Diagnostic
        } else {
            Mode::Latency
        },
        cpus: vec![cpu],
        attempts: 8,
        requests: 7,
        seed: u64::MAX,
        sync: "handoff".into(),
        control: None,
    }
}

#[test]
fn matched_inputs_and_successful_samples() -> Result<()> {
    for workload in [Workload::Sum, Workload::ReplacePair, Workload::Churn] {
        let mut j = job(workload);
        let expected = if j.mode == Mode::Latency {
            j.requests
        } else {
            0
        };
        let segmented = record_replay(&j)?;
        j.store = "fixed".into();
        j.attempts = 1;
        let fixed = record_replay(&j)?;
        assert_eq!(fixed["input_hash"], segmented["input_hash"]);
        for row in [fixed, segmented] {
            assert_eq!(row["terminals"], json!({"success":j.requests}));
            assert_eq!(row["latency_ns"].as_array().unwrap().len(), expected);
            assert_eq!(row["extra"]["conflicts"], 0);
            if j.mode == Mode::Diagnostic && j.workload == Workload::Churn {
                assert!(
                    row["extra"]["diagnostics"][0]["spi"]["head_accesses"]
                        .as_u64()
                        .unwrap()
                        > 0
                );
            }
        }
    }
    Ok(())
}

#[test]
fn invalid_profiles_and_corrupt_images_are_rejected() {
    let mut j = job(Workload::Grow);
    j.store = "fixed".into();
    assert!(j.validate().is_err());
    j.workload = Workload::Sum;
    j.attempts = 0;
    assert!(j.validate().is_err());
    let mut image = Image {
        header: None,
        root: 6,
        tail: 0,
        head: 0,
        free: Some(0),
        cells: vec![3, TOTAL, TOTAL, 0, 3, 0, 0, 5],
    };
    image.pair(Some(0), TOTAL).unwrap();
    for i in 0..8 {
        image.cells[i] ^= 1;
        assert!(image.pair(Some(0), TOTAL).is_err());
        image.cells[i] ^= 1;
    }
    image.free = Some(1);
    assert!(image.pair(Some(0), TOTAL).is_err());
}

#[test]
#[cfg(not(feature = "diagnostic"))]
fn growth_cancellation_and_deferred_cleanup() -> Result<()> {
    for backend in ["global-try", "tl2-bounded", "norec-bounded"] {
        for workload in [Workload::Grow, Workload::Cancel] {
            let mut j = job(workload);
            j.backend = backend.into();
            let row = record_replay(&j)?;
            let stages = &row["extra"]["stages_ns"];
            let grow = workload == Workload::Grow;
            for (k, active) in [
                ("initial", true),
                ("reserve", true),
                ("prepare", true),
                ("publish", grow),
                ("resubmit", grow),
                ("cancel", !grow),
                ("pop", grow),
                ("trim", grow),
                ("reclaim", grow && backend != "global-try"),
            ] {
                assert_eq!(
                    stages[k].as_array().unwrap().len(),
                    if active { j.requests } else { 0 }
                );
            }
            assert_eq!(stages["whole"], row["latency_ns"]);
        }
    }
    Ok(())
}

#[test]
fn startup_failure_cancels_waiting_peer() {
    let mut j = job(Workload::Sum);
    j.cpus.push(CpuSet::MAX_CPU);
    assert!(record_replay(&j).is_err());
}

fn record_replay(job: &Job) -> Result<Value> {
    let inputs = job.inputs();
    let (row, raw) = dispatch(job, &inputs, None)?;
    let bytes = serde_json::to_vec(&raw)?;
    assert!(bytes.len() <= 2048 * job.requests * job.cpus.len() + 262144);
    let replay = dispatch(job, &inputs, Some(serde_json::from_slice(&bytes)?))?.0;
    assert_eq!(row, replay);
    Ok(row)
}
#[test]
fn replay_rejects_bad_results_or_header() -> Result<()> {
    let j = job(Workload::Sum);
    let inputs = j.inputs();
    let (_, Data::Normal(mut raw)) = dispatch(&j, &inputs, None)? else {
        unreachable!()
    };
    raw.workers[0].slots[0].conflicts = u32::MAX;
    assert!(raw.check(&j, &inputs).is_err());
    raw.workers[0].slots[0].conflicts = 0;
    raw.image.header.as_mut().unwrap()[stm::segmented::header::USED_BYTES] ^= 1;
    assert!(dispatch(&j, &inputs, Some(Data::Normal(raw))).is_err());
    Ok(())
}
