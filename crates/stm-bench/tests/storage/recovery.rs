use super::*;

fn lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap()
        .split_inclusive('\n')
        .map(str::to_owned)
        .collect()
}

fn interrupted(f: &Fixture, dir: &str, starts: usize, rows: usize, tail: &str) {
    let out = f.0.join(dir);
    let started = out.join("started.txt");
    let records = out.join("runs.jsonl");
    fs::remove_file(out.join("complete")).unwrap();
    fs::write(&started, lines(&started)[..starts].concat()).unwrap();
    fs::write(&records, lines(&records)[..rows].concat() + tail).unwrap();
}

fn excluded(f: &Fixture, dir: &str, reason: &str) {
    let error = f.invoke(&["verify", dir], false);
    assert!(error.contains(reason), "{error}");
    f.invoke(&["summarize", dir], true);
    let text = fs::read_to_string(f.0.join(dir).join("report.md")).unwrap();
    assert!(text.contains(reason), "{text}");
}

fn refused(f: &Fixture, dir: &str, reason: &str) {
    let error = f.invoke(&["resume", dir, "--out", "store/refused"], false);
    assert!(error.contains(reason), "{error}");
    assert!(!f.0.join("store/refused").exists());
}

#[test]
fn resume_requires_a_plan_approval_and_unambiguous_journals() {
    let f = Fixture::new("resume-errors");
    fs::create_dir_all(f.isolated().parent().unwrap()).unwrap();
    copy_executable(BIN, f.isolated());
    f.plan("store/a");
    f.invoke(&STRICT_RUN[..5], true);
    refused(&f, "store/out", "G05 approval required");
    let out = f.0.join("store/out");
    let rows = out.join("runs.jsonl");
    let records = lines(&rows);
    interrupted(&f, "store/out", 6, 5, records[5].trim_end());
    excluded(&f, "store/out", "unterminated JSONL");
    fs::write(&rows, records[..5].concat() + &records[5][..21]).unwrap();
    excluded(&f, "store/out", "bad run");
    for tail in [
        r#"{"schema_version":6,"run_id":"unexpected"#,
        r#"{"not_a_run":"#,
        "invalid\n",
    ] {
        fs::write(&rows, records[..5].concat() + tail).unwrap();
        for cmd in ["verify", "summarize"] {
            let err = f.invoke(&[cmd, "store/out"], false);
            assert!(err.contains("bad run"), "{err}");
        }
    }
    fs::write(&rows, records[..4].concat() + &records[4][..21]).unwrap();
    for cmd in ["verify", "summarize"] {
        f.invoke(&[cmd, "store/out"], false);
    }
}

// A passing G05 preflight always needs a release executable, even with an
// isolated fixture. Only these tests require cargo test --release.
#[cfg(not(debug_assertions))]
mod release {
    use super::*;

    fn fixture(tag: &str, seven: bool) -> Fixture {
        let f = Fixture::new(tag);
        synthetic_approval(&f, cfg!(feature = "diagnostic"));
        let path = f.0.join("input");
        let mut config = fs::read_to_string(&path)
            .unwrap()
            .replace("[11]", "[11, 29, 31]");
        if seven {
            let seven = include_str!("../../../../bench/smoke-seven.toml");
            let list = seven
                .split("backends = ")
                .nth(1)
                .unwrap()
                .split(']')
                .next()
                .unwrap();
            let old = config
                .lines()
                .find(|s| s.starts_with("backends = "))
                .unwrap();
            config = config.replace(old, &format!("backends = {list}]\nwriter_id_bits = 64"));
        }
        fs::write(path, config).unwrap();
        f.plan("store/a");
        f.invoke(STRICT_RUN, true);
        f
    }

    fn resume(f: &Fixture, prior: &str, next: &str, expected: &[String]) {
        let report = f.invoke(&["resume", prior, "--out", next], true);
        assert!(report.contains("0 excluded groups"), "{report}");
        let out = f.0.join(next);
        let starts = lines(&out.join("started.txt"));
        assert_eq!(starts, expected);
        let rows = lines(&out.join("runs.jsonl"));
        assert_eq!(rows.len(), starts.len());
        for (row, id) in rows.iter().zip(starts) {
            let row: Value = serde_json::from_str(row).unwrap();
            assert_eq!(row["run_id"], id.trim_end());
        }
        assert_eq!(
            fs::read_dir(out.join("workers")).unwrap().count(),
            expected.len()
        );
        assert!(
            f.invoke(&["verify", next], true)
                .contains("0 excluded groups")
        );
    }

