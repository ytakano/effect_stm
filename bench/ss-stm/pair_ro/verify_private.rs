//! Replay private counter traces without linking the checker into the benchmark.
#![forbid(unsafe_code)]

use anyhow::{Result, ensure};
use stm_bench_clock::{Calibration, Trace, check_traces};

fn main() -> Result<()> {
    let (cal, traces): (Vec<Calibration>, Vec<Trace>) =
        serde_json::from_reader(std::io::stdin().lock())?;
    ensure!(matches!(cal.len(), 1 | 7) && traces.len() == cal.len());
    for (id, (c, trace)) in cal.iter().zip(&traces).enumerate() {
        ensure!(c.cpu == 2 * (id + 1));
        trace.check(c, 200_000)?;
        trace.batch()?;
    }
    check_traces(&cal, &traces)
}
