use super::*;

#[test]
fn exact_integer_bins_and_invalid_deltas() -> Result<()> {
    let bins = BTreeMap::from([(0, 2), (1, 1), (17, 3), (u64::MAX, 1)]);
    let encoded = histogram::encode(bins.clone())?;
    assert_eq!(encoded, [(0, 2), (1, 1), (16, 3), (u64::MAX - 17, 1)]);
    assert_eq!(histogram::decode(encoded, 7)?, bins);
    for invalid in [
        vec![],
        vec![(0, 0)],
        vec![(1, 1), (0, 1)],
        vec![(u64::MAX, 1), (1, 1)],
        vec![(1, 1); 3],
    ] {
        assert!(histogram::decode(invalid, 2).is_err());
    }
    Ok(())
}

// Use the very same sample on each side of the archive, including the
// unencoded byte count in the report. The fixture repeats one job to
// exercise every file position without scheduling another experiment.
pub(in crate::controlled) fn roundtrip(
    c: Condition,
    mode: Mode,
    job: &Job,
    row: &Row,
) -> Result<()> {
    let root = std::env::temp_dir().join(format!("controlled-group-{}", std::process::id()));
    let dir = root.join("source");
    let copy = root.join("copy");
    fs::create_dir(&root)?;
    fs::create_dir(&dir)?;
    fs::create_dir(&copy)?;
    separate(&dir, &copy)?;
    assert!(separate(&dir, &dir.join("nested")).is_err());
    assert!(check_space(&File::open(&dir)?, u64::MAX).is_err());
    let g = Group {
        condition: c,
        mode,
        seed: 12,
        q: 3,
        jobs: vec![job.clone(); 16],
        latency_row_bytes: schedule::DEFAULT_LATENCY_BYTES,
        input_hash: String::new(),
    };
    let mut inventory = Vec::new();
    let mut memory = Vec::new();
    for index in 0..16 {
        let path = dir.join(format!("{index:02}.json.zst"));
        let saved = Saved {
            plan: "plan".into(),
            group: 5,
            index,
            job: job.clone(),
            row: row.clone().map_bins(histogram::encode)?,
        };
        let expected = details::write(io::sink(), &saved)?;
        let limit = expected.compression.compressed_bytes;
        let meta = archive(&path, &saved, limit)?;
        assert_eq!(meta, expected);
        assert_eq!(&load_row(&path, &meta, "plan", 5, &g, index, None)?, row);
        inventory.push(meta);
        memory.push(summary::reduce(row)?);
        if index == 0 {
            let overflow = root.join("overflow.json.zst");
            assert!(archive(&overflow, &saved, limit - 1).is_err());
            assert_eq!(fs::read(overflow)?, fs::read(&path)?);
        }
    }
    assert!(read_group(&dir, "plan", 5, &g, None).is_err());
    finish(&dir, &inventory)?;
    let restored = read_group(&dir, "plan", 5, &g, Some(&copy))?;
    let reports = [root.join("before"), root.join("after")];
    for (out, samples) in reports.iter().zip([memory, restored]) {
        fs::create_dir(out)?;
        // Compare calibration using the recorded elapsed times as a
        // synthetic throughput group. Keep the real histogram group too.
        let mut throughput = g.clone();
        throughput.mode = Mode::Throughput;
        let rates = samples.clone();
        summary::write(
            out,
            &[(g.clone(), Ok(samples)), (throughput, Ok(rates))],
            "pilot",
        )?;
    }
    for table in ["summary.csv", "paired.csv", "report.md", "calibration.json"] {
        assert_eq!(
            fs::read(reports[0].join(table))?,
            fs::read(reports[1].join(table))?
        );
    }
    let path = copy.join("00.json.zst");
    let read = |meta: &Archive| load_row(&path, meta, "plan", 5, &g, 0, None);
    let mut meta = inventory[0].clone();
    meta.sha256 = "0".repeat(64);
    assert!(read(&meta).is_err());
    meta = inventory[0].clone();
    meta.compression.bytes = g.row_limit() + 1;
    assert!(read(&meta).is_err());
    let mut frame = fs::read(&path)?;
    frame.extend(zstd::encode_all(io::empty(), 3)?);
    fs::write(&path, &frame)?;
    let mut tampered = serde_json::to_value(&inventory[0])?;
    tampered["compression"]["compressed_bytes"] = frame.len().into();
    tampered["compression"]["compressed_sha256"] = crate::digest(frame).into();
    let err = read(&serde_json::from_value(tampered)?).unwrap_err();
    assert!(err.to_string().contains("trailing data"));
    assert!(read_group(&dir, "plan", 5, &g, None).is_ok());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn distinct_latencies_roundtrip_without_rounding() -> Result<()> {
    // Exercise thousands of bins with irregular gaps, including timestamp zero.
    let mut state = 0x9e3779b97f4a7c15u64;
    let bins: BTreeMap<_, _> = (0..100_000u64)
        .map(|i| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (if i == 0 { 0 } else { (i << 32) | (state >> 32) }, 1)
        })
        .collect();
    let encoded = histogram::encode(bins.clone())?;
    let mut bytes = Vec::new();
    let archive = details::write(&mut bytes, &encoded)?;
    assert!(archive.compression.compressed_bytes > schedule::DEFAULT_LATENCY_BYTES);
    let decoded = serde_json::from_reader(zstd::Decoder::new(bytes.as_slice())?)?;
    assert_eq!(histogram::decode(decoded, bins.len())?, bins);
    Ok(())
}