    fn check_tables(f: &Fixture, dir: &str) {
        let out = f.0.join(dir);
        let dest = format!("{dir}-tables");
        f.invoke(&["summarize", dir], true);
        f.invoke(&["summarize", dir, "--out", &dest], true);
        for name in ["paired.csv", "summary.csv", "report.md"] {
            assert_eq!(
                fs::read(out.join(name)).unwrap(),
                fs::read(f.0.join(&dest).join(name)).unwrap()
            );
        }
        let meta: Value =
            serde_json::from_slice(&fs::read(out.join("manifest.json")).unwrap()).unwrap();
        let pairs = lines(&out.join("paired.csv"));
        let names = pairs[0].trim_end().split(',').collect::<Vec<_>>();
        let col = |name| names.iter().position(|&key| key == name).unwrap();
        let ids: Vec<_> = pairs
            .iter()
            .skip(1)
            .filter_map(|line| {
                let fields: Vec<_> = line.split(',').collect();
                (fields[col("operation")] == "all").then(|| json!(fields[col("run_id")]))
            })
            .collect();
        assert_eq!(meta["schedule"]["rows"], json!(ids));
    }

    #[test]
    fn partial_units_restart_at_the_first_missing_unit_even_after_another_interruption() {
        let f = fixture("interrupted", false);
        let root = f.0.join("store");
        let raw = root.join("out");
        let ids = lines(&raw.join("started.txt"));
        let rows = lines(&raw.join("runs.jsonl"));
        let path = raw.join(format!("workers/{}.json.zst", ids[8].trim_end()));
        let tmp = path.with_added_extension("tmp");
        fs::rename(&path, &tmp).unwrap();
        File::options()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_len(13)
            .unwrap();
        interrupted(&f, "store/out", 9, 8, "");
        let bytes = fs::read(raw.join("runs.jsonl")).unwrap();
        excluded(&f, "store/out", "missing row");
        resume(&f, "store/out", "store/one", &ids[6..]);
        assert_eq!(fs::read(raw.join("runs.jsonl")).unwrap(), bytes);
        assert_eq!(size(&tmp), 13);
        assert_eq!(fs::read_dir(root.join("one/inputs")).unwrap().count(), 2);
        interrupted(&f, "store/one", 10, 9, &rows[15][..31]);
        excluded(&f, "store/one", "bad run");
        resume(&f, "store/one", "store/two", &ids[12..]);
        check_tables(&f, "store/two");
        resume(&f, "store/two", "store/done", &[]);
        check_tables(&f, "store/done");
        // The two reports embed different manifests (history and CPU
        // samples). check_tables compares all three files for each.
        for name in ["paired.csv", "summary.csv"] {
            assert_eq!(
                fs::read(root.join("two").join(name)).unwrap(),
                fs::read(root.join("done").join(name)).unwrap()
            );
        }
        assert_eq!(f.report()["pending_bytes"], 0);
        let starts = raw.join("started.txt");
        let original = fs::read_to_string(&starts).unwrap();
        fs::write(&starts, original.replacen('\n', "\r\n", 1)).unwrap();
        excluded(&f, "store/done", "inherited journal digest mismatch");
        fs::write(&starts, original).unwrap();
        let journal = raw.join("runs.jsonl");
        let original = fs::read_to_string(&journal).unwrap();
        fs::write(&journal, original.replacen('{', "{ ", 1)).unwrap();
        excluded(&f, "store/done", "inherited journal digest mismatch");
        fs::write(&journal, original).unwrap();
        let detail = raw.join(format!("workers/{}.json.zst", ids[0].trim_end()));
        fs::write(detail, "torn").unwrap();
        excluded(&f, "store/done", "compressed length mismatch");
        resume(&f, "store/done", "store/repaired", &ids[..6]);
        check_tables(&f, "store/repaired");
    }

