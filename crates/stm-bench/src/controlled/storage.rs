//! A group is complete only after all sixteen row files and their inventory
//! are durable. Recovery never opens the original files for writing.
use super::*;
use crate::details::{self, Archive};
use serde::de::DeserializeOwned;
use std::io::{self, Read};

mod histogram;
#[cfg(test)]
pub(super) mod tests;

const INVENTORY: u64 = 8192;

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

pub(super) fn save(path: &Path, data: &[u8]) -> Result<()> {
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
    check_results(row, c, mode, q, j, 1)
}

pub(super) fn check_results(
    row: &Row,
    c: Condition,
    mode: Mode,
    q: usize,
    j: &Job,
    stride: usize,
) -> Result<()> {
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
            let mut sampled = 0;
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
                ensure!(stride > 1 || count == n, "missing latency samples");
                sampled += count;
            }
            ensure!(
                q.checked_div(stride as u64) == Some(sampled),
                "wrong sample count"
            );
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
    row: Row<histogram::Deltas>,
}

// Hash either representation without allocating an expanded JSON buffer.
fn row_hash(value: &impl Serialize) -> Result<String> {
    use sha2::{Digest, Sha256};
    struct Sink(Sha256);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink(Sha256::new());
    let mut buffer = io::BufWriter::new(&mut sink);
    serde_json::to_writer(&mut buffer, value)?;
    buffer.into_inner().map_err(|e| e.into_error())?;
    Ok(crate::hex(sink.0.finalize()))
}

// Preserve even an oversized frame for investigation. The plan reserves
// space for one such failure, and the group gets no completion marker.
pub(super) fn archive(path: &Path, data: &impl Serialize, limit: u64) -> Result<Archive> {
    let file = File::create_new(path)?;
    let meta = details::write(&file, data)?;
    file.sync_all()?;
    File::open(path.parent().context("missing archive parent")?)?.sync_all()?;
    ensure!(
        meta.compression.compressed_bytes <= limit,
        "{} exceeds compressed budget ({} > {limit})",
        path.display(),
        meta.compression.compressed_bytes
    );
    Ok(meta)
}

fn load_row(
    path: &Path,
    meta: &Archive,
    id: &str,
    n: usize,
    g: &Group,
    index: usize,
    copy: Option<&Path>,
) -> Result<Row> {
    let info = path.symlink_metadata()?;
    ensure!(
        info.is_file()
            && info.len() == meta.compression.compressed_bytes
            && info.len() <= g.compressed_limit(),
        "invalid compressed row"
    );
    // Verify the actual bytes in the new tree before marking a copy complete.
    let source = if let Some(target) = copy {
        let mut dst = File::create_new(target)?;
        let mut src = File::open(path)?.take(info.len());
        ensure!(io::copy(&mut src, &mut dst)? == info.len(), "short copy");
        dst.sync_all()?;
        target
    } else {
        path
    };
    let (saved, digest): (Saved, _) = details::load(source, &meta.compression, g.row_limit())?;
    let job = &g.jobs[index];
    ensure!(
        saved.job.writer_id_bits == job.writer_id_bits,
        crate::writer::Mismatch
    );
    ensure!(
        saved.plan == id && saved.group == n && saved.index == index && &saved.job == job,
        "wrong measurement ID"
    );
    // Canonical JSON also rejects duplicate reason keys hidden by map decoding.
    ensure!(
        digest == meta.sha256 && row_hash(&saved)? == digest,
        "row checksum mismatch"
    );
    ensure!(
        saved.row.workers.len() == g.condition.workers,
        "wrong worker count"
    );
    let row = saved.row.map_bins(|bins| histogram::decode(bins, g.q))?;
    check(&row, g.condition, g.mode, g.q, job)?;
    Ok(row)
}

