//! Diagnostic runs only. Keep the original samples and clock evidence even
//! when verification fails, so a failed run can be identified on replay.
use super::Log;
use serde_json::{Value, json};

pub(super) fn report(data: &mut Value, cpus: &[usize], mut logs: Vec<Log>) {
    let clocks: Vec<_> = logs.iter_mut().map(|log| log.clock.take()).collect();
    let mut checks = Vec::new();
    let mut by_worker = Vec::new();
    let mut success = Vec::new();
    let mut failed = Vec::new();
    for ((log, cpu), clock) in logs.into_iter().zip(cpus).zip(&clocks) {
        assert_eq!(log.latency.len(), log.replies.len());
        let check = app_instruments::verify(std::slice::from_ref(cpu), std::slice::from_ref(clock));
        checks.push(check.is_ok_and(|count| count == log.replies.len()));
        let mut samples = Vec::with_capacity(log.replies.len());
        for (ns, out) in log.latency.into_iter().zip(log.replies) {
            if out.gain.is_ok() {
                success.push(ns);
                samples.push(Value::from(ns));
            } else {
                failed.push(ns);
                samples.push(json!(-1 - i128::from(ns)));
            }
        }
        by_worker.push(Value::Array(samples));
    }
    let total = success.len() + failed.len();
    let verify = app_instruments::verify(cpus, &clocks);
    let ok = checks.iter().all(|&v| v) && verify.as_ref().is_ok_and(|&n| n == total);
    data["clock_ok"] = json!(ok);
    data["clock_checks"] = json!(checks);
    data["clocks"] = Value::Array(clocks);
    data["worker_latency_ns"] = Value::Array(by_worker);
    if !ok {
        let cause = verify
            .err()
            .map_or_else(|| "worker CPU or count mismatch".into(), |e| e.to_string());
        data["clock_failure"] = json!(cause);
        if data["status"] == "ok" {
            data["status"] = json!("clock_error");
            data["failure"] = json!({"error":cause});
        }
        return;
    }
    let successful = quantiles(&mut success);
    data["latency_ns"] = if failed.is_empty() {
        successful.clone()
    } else {
        success.extend(failed);
        quantiles(&mut success)
    };
    data["successful_latency_ns"] = successful;
}

pub(super) fn quantiles(samples: &mut [u64]) -> Value {
    samples.sort_unstable();
    let n = samples.len();
    let q = |p: usize| (n > 0).then(|| samples[(n * p).div_ceil(100) - 1]);
    json!({"count":n,"p50":q(50),"p99":q(99)})
}
