use crate::{
    digest, hash,
    input::{Config, GENERATOR, Mode},
    placement::{Environment, Placement},
    schedule::Schedule,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs};
use stm_workloads::bank;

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
    fn current(sha: &str) -> Result<Option<Self>> {
        let path = std::env::current_exe()?.with_file_name(format!("stm-bench.{sha}.g05.json"));
        if !path.try_exists()? {
            eprintln!("G05 not reviewed for this binary. Unreviewed binary.");
            return Ok(None);
        }
        let audit: Self = serde_json::from_slice(&fs::read(path)?)?;
        audit.check(sha)?;
        Ok(Some(audit))
    }

    fn check(&self, sha: &str) -> Result<()> {
        ensure!(
            self.result == "pass"
                && !self.review.trim().eq_ignore_ascii_case(sha)
                && self
                    .review
                    .split(|c: char| !c.is_ascii_hexdigit())
                    .any(|token| token.eq_ignore_ascii_case(sha))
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
    diagnostic: bool,
    conditions: String,
    pub generator_id: String,
    generator_revision: String,
    generator_settings: String,
    input_generator: String,
    transactions: BTreeMap<String, (u32, String, u32, u32)>,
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
        macro_rules! transaction {
            ($name:ident) => {{
                use bank::$name::{K, PROGRAM_HASH, READ_BOUND, WRITE_BOUND};
                (
                    stringify!($name).to_owned(),
                    (K, format!("{PROGRAM_HASH:016x}"), READ_BOUND, WRITE_BOUND),
                )
            }};
        }
        let transactions = [
            transaction!(read8),
            transaction!(increment),
            transaction!(transfer),
        ]
        .into();
        Ok(Self {
            binary_sha256,
            diagnostic: cfg!(feature = "diagnostic"),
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
    source_sha256: String,
    pub mode: Mode,
    pub schedule: Schedule,
    pub environment: Environment,
    pub build: Build,
    pub environment_id: String,
    pub build_id: String,
    g05: Option<Audit>,
}

impl Manifest {
    pub fn new(source: &str, mode: Mode, placement: Option<Placement>) -> Result<Self> {
        mode.check_build()?;
        let source_sha256 = digest(source);
        let source: Config = toml::from_str(source)?;
        ensure!(
            !source.full || placement.is_some(),
            "full suite requires explicit control and worker CPUs"
        );
        let count = source.workers.iter().copied().max().unwrap_or_default();
        let environment = Environment::inspect(placement, count)?;
        let config = source.resolve(mode, environment.cpus.len())?;
        let build = Build::inspect()?;
        let g05 = Audit::current(&build.binary_sha256)?;
        let environment_id = hash(&environment)?;
        let build_id = hash(&(&build, &g05))?;
        Ok(Self {
            schema_version: 3,
            source_sha256,
            mode,
            schedule: Schedule::generate(&config)?,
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
            "unreviewed"
        }
    }

    pub fn refresh_for_run(&mut self) -> Result<()> {
        self.check_schedule(Schedule::generate(&self.config)?)?;
        let current = Audit::current(&self.build.binary_sha256)
            .context("invalid G05 receipt, check approval and generate a new plan")?;
        ensure!(
            current == self.g05,
            "G05 receipt changed, generate a new plan"
        );
        self.environment.refresh()?;
        self.environment_id = hash(&self.environment)?;
        Ok(())
    }

    pub fn verify_metadata(&self, source: &str) -> Result<()> {
        ensure!(
            self.source_sha256 == digest(source),
            "changed configuration"
        );
        let source: Config = toml::from_str(source)?;
        self.mode.check_build()?;
        let resolved = source.resolve(self.mode, self.environment.cpus.len())?;
        ensure!(
            hash(&resolved)? == hash(&self.config)?,
            "changed configuration"
        );
        ensure!(
            self.schema_version == 3
                && self.build == Build::inspect()?
                && self.build_id == hash(&(&self.build, &self.g05))?,
            "inconsistent build, generator or audit"
        );
        if let Some(audit) = &self.g05 {
            audit.check(&self.build.binary_sha256)?;
        }
        self.environment.check(self.config.full)?;
        ensure!(
            self.environment_id == hash(&self.environment)?,
            "inconsistent environment"
        );
        Ok(())
    }

    pub fn check_schedule(&self, regenerated: Schedule) -> Result<()> {
        ensure!(
            self.schedule == regenerated,
            "changed schedule or planned inputs"
        );
        Ok(())
    }
}
