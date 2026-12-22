//! Keep only one pair in memory. The inventory is the last durable file in a pair.
use super::*;
use crate::digest;
use std::{
    fs::File,
    io::{Read, Write},
    path::PathBuf,
};

const HEADER: u64 = 16 * 1024 * 1024;
pub(super) fn row_limit(requests: usize) -> u64 {
    65_536 + 192 * requests as u64
}

pub(super) fn save(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("missing {}", path.display()))?;
    ensure!(
        meta.is_file() && meta.len() <= max,
        "invalid file {}",
        path.display()
    );
    let mut data = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 == meta.len(), "file changed during read");
    Ok(data)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(super) fn separate(source: &Path, out: &Path) -> Result<()> {
    ensure!(
        !parent(out)
            .canonicalize()?
            .starts_with(source.canonicalize()?),
        "output inside input tree"
    );
    Ok(())
}

pub(super) fn create(out: &Path) -> Result<()> {
    ensure!(
        crate::budget::RootLock::for_input(out)?.is_none(),
        "use a separate tree outside the legacy budget"
    );
    fs::create_dir(out)?;
    Ok(())
}

pub(super) fn publish(out: &Path, p: &Plan) -> Result<()> {
    let bytes = serde_json::to_vec(p)?;
    ensure!(bytes.len() as u64 <= HEADER, "plan too large");
    create(out)?;
    save(&out.join("plan.json"), &bytes)?;
    save(&out.join("plan.sha256"), digest(bytes).as_bytes())?;
    File::open(out)?.sync_all()?;
    Ok(())
}

pub(super) fn load(dir: &Path) -> Result<Plan> {
    let bytes = read(&dir.join("plan.json"), HEADER)?;
    ensure!(
        read(&dir.join("plan.sha256"), 64)? == digest(&bytes).as_bytes(),
        "plan digest mismatch"
    );
    let p: Plan = serde_json::from_slice(&bytes)?;
    p.check()?;
    Ok(p)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    plan: String,
    workload: Workload,
    seed: u64,
    input_hash: String,
    program_hash: String,
    position: usize,
    body: Body,
    source_sha256: String,
    elapsed_ns: u64,
    commits: usize,
    details: engine::Details,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    plan: String,
    prior: Option<PathBuf>,
    remeasure: BTreeMap<usize, String>,
}

pub(super) type Entry = Result<[u64; 2], String>;

fn check_tree(dir: &Path, p: &Plan, id: &str) -> Result<()> {
    let log: Run = serde_json::from_slice(&read(&dir.join("run.json"), HEADER)?)?;
    let n = p.schedule.pairs.len();
    ensure!(
        log.plan == id
            && (log.prior.is_some() || log.remeasure.is_empty())
            && log
                .remeasure
                .iter()
                .all(|(&i, reason)| i < n && !reason.is_empty() && reason.len() <= 1024),
        "invalid run metadata"
    );
    for item in fs::read_dir(dir)? {
        let name = item?.file_name();
        let name = name.to_str().context("invalid result path")?;
        if !matches!(name, "plan.json" | "plan.sha256" | "run.json") {
            ensure!(
                name.strip_prefix("pair-")
                    .and_then(|s| s.parse::<usize>().ok())
                    .is_some_and(|i| i < n && name == format!("pair-{i:02}")),
                "unrecognized result or duplicate pair"
            );
        }
    }
    Ok(())
}

pub(super) fn inspect(dir: &Path, p: &Plan) -> Result<Vec<Entry>> {
    let id = hash(p)?;
    check_tree(dir, p, &id)?;
    Ok(p.schedule
        .pairs
        .iter()
        .enumerate()
        .map(|(i, pair)| {
            read_pair(&dir.join(format!("pair-{i:02}")), &id, pair, None)
                .map_err(|e| crate::bounded_message(format_args!("pair-{i:02} {e:#}")))
        })
        .collect())
}