fn read_group(
    dir: &Path,
    id: &str,
    n: usize,
    g: &Group,
    copy: Option<&Path>,
) -> Result<Vec<summary::Sample>> {
    ensure!(dir.symlink_metadata()?.is_dir(), "missing group");
    let inventory: [Archive; 16] = read(&dir.join("complete.json"), INVENTORY)?;
    ensure!(
        g.jobs.len() == 16 && fs::read_dir(dir)?.count() == 17,
        "incomplete or duplicate results"
    );
    let mut samples = vec![];
    for (i, meta) in inventory.iter().enumerate() {
        let name = format!("{i:02}.json.zst");
        let target = copy.map(|out| out.join(&name));
        let row = load_row(&dir.join(&name), meta, id, n, g, i, target.as_deref()).context(name)?;
        samples.push(summary::reduce(&row)?);
    }
    if let Some(out) = copy {
        finish(out, &inventory)?;
    }
    Ok(samples)
}

fn finish(dir: &Path, inventory: &[Archive]) -> Result<()> {
    let data = serde_json::to_vec(inventory)?;
    ensure!(
        inventory.len() == 16 && data.len() as u64 <= INVENTORY,
        "invalid inventory"
    );
    save(&dir.join("complete.json"), &data)?;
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

fn parent(out: &Path) -> &Path {
    out.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(super) fn separate(input: &Path, out: &Path) -> Result<()> {
    ensure!(
        !parent(out)
            .canonicalize()?
            .starts_with(input.canonicalize()?),
        "output would modify the input archive"
    );
    Ok(())
}

pub(super) fn check_space(budget: &File, required: u64) -> Result<()> {
    let stat = rustix::fs::fstatvfs(budget)?;
    ensure!(
        stat.f_bavail.saturating_mul(stat.f_frsize) >= required,
        "insufficient disk space"
    );
    Ok(())
}

pub(super) fn execute(mut p: Plan, prior: Option<&Path>, out: &Path) -> Result<()> {
    if let Some(prev) = prior {
        separate(prev, out)?;
        check_tree(prev, &p)?;
    }
    p.preflight()?;
    let budget = File::open(parent(out))?;
    budget
        .try_lock()
        .context("another measurement is using this directory")?;
    let required = if prior.is_some() {
        p.storage_bytes / 2
    } else {
        p.storage_bytes
    };
    check_space(&budget, required)?;
    publish(out, &p)?;
    budget.sync_all()?;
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
    let log_bytes = serde_json::to_vec(&log)?;
    ensure!(log_bytes.len() as u64 <= HEADER, "recovery log too large");
    save(&out.join("run.json"), &log_bytes)?;
    File::open(out)?.sync_all()?;
    for (i, g) in p.groups.iter().enumerate() {
        let name = format!("group-{i:04}");
        let dir = out.join(&name);
        check_space(&budget, g.group_limit())?;
        fs::create_dir(&dir)?;
        File::open(out)?.sync_all()?;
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
        let mut inventory = Vec::with_capacity(16);
        for (index, job) in g.jobs.iter().enumerate() {
            let anomaly = dir.join(format!("{index:02}.anomaly.json.zst"));
            let row = measure::run(g, job, &p.env, &inputs, &anomaly)
                .with_context(|| format!("{name} row {index} {job:?} {:?}", g.condition))?;
            let original = row_hash(&row)?;
            let saved = Saved {
                plan: id.clone(),
                group: i,
                index,
                job: job.clone(),
                row: row.map_bins(histogram::encode)?,
            };
            let path = dir.join(format!("{index:02}.json.zst"));
            let meta = archive(&path, &saved, g.compressed_limit())?;
            drop(saved);
            let replayed = load_row(&path, &meta, &id, i, g, index, None)?;
            ensure!(
                row_hash(&replayed)? == original,
                "stored measurement changed"
            );
            inventory.push(meta);
        }
        finish(&dir, &inventory)?;
    }
    println!(
        "completed {} groups ({} rows), {} groups remeasured",
        p.groups.len(),
        16 * p.groups.len(),
        log.remeasure.len()
    );
    Ok(())
}
