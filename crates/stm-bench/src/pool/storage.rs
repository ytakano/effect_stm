//! A group is complete only after all five row files and their inventory
//! are durable. Recovery never opens the original files for writing.
use super::*;
use crate::details::{self, Archive};
use serde::de::DeserializeOwned;
use std::io::Read;

#[cfg(test)]
mod tests;

const COMPACT: u64 = 512 << 10;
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
    File::open(parent(out))?.sync_all()?;
    Ok(())
}

pub(super) fn load(dir: &Path) -> Result<Plan> {
    let mut p: Plan = read(&dir.join("plan.json"), HEADER)?;
    let mut digest = String::new();
    File::open(dir.join("plan.sha256"))?
        .take(65)
        .read_to_string(&mut digest)?;
    ensure!(hash(&p)? == digest, "plan digest mismatch");
    p.resolve()?;
    ensure!(hash(&p)? == digest, "resolved plan mismatch");
    Ok(p)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    #[serde(default = "crate::writer::missing")]
    writer_id_bits: Option<u32>,
    plan: String,
    group: usize,
    index: usize,
    policy: Policy,
    inputs: Inputs,
    row: Row,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Compact {
    #[serde(default = "crate::writer::missing")]
    writer_id_bits: Option<u32>,
    plan: String,
    group: usize,
    index: usize,
    pub policy: Policy,
    input_hash: String,
    raw: Archive,
    initial_sha256: String,
    pub resources: Value,
    pub elapsed_ns: u64,
    pub metrics: summary::Aggregate,
}

impl Compact {
    fn from_raw(g: &Group, saved: &Saved, raw: Archive) -> Result<Self> {
        let row = &saved.row;
        engine::verify(g, saved.policy, &saved.inputs, row)?;
        Ok(Self {
            writer_id_bits: saved.writer_id_bits,
            plan: saved.plan.clone(),
            group: saved.group,
            index: saved.index,
            policy: saved.policy,
            input_hash: g.input_hash.clone(),
            raw,
            initial_sha256: engine::initial_hash(&row.state)?,
            resources: row.resources.clone(),
            elapsed_ns: row.elapsed_ns,
            metrics: summary::Aggregate::collect(g, &saved.inputs, row)?,
        })
    }

    fn check(&self, id: &str, n: usize, g: &Group, i: usize) -> Result<()> {
        ensure!(
            self.writer_id_bits == g.writer_id_bits,
            crate::writer::Mismatch
        );
        ensure!(
            self.plan == id
                && self.group == n
                && self.index == i
                && self.policy == g.policies[i]
                && self.input_hash == g.input_hash,
            "row or logical input mismatch"
        );
        engine::check_initial(&g.condition, self.policy, &self.initial_sha256)?;
        self.raw
            .check_receipt(g.row_limit(), g.compressed_limit())?;
        ensure!(
            self.resources == engine::expected_resources(g, self.policy)?,
            "resources mismatch"
        );
        self.metrics
            .check(g, self.policy, self.elapsed_ns, &self.resources)
    }
}

fn load_frame<T: DeserializeOwned>(
    path: &Path,
    archive: &Archive,
    expanded: u64,
    compressed: u64,
) -> Result<T> {
    ensure!(path.symlink_metadata()?.is_file(), "invalid row file");
    archive.check_receipt(expanded, compressed)?;
    let (row, sha) = details::load(path, &archive.compression, expanded)?;
    ensure!(sha == archive.sha256, "row checksum mismatch");
    Ok(row)
}

pub(super) fn inspect(
    dir: &Path,
    id: &str,
    n: usize,
    g: &Group,
    copy: Option<&Path>,
) -> Result<Vec<Compact>> {
    ensure!(dir.symlink_metadata()?.is_dir(), "missing group");
    let inventory: [Archive; 5] = read(&dir.join("complete.json"), 4096)?;
    // Any remaining raw files imply an interruption during publication.
    ensure!(
        fs::read_dir(dir)?.count() == 6,
        "incomplete or duplicate results"
    );
    let mut rows = vec![];
    for (i, archive) in inventory.iter().enumerate() {
        let name = format!("{i}.json.zst");
        let path = dir.join(&name);
        let row: Compact = load_frame(&path, archive, COMPACT, g.compact_limit())?;
        row.check(id, n, g, i)?;
        ensure!(hash(&row)? == archive.sha256, "non-canonical compact row");
        if let Some(out) = copy {
            let mut bytes = vec![];
            File::open(&path)?
                .take(g.compact_limit() + 1)
                .read_to_end(&mut bytes)?;
            let dest = out.join(name);
            ensure!(bytes.len() as u64 <= g.compact_limit(), "oversized row");
            save(&dest, &bytes)?;
            let _: Compact = load_frame(&dest, archive, COMPACT, g.compact_limit())?;
        }
        rows.push(row);
    }
    if let Some(out) = copy {
        finish(out, &inventory)?;
    }
    Ok(rows)
}
fn finish(dir: &Path, inventory: &[Archive]) -> Result<()> {
    save(&dir.join("complete.json"), &serde_json::to_vec(inventory)?)?;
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

pub(super) fn check_tree(dir: &Path, p: &Plan) -> Result<()> {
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

pub(super) fn verify(dir: &Path) -> Result<()> {
    let p = load(dir)?;
    check_tree(dir, &p)?;
    let id = hash(&p)?;
    let mut bad = 0;
    for (i, g) in p.groups.iter().enumerate() {
        if let Err(e) = inspect(&dir.join(format!("group-{i:04}")), &id, i, g, None) {
            eprintln!("group-{i:04}: {e:#}");
            bad += 1;
        }
    }
    ensure!(bad == 0, "{bad} invalid groups");
    println!(
        "verified {} groups, {} rows",
        p.groups.len(),
        p.groups.len() * 5
    );
    Ok(())
}

struct LimitedFile(File, u64);
impl Write for LimitedFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() as u64 > self.1 {
            return Err(std::io::Error::other("raw frame exceeds reserve"));
        }
        let written = self.0.write(buf)?;
        self.1 -= written as u64;
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

fn run(dir: &Path, id: &str, n: usize, g: &Group, cpus: &[usize]) -> Result<()> {
    let mut rows = Vec::new();
    let inputs = generate(&g.condition, g.seed);
    let count = g.condition.requests.len().max(1 + g.condition.readers);
    for (index, policy) in g.policies.into_iter().enumerate() {
        let row = engine::run(g, policy, &inputs, &cpus[..count])
            .with_context(|| format!("{policy:?} {:?}", g.condition))?;
        let saved = Saved {
            writer_id_bits: g.writer_id_bits,
            plan: id.into(),
            group: n,
            index,
            policy,
            inputs: inputs.clone(),
            row,
        };
        let path = dir.join(format!("raw-{index}.json.zst"));
        let mut file = LimitedFile(
            File::create_new(path)?,
            crate::archive_budget::frame_space(g.row_limit()),
        );
        let raw = details::write(&mut file, &saved)?;
        file.0.sync_all()?;
        File::open(dir)?.sync_all()?;
        raw.check_receipt(g.row_limit(), g.compressed_limit())?;
        rows.push(Compact::from_raw(g, &saved, raw)?);
    }
    publish_group(dir, id, n, g, &inputs, &rows)
}

fn publish_group(
    dir: &Path,
    id: &str,
    n: usize,
    g: &Group,
    inputs: &Inputs,
    rows: &[Compact],
) -> Result<()> {
    ensure!(rows.len() == 5, "incomplete raw group");
    let mut inventory = vec![];
    for (i, expected) in rows.iter().enumerate() {
        let path = dir.join(format!("raw-{i}.json.zst"));
        let saved: Saved = load_frame(&path, &expected.raw, g.row_limit(), g.compressed_limit())?;
        ensure!(&saved.inputs == inputs, "logical input mismatch");
        let row = Compact::from_raw(g, &saved, expected.raw.clone())?;
        ensure!(row == *expected, "raw replay disagrees with live metrics");
        row.check(id, n, g, i)?;
        let mut bytes = vec![];
        let archive = details::write(&mut bytes, &row)?;
        archive.check_receipt(COMPACT, g.compact_limit())?;
        let dest = dir.join(format!("{i}.json.zst"));
        save(&dest, &bytes)?;
        let checked: Compact = load_frame(&dest, &archive, COMPACT, g.compact_limit())?;
        ensure!(checked == row, "compact replay mismatch");
        inventory.push(archive);
    }
    finish(dir, &inventory)?;
    // Only the just-created group is eligible for cleanup. A prior run
    // (even one interrupted during this loop) is always read-only.
    for i in 0..5 {
        fs::remove_file(dir.join(format!("raw-{i}.json.zst")))?;
    }
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn parent(out: &Path) -> &Path {
    out.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(super) fn separate(input: &Path, out: &Path) -> Result<()> {
    let parent = parent(out);
    ensure!(
        !parent.canonicalize()?.starts_with(input.canonicalize()?),
        "output would modify the input archive"
    );
    Ok(())
}

pub(super) fn execute(p: Plan, prior: Option<&Path>, out: &Path) -> Result<()> {
    if let Some(prev) = prior {
        separate(prev, out)?;
        check_tree(prev, &p)?;
    }
    p.preflight()?;
    let parent = parent(out);
    let budget = File::open(parent)?;
    budget
        .try_lock()
        .context("another measurement is using this directory")?;
    let stat = rustix::fs::fstatvfs(&budget)?;
    let required = if prior.is_some() {
        p.storage_bytes / 2
    } else {
        p.storage_bytes
    };
    ensure!(
        stat.f_bavail.saturating_mul(stat.f_frsize) >= required,
        "insufficient disk space"
    );
    publish(out, &p)?;
    let id = hash(&p)?;
    let mut retry = BTreeMap::new();
    if let Some(prev) = prior {
        for (i, g) in p.groups.iter().enumerate() {
            let dir = prev.join(format!("group-{i:04}"));
            if let Err(e) = inspect(&dir, &id, i, g, None) {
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
    let cpus: Vec<_> = p.env.cpus.iter().map(|c| c.id).collect();
    for (i, g) in p.groups.iter().enumerate() {
        let name = format!("group-{i:04}");
        let dir = out.join(&name);
        let stat = rustix::fs::fstatvfs(&budget)?;
        ensure!(
            stat.f_bavail.saturating_mul(stat.f_frsize) >= g.group_limit(),
            "insufficient space for {name}"
        );
        fs::create_dir(&dir)?;
        File::open(out)?.sync_all()?;
        if let Some(prev) = prior
            && !log.remeasure.contains_key(&i)
        {
            inspect(&prev.join(name), &id, i, g, Some(&dir))?;
            continue;
        }
        if let Err(e) = run(&dir, &id, i, g, &cpus) {
            let why = crate::bounded_message(format_args!("{e:#}"));
            save(&dir.join("failed.txt"), why.as_bytes())?;
            bail!("group-{i:04} {}: {why}", g.backend);
        }
        File::open(out)?.sync_all()?;
    }
    println!(
        "completed {} groups ({} rows), {} groups remeasured",
        p.groups.len(),
        5 * p.groups.len(),
        log.remeasure.len()
    );
    Ok(())
}