fn finish(dir: &Path, hashes: &[String; 2]) -> Result<()> {
    save(&dir.join("complete.json"), &serde_json::to_vec(hashes)?)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn read_pair(dir: &Path, id: &str, pair: &Pair, copy: Option<&Path>) -> Result<[u64; 2]> {
    ensure!(
        dir.symlink_metadata().is_ok_and(|m| m.is_dir()),
        "missing pair"
    );
    let failure = dir.join("failed.txt");
    if failure.try_exists()? {
        bail!(
            "measurement failed: {}",
            String::from_utf8(read(&failure, 1024)?)?
        );
    }
    ensure!(
        fs::read_dir(dir)?
            .take(5)
            .collect::<std::io::Result<Vec<_>>>()?
            .len()
            == 4,
        "incomplete or duplicate files"
    );
    let hashes: [String; 2] = serde_json::from_slice(&read(&dir.join("complete.json"), 512)?)?;
    let bytes = read(&dir.join("input.json"), row_limit(pair.requests))?;
    ensure!(digest(&bytes) == pair.input_hash, "different input");
    let input: Input = serde_json::from_slice(&bytes)?;
    if let Some(out) = copy {
        save(&out.join("input.json"), &bytes)?;
    }
    let mut times = [0; 2];
    let mut first = None;
    for (position, body) in pair.order.into_iter().enumerate() {
        let name = format!("{position}.json");
        let bytes = read(&dir.join(&name), row_limit(pair.requests))?;
        ensure!(digest(&bytes) == hashes[position], "row checksum mismatch");
        let row: Row = serde_json::from_slice(&bytes)?;
        ensure!(row.elapsed_ns > 0, "zero elapsed time");
        ensure!(
            row.plan == id
                && row.workload == pair.workload
                && row.seed == pair.seed
                && row.input_hash == pair.input_hash
                && row.program_hash == pair.program_hash
                && row.position == position
                && row.body == body
                && row.source_sha256 == body.source(),
            "wrong pair, order or body"
        );
        ensure!(
            row.commits == pair.requests && row.details.len() == pair.requests,
            "wrong count"
        );
        engine::validate(&input, pair.workload, &row.details)?;
        if let Some(other) = first {
            ensure!(other == row.details, "results differ");
        }
        first = Some(row.details);
        times[usize::from(body == Body::Handwritten)] = row.elapsed_ns;
        if let Some(out) = copy {
            save(&out.join(name), &bytes)?;
        }
    }
    if let Some(out) = copy {
        finish(out, &hashes)?;
    }
    Ok(times)
}

fn measure_pair(dir: &Path, id: &str, pair: &Pair, cpu: usize) -> Result<()> {
    let input = generate(pair.workload, pair.seed, pair.requests);
    let bytes = serde_json::to_vec(&input)?;
    ensure!(digest(&bytes) == pair.input_hash, "input changed");
    save(&dir.join("input.json"), &bytes)?;
    let mut hashes = [String::new(), String::new()];
    let mut first = None;
    for (position, body) in pair.order.into_iter().enumerate() {
        let (elapsed_ns, details) =
            engine::measure(&input, pair.workload, cpu, body == Body::Handwritten)?;
        let row = Row {
            plan: id.into(),
            workload: pair.workload,
            seed: pair.seed,
            input_hash: pair.input_hash.clone(),
            program_hash: pair.program_hash.clone(),
            position,
            body,
            source_sha256: body.source().into(),
            elapsed_ns,
            commits: details.commits(),
            details,
        };
        let bytes = serde_json::to_vec(&row)?;
        ensure!(
            bytes.len() as u64 <= row_limit(pair.requests),
            "row too large"
        );
        save(&dir.join(format!("{position}.json")), &bytes)?;
        hashes[position] = digest(bytes);
        engine::validate(&input, pair.workload, &row.details)?;
        if let Some(other) = first {
            ensure!(other == row.details, "results differ");
        }
        first = Some(row.details);
    }
    finish(dir, &hashes)
}

fn check_space(available: u64, storage_bytes: u64, resume: bool) -> Result<()> {
    let required = if resume {
        storage_bytes / 2
    } else {
        storage_bytes
    };
    ensure!(available >= required, "insufficient disk space");
    Ok(())
}

pub(super) fn execute(source: &Path, out: &Path, resume: bool) -> Result<()> {
    separate(source, out)?;
    let p = load(source)?;
    let id = hash(&p)?;
    let mut remeasure = BTreeMap::new();
    if resume {
        for (i, result) in inspect(source, &p)?.into_iter().enumerate() {
            if let Err(reason) = result {
                remeasure.insert(i, reason);
            }
        }
    } else {
        ensure!(
            fs::read_dir(source)?.count() == 2,
            "expected a plan, use resume for results"
        );
    }
    let lock = File::open(parent(out))?;
    lock.try_lock()
        .context("another measurement is using this directory")?;
    let stat = rustix::fs::fstatvfs(&lock)?;
    check_space(
        stat.f_bavail.saturating_mul(stat.f_frsize),
        p.schedule.storage_bytes,
        resume,
    )?;
    p.preflight()?;
    publish(out, &p)?;
    let log = Run {
        plan: id.clone(),
        prior: resume.then(|| source.to_owned()),
        remeasure,
    };
    save(&out.join("run.json"), &serde_json::to_vec(&log)?)?;
    File::open(out)?.sync_all()?;
    for (i, pair) in p.schedule.pairs.iter().enumerate() {
        let name = format!("pair-{i:02}");
        let dir = out.join(&name);
        fs::create_dir(&dir)?;
        if resume && !log.remeasure.contains_key(&i) {
            read_pair(&source.join(&name), &id, pair, Some(&dir))?;
        } else if let Err(e) = measure_pair(&dir, &id, pair, p.environment.cpus[0].id) {
            let reason = crate::bounded_message(format_args!("{e:#}"));
            save(&dir.join("failed.txt"), reason.as_bytes())?;
            File::open(&dir)?.sync_all()?;
            bail!("measuring {name}: {reason}");
        }
        File::open(out)?.sync_all()?;
    }
    println!(
        "completed {} pairs, {} remeasured",
        p.schedule.pairs.len(),
        log.remeasure.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn reject_unmatched_or_swapped_rows_even_with_recomputed_checksums() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rq1-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root)?;
        let plan = Schedule::resolve(super::super::tests::SOURCE, Stage::Transfer)?;
        let pair = &plan.pairs[0];
        let input = generate(pair.workload, pair.seed, pair.requests);
        let bytes = serde_json::to_vec(&input)?;
        save(&root.join("input.json"), &bytes)?;
        let mut totals = input.initial;
        let records: Vec<_> = input.streams[0].requests.iter().enumerate().map(|(index, op)| {
            let crate::input::Operation::Transfer(a,b,n) = *op else { unreachable!() };
            totals[a] -= n;
            totals[b] += n;
            json!({"kind":"transfer", "index":index, "result":{"Ok": totals[a]}, "attempts":1, "conflicts":0})
        }).collect();
        let mut hashes = [String::new(), String::new()];
        for (position, body) in pair.order.into_iter().enumerate() {
            let row = Row {
                plan: "plan".into(),
                workload: pair.workload,
                seed: pair.seed,
                input_hash: pair.input_hash.clone(),
                program_hash: pair.program_hash.clone(),
                position,
                body,
                source_sha256: body.source().to_owned(),
                elapsed_ns: 2000 - position as u64 * 1000,
                commits: pair.requests,
                details: serde_json::from_value(json!({"records":records,"final_state":totals}))?,
            };
            let data = serde_json::to_vec(&row)?;
            save(&root.join(format!("{position}.json")), &data)?;
            hashes[position] = digest(data);
            assert!(read_pair(&root, "plan", pair, None).is_err());
        }
        finish(&root, &hashes)?;
        assert_eq!(read_pair(&root, "plan", pair, None)?, [2000, 1000]);
        let second = root.join("1.json");
        let stored = fs::read(&second)?;
        save(&root.join("duplicate.json"), &stored)?;
        assert!(read_pair(&root, "plan", pair, None).is_err());
        fs::remove_file(root.join("duplicate.json"))?;
        fs::remove_file(&second)?;
        assert!(read_pair(&root, "plan", pair, None).is_err());
        for (key, bad) in [
            ("/elapsed_ns", json!(0)),
            ("/body", json!("generated")),
            ("/seed", json!(2)),
            ("/position", json!(0)),
            ("/plan", json!("other")),
            ("/source_sha256", json!(pair.order[0].source())),
            ("/input_hash", json!("bad")),
            ("/program_hash", json!("bad")),
            ("/details/records/0/result/Ok", json!(0)),
            ("/details/final_state/0", json!(0)),
        ] {
            let mut row: Value = serde_json::from_slice(&stored)?;
            *row.pointer_mut(key).unwrap() = bad;
            let data = serde_json::to_vec(&row)?;
            fs::write(&second, &data)?;
            hashes[1] = digest(data);
            fs::write(root.join("complete.json"), serde_json::to_vec(&hashes)?)?;
            assert!(read_pair(&root, "plan", pair, None).is_err(), "{key}");
        }
        save(&root.join("failed.txt"), b"warmup failed")?;
        assert!(
            read_pair(&root, "plan", pair, None)
                .unwrap_err()
                .to_string()
                .contains("warmup failed")
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn recovery_needs_only_the_reserved_second_tree() {
        assert!(check_space(199, 200, false).is_err());
        assert!(check_space(200, 200, false).is_ok());
        assert!(check_space(99, 200, true).is_err());
        assert!(check_space(100, 200, true).is_ok());
    }
}
