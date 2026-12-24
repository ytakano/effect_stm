//! Environment reads happen on the control thread, outside the timed window.
use super::*;
use std::{process::Command, thread, time::Instant};
use stm_bench_clock::{Monitor, check_cores};

const SYS: &str = "/sys/devices/system/clocksource/clocksource0";

pub(crate) fn current() -> String {
    fs::read_to_string(Path::new(SYS).join("current_clocksource"))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub source: String,
    available: String,
    boot: String,
    journal: Option<String>,
}

impl Evidence {
    pub fn capture() -> Self {
        // A journal with no clocksource history is not evidence that the
        // watchdog was silent. Record earlier warnings even after a switch.
        let journal = Command::new("journalctl")
            .args([
                "--boot",
                "--dmesg",
                "--quiet",
                "--no-pager",
                "--output=short-monotonic",
                "--grep=clocksource|[Tt][Ss][Cc].*unstable",
                "--lines=256",
                "--reverse",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success() && o.stdout.len() <= 256 * 1024)
            .and_then(|o| String::from_utf8(o.stdout).ok());
        Self {
            source: current(),
            available: fs::read_to_string(Path::new(SYS).join("available_clocksource"))
                .unwrap_or_default(),
            boot: fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default(),
            journal,
        }
    }

    fn warning(line: &str) -> bool {
        let line = line.to_ascii_lowercase();
        ["unstable", "skew", "watchdog"]
            .iter()
            .any(|s| line.contains(s))
    }

    pub fn prior_warning(&self) -> bool {
        self.journal
            .as_deref()
            .is_some_and(|s| s.lines().any(Self::warning))
    }

    pub fn validate(&self, source: Source) -> Result<()> {
        ensure!(
            !self.source.is_empty() && !self.boot.trim().is_empty(),
            "uncheckable: missing clocksource or boot ID"
        );
        if source == Source::Tsc {
            // Unknown clocks, including paravirtual clocks, may use the TSC.
            ensure!(
                matches!(self.source.as_str(), "hpet" | "acpi_pm")
                    && self.available.split_whitespace().any(|s| s == self.source),
                "uncheckable: independent RAW clocksource required, found {}",
                self.source
            );
            let log = self
                .journal
                .as_deref()
                .context("uncheckable: kernel clocksource history unavailable")?;
            ensure!(
                log.lines().count() < 256,
                "uncheckable: truncated clocksource history"
            );
            // journalctl --reverse puts the most recent switch first. On
            // machines where the watchdog disabled the TSC, require evidence
            // of a subsequent switch to the independent reference.
            let mut switched = false;
            for line in log.lines() {
                if let Some((_, clock)) = line.split_once("clocksource: Switched to clocksource ") {
                    ensure!(
                        clock.trim() == self.source,
                        "reference: journal disagrees with clocksource"
                    );
                    switched = true;
                    break;
                }
                ensure!(
                    !Self::warning(line),
                    "uncheckable: unresolved clocksource warning"
                );
            }
            ensure!(
                switched,
                "uncheckable: no independent clocksource switch in journal"
            );
        }
        Ok(())
    }

    pub fn compare(&self, next: &Self, source: Source) -> Result<()> {
        self.validate(source)?;
        ensure!(self.boot == next.boot, "uncheckable: boot changed");
        ensure!(
            !next.source.is_empty(),
            "uncheckable: clocksource unavailable"
        );
        ensure!(
            self.source == next.source && self.available == next.available,
            "reference: clocksource changed from {} to {}",
            self.source,
            next.source
        );
        next.validate(source)?;
        ensure!(
            self.journal == next.journal,
            "uncheckable: kernel clocksource/watchdog log changed"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Cost {
    cpu: usize,
    instant_pair_ns: BTreeMap<u64, u64>,
    tsc_pair_ns: BTreeMap<u64, u64>,
    trace: Option<Trace>,
}

const SAMPLES: usize = 2048;

fn measure(cpu: usize, source: Source, config: Config) -> Result<(Option<CalibrationCpu>, Cost)> {
    placement::pin(cpu)?;
    let cal = (source == Source::Tsc)
        .then(|| CalibrationCpu::measure(cpu, config))
        .transpose()?;
    let mut instant = [0u64; SAMPLES];
    for x in &mut instant {
        let start = Instant::now();
        *x = Instant::now()
            .checked_duration_since(start)
            .context("reference: monotonic clock reversed")?
            .as_nanos()
            .try_into()?;
    }
    let bins = |values: &[u64]| {
        let mut hist = BTreeMap::new();
        for &x in values {
            *hist.entry(x).or_default() += 1;
        }
        hist
    };
    let mut cost = Cost {
        cpu,
        instant_pair_ns: bins(&instant),
        tsc_pair_ns: BTreeMap::new(),
        trace: None,
    };
    if let Some(c) = &cal {
        let mut times = [0u64; SAMPLES];
        let mut timer = Monitor::new(c)?;
        timer.start();
        for (i, x) in times.iter_mut().enumerate() {
            if i % 32 == 0 {
                timer.poll(i);
            }
            let start = timer.stamp();
            let end = timer.stamp();
            *x = timer.elapsed_ns(start, end);
        }
        timer.finish(SAMPLES);
        cost.trace = Some(timer.into_trace());
        cost.tsc_pair_ns = bins(&times);
    }
    Ok((cal, cost))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Session {
    pub before: Evidence,
    after: Evidence,
    pub cal: Vec<CalibrationCpu>,
    costs: Vec<Cost>,
}

impl Session {
    pub(super) fn prepare(before: Evidence, plan: &Plan) -> Result<Self> {
        Self::calibrate(
            before,
            &plan.env,
            plan.settings.source,
            plan.settings.config,
        )
    }

    pub(crate) fn calibrate(
        before: Evidence,
        env: &Environment,
        source: Source,
        config: Config,
    ) -> Result<Self> {
        before.validate(source)?;
        let mut cal = vec![];
        let mut costs = vec![];
        thread::scope(|scope| -> Result<()> {
            let handles = env
                .cpus
                .iter()
                .map(|c| {
                    thread::Builder::new()
                        .spawn_scoped(scope, move || measure(c.id, source, config))
                })
                .collect::<std::io::Result<Vec<_>>>()?;
            for h in handles {
                let (c, cost) = h
                    .join()
                    .map_err(|_| anyhow::anyhow!("clock probe failed"))??;
                cal.extend(c);
                costs.push(cost);
            }
            Ok(())
        })?;
        Ok(Self {
            before,
            after: Evidence::capture(),
            cal,
            costs,
        })
    }

    pub fn pair_costs(&self) -> Vec<Value> {
        let describe = |bins: &BTreeMap<u64, u64>| {
            let quantile = |p| summary::percentile(bins, p).map(|n| n as f64 / 100.);
            json!({"samples":bins.values().sum::<u64>(), "p50_ns":quantile(50), "p99_ns":quantile(99)})
        };
        self.costs
            .iter()
            .map(|cost| {
                json!({
                    "cpu":cost.cpu,
                    "instant":describe(&cost.instant_pair_ns),
                    "tsc":describe(&cost.tsc_pair_ns),
                })
            })
            .collect()
    }

    pub(super) fn check(&self, plan: &Plan) -> Result<()> {
        Self::validate(self, &plan.env, plan.settings.source, plan.settings.config)
    }

    pub(crate) fn validate(&self, env: &Environment, source: Source, config: Config) -> Result<()> {
        self.before.compare(&self.after, source)?;
        let tsc = source == Source::Tsc;
        ensure!(
            self.costs.len() == env.cpus.len()
                && self.cal.len() == if tsc { self.costs.len() } else { 0 },
            "uncheckable: clock probe count"
        );
        if tsc {
            check_cores(&self.cal)?;
        }
        for (i, (cost, cpu)) in self.costs.iter().zip(&env.cpus).enumerate() {
            let count =
                |freq: &BTreeMap<u64, u64>| freq.values().try_fold(0u64, |s, &n| s.checked_add(n));
            ensure!(
                cost.cpu == cpu.id && count(&cost.instant_pair_ns) == Some(SAMPLES as u64),
                "uncheckable: incomplete clock probe"
            );
            if tsc {
                let c = &self.cal[i];
                ensure!(
                    c.cpu == cpu.id
                        && c.config == config
                        && count(&cost.tsc_pair_ns) == Some(SAMPLES as u64),
                    "uncheckable: wrong calibration"
                );
                cost.trace
                    .as_ref()
                    .context("uncheckable: no probe trace")?
                    .check(c, SAMPLES)?;
            } else {
                ensure!(
                    cost.trace.is_none() && cost.tsc_pair_ns.is_empty(),
                    "unexpected TSC probe"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_source_is_not_independent_and_log_changes_invalidate_group() {
        let mut a = Evidence {
            boot: "a".into(),
            source: "tsc".into(),
            available: "tsc hpet".into(),
            journal: Some("clocksource: Switched to clocksource hpet".into()),
        };
        assert!(a.validate(Source::Tsc).is_err());
        a.source = "hpet".into();
        assert!(a.compare(&a, Source::Tsc).is_ok());
        let mut b = a.clone();
        b.journal =
            Some("tsc: Marking TSC unstable\nclocksource: Switched to clocksource hpet".into());
        assert!(b.validate(Source::Tsc).is_err());
        b.journal =
            Some("clocksource: Switched to clocksource hpet\ntsc: Marking TSC unstable".into());
        assert!(b.prior_warning());
        b.validate(Source::Tsc).unwrap();
        assert!(a.compare(&b, Source::Tsc).is_err());
        b.source = "tsc".into();
        assert!(
            a.compare(&b, Source::Tsc)
                .unwrap_err()
                .to_string()
                .contains("reference:")
        );
        b = a.clone();
        b.journal.as_mut().unwrap().push_str(" watchdog");
        assert!(a.compare(&b, Source::Tsc).is_err());
        b.journal = None;
        assert!(b.validate(Source::Tsc).is_err());
    }
}
