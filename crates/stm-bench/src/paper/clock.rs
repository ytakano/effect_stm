//! Run calibration and evidence replay outside any measured interval.
use super::*;
use stm_bench_clock::{check_cores, check_traces};

pub(super) fn calibrate() -> Result<()> {
    let handles: Vec<_> = (0..=14)
        .step_by(2)
        .map(|cpu| {
            thread::spawn(move || -> Result<_> {
                measure::pin(cpu)?;
                let cal = Calibration::measure(cpu, Default::default())?;
                let mut monitor = Monitor::new(&cal)?;
                let mut pairs = [0u64; 4096];
                monitor.start();
                for pair in &mut pairs {
                    let before = monitor.stamp();
                    let after = monitor.stamp();
                    *pair = monitor.elapsed_ns(before, after);
                }
                monitor.finish(pairs.len());
                monitor.into_trace().check(&cal, pairs.len())?;
                pairs.sort_unstable();
                let mut instant = [0u64; 4096];
                for x in &mut instant {
                    *x = std::time::Instant::now().elapsed().as_nanos() as u64;
                }
                instant.sort_unstable();
                Ok((
                    cal,
                    json!({"cpu":cpu,"n":pairs.len(),"min":pairs[0],
            "median":(pairs[2047]+pairs[2048]) as f64/2.0,"max":pairs[4095],
            "instant_median":(instant[2047]+instant[2048]) as f64/2.0}),
                ))
            })
        })
        .collect();
    let mut calibration = Vec::new();
    let mut cost = Vec::new();
    for h in handles {
        let (cal, pair) = h
            .join()
            .map_err(|_| anyhow::anyhow!("calibration panicked"))??;
        calibration.push(cal);
        cost.push(pair);
    }
    check_cores(&calibration)?;
    println!("{}", json!({"calibration":calibration,"pair_ns":cost}));
    Ok(())
}

#[derive(Deserialize)]
struct Evidence {
    control_ticks: [u64; 2],
    elapsed_ns: u64,
    calibration: Vec<Calibration>,
    traces: Vec<Trace>,
    requests: Vec<usize>,
}
pub(super) fn replay() -> Result<()> {
    use std::io::BufRead;
    for line in std::io::stdin().lock().lines() {
        let e: Evidence = serde_json::from_str(&line?)?;
        ensure!(
            e.calibration.len() == 8
                && (1..=8).contains(&e.traces.len())
                && e.traces.len() == e.requests.len(),
            "missing clock evidence"
        );
        check_cores(&e.calibration)?;
        for (i, c) in e.calibration.iter().enumerate() {
            ensure!(
                c.cpu == 2 * i && c.config == Default::default(),
                "clock mismatch"
            );
        }
        for ((t, c), n) in e.traces.iter().zip(&e.calibration).zip(e.requests) {
            t.check(c, n)?;
        }
        check_traces(&e.calibration[..e.traces.len()], &e.traces)?;
        e.traces[0].check_elapsed(e.control_ticks, e.elapsed_ns)?;
    }
    Ok(())
}
