//! Worker-local TSC measurements for diagnostic runs only.
#![forbid(unsafe_code)]

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use stm_bench_clock::{Calibration, Config, Monitor, Trace, check_traces};

pub struct Timer {
    clock: Result<(Calibration, Monitor)>,
    samples: usize,
}

impl Timer {
    /// Defer reporting clock failures until the worker leaves the barrier.
    pub fn start(cpu: usize) -> Self {
        let clock = Calibration::measure(cpu, Config::default()).and_then(|cal| {
            let mut monitor = Monitor::new(&cal)?;
            monitor.start();
            Ok((cal, monitor))
        });
        Self { clock, samples: 0 }
    }

    pub fn begin(&mut self) -> u64 {
        if let Ok((_, monitor)) = &mut self.clock {
            monitor.poll(self.samples);
            monitor.stamp()
        } else {
            0
        }
    }

    pub fn end(&mut self, start: u64) -> u64 {
        self.samples += 1;
        if let Ok((_, monitor)) = &mut self.clock {
            let stop = monitor.stamp();
            monitor.elapsed_ns(start, stop)
        } else {
            0
        }
    }

    pub fn finish(self) -> Value {
        match self.clock {
            Err(err) => json!({"error":err.to_string(), "samples":self.samples}),
            Ok((cal, mut monitor)) => {
                monitor.finish(self.samples);
                let trace = monitor.into_trace();
                json!({"calibration":cal, "trace":trace, "samples":self.samples})
            }
        }
    }
}

/// Verify individual traces and cross-core offsets using only the saved data.
pub fn verify(cpus: &[usize], workers: &[Value]) -> Result<usize> {
    ensure!(
        !cpus.is_empty() && cpus.len() == workers.len(),
        "missing workers"
    );
    let mut calibrations = Vec::new();
    let mut traces = Vec::new();
    let mut total = 0usize;
    for worker in workers {
        ensure!(
            worker.get("error").is_none(),
            "calibration failed: {worker}"
        );
        let cal: Calibration = serde_json::from_value(worker["calibration"].clone())?;
        let trace: Trace = serde_json::from_value(worker["trace"].clone())?;
        let samples: usize = serde_json::from_value(worker["samples"].clone())?;
        ensure!(
            cal.config == Config::default() && cpus.contains(&cal.cpu),
            "clock configuration"
        );
        trace.check(&cal, samples)?;
        total = total
            .checked_add(samples)
            .ok_or_else(|| anyhow::anyhow!("sample count overflow"))?;
        calibrations.push(cal);
        traces.push(trace);
    }
    check_traces(&calibrations, &traces)?;
    Ok(total)
}
