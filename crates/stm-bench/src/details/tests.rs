use super::*;
use crate::digest;
use serde_json::{Value, json};

#[test]
fn only_accepted_bytes_enter_the_digests() -> Result<()> {
    #[derive(Default)]
    struct Short(Vec<u8>);
    impl Write for Short {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let n = bytes.len().min(7);
            self.0.extend_from_slice(&bytes[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let value = json!({"x": "x".repeat(BUFFER + 3)});
    let mut short = Short::default();
    let result = write(&mut short, &value)?;
    assert_eq!(result.sha256, crate::hash(&value)?);
    assert_eq!(result.compression.compressed_sha256, digest(&short.0));
    assert_eq!(write(io::sink(), &value)?, result);
    assert!(write(&mut [0u8; 16][..], &value).is_err());
    Ok(())
}

#[test]
fn reject_false_sizes_hashes_and_excess_output() -> Result<()> {
    let mut frame = Vec::new();
    let meta = write(&mut frame, &json!({"a":1}))?.compression;
    let check = |m: &Compression, limit| decode::<Value>(&frame[..], m, limit);
    assert!(check(&meta, meta.bytes).is_ok());
    assert!(check(&meta, meta.bytes - 1).is_err());
    for change in [
        |m: &mut Compression| m.bytes -= 1,
        |m: &mut Compression| m.bytes += 1,
        |m: &mut Compression| m.bytes = u64::MAX,
        |m: &mut Compression| m.compressed_bytes -= 1,
        |m: &mut Compression| m.compressed_bytes += 1,
        |m: &mut Compression| m.compressed_sha256 = "0".repeat(64),
        |m: &mut Compression| m.codec = "unknown".to_owned(),
        |m: &mut Compression| m.level += 1,
    ] {
        let mut bad = meta.clone();
        change(&mut bad);
        assert!(check(&bad, u64::MAX).is_err());
    }
    assert!(worker_limit(Mode::Diagnostic, usize::MAX, usize::MAX).is_err());
    // A small false declaration must not let a long valid whitespace
    // suffix disappear at an apparent EOF.
    let raw = format!("{{}}{}", " ".repeat(4 * BUFFER));
    let bytes = zstd::encode_all(raw.as_bytes(), LEVEL)?;
    for length in [2, raw.len() as u64] {
        let expected = Compression {
            bytes: length,
            compressed_bytes: bytes.len() as u64,
            compressed_sha256: digest(&bytes),
            ..meta.clone()
        };
        assert!(decode::<Value>(&bytes[..], &expected, length).is_err());
    }
    Ok(())
}

#[test]
fn reject_corruption_truncation_second_frames_and_large_windows_even_if_rehashed() -> Result<()> {
    let mut frame = Vec::new();
    let metadata = write(&mut frame, &json!({"a":1}))?;
    let check = |bytes: &[u8]| {
        let mut expected = metadata.compression.clone();
        expected.compressed_bytes = bytes.len() as u64;
        expected.compressed_sha256 = digest(bytes);
        decode::<Value>(bytes, &expected, expected.bytes)
    };
    for len in 0..frame.len() {
        assert!(check(&frame[..len]).is_err());
    }
    let mut corrupt = frame.clone();
    corrupt[0] ^= 1;
    assert!(check(&corrupt).is_err());
    let mut encoder = zstd::Encoder::new(Vec::new(), LEVEL)?;
    encoder.window_log(WINDOW_LOG + 1)?;
    encoder.write_all(b"{\"a\":1}")?;
    let large = encoder.finish()?;
    assert_eq!(zstd::decode_all(&large[..])?, b"{\"a\":1}");
    assert!(check(&large).is_err());
    for extra in [
        vec![0],
        frame.clone(),
        zstd::encode_all(io::empty(), LEVEL)?,
    ] {
        let mut appended = frame.clone();
        appended.extend(extra);
        assert!(
            check(&appended)
                .unwrap_err()
                .to_string()
                .contains("trailing data")
        );
    }
    Ok(())
}

// Compare a single observation before and after storage, never the
// outcomes or timings of two independent concurrent runs.
#[cfg(target_os = "linux")]
#[test]
fn storage_preserves_all_requests_final_state_verification_and_three_tables() -> Result<()> {
    use std::fs;
    let root = std::env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("storage-roundtrip-{}", std::process::id()));
    fs::create_dir(&root)?;
    let tables = [root.join("before"), root.join("after")];
    for dir in &tables {
        fs::create_dir(dir)?;
    }
    let modes = if cfg!(feature = "diagnostic") {
        &[Mode::Diagnostic][..]
    } else {
        &[Mode::Throughput, Mode::Latency][..]
    };
    for &mode in modes {
        for suite in [
            include_str!("../../../../bench/smoke.toml"),
            include_str!("../../../../bench/smoke-extended.toml"),
        ] {
            // Each measurement pins its control thread. Keep that affinity
            // local so the next suite sees the original set of allowed CPUs.
            std::thread::scope(|scope| {
                scope
                    .spawn(|| compare_suite(suite, mode, &tables))
                    .join()
                    .unwrap()
            })?;
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn compare_suite(suite: &str, mode: Mode, tables: &[std::path::PathBuf; 2]) -> Result<()> {
    use crate::{
        Input, Manifest, Trial, lookup,
        measure::Measurement,
        stats::Stats,
        summary::{Sample, Summary},
    };
    use std::fs;
    let source = suite
        .replace("throughput", &format!("{mode:?}").to_ascii_lowercase())
        .replace(
            "1000",
            if mode == Mode::Throughput {
                "1000"
            } else {
                "100"
            },
        );
    let manifest = Manifest::new(&source, mode, None)?;
    let cfg = &manifest.config;
    let mut reports = [Summary::default(), Summary::default()];
    for group in cfg.groups() {
        let input = group.generate(cfg.requests_per_worker);
        let expected = serde_json::to_vec(&input)?;
        let mut frame = Vec::new();
        let meta = write(&mut frame, &input)?;
        assert_eq!(
            meta,
            manifest.schedule.inputs[&group.file().display().to_string()]
        );
        assert_eq!(zstd::decode_all(&frame[..])?, expected);
        let (replayed, hash) =
            decode::<Input>(&frame[..], &meta.compression, expected.len() as u64)?;
        assert_eq!(hash, digest(&expected));
        assert_eq!(serde_json::to_vec(&replayed)?, expected);
        let maximum = worker_limit(mode, group.workers, cfg.requests_per_worker)?;
        for limit in group.limits(cfg) {
            for (order, id) in group.order(cfg) {
                let trial = Trial {
                    manifest: &manifest,
                    group,
                    limit,
                    order,
                    backend: lookup(id, cfg.version_bits)?,
                    input: &replayed,
                    input_hash: &hash,
                };
                let policy = stm::Policy::max_attempts(limit)
                    .unwrap()
                    .with_instruction_budget(cfg.instruction_budget);
                let original = (trial.backend.measure)(&trial, policy)?;
                trial.check(&original)?;
                let raw = serde_json::to_vec(&original)?;
                frame.clear();
                let meta = write(&mut frame, &original)?;
                assert_eq!(zstd::decode_all(&frame[..])?, raw);
                assert_eq!(meta.sha256, digest(&raw));
                assert_eq!(meta.compression.compressed_sha256, digest(&frame));
                let (restored, sha) =
                    decode::<Measurement>(&frame[..], &meta.compression, maximum)?;
                assert_eq!(serde_json::to_vec(&restored)?, raw);
                assert_eq!(original.workers, restored.workers);
                assert_eq!(original.final_cells, restored.final_cells);
                let row = trial.row(&original, true, meta.clone());
                for (report, data) in reports.iter_mut().zip([&original, &restored]) {
                    trial.check_row(&row)?;
                    trial.check_details(&row, data, sha.clone())?;
                    let stats = Stats::checked(&row, data, true)?;
                    report.rows.push(Sample {
                        row: trial.row(data, true, meta.clone()),
                        stats,
                    });
                }
            }
        }
    }
    for (report, dir) in reports.iter().zip(tables) {
        assert_eq!(report.rows.len(), manifest.schedule.rows.len());
        report.write(dir, &manifest, &crate::budget::Budget::default())?;
    }
    for table in ["paired.csv", "summary.csv", "report.md"] {
        assert_eq!(
            fs::read(tables[0].join(table))?,
            fs::read(tables[1].join(table))?
        );
    }
    Ok(())
}
