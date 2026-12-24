//! Pinned host benchmark clocks. The caller checks the kernel clocksource and
//! watchdog before and after each run. RAW can itself be derived from the TSC.
//! Only calibration waits. A monitor records the readings for offline checks.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

mod monitor;
pub use monitor::{Monitor, Trace, check_traces};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod platform;

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod platform {
    use super::*;

    pub fn raw_ns() -> u64 {
        0
    }
    pub(crate) enum Reader {}
    impl Reader {
        pub(crate) fn open(_: usize) -> Result<(Self, Capabilities)> {
            anyhow::bail!("uncheckable: TSC requires Linux/x86-64")
        }
        pub(crate) fn read(&self) -> Stamp {
            match *self {}
        }
    }
}

use platform::Reader;
pub use platform::raw_ns;

const SECOND: u64 = 1_000_000_000;
const MILLION: u64 = 1_000_000;
const CALIBRATION_MS: u64 = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub interval_ms: u64,
    pub tolerance_ppm: u64,
    pub max_width_ns: u64,
    pub fixed_error_ns: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            interval_ms: 100,
            tolerance_ppm: 100,
            max_width_ns: 10_000,
            fixed_error_ns: 500,
        }
    }
}

impl Config {
    pub fn check(&self) -> Result<()> {
        ensure!(
            (1..=1000).contains(&self.interval_ms),
            "uncheckable: invalid inspection interval"
        );
        ensure!(
            (1..=1000).contains(&self.tolerance_ppm),
            "uncheckable: invalid ppm bound"
        );
        ensure!(
            (1..=100_000).contains(&self.max_width_ns),
            "uncheckable: invalid bracket limit"
        );
        ensure!(
            (1..=10_000).contains(&self.fixed_error_ns),
            "uncheckable: invalid fixed error"
        );
        Ok(())
    }
}

