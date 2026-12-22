//! A group is complete only after all sixteen row files and their inventory
//! are durable. Recovery never opens the original files for writing.
use super::*;
use serde::de::DeserializeOwned;
use std::io::Read;

pub(super) type Entry = (Group, Result<Vec<summary::Sample>, String>);
const HEADER: u64 = 16 * 1024 * 1024;

pub(super) fn read<T: DeserializeOwned>(path: &Path, max: u64) -> Result<T> {
    let info = path.symlink_metadata()?;
    ensure!(
        info.is_file() && info.len() <= max,
        "invalid file {}",
        path.display()
    );
    let mut bytes = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == info.len(), "changed size");
    Ok(serde_json::from_slice(&bytes)?)
}

fn save(path: &Path, data: &[u8]) -> Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(data)?;
    file.sync_all()?;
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
    create(out)?;
    let bytes = serde_json::to_vec(p)?;
    ensure!(bytes.len() as u64 <= HEADER, "plan too large");
    save(&out.join("plan.json"), &bytes)?;
    save(&out.join("plan.sha256"), crate::digest(&bytes).as_bytes())?;
    File::open(out)?.sync_all()?;
    Ok(())
}

pub(super) fn load(dir: &Path) -> Result<Plan> {
    let mut p: Plan = read(&dir.join("plan.json"), HEADER)?;
    let mut digest = String::new();
    File::open(dir.join("plan.sha256"))?
        .take(65)
        .read_to_string(&mut digest)?;
    ensure!(hash(&p)? == digest, "plan digest mismatch");
    p.verify()?;
    Ok(p)
}

pub(super) fn check(row: &Row, c: Condition, mode: Mode, q: usize, j: &Job) -> Result<()> {
    ensure!(
        row.elapsed_ns > 0
            && row.workers.len() == c.workers
            && row.cells.len() == N
            && row.minor == 0
            && row.major == 0,
        "invalid elapsed time, worker count, cell count or page faults"
    );
    measure::check_layout(c, j, mode, q, &row.layout)?;
    match (&row.clock, mode) {
        (Some(clock), Mode::Latency) => {
            serde_json::from_value::<crate::measure::Clock>(clock.clone())?.check()?
        }
        (None, Mode::Throughput | Mode::Diagnostic) => (),
        _ => bail!("wrong clock metadata"),
    }
    let q = q as u64;
    let mut updates = 0;
    for w in &row.workers {
        ensure!(
            w.success <= q
                && w.retry_limit <= q
                && w.rejected == 0
                && w.success + w.retry_limit == q,
            "wrong worker totals or unexpected rejection"
        );
        updates += w.success * c.w as u64;
        if let Some(a) = j.attempts {
            let max = u64::from(a);
            let (attempts, conflicts, streak) = (
                w.attempts.context("no attempts")?,
                w.conflicts.context("no conflicts")?,
                w.max_streak.context("no streak")?,
            );
            ensure!(
                (q..=q * max).contains(&attempts)
                    && attempts - w.success == conflicts
                    && conflicts >= w.retry_limit * max
                    && (c.workers > 1 || conflicts == 0)
                    && streak <= w.retry_limit
                    && (streak == 0) == (w.retry_limit == 0),
                "inconsistent STM counts"
            );
        } else {
            ensure!(
                w.retry_limit == 0
                    && w.attempts.is_none()
                    && w.conflicts.is_none()
                    && w.max_streak.is_none(),
                "invalid mutex counts"
            );
        }
        if mode == Mode::Latency {
            ensure!(
                w.histogram
                    .keys()
                    .all(|k| matches!(k.as_str(), "success" | "rejected" | "retry_limit")),
                "unexpected histogram"
            );
            for (name, n) in [
                ("success", w.success),
                ("retry_limit", w.retry_limit),
                ("rejected", w.rejected),
            ] {
                let mut count = 0;
                if let Some(bins) = w.histogram.get(name) {
                    for (&ns, &freq) in bins {
                        ensure!(
                            ns <= row.elapsed_ns && freq > 0 && freq <= n - count,
                            "invalid latency histogram"
                        );
                        count += freq;
                    }
                }
                ensure!(count == n, "missing latency samples");
            }
        } else {
            ensure!(w.histogram.is_empty(), "unexpected latency data");
        }
        measure::check_diagnostic(c, j, mode, w)?;
    }
    let total = row.cells.iter().map(|&v| u64::from(v)).sum::<u64>();
    ensure!((updates..=updates * 2).contains(&total), "bad final sum");
    for (i, &v) in row.cells.iter().enumerate() {
        let region = i / STRIDE;
        if v != 0 {
            ensure!(
                i % STRIDE < c.w
                    && ((region < c.workers && !(c.overlap == Overlap::Ww && c.percent == 100))
                        || (region == 7 && c.overlap == Overlap::Ww)),
                "unexpected destination"
            );
        }
        if c.w == 16 {
            ensure!(
                v == if i % STRIDE < c.w {
                    row.cells[region * STRIDE]
                } else {
                    0
                },
                "partial batch update"
            );
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    plan: String,
    group: usize,
    index: usize,
    job: Job,
    row: Row,
}
fn read_group(
    dir: &Path,
    id: &str,
    n: usize,
    g: &Group,
    copy: Option<&Path>,
) -> Result<Vec<summary::Sample>> {
    ensure!(dir.symlink_metadata()?.is_dir(), "missing group");
    let hashes: Vec<String> = read(&dir.join("complete.json"), 4096)?;
    ensure!(
        hashes.len() == 16 && fs::read_dir(dir)?.count() == 17,
        "incomplete or duplicate results"
    );
    let mut samples = vec![];
    for (i, (job, sha)) in g.jobs.iter().zip(&hashes).enumerate() {
        let name = format!("{i:02}.json");
        let max = 65536 + 48 * (g.q * g.condition.workers) as u64;
        let saved: Saved = read(&dir.join(&name), max)?;
        ensure!(
            saved.job.writer_id_bits == job.writer_id_bits,
            crate::writer::Mismatch
        );
        ensure!(
            saved.plan == id && saved.group == n && saved.index == i && &saved.job == job,
            "wrong measurement ID"
        );
        let bytes = serde_json::to_vec(&saved)?;
        ensure!(
            crate::digest(&bytes) == *sha
                && fs::metadata(dir.join(&name))?.len() == bytes.len() as u64,
            "row checksum mismatch"
        );
        check(&saved.row, g.condition, g.mode, g.q, job)?;
        samples.push(summary::reduce(&saved.row)?);
        if let Some(out) = copy {
            save(&out.join(name), &bytes)?;
        }
    }
    if let Some(out) = copy {
        finish(out, &hashes)?;
    }
    Ok(samples)
}
fn finish(dir: &Path, hashes: &[String]) -> Result<()> {
    save(&dir.join("complete.json"), &serde_json::to_vec(hashes)?)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    plan: String,
    prior: Option<std::path::PathBuf>,
    remeasure: BTreeMap<usize, String>,
}

fn check_tree(dir: &Path, p: &Plan) -> Result<()> {
    let run: Run = read(&dir.join("run.json"), HEADER)?;
    ensure!(
        run.plan == hash(p)?
            && (run.prior.is_some() || run.remeasure.is_empty())
            && run.prior.is_none_or(|path| !path.as_os_str().is_empty())
            && run.remeasure.iter().all(|(i, reason)| *i < p.groups.len()
                && !reason.is_empty()
                && reason.len() <= 1024),
        "invalid recovery metadata"
    );
    let expected: BTreeSet<_> = (0..p.groups.len())
        .map(|i| format!("group-{i:04}"))
        .chain(["plan.json", "plan.sha256", "run.json"].map(String::from))
        .collect();
    for file in fs::read_dir(dir)? {
        ensure!(
            expected.contains(file?.file_name().to_str().context("invalid result path")?),
            "unexpected result file or duplicate group"
        );
    }
    Ok(())
}

pub(super) fn inspect(dir: &Path, p: &Plan) -> Result<Vec<Entry>> {
    check_tree(dir, p)?;
    let id = hash(p)?;
    Ok(p.groups
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let data = read_group(&dir.join(format!("group-{i:04}")), &id, i, g, None)
                .map_err(|e| crate::bounded_message(format_args!("group-{i:04}: {e:#}")));
            (g.clone(), data)
        })
        .collect())
}

