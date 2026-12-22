use super::*;

fn fixture(kind: Kind) -> Group {
    Group {
        condition: Condition {
            kind,
            initial_free: match kind {
                Kind::Steady => 128,
                Kind::Grow => 0,
                Kind::Trim => 64,
            },
            requests: if kind == Kind::Steady {
                vec![16]
            } else {
                vec![]
            },
            readers: 0,
            samples: if kind == Kind::Steady { 0 } else { 2 },
            attempts: 8,
        },
        mode: if cfg!(feature = "diagnostic") {
            Mode::Diagnostic
        } else {
            Mode::Latency
        },
        seed: 101,
        backend: "tl2-bounded".into(),
        writer_id_bits: None,
        policies: POLICIES,
        input_hash: "logical_input".into(),
    }
}

#[test]
fn compact_group_roundtrip_and_failure_retention() -> Result<()> {
    let root = std::env::temp_dir().join(format!("pool-group-{}", std::process::id()));
    fs::create_dir(&root)?;
    for kind in [Kind::Steady, Kind::Grow, Kind::Trim] {
        let g = fixture(kind);
        let inputs = generate(&g.condition, g.seed);
        let dir = root.join(format!("{kind:?}"));
        let copy = dir.with_extension("copy");
        fs::create_dir(&dir)?;
        fs::create_dir(&copy)?;
        let mut rows = vec![];
        for (index, policy) in POLICIES.into_iter().enumerate() {
            let row = engine::run(&g, policy, &inputs, &[rustix::thread::sched_getcpu()])?;
            let saved = Saved {
                writer_id_bits: None,
                plan: "id".into(),
                group: 0,
                index,
                policy,
                inputs: inputs.clone(),
                row,
            };
            let path = dir.join(format!("raw-{index}.json.zst"));
            let raw = details::write(File::create_new(&path)?, &saved)?;
            let compressed = raw.compression.compressed_bytes;
            let expanded = raw.compression.bytes;
            raw.check_receipt(expanded, compressed)?;
            assert!(raw.check_receipt(expanded - 1, compressed).is_err());
            assert!(raw.check_receipt(expanded, compressed - 1).is_err());
            rows.push(Compact::from_raw(&g, &saved, raw)?);
        }
        let publish = |rows: &[Compact]| publish_group(&dir, "id", 0, &g, &inputs, rows);
        let inspect_dir = || inspect(&dir, "id", 0, &g, None);
        assert!(publish(&rows[..4]).is_err());
        rows[0].elapsed_ns += 1;
        assert!(publish(&rows).is_err());
        rows[0].elapsed_ns -= 1;
        let path = dir.join("raw-0.json.zst");
        let bytes = fs::read(&path)?;
        fs::write(&path, &bytes[..bytes.len() - 1])?;
        assert!(publish(&rows).is_err());
        assert_eq!(fs::read_dir(&dir)?.count(), 5);
        assert!(inspect_dir().is_err());
        fs::write(&path, &bytes)?;
        publish(&rows)?;
        assert!(!path.exists());
        assert_eq!(inspect(&dir, "id", 0, &g, Some(&copy))?, rows);
        assert_eq!(inspect(&copy, "id", 0, &g, None)?, rows);
        // Simulate interruption after publication, before cleanup.
        fs::write(&path, &bytes)?;
        assert!(inspect_dir().is_err());
        assert_eq!(fs::read(&path)?, bytes);
        // Recompute the inventory to exercise semantic checks independently.
        let inventory_path = copy.join("complete.json");
        let mut inventory: [Archive; 5] = read(&inventory_path, 4096)?;
        let mut reject = |value: Value, reason: &str| -> Result<()> {
            let row: Compact = serde_json::from_slice(&serde_json::to_vec(&value)?)?;
            inventory[0] = details::write(File::create(copy.join("0.json.zst"))?, &row)?;
            fs::write(&inventory_path, serde_json::to_vec(&inventory)?)?;
            let err = inspect(&copy, "id", 0, &g, None).unwrap_err().to_string();
            assert!(err.contains(reason), "{err}");
            Ok(())
        };
        let original = serde_json::to_value(&rows[0])?;
        let mut changed = original.clone();
        changed["initial_sha256"] = crate::digest("wrong image").into();
        reject(changed, "inconsistent initial image")?;
        let mut changed = original.clone();
        if kind == Kind::Steady {
            changed["metrics"]["steady"]["push"]["success"] = u32::MAX.into();
            reject(changed, "request totals")?;
            let mut changed = original.clone();
            if g.mode == Mode::Latency {
                let quantiles = &mut changed["metrics"]["steady"]["latency"]["hundredths_ns"];
                let different = if quantiles[2] == 0 { 100 } else { 0 };
                *quantiles = serde_json::json!([different, different, different]);
                reject(changed, "inconsistent pooled latency")?;
            } else {
                changed["metrics"]["steady"]["diagnostics"][0]["free"]["writes"] = u32::MAX.into();
                reject(changed, "allocator access totals")?;
                let mut changed = original.clone();
                changed["metrics"]["steady"]["diagnostics"][1]["search_nodes"] = 1.into();
                reject(changed, "search totals")?;
            }
        } else {
            changed["metrics"]["management"]["eligible"]["success"] = u32::MAX.into();
            reject(changed, "sample counts")?;
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