// Both factors are u64, leaving enough room for rounding in u128.
fn scaled(value: u64, factor: u64, divisor: u64) -> Option<u64> {
    let product = u128::from(value) * u128::from(factor);
    ((product + u128::from(divisor / 2)).checked_div(u128::from(divisor))?)
        .try_into()
        .ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Capabilities {
    aux: u32,
    tsc: bool,
    rdtscp: bool,
    invariant_tsc: bool,
    hypervisor: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    nominal_hz: Option<u64>,
    resolution_ns: u64,
}

impl Capabilities {
    fn check_features(&self) -> Result<()> {
        ensure!(
            self.tsc && self.rdtscp,
            "uncheckable: TSC or RDTSCP unavailable"
        );
        ensure!(self.invariant_tsc, "uncheckable: invariant TSC unavailable");
        ensure!(!self.hypervisor, "uncheckable: hypervisor present");
        Ok(())
    }

    fn check(&self) -> Result<()> {
        self.check_features()?;
        ensure!(
            (1..=10_000).contains(&self.resolution_ns),
            "uncheckable: invalid RAW resolution"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    ticks: u64,
    aux: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bracket {
    before: Stamp,
    raw: u64,
    after: Stamp,
}

impl Bracket {
    fn read(reader: &Reader) -> Self {
        Self {
            before: reader.read(),
            raw: raw_ns(),
            after: reader.read(),
        }
    }

    fn midpoint(self) -> u64 {
        self.before.ticks.midpoint(self.after.ticks)
    }

    fn check(self, previous: Option<Self>, aux: u32) -> Result<()> {
        ensure!(
            self.before.aux == aux && self.after.aux == aux,
            "inconsistent: CPU migration"
        );
        ensure!(
            self.before.ticks <= self.after.ticks
                && previous.is_none_or(|p| p.after.ticks <= self.before.ticks),
            "inconsistent: TSC rollback"
        );
        ensure!(
            self.raw != 0 && previous.is_none_or(|p| p.raw < self.raw),
            "reference: RAW failed, stopped or reversed"
        );
        Ok(())
    }

    // Compare the unrounded width to the bound. Capture the full half-width
    // including an odd tick when budgeting uncertainty for a midpoint.
    fn wide(self, hz: u64, config: Config) -> bool {
        u128::from(self.after.ticks.abs_diff(self.before.ticks)) * u128::from(SECOND)
            > u128::from(hz) * u128::from(config.max_width_ns)
    }

    fn radius(self, hz: u64) -> u128 {
        let ticks = self.after.ticks.abs_diff(self.before.ticks).div_ceil(2);
        (u128::from(ticks) * u128::from(SECOND)).div_ceil(u128::from(hz))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calibration {
    pub cpu: usize,
    pub config: Config,
    pub hz: u64,
    capabilities: Capabilities,
    // Three slopes for fitting followed by a disjoint validation interval.
    bursts: [[Bracket; 3]; 5],
    slopes_hz: [u64; 4],
    rounding: Rounding,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Rounding {
    NearestTiesUp,
}

impl Calibration {
    /// Measure only after pinning this thread. The caller is responsible for
    /// checking clocksource independence, kernel warnings and boot identity.
    pub fn measure(cpu: usize, config: Config) -> Result<Self> {
        config.check()?;
        let (reader, capabilities) = Reader::open(cpu)?;
        // Resolve clock_gettime and warm the vDSO outside the first bracket.
        ensure!(raw_ns() != 0, "reference: RAW unavailable");
        let bursts = std::array::from_fn(|index| {
            if index > 0 {
                std::thread::sleep(std::time::Duration::from_millis(CALIBRATION_MS));
            }
            std::array::from_fn(|_| Bracket::read(&reader))
        });
        Self::fit(cpu, config, capabilities, bursts)
    }

    fn fit(
        cpu: usize,
        config: Config,
        capabilities: Capabilities,
        bursts: [[Bracket; 3]; 5],
    ) -> Result<Self> {
        config.check()?;
        capabilities.check()?;
        let mut slopes_hz = [0; 4];
        // Use the narrowest of three calibration readings, retaining and
        // validating even those not used to estimate the slopes.
        let mut previous = None;
        for sample in bursts.iter().flatten() {
            sample.check(previous, capabilities.aux)?;
            previous = Some(*sample);
        }
        let points = bursts.map(narrowest);
        for (slope, pair) in slopes_hz.iter_mut().zip(points.windows(2)) {
            let (a, b) = (pair[0], pair[1]);
            let elapsed = b.raw - a.raw;
            ensure!(
                elapsed >= (CALIBRATION_MS - 1) * MILLION,
                "reference: calibration interval too short"
            );
            *slope = scaled(b.midpoint() - a.midpoint(), SECOND, elapsed)
                .context("uncheckable: calibration overflow")?;
        }
        let mut fit = [slopes_hz[0], slopes_hz[1], slopes_hz[2]];
        fit.sort_unstable();
        let hz = fit[1];
        ensure!(
            (1_000_000..=100_000_000_000).contains(&hz),
            "inconsistent: implausible TSC frequency"
        );
        if let Some(nominal) = capabilities.nominal_hz {
            ensure!(
                close_hz(hz, nominal, config),
                "inconsistent: CPUID nominal frequency mismatch"
            );
        }
        let result = Self {
            cpu,
            config,
            hz,
            capabilities,
            bursts,
            slopes_hz,
            rounding: Rounding::NearestTiesUp,
        };
        ensure!(
            points.iter().all(|p| !p.wide(hz, config)),
            "uncheckable: wide calibration bracket"
        );
        for pair in points.windows(2) {
            result.compare(pair[0], pair[1])?;
        }
        Ok(result)
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            Self::fit(self.cpu, self.config, self.capabilities, self.bursts)? == *self,
            "inconsistent: altered TSC calibration"
        );
        Ok(())
    }

    fn anchor(&self) -> Bracket {
        narrowest(self.bursts[4])
    }

    fn error(&self, a: Bracket, b: Bracket, hz: u64) -> u128 {
        a.radius(hz)
            + b.radius(hz)
            + u128::from(self.config.fixed_error_ns + 2 * self.capabilities.resolution_ns + 1)
    }

    fn compare(&self, a: Bracket, b: Bracket) -> Result<()> {
        let ticks = b
            .midpoint()
            .checked_sub(a.midpoint())
            .context("inconsistent: TSC rollback")?;
        let elapsed =
            scaled(ticks, SECOND, self.hz).context("uncheckable: TSC conversion overflow")?;
        let raw = b
            .raw
            .checked_sub(a.raw)
            .context("reference: RAW rollback")?;
        let limit = self.error(a, b, self.hz) + drift(raw, self.config);
        ensure!(
            u128::from(elapsed.abs_diff(raw)) <= limit,
            "inconsistent: TSC elapsed {elapsed} ns, RAW {raw} ns, tolerance {limit} ns"
        );
        Ok(())
    }
}

fn narrowest([a, b, c]: [Bracket; 3]) -> Bracket {
    [b, c].into_iter().fold(a, |best, candidate| {
        let width = |s: Bracket| s.after.ticks.abs_diff(s.before.ticks);
        if width(candidate) < width(best) {
            candidate
        } else {
            best
        }
    })
}

fn drift(raw: u64, config: Config) -> u128 {
    (u128::from(raw) * u128::from(config.tolerance_ppm)).div_ceil(u128::from(MILLION))
}

fn close_hz(a: u64, b: u64, config: Config) -> bool {
    u128::from(a.abs_diff(b)) * u128::from(MILLION)
        <= u128::from(a.min(b)) * u128::from(config.tolerance_ppm)
}

pub fn check_cores(calibrations: &[Calibration]) -> Result<()> {
    ensure!(
        !calibrations.is_empty(),
        "uncheckable: missing calibrations"
    );
    for (i, cal) in calibrations.iter().enumerate() {
        cal.check()?;
        for other in &calibrations[..i] {
            ensure!(
                cal.config == other.config,
                "uncheckable: mixed clock settings"
            );
            ensure!(
                cal.cpu != other.cpu && cal.capabilities.aux != other.capabilities.aux,
                "inconsistent: duplicate CPU or TSC_AUX"
            );
            ensure!(
                close_hz(cal.hz, other.hz, cal.config),
                "inconsistent: inter-CPU TSC frequency mismatch"
            );
        }
    }
    Ok(())
}