pub(super) fn execute(mut p: Plan, prior: Option<&Path>, out: &Path) -> Result<()> {
    if let Some(prev) = prior {
        check_tree(prev, &p)?;
    }
    p.preflight()?;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let budget = File::open(parent)?;
    budget
        .try_lock()
        .context("another measurement is using this directory")?;
    let stat = rustix::fs::fstatvfs(&budget)?;
    ensure!(
        stat.f_bavail.saturating_mul(stat.f_frsize) >= p.storage_bytes,
        "insufficient disk space"
    );
    publish(out, &p)?;
    let id = hash(&p)?;
    let mut retry = BTreeMap::new();
    if let Some(prev) = prior {
        for (i, g) in p.groups.iter().enumerate() {
            let dir = prev.join(format!("group-{i:04}"));
            if let Err(e) = read_group(&dir, &id, i, g, None) {
                if e.is::<crate::writer::Mismatch>() {
                    return Err(e);
                }
                retry.insert(i, crate::bounded_message(format_args!("{e:#}")));
            }
        }
    }
    let log = Run {
        plan: id.clone(),
        prior: prior.map(Path::to_owned),
        remeasure: retry,
    };
    save(&out.join("run.json"), &serde_json::to_vec(&log)?)?;
    File::open(out)?.sync_all()?;
    for (i, g) in p.groups.iter().enumerate() {
        let name = format!("group-{i:04}");
        let dir = out.join(&name);
        fs::create_dir(&dir)?;
        if let Some(prev) = prior
            && !log.remeasure.contains_key(&i)
        {
            read_group(&prev.join(name), &id, i, g, Some(&dir))?;
            continue;
        }
        let inputs = generate(g.condition, g.seed, g.q)?;
        ensure!(
            schedule::input_hash(g.condition, &inputs)? == g.input_hash,
            "input changed"
        );
        let mut hashes = vec![];
        for (index, job) in g.jobs.iter().enumerate() {
            let anomaly = dir.join(format!("{index:02}.anomaly.json"));
            let row = measure::run(g.condition, job, g.mode, &p.env, &inputs, &anomaly)
                .with_context(|| format!("{name} row {index} {job:?} {:?}", g.condition))?;
            let saved = Saved {
                plan: id.clone(),
                group: i,
                index,
                job: job.clone(),
                row,
            };
            let bytes = serde_json::to_vec(&saved)?;
            ensure!(
                bytes.len() <= 65536 + 48 * g.q * g.condition.workers,
                "row exceeds budget"
            );
            save(&dir.join(format!("{index:02}.json")), &bytes)?;
            File::open(&dir)?.sync_all()?;
            hashes.push(crate::digest(bytes));
        }
        finish(&dir, &hashes)?;
        File::open(out)?.sync_all()?;
    }
    println!(
        "completed {} groups ({} rows), {} groups remeasured",
        p.groups.len(),
        16 * p.groups.len(),
        log.remeasure.len()
    );
    Ok(())
}
