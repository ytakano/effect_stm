use crate::{
    digest, hash,
    input::{Config, GENERATOR},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
use stm_workloads::bank;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cpu {
    pub id: usize,
    package: usize,
    core: usize,
    frequency_khz: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    os: String,
    model: String,
    policy: String,
    pub cpus: Vec<Cpu>,
    pub line_bytes: usize,
}

#[cfg(target_os = "linux")]
impl Environment {
    fn inspect(count: usize) -> Result<Self> {
        use rustix::thread::{CpuSet, sched_getaffinity};
        let allowed = sched_getaffinity(None)?;
        let mut cores = BTreeSet::new();
        let mut cpus = vec![];
        let mut line_bytes = 0;
        for id in (0..CpuSet::MAX_CPU).filter(|&i| allowed.is_set(i)) {
            let read = |path: &str| -> Result<usize> {
                Ok(
                    fs::read_to_string(format!("/sys/devices/system/cpu/cpu{id}/{path}"))?
                        .trim()
                        .parse()?,
                )
            };
            let package = read("topology/physical_package_id")?;
            let core = read("topology/core_id")?;
            if cores.insert((package, core)) {
                let frequency_khz = read("cpufreq/scaling_cur_freq").ok().map(|v| v as u64);
                cpus.push(Cpu {
                    id,
                    package,
                    core,
                    frequency_khz,
                });
                line_bytes = line_bytes.max(read("cache/index0/coherency_line_size")?);
                if cpus.len() == count {
                    break;
                }
            }
        }
        ensure!(cpus.len() == count, "insufficient distinct physical cores");
        let os = fs::read_to_string("/proc/version")?.trim().to_string();
        let model = fs::read_to_string("/proc/cpuinfo")?
            .lines()
            .find(|s| s.starts_with("model name"))
            .unwrap_or("unknown")
            .to_string();
        let policy = "ascending allowed CPU, one per physical core, fixed across backends; default OS preemption, interrupts enabled; std::time::Instant; full separate-store warmup".to_owned();
        Ok(Self {
            os,
            model,
            cpus,
            line_bytes,
            policy,
        })
    }
}

#[cfg(target_os = "linux")]
pub fn pin(cpu: usize) -> Result<usize> {
    use rustix::thread::{CpuSet, sched_getcpu, sched_setaffinity};
    let mut set = CpuSet::new();
    set.set(cpu);
    sched_setaffinity(None, &set)?;
    let actual = sched_getcpu();
    ensure!(actual == cpu, "worker CPU mismatch");
    Ok(actual)
}

#[cfg(not(target_os = "linux"))]
impl Environment {
    fn inspect(_: usize) -> Result<Self> {
        anyhow::bail!("measurement requires Linux affinity and cache topology")
    }
}
#[cfg(not(target_os = "linux"))]
pub fn pin(_: usize) -> Result<usize> {
    anyhow::bail!("measurement requires Linux affinity")
}

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Audit {
    result: String,
    binary_sha256: String,
    evidence: String,
    hashes: BTreeMap<String, String>,
    review: String,
}

impl Audit {
    fn check(&self, sha: &str) -> Result<()> {
        ensure!(
            self.result == "pass"
                && !self.review.trim().is_empty()
                && !self.evidence.is_empty()
                && self.binary_sha256 == sha
                && self.hashes.get("stm-bench").is_some_and(|v| v == sha),
            "invalid G05 receipt"
        );
        for key in [
            "artifact.json",
            "expanded.rs",
            "link.map",
            "tree.txt",
            "disassembly.txt",
            "symbols.txt",
        ] {
            ensure!(
                self.hashes
                    .get(key)
                    .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())),
                "missing G05 evidence {key}"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub binary_sha256: String,
    conditions: String,
    pub generator_id: String,
    generator_revision: String,
    generator_settings: String,
    input_generator: String,
    transactions: BTreeMap<String, (u32, String)>,
}

impl Build {
    fn inspect() -> Result<Self> {
        let generator_revision = env!("GENERATOR_REVISION").to_owned();
        let generator_settings = String::from(
            "stm_module! AOT; verified forward TIR; inline helpers; unrolled loops; static and metered budgets; checked u32 arithmetic; linear logs; no external backoff",
        );
        let generator_id = hash(&(&generator_revision, &generator_settings))?;
        #[cfg(target_os = "linux")]
        let binary_sha256 = digest(fs::read("/proc/self/exe")?);
        #[cfg(not(target_os = "linux"))]
        let binary_sha256 = digest(fs::read(std::env::current_exe()?)?);
        let conditions = include_str!(concat!(env!("OUT_DIR"), "/build.txt")).to_owned();
        let transactions = [
            ("read8", bank::read8::K, bank::read8::PROGRAM_HASH),
            (
                "increment",
                bank::increment::K,
                bank::increment::PROGRAM_HASH,
            ),
            ("transfer", bank::transfer::K, bank::transfer::PROGRAM_HASH),
        ]
        .map(|(name, k, p)| (name.to_owned(), (k, format!("{p:016x}"))))
        .into();
        Ok(Self {
            binary_sha256,
            conditions,
            generator_id,
            generator_revision,
            generator_settings,
            input_generator: GENERATOR.into(),
            transactions,
        })
    }
}

#[test]
fn generator_revision_includes_nested_pool_codegen() {
    // Keep this inventory independent of the build script's directory walk.
    // Order is by crate, then by sorted path components within each crate.
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources = Vec::new();
    for path in [
        "../stm-ir/src/hash.rs",
        "../stm-ir/src/lib.rs",
        "../stm-ir/src/pool.rs",
        "../stm-ir/src/values.rs",
        "../stm-compiler/src/enums.rs",
        "../stm-compiler/src/generate/pool.rs",
        "../stm-compiler/src/generate.rs",
        "../stm-compiler/src/lib.rs",
        "../stm-macros/src/lib.rs",
    ] {
        sources.extend_from_slice(path.as_bytes());
        sources.extend(fs::read(base.join(path)).unwrap());
    }
    assert_eq!(env!("GENERATOR_REVISION"), digest(sources));
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub config: Config,
    pub environment: Environment,
    pub build: Build,
    pub environment_id: String,
    pub build_id: String,
    g05: Option<Audit>,
}

impl Manifest {
    pub fn new(config: Config) -> Result<Self> {
        let environment = Environment::inspect(*config.workers.iter().max().unwrap())?;
        let build = Build::inspect()?;
        let receipt = std::env::current_exe()?
            .with_file_name(format!("stm-bench.{}.g05.json", build.binary_sha256));
        let g05 = if receipt.try_exists()? {
            let audit: Audit = serde_json::from_slice(&fs::read(receipt)?)?;
            audit.check(&build.binary_sha256)?;
            Some(audit)
        } else {
            eprintln!("G05 not reviewed for this binary. Diagnostic run only.");
            None
        };
        let environment_id = hash(&environment)?;
        let build_id = hash(&(&build, &g05))?;
        Ok(Self {
            schema_version: 1,
            config,
            environment,
            build,
            environment_id,
            build_id,
            g05,
        })
    }

    pub fn audit_status(&self) -> &'static str {
        if self.g05.is_some() {
            "reviewed"
        } else {
            "unreviewed, diagnostic run only"
        }
    }

    pub fn verify(&self) -> Result<()> {
        self.config.validate()?;
        ensure!(
            self.schema_version == 1
                && self.build == Build::inspect()?
                && self.build_id == hash(&(&self.build, &self.g05))?,
            "inconsistent build, generator or audit"
        );
        if let Some(audit) = &self.g05 {
            audit.check(&self.build.binary_sha256)?;
        }
        let env = &self.environment;
        let count = *self.config.workers.iter().max().unwrap();
        ensure!(
            env.cpus.len() == count
                && env
                    .cpus
                    .iter()
                    .map(|cpu| (cpu.package, cpu.core))
                    .collect::<BTreeSet<_>>()
                    .len()
                    == count
                && env.cpus.windows(2).all(|p| p[0].id < p[1].id)
                && self.environment_id == hash(env)?,
            "inconsistent environment"
        );
        Ok(())
    }
}