    #[test]
    #[cfg(not(feature = "diagnostic"))]
    fn incompatible_writer_width_is_not_a_remeasurement_candidate() {
        let f = fixture("resume-writer", true);
        let root = f.0.join("store/out");
        let log = root.join("runs.jsonl");
        let mut rows = lines(&log);
        let mut row: Value = serde_json::from_str(&rows[3]).unwrap();
        assert_eq!(row["writer_id_bits"], 64);
        let save = |lines: &mut Vec<String>, row: &Value| {
            lines[3] = format!("{row}\n");
            fs::write(&log, lines.concat()).unwrap();
            refused(&f, "store/out", "incompatible");
        };
        row["writer_id_bits"] = json!(32);
        save(&mut rows, &row);
        row.as_object_mut().unwrap().remove("writer_id_bits");
        save(&mut rows, &row);
        row["writer_id_bits"] = json!(64);
        let file = root.join(format!(
            "workers/{}.json.zst",
            row["run_id"].as_str().unwrap()
        ));
        let mut raw: Value = serde_json::from_slice(&crate::support::read(&file)).unwrap();
        raw.as_object_mut().unwrap().remove("writer_id_bits");
        crate::support::save_details(&file, &raw, &mut row);
        save(&mut rows, &row);
    }

    #[test]
    #[cfg(not(feature = "diagnostic"))]
    fn latency_recomputes_samples_from_the_selected_generation() {
        let f = Fixture::new("latency-resume");
        synthetic_approval(&f, false);
        let cfg = f.0.join("input");
        let latency = fs::read_to_string(&cfg)
            .unwrap()
            .replace("throughput", "latency")
            .replace("[11]", "[11, 29]");
        fs::write(cfg, latency).unwrap();
        f.plan("store/a");
        f.invoke(STRICT_RUN, true);
        let ids = lines(&f.0.join("store/out/started.txt"));
        interrupted(&f, "store/out", 7, 6, "");
        resume(&f, "store/out", "store/next", &ids[6..]);
        check_tables(&f, "store/next");
        let csv = fs::read_to_string(f.0.join("store/next/summary.csv")).unwrap();
        assert!(csv.contains("committed_p99_ns,2,0,"));
    }

    #[test]
    fn missing_start_does_not_hide_an_unterminated_final_id() {
        let f = fixture("start-gap", false);
        let path = f.0.join("store/out/started.txt");
        let ids = lines(&path);
        fs::write(&path, ids[1..].concat().trim_end()).unwrap();
        excluded(&f, "store/out", "started.txt unterminated ID");
        let report = fs::read_to_string(f.0.join("store/out/report.md")).unwrap();
        assert!(report.contains("12 included rows. 2 excluded seed groups"));
        let retry = [&ids[..6], &ids[12..]].concat();
        resume(&f, "store/out", "store/fixed", &retry);
        check_tables(&f, "store/fixed");

        fs::write(&path, ids.concat() + ids[0].trim_end()).unwrap();
        refused(&f, "store/out", "duplicate");
        fs::write(&path, ids.concat() + "unknown").unwrap();
        refused(&f, "store/out", "unexpected run IDs");
    }

    #[test]
    fn extra_inherited_id_does_not_shift_the_local_journal() {
        let f = Fixture::new("inherited-duplicate");
        synthetic_approval(&f, cfg!(feature = "diagnostic"));
        let cfg = f.0.join("input");
        let two = fs::read_to_string(&cfg)
            .unwrap()
            .replace("[11]", "[11, 29]");
        fs::write(cfg, two).unwrap();
        f.plan("store/a");
        f.invoke(STRICT_RUN, true);
        let raw = f.0.join("store/out");
        let ids = lines(&raw.join("started.txt"));
        interrupted(&f, "store/out", 6, 6, "");
        resume(&f, "store/out", "store/child", &ids[6..]);
        let child = f.0.join("store/child");
        for name in ["started.txt", "runs.jsonl"] {
            let file = child.join(name);
            let local = fs::read_to_string(&file).unwrap();
            fs::write(&file, local.clone() + &lines(&raw.join(name))[0]).unwrap();
            excluded(&f, "store/child", "duplicate inherited ID");
            let report = fs::read_to_string(child.join("report.md")).unwrap();
            assert!(report.contains("9 included rows. 1 excluded seed groups"));
            refused(&f, "store/child", "duplicate inherited journal ID");
            fs::write(file, local).unwrap();
        }
        check_tables(&f, "store/child");
    }

