//! Detect physical cores from Linux topology, independently of CPU numbering.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug)]
pub struct Placement {
    pub control: usize,
    pub workers: Vec<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Cpu {
    pub id: usize,
    package: usize,
    core: usize,
    kind: String,
    siblings: String,
    numa: Option<usize>,
    frequency_khz: Option<u64>,
    line_bytes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    os: String,
    policy: String,
    explicit: bool,
    initial_affinity: Vec<usize>,
    smt_active: Option<bool>,
    pub control: Option<Cpu>,
    pub cpus: Vec<Cpu>,
    pub line_bytes: usize,
}

impl Environment {
    // Keep the budget binding stable when a fresh frequency sample is taken.
    pub fn placement_id(&self) -> Result<String> {
        let mut placement = self.clone();
        for cpu in placement.control.iter_mut().chain(&mut placement.cpus) {
            cpu.frequency_khz = None;
        }
        crate::hash(&placement)
    }

    // A refreshed frequency can occupy up to 20 decimal digits in JSON.
    // Reserve exactly the remaining growth so plan and run agree.
    pub fn frequency_growth(&self) -> u64 {
        self.control
            .iter()
            .chain(&self.cpus)
            .map(|cpu| 20 - cpu.frequency_khz.map_or(4, |v| v.to_string().len() as u64))
            .sum()
    }

    #[cfg(all(feature = "explicit-layout", target_os = "linux"))]
    pub(crate) fn use_raw_batch(&mut self) {
        self.policy = self.policy.replace(
            "std::time::Instant",
            "CLOCK_MONOTONIC_RAW batch, checked TSC requests",
        );
    }

    #[cfg(all(feature = "stamp", target_os = "linux"))]
    pub(crate) fn use_stamp_clock(&mut self) {
        self.policy = "STAMP physical cores, same-store warmup and reset, CLOCK_MONOTONIC_RAW checkpoints, checked TSC calls".into();
    }

    pub fn check(&self, full: bool) -> Result<()> {
        ensure!(!self.cpus.is_empty(), "no worker CPU");
        ensure!(
            !full || (self.explicit && self.control.is_some()),
            "full suite requires explicit control and worker CPUs"
        );
        let mut ids = BTreeSet::new();
        let mut cores = BTreeSet::new();
        for cpu in self.control.iter().chain(&self.cpus) {
            ensure!(
                ids.insert(cpu.id) && cores.insert((cpu.package, cpu.core)),
                "duplicate CPU or physical core at CPU {}",
                cpu.id
            );
        }
        for cpu in &self.cpus {
            ensure!(cpu.kind == self.cpus[0].kind, "heterogeneous worker cores");
            ensure!(
                cpu.line_bytes == self.line_bytes
                    && self.line_bytes.is_power_of_two()
                    && self.line_bytes >= 4,
                "invalid or heterogeneous cache geometry"
            );
        }
        Ok(())
    }

    pub(crate) fn explicit_placement(&self) -> Option<Placement> {
        self.control
            .as_ref()
            .filter(|_| self.explicit)
            .map(|cpu| Placement {
                control: cpu.id,
                workers: self.cpus.iter().map(|cpu| cpu.id).collect(),
            })
    }

    pub fn refresh(&mut self) -> Result<()> {
        let current = Self::inspect(self.explicit_placement(), self.cpus.len())?;
        // Frequency samples are observations, not topology constraints.
        for (old, new) in self
            .control
            .iter_mut()
            .chain(&mut self.cpus)
            .zip(current.control.iter().chain(&current.cpus))
        {
            old.frequency_khz = new.frequency_khz;
        }
        ensure!(*self == current, "environment changed since preflight");
        Ok(())
    }

