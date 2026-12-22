//! A group is complete only after all five row files and their inventory
//! are durable. Recovery never opens the original files for writing.
use super::*;
use serde::de::DeserializeOwned;
use std::io::Read;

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
pub(super) fn inspect<T>(
    dir: &Path,
    id: &str,
    n: usize,
    g: &Group,
    copy: Option<&Path>,
    mut reduce: impl FnMut(Policy, &Inputs, &Row) -> Result<T>,
) -> Result<Vec<T>> {
    ensure!(dir.symlink_metadata()?.is_dir(), "missing group");
    let hashes: Vec<String> = read(&dir.join("complete.json"), 4096)?;
    ensure!(
        hashes.len() == 5 && fs::read_dir(dir)?.count() == 6,
        "incomplete or duplicate results"
    );
    let mut samples = vec![];
    let inputs = generate(&g.condition, g.seed);
    for (i, policy) in g.policies.into_iter().enumerate() {
        let name = format!("{i}.json.zst");
        let path = dir.join(&name);
        let info = path.symlink_metadata()?;
        ensure!(
            info.is_file() && info.len() <= g.compressed_limit(),
            "oversized row"
        );
        let mut bytes = vec![];
        File::open(path)?
            .take(g.compressed_limit() + 1)
            .read_to_end(&mut bytes)?;
        ensure!(crate::digest(&bytes) == hashes[i], "row checksum mismatch");
        let mut decoder = zstd::Decoder::new(bytes.as_slice())?;
        decoder.window_log_max(23)?;
        let mut input = std::io::BufReader::new(decoder.take(g.row_limit() + 1));
        let saved: Saved = serde_json::from_reader(&mut input)?;
        ensure!(input.get_ref().limit() > 0, "oversized row");
        ensure!(
            saved.writer_id_bits == g.writer_id_bits,
            crate::writer::Mismatch
        );
        ensure!(
            saved.plan == id
                && saved.group == n
                && saved.index == i
                && saved.policy == policy
                && saved.inputs == inputs,
            "row or logical input mismatch"
        );
        engine::verify(g, policy, &inputs, &saved.row)?;
        samples.push(reduce(policy, &inputs, &saved.row)?);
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
        if let Err(e) = inspect(
            &dir.join(format!("group-{i:04}")),
            &id,
            i,
            g,
            None,
            |_, _, _| Ok(()),
        ) {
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

fn run(dir: &Path, id: &str, n: usize, g: &Group, cpus: &[usize]) -> Result<()> {
    let mut hashes = Vec::new();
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
        let mut encoder = zstd::Encoder::new(Vec::new(), 1)?;
        {
            let mut buffer = std::io::BufWriter::new(&mut encoder);
            serde_json::to_writer(&mut buffer, &saved)?;
            buffer.flush()?;
        }
        let compressed = encoder.finish()?;
        ensure!(
            compressed.len() as u64 <= g.compressed_limit(),
            "row exceeds storage limit"
        );
        save(&dir.join(format!("{index}.json.zst")), &compressed)?;
        engine::verify(g, policy, &inputs, &saved.row)?;
        hashes.push(crate::digest(&compressed));
    }
    finish(dir, &hashes)
}

pub(super) fn separate(input: &Path, out: &Path) -> Result<()> {
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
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
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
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
            if let Err(e) = inspect(&dir, &id, i, g, None, |_, _, _| Ok(())) {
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
    let cpus: Vec<_> = p.env.cpus.iter().map(|c| c.id).collect();
    for (i, g) in p.groups.iter().enumerate() {
        let name = format!("group-{i:04}");
        let dir = out.join(&name);
        fs::create_dir(&dir)?;
        if let Some(prev) = prior
            && !log.remeasure.contains_key(&i)
        {
            inspect(&prev.join(name), &id, i, g, Some(&dir), |_, _, _| Ok(()))?;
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