    #[test]
    fn truncation_at_start_between_limits_and_at_unit_boundaries() {
        for (tag, n, extra) in [
            ("after-start", 0, 1),
            ("one-limit", 9, 0),
            ("boundary", 12, 0),
        ] {
            let f = fixture(tag, false);
            let ids = lines(&f.0.join("store/out/started.txt"));
            interrupted(&f, "store/out", n + extra, n, "");
            excluded(&f, "store/out", "missing row");
            resume(&f, "store/out", "store/next", &ids[n / 6 * 6..]);
        }
    }

    #[test]
    fn a_middle_gap_or_bad_input_only_repeats_its_unit_and_seven_uses_fourteen_rows() {
        for seven in [false, true]
            .into_iter()
            .filter(|&x| !x || !cfg!(feature = "diagnostic"))
        {
            let f = fixture("gap", seven);
            let raw = f.0.join("store/out");
            let ids = lines(&raw.join("started.txt"));
            let width = if seven { 14 } else { 6 };
            let log = raw.join("runs.jsonl");
            let mut rows = lines(&log);
            rows.remove(width + 1);
            fs::write(&log, rows.concat()).unwrap();
            excluded(&f, "store/out", "missing row");
            resume(&f, "store/out", "store/fixed", &ids[width..2 * width]);
            check_tables(&f, "store/fixed");
            fs::write(raw.join("inputs/read8-1-31.json.zst"), b"bad").unwrap();
            excluded(&f, "store/fixed", "missing or inconsistent input");
            resume(&f, "store/fixed", "store/again", &ids[2 * width..]);
        }
    }

    #[cfg(feature = "version32")]
    #[test]
    fn a_wide_resume_rejects_a_narrow_row_and_narrow_details() {
        let f = Fixture::new("mixed-width");
        synthetic_approval(&f, cfg!(feature = "diagnostic"));
        let input = f.0.join("input");
        let config = fs::read_to_string(&input).unwrap();
        fs::write(
            &input,
            config.replace("version_bits = 64", "version_bits = 32"),
        )
        .unwrap();
        f.plan("store/a");
        f.invoke(STRICT_RUN, true);
        fs::write(&input, config).unwrap();
        f.plan("store/wide");
        f.invoke(
            &[
                "run",
                "--plan",
                "store/wide",
                "--out",
                "store/b",
                "--preflight",
            ],
            true,
        );
        let narrow = lines(&f.0.join("store/out/runs.jsonl"));
        let log = f.0.join("store/b/runs.jsonl");
        let wide = lines(&log);
        fs::write(&log, narrow[0].clone() + &wide[1..].concat()).unwrap();
        refused(&f, "store/b", "unexpected run IDs");

        // Even an identical Global Lock layout carries a suite width.
        let mut row: Value = serde_json::from_str(&wide[0]).unwrap();
        let file = f.0.join(format!(
            "store/b/workers/{}.json.zst",
            row["run_id"].as_str().unwrap()
        ));
        let original = fs::read(&file).unwrap();
        let mut data: Value = serde_json::from_slice(&crate::support::read(&file)).unwrap();
        data["version_bits"] = json!(32);
        crate::support::save_details(&file, &data, &mut row);
        fs::write(&log, format!("{row}\n{}", wide[1..].concat())).unwrap();
        refused(&f, "store/b", "incompatible");
        fs::write(&file, original).unwrap();
        fs::write(&log, wide.concat()).unwrap();
        resume(&f, "store/b", "store/resumed", &[]);
    }