    pub fn pin_control(&self) -> Result<()> {
        if let Some(cpu) = &self.control {
            pin(cpu.id)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use anyhow::Context;
    use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
    use std::{fs, path::Path, thread};

    pub fn pin(cpu: usize) -> Result<usize> {
        ensure!(cpu < CpuSet::MAX_CPU, "CPU number out of range");
        let mut set = CpuSet::new();
        set.set(cpu);
        sched_setaffinity(None, &set).with_context(|| format!("cannot pin CPU {cpu}"))?;
        ensure!(
            sched_getaffinity(None)? == set && sched_getcpu() == cpu,
            "CPU {cpu} affinity mismatch"
        );
        Ok(cpu)
    }

    fn core_kind(id: usize, cpuinfo: &str, dir: &Path) -> Result<String> {
        let mut model = None;
        for section in cpuinfo.split("\n\n") {
            let field = |key: &str| {
                section
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find_map(|(k, v)| (k.trim() == key).then(|| v.trim()))
            };
            if field("processor").and_then(|v| v.parse::<usize>().ok()) == Some(id) {
                model = field("model name").or_else(|| field("CPU part"));
                break;
            }
        }
        let mut kind = model.context("missing CPU model")?.to_owned();
        for name in ["topology/core_type", "cpu_capacity"] {
            let file = dir.join(name);
            if file.try_exists()? {
                kind.push_str(&format!(" {name}={}", fs::read_to_string(file)?.trim()));
            }
        }
        // Intel hybrid CPUs can share a model name and lack core_type.
        for name in ["cpu_core", "cpu_atom"] {
            let path = format!("/sys/bus/event_source/devices/{name}/cpus");
            if Path::new(&path).try_exists()? {
                for range in fs::read_to_string(path)?.trim().split(',') {
                    let (lo, hi) = range.split_once('-').unwrap_or((range, range));
                    if (lo.parse()?..=hi.parse()?).contains(&id) {
                        kind.push_str(name);
                    }
                }
            }
        }
        Ok(kind)
    }

    impl Cpu {
        fn read(id: usize, cpuinfo: &str) -> Result<Self> {
            let dir = Path::new("/sys/devices/system/cpu").join(format!("cpu{id}"));
            let read = |path: &str| -> Result<usize> {
                Ok(fs::read_to_string(dir.join(path))?.trim().parse()?)
            };
            let mut numa = None;
            for file in fs::read_dir(&dir)? {
                if let Some(node) = file?.file_name().to_string_lossy().strip_prefix("node") {
                    numa = Some(node.parse()?);
                }
            }
            Ok(Self {
                id,
                package: read("topology/physical_package_id")?,
                core: read("topology/core_id")?,
                kind: core_kind(id, cpuinfo, &dir)?,
                siblings: fs::read_to_string(dir.join("topology/thread_siblings_list"))?
                    .trim()
                    .into(),
                numa,
                frequency_khz: read("cpufreq/scaling_cur_freq").ok().map(|v| v as u64),
                line_bytes: read("cache/index0/coherency_line_size")?,
            })
        }
    }

    // Select the first class to reach the requested worker count.
    // Any unused physical core, including an earlier one, can run control.
    pub(super) fn automatic(
        cpus: impl Iterator<Item = Result<Cpu>>,
        count: usize,
    ) -> Result<(Option<Cpu>, Vec<Cpu>)> {
        ensure!(count > 0, "no workers requested");
        let mut cores = BTreeSet::new();
        let mut classes = std::collections::BTreeMap::new();
        let mut workers = None;
        for cpu in cpus {
            let cpu = cpu?;
            if !cores.insert((cpu.package, cpu.core)) {
                continue;
            }
            if let Some(workers) = workers {
                return Ok((Some(cpu), workers));
            }
            let class = classes
                .entry((cpu.kind.clone(), cpu.line_bytes))
                .or_insert_with(Vec::new);
            class.push(cpu);
            if class.len() == count {
                workers = Some(std::mem::take(class));
                if cores.len() > count {
                    break;
                }
            }
        }
        let control = classes.into_values().flatten().min_by_key(|cpu| cpu.id);
        Ok((
            control,
            workers.context("insufficient homogeneous physical cores")?,
        ))
    }

    // Use the largest homogeneous class allowed by this process's affinity.
    pub(super) fn maximum(cpus: impl Iterator<Item = Result<Cpu>>) -> Result<usize> {
        let mut classes = std::collections::BTreeMap::new();
        let mut cores = BTreeSet::new();
        for cpu in cpus {
            let cpu = cpu?;
            if cores.insert((cpu.package, cpu.core)) {
                *classes.entry((cpu.kind, cpu.line_bytes)).or_insert(0) += 1;
            }
        }
        classes.into_values().max().context("no physical cores")
    }

    impl Environment {
        pub fn inspect_all() -> Result<Self> {
            Self::inspect_count(None, None)
        }

        pub fn inspect(placement: Option<Placement>, count: usize) -> Result<Self> {
            Self::inspect_count(placement, Some(count))
        }

        fn inspect_count(placement: Option<Placement>, count: Option<usize>) -> Result<Self> {
            let allowed = sched_getaffinity(None)?;
            let initial_affinity: Vec<_> = (0..CpuSet::MAX_CPU)
                .filter(|&i| allowed.is_set(i))
                .collect();
            let cpuinfo = fs::read_to_string("/proc/cpuinfo")?;
            let read = |id| Cpu::read(id, &cpuinfo).with_context(|| format!("CPU {id} topology"));
            let explicit = placement.is_some();
            let (control, cpus, policy) = match placement {
                Some(placement) => {
                    ensure!(placement.workers.len() <= CpuSet::MAX_CPU, "too many CPUs");
                    let control = read(placement.control)?;
                    let cpus = placement
                        .workers
                        .into_iter()
                        .map(read)
                        .collect::<Result<Vec<_>>>()?;
                    (Some(control), cpus, "explicit control and worker CPU list")
                }
                None => {
                    let count = match count {
                        Some(n) => n,
                        None => maximum(initial_affinity.iter().copied().map(read))?,
                    };
                    let (control, cpus) =
                        automatic(initial_affinity.iter().copied().map(read), count)?;
                    (
                        control,
                        cpus,
                        "ascending affinity, separate control core when available",
                    )
                }
            };
            let env = Self {
                os: fs::read_to_string("/proc/version")?.trim().into(),
                policy: format!(
                    "{policy}; one worker per physical core; default OS preemption, interrupts enabled; std::time::Instant; full separate-store warmup"
                ),
                initial_affinity,
                explicit,
                smt_active: fs::read_to_string("/sys/devices/system/cpu/smt/active")
                    .ok()
                    .map(|s| s.trim() == "1"),
                line_bytes: cpus.first().context("no worker CPU")?.line_bytes,
                cpus,
                control,
            };
            env.check(false)?;
            // The launcher may be pinned to a narrower mask than the
            // effective cpuset. Probe every requested CPU in a child.
            thread::scope(|scope| -> Result<()> {
                thread::Builder::new()
                    .spawn_scoped(scope, || -> Result<()> {
                        for cpu in &env.cpus {
                            pin(cpu.id)?;
                        }
                        Ok(())
                    })?
                    .join()
                    .map_err(|_| anyhow::anyhow!("CPU probe panicked"))?
            })?;
            env.pin_control()?;
            Ok(env)
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::pin;

#[cfg(not(target_os = "linux"))]
impl Environment {
    pub fn inspect_all() -> Result<Self> {
        anyhow::bail!("measurement requires Linux affinity and cache topology")
    }

    pub fn inspect(_: Option<Placement>, _: usize) -> Result<Self> {
        anyhow::bail!("measurement requires Linux affinity and cache topology")
    }
}
#[cfg(not(target_os = "linux"))]
pub fn pin(_: usize) -> Result<usize> {
    anyhow::bail!("measurement requires Linux affinity")
}

#[test]
fn physical_placement_checks_topology_not_cpu_numbering() {
    let cpu = |id, core| Cpu {
        id,
        package: 1,
        core,
        kind: "model".into(),
        siblings: id.to_string(),
        numa: Some(0),
        frequency_khz: None,
        line_bytes: 64,
    };
    let mut env = Environment {
        os: String::new(),
        policy: String::new(),
        explicit: true,
        initial_affinity: vec![11],
        smt_active: Some(true),
        control: Some(cpu(11, 4)),
        cpus: vec![cpu(9, 1), cpu(3, 7)],
        line_bytes: 64,
    };
    env.check(true).unwrap();
    env.cpus[1] = cpu(3, 4);
    assert!(env.check(true).is_err());
    env.cpus[1] = cpu(3, 1);
    assert!(env.check(true).is_err());
    env.cpus[1] = cpu(9, 2);
    assert!(env.check(true).is_err());
    env.cpus[1] = cpu(3, 2);
    env.cpus[1].kind = "different".into();
    assert!(env.check(true).is_err());
    env.cpus.clear();
    assert!(env.check(true).is_err());
    #[cfg(target_os = "linux")]
    assert!(pin(rustix::thread::CpuSet::MAX_CPU).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn automatic_uses_any_adequate_class_and_preserves_spare_control_cores() {
    let cpu = |id, core, kind: &str, line_bytes| {
        Ok(Cpu {
            id,
            package: 0,
            core,
            kind: kind.into(),
            line_bytes,
            siblings: id.to_string(),
            numa: None,
            frequency_khz: None,
        })
    };
    for (kinds, widths, expected, control) in [
        (["A", "B", "B"], [64; 3], [1, 2], 0),
        (["A", "B", "A"], [64; 3], [0, 2], 1),
        (["A"; 3], [64, 128, 128], [1, 2], 0),
        (["A"; 3], [64; 3], [0, 1], 2),
    ] {
        let candidates = (0..3).map(|id| cpu(id, id, kinds[id], widths[id]));
        let (spare, workers) = linux::automatic(candidates, 2).unwrap();
        assert_eq!(spare.unwrap().id, control);
        assert_eq!(
            workers.into_iter().map(|c| c.id).collect::<Vec<_>>(),
            expected
        );
    }
    let smt = || [cpu(0, 0, "A", 64), cpu(2, 0, "A", 64), cpu(7, 1, "A", 64)].into_iter();
    assert_eq!(linux::maximum(smt()).unwrap(), 2);
    assert_eq!(
        linux::maximum([cpu(1, 0, "A", 64), cpu(2, 1, "B", 64), cpu(3, 2, "B", 64)].into_iter())
            .unwrap(),
        2
    );
    let (control, workers) = linux::automatic(smt(), 2).unwrap();
    assert!(control.is_none());
    assert_eq!(workers[1].id, 7);
    assert!(linux::automatic(smt(), 3).is_err());
}
