//! Recheck the files approved by bench/g05.py before starting a measured suite.
use super::Build;
use crate::{budget::LIMIT, estimate::add};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

const MAX_METADATA: u64 = 4 * 1024 * 1024;
const FILES: [&str; 7] = [
    "artifact.json",
    "stm-bench",
    "expanded.rs",
    "link.map",
    "tree.txt",
    "disassembly.txt",
    "symbols.txt",
];

pub(super) fn file_sha256(path: &Path) -> Result<String> {
    let length = path.metadata()?.len();
    ensure!(length <= LIMIT, "executable too large");
    hash_bytes(path, length)
}

fn hash_bytes(path: &Path, length: u64) -> Result<String> {
    let mut file = fs::File::open(path)?.take(add(length, 1)?);
    let mut hash = Sha256::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        let count = file.read(&mut chunk)?;
        if count == 0 {
            ensure!(file.limit() == 1, "size changed while hashing");
            return Ok(crate::hex(hash.finalize()));
        }
        hash.update(&chunk[..count]);
    }
}

// Only the receipts, inventory, Cargo artifact and review are metadata.
// Never buffer the executable, map, expansion or disassembly in memory.
fn read_text(path: &Path) -> Result<String> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_METADATA,
        "invalid G05 metadata {}",
        path.display()
    );
    let mut text = String::new();
    fs::File::open(path)?
        .take(MAX_METADATA + 1)
        .read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= MAX_METADATA, "G05 metadata too large");
    Ok(text)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = read_text(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))
}

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Audit {
    result: String,
    writer_id_bits: BTreeMap<String, u32>,
    binary_sha256: String,
    pub(super) evidence: String,
    hashes: BTreeMap<String, String>,
    review: String,
}

impl Audit {
    pub(crate) fn current(sha: &str) -> Result<Option<Self>> {
        let path = std::env::current_exe()?.with_file_name(format!("stm-bench.{sha}.g05.json"));
        if !path.try_exists()? {
            eprintln!("G05 not reviewed for this binary. Unreviewed binary.");
            return Ok(None);
        }
        let audit: Self = read_json(&path)?;
        audit.check(sha)?;
        Ok(Some(audit))
    }

    pub(crate) fn check(&self, sha: &str) -> Result<()> {
        ensure!(
            self.result == "pass"
                && self.writer_id_bits == crate::writer::inventory()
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
        for key in FILES {
            ensure!(
                self.hashes
                    .get(key)
                    .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())),
                "missing G05 evidence {key}"
            );
        }
        Ok(())
    }

    pub(super) fn verify_evidence(&self, build: &Build) -> Result<()> {
        check_artifact(&self.verify_files()?.join("artifact.json"), build)
    }

    #[cfg(all(feature = "explicit-layout", target_os = "linux"))]
    pub(crate) fn verify_controlled(&self) -> Result<()> {
        self.verify_experiment("controlled", vec!["explicit-layout"])
    }

    #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
    pub(crate) fn verify_pool(&self) -> Result<()> {
        self.verify_experiment("pool", vec!["explicit-layout", "pool-evaluation"])
    }

    #[cfg(all(feature = "codegen-evaluation", target_os = "linux"))]
    pub(crate) fn verify_codegen(&self) -> Result<()> {
        self.verify_experiment("codegen", vec!["codegen-evaluation"])
    }

    #[cfg(all(
        any(feature = "explicit-layout", feature = "codegen-evaluation"),
        target_os = "linux"
    ))]
    fn verify_experiment(&self, name: &str, mut features: Vec<&str>) -> Result<()> {
        use serde_json::{Value, json};
        let artifact: Value = read_json(&self.verify_files()?.join("artifact.json"))?;
        let exe = std::env::current_exe()?;
        let variant = if cfg!(feature = "diagnostic") {
            features.insert(0, "diagnostic");
            "-diagnostic"
        } else {
            ""
        };
        let suffix = format!("target/{name}{variant}/release/stm-bench");
        ensure!(
            artifact["reason"] == "compiler-artifact"
                && artifact["target"]["name"] == "stm-bench"
                && artifact["target"]["kind"] == json!(["bin"])
                && artifact["profile"]["test"] == false
                && artifact["profile"]["opt_level"] == "3"
                && artifact["features"] == json!(features)
                && artifact["executable"] == json!(exe)
                && exe.ends_with(suffix),
            "wrong {name} G05 artifact"
        );
        Ok(())
    }

    fn verify_files(&self) -> Result<&Path> {
        let dir = Path::new(&self.evidence);
        ensure!(
            dir.is_absolute() && dir.canonicalize()? == dir,
            "invalid G05 evidence directory"
        );
        let receipt: Self = read_json(&dir.join("g05.json"))?;
        ensure!(&receipt == self, "g05.json differs from planned approval");
        let hashes: BTreeMap<String, String> = read_json(&dir.join("hashes.json"))?;
        ensure!(
            hashes == self.hashes && hashes.len() == FILES.len(),
            "hashes.json differs from approved inventory"
        );
        let notes = read_text(&dir.join("review.md")).context("missing or invalid review.md")?;
        ensure!(
            notes.replace("\r\n", "\n").replace('\r', "\n").trim() == self.review,
            "review.md differs from approval"
        );
        // Reject an impossible inventory before reading any of its payloads.
        let mut total = 0;
        let mut lengths = [0; FILES.len()];
        for (key, length) in FILES.into_iter().zip(&mut lengths) {
            let path = dir.join(key);
            let meta = path
                .symlink_metadata()
                .with_context(|| format!("missing {key}"))?;
            ensure!(meta.is_file(), "invalid file {key}");
            *length = meta.len();
            ensure!(
                key != "artifact.json" || *length <= MAX_METADATA,
                "artifact.json too large"
            );
            total = add(total, *length)?;
            ensure!(total <= LIMIT, "G05 evidence too large for storage budget");
        }
        for (key, length) in FILES.into_iter().zip(lengths) {
            let actual =
                hash_bytes(&dir.join(key), length).with_context(|| format!("hashing {key}"))?;
            ensure!(
                hashes.get(key) == Some(&actual),
                "SHA-256 mismatch for {key}"
            );
        }
        Ok(dir)
    }
}

// Keep these conditions aligned with check_artifact in bench/g05.py.
fn check_artifact(path: &Path, build: &Build) -> Result<()> {
    use serde_json::{Value, json};
    let artifact: Value = read_json(path)?;
    let exe = std::env::current_exe()?;
    let (suffix, features) = match (build.version64, build.diagnostic) {
        (false, false) => ("target/release/stm-bench", json!([])),
        (false, true) => ("target/diagnostic/release/stm-bench", json!(["diagnostic"])),
        (true, false) => ("target/version64/release/stm-bench", json!(["version64"])),
        (true, true) => (
            "target/version64-diagnostic/release/stm-bench",
            json!(["diagnostic", "version64"]),
        ),
    };
    ensure!(
        artifact["reason"] == "compiler-artifact"
            && artifact["target"]["name"] == "stm-bench"
            && artifact["target"]["kind"] == json!(["bin"])
            && artifact["profile"]["test"] == false
            && artifact["profile"]["opt_level"] == "3"
            && artifact["features"] == features
            && artifact["executable"] == json!(exe)
            && exe.ends_with(suffix),
        "wrong G05 artifact.json for {suffix}"
    );
    ensure!(
        build
            .conditions
            .lines()
            .any(|l| l == r#"PROFILE="release""#)
            && build.conditions.lines().any(|l| l == r#"OPT_LEVEL="3""#),
        "G05 requires a release build with opt-level 3"
    );
    Ok(())
}