    #[test]
    fn inconsistent_identity_order_or_history_is_rejected_before_output() {
        let f = fixture("refused", false);
        let root = f.0.join("store");
        refused(&f, "store/a", "invalid result directory");
        for path in ["store/out", "store/a/new", "store/out/new", "outside"] {
            f.invoke(&["resume", "store/out", "--out", path], false);
        }
        let lock = File::open(&root).unwrap();
        lock.try_lock().unwrap();
        refused(&f, "store/out", "budget busy");
        // Release explicitly even if a concurrent fork still holds a copy.
        lock.unlock().unwrap();
        drop(lock);
        for (name, duplicate, order) in [
            ("started.txt", "started.txt", "misplaced ID"),
            ("runs.jsonl", "duplicate rows", "JSONL order mismatch"),
        ] {
            let log = root.join("out").join(name);
            let mut rows = lines(&log);
            fs::write(&log, rows.concat() + &rows[0]).unwrap();
            excluded(&f, "store/out", duplicate);
            refused(&f, "store/out", "duplicate");
            rows.swap(0, 3);
            fs::write(&log, rows.concat()).unwrap();
            excluded(&f, "store/out", order);
            refused(&f, "store/out", "order");
            rows.swap(0, 3);
            fs::write(&log, rows.concat()).unwrap();
        }
        let log = root.join("out/runs.jsonl");
        let rows = lines(&log);
        for field in [
            "build_id",
            "environment_id",
            "input_hash",
            "run_order",
            "version_bits",
            "backend_version_bits",
            "writer_id_bits",
            "measured_id",
        ] {
            let mut row: Value = serde_json::from_str(&rows[0]).unwrap();
            row[field] = match field {
                "run_order" => json!(1),
                "version_bits" | "backend_version_bits" | "writer_id_bits" => json!(32),
                _ => json!("other"),
            };
            fs::write(&log, format!("{row}\n{}", rows[1..].concat())).unwrap();
            refused(&f, "store/out", "incompatible");
        }
        let mut row: Value = serde_json::from_str(&rows[0]).unwrap();
        let path = root.join(format!(
            "out/workers/{}.json.zst",
            row["run_id"].as_str().unwrap()
        ));
        let bytes = fs::read(&path).unwrap();
        let mut data: Value = serde_json::from_slice(&crate::support::read(&path)).unwrap();
        data["build_id"] = json!("different");
        crate::support::save_details(&path, &data, &mut row);
        fs::write(&log, format!("{row}\n{}", rows[1..].concat())).unwrap();
        refused(&f, "store/out", "incompatible");
        fs::write(path, bytes).unwrap();
        fs::write(&log, rows.concat()).unwrap();
        let evidence = f.0.join("external-audit/tree.txt");
        fs::write(&evidence, "changed").unwrap();
        refused(&f, "store/out", "G05 preflight");
        fs::write(&evidence, "tree.txt").unwrap();
        resume(&f, "store/out", "store/next", &[]);
        let next = root.join("next");
        fs::remove_file(next.join("complete")).unwrap();
        let meta = next.join("manifest.json");
        let original: Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        for bad in [&next, &root.join("a"), &f.0, &root.join("../store/out")] {
            let mut m = original.clone();
            m["resume"]["parent"] = json!(bad);
            fs::write(&meta, m.to_string()).unwrap();
            for cmd in ["verify", "summarize"] {
                f.invoke(&[cmd, "store/next"], false);
            }
            refused(&f, "store/next", "");
        }
        let mut changed = original.clone();
        changed["resume"]["inherited"][0] = Value::Null;
        fs::write(&meta, changed.to_string()).unwrap();
        refused(&f, "store/next", "partial or missing unit");
        changed = original.clone();
        changed["resume"]["parent_sha256"] = json!("different");
        fs::write(&meta, changed.to_string()).unwrap();
        refused(&f, "store/next", "different prior manifest");
        fs::write(&meta, original.to_string()).unwrap();
        fs::write(next.join("runs.jsonl"), &rows[0]).unwrap();
        excluded(&f, "store/next", "duplicate inherited ID");
        refused(&f, "store/next", "duplicate inherited");
    }

    #[test]
    fn preflight_charges_other_plans_and_only_the_remaining_work_in_this_one() {
        let f = fixture("resume-budget", false);
        f.plan("store/b");
        let root = f.0.join("store");
        let ids = lines(&root.join("out/started.txt"));
        interrupted(&f, "store/out", 13, 12, "");
        let usage = f.report();
        let sparse = File::create_new(root.join("padding.tmp")).unwrap();
        let slack =
            usage["limit_bytes"].as_u64().unwrap() - usage["projected_bytes"].as_u64().unwrap();
        let full = usage["pending_bytes"].as_u64().unwrap() / 2;
        sparse.set_len(slack + full).unwrap();
        refused(&f, "store/out", "budget exceeded");
        sparse.set_len(slack + full / 2).unwrap();
        assert!(f.invoke(PREFLIGHT, false).contains("budget exceeded"));
        resume(&f, "store/out", "store/next", &ids[12..]);
        assert_eq!(f.report()["pending_bytes"], full);
    }
}
