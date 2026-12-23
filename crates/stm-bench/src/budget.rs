//! One cooperative writer per measurement tree. Rebuild usage from physical
//! files on every invocation, including interrupted writes and abandoned runs.
#[cfg(target_os = "linux")]
use crate::estimate::multiply;
use crate::{
    estimate::{Estimate, add},
    metadata::Manifest,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) const LIMIT: u64 = 20_000_000_000;
const FAILURE: u64 = 4096;
const MARKER: &str = ".stm-budget";

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    root: PathBuf,
    plan: Option<PathBuf>,
    executable: PathBuf,
    id: String,
}

fn absolute(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    ensure!(
        !path
            .components()
            .any(|c| c == std::path::Component::ParentDir),
        "avoid .. in budget paths"
    );
    Ok(path)
}

fn existing(path: &Path) -> Result<PathBuf> {
    let path = absolute(path)?;
    ensure!(
        path.canonicalize()? == path,
        "links in budget path {}",
        path.display()
    );
    Ok(path)
}

// Run even for ordinary smoke commands. An unbudgeted command must never
// write inside an already initialized measurement tree.
fn enclosing(path: &Path) -> Result<Option<PathBuf>> {
    let path = std::path::absolute(path)?;
    for ancestor in path.ancestors() {
        if ancestor.try_exists()? {
            ensure!(
                !path
                    .strip_prefix(ancestor)?
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
                "ambiguous .. after missing directory"
            );
            for dir in ancestor.canonicalize()?.ancestors() {
                if dir.is_dir() && dir.join(MARKER).try_exists()? {
                    return Ok(Some(dir.to_owned()));
                }
            }
            break;
        }
    }
    Ok(None)
}

impl Binding {
    fn identity(&self, m: &Manifest) -> Result<String> {
        crate::hash(&(
            &self.root,
            &self.plan,
            &self.executable,
            &m.build_id,
            &m.source_sha256,
            &m.config,
            m.environment.placement_id()?,
            &m.schedule,
            m.evidence(),
        ))
    }

    pub fn new(root: &Path, plan: Option<&Path>, m: &Manifest) -> Result<Self> {
        let root = existing(root)?;
        ensure!(root.is_dir(), "budget root must be a directory");
        let mut binding = Self {
            root,
            plan: plan.map(absolute).transpose()?,
            executable: std::env::current_exe()?,
            id: String::new(),
        };
        binding.id = binding.identity(m)?;
        Ok(binding)
    }

    pub fn plan_dir(&self) -> Result<&Path> {
        let plan = self.plan.as_deref().context("resume requires run --plan")?;
        ensure!(
            plan.starts_with(&self.root) && existing(plan)? == plan,
            "invalid budget plan"
        );
        Ok(plan)
    }

    pub fn result_dir(&self, dir: &Path) -> Result<PathBuf> {
        let dir = absolute(dir)?;
        ensure!(
            dir.starts_with(&self.root) && dir != self.root && Some(&dir) != self.plan.as_ref(),
            "invalid result directory in resume history"
        );
        existing(&dir)
    }

    pub fn check_resume_output(&self, out: &Path) -> Result<()> {
        for dir in absolute(out)?.ancestors().skip(1) {
            if dir == self.root {
                return Ok(());
            }
            ensure!(
                !dir.join("manifest.json").try_exists()?,
                "resume output must be separate from existing plans and results"
            );
        }
        anyhow::bail!("output outside budget root")
    }

    pub fn check_plan(&self, dir: &Path) -> Result<()> {
        ensure!(
            self.plan.as_ref() == Some(&existing(dir)?),
            "not the original budget plan"
        );
        Ok(())
    }

    pub fn validate(m: &Manifest, path: &Path) -> Result<()> {
        let binding = m.budget.as_ref();
        ensure!(
            !m.config.full || binding.is_some(),
            "full suite requires --budget-root"
        );
        ensure!(
            enclosing(path)?.as_ref() == binding.map(|b| &b.root),
            "budget root mismatch"
        );
        if let Some(b) = binding {
            ensure!(
                b.id == b.identity(m)?,
                "changed budget, placement, schedule or planned inputs"
            );
            ensure!(
                existing(path)?.starts_with(&b.root) && b.executable == std::env::current_exe()?,
                "budget directory or executable path changed"
            );
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn free_space(dir: &File) -> Result<u64> {
    let stat = rustix::fs::fstatvfs(dir)?;
    multiply(stat.f_bavail, stat.f_frsize)
}

#[cfg(not(target_os = "linux"))]
fn free_space(_: &File) -> Result<u64> {
    anyhow::bail!("budgeted measurements require Linux")
}

#[derive(Serialize)]
struct Plan {
    id: String,
    rows: usize,
    estimates: Vec<Estimate>,
    estimated_bytes: u64,
    header_extra_bytes: u64,
    complete: bool,
}

#[derive(Default)]
struct Inventory {
    bytes: u64,
    external_bytes: u64,
    shared: BTreeSet<PathBuf>,
    plans: BTreeMap<PathBuf, Plan>,
    linked: BTreeMap<PathBuf, (String, bool)>,
}

impl Inventory {
    fn register_shared(&mut self, m: &Manifest) -> Result<()> {
        let binding = m
            .budget
            .as_ref()
            .context("unbudgeted manifest inside budget")?;
        ensure!(
            binding.id == binding.identity(m)?,
            "changed budget, placement, schedule or planned inputs"
        );
        let exe = &binding.executable;
        self.shared.insert(exe.clone());
        if let Some(dir) = m.evidence() {
            let sha = &m.build.binary_sha256;
            self.shared
                .insert(exe.with_file_name(format!("stm-bench.{sha}.g05.json")));
            self.shared.insert(dir.to_owned());
        }
        Ok(())
    }

    fn record(&mut self, path: &Path, root: &Path) -> Result<()> {
        let (m, bytes) = Manifest::read(path)?;
        self.register_shared(&m)?;
        let binding = m.budget.as_ref().context("missing budget")?;
        ensure!(binding.root == root, "budget root mismatch");
        let dir = path.parent().context("manifest directory")?;
        if let Some(plan) = binding.plan.clone() {
            ensure!(plan.starts_with(root), "plan outside budget root");
            if dir == plan {
                let header = add(
                    bytes.len() as u64,
                    Manifest::header_len(&dir.join("config.toml"), "configuration")?,
                )?;
                let estimated_bytes = m.storage_estimate(header)?;
                let schedule = m.schedule;
                let estimate = schedule
                    .estimates
                    .iter()
                    .try_fold(0, |n, e| add(n, e.total_bytes))?;
                ensure!(
                    estimate == schedule.estimated_bytes,
                    "changed schedule estimate"
                );
                self.plans.insert(
                    plan,
                    Plan {
                        id: binding.id.clone(),
                        rows: schedule.rows.len(),
                        estimates: schedule.estimates,
                        estimated_bytes,
                        header_extra_bytes: estimated_bytes - estimate,
                        complete: false,
                    },
                );
            } else {
                let complete = dir.join("complete");
                let linked = self
                    .linked
                    .entry(plan)
                    .or_insert_with(|| (binding.id.clone(), false));
                ensure!(linked.0 == binding.id, "conflicting budget plans");
                if complete.try_exists()? {
                    let meta = complete.symlink_metadata()?;
                    ensure!(
                        meta.is_file()
                            && meta.len() == 64
                            && fs::read_to_string(&complete)? == crate::digest(bytes),
                        "invalid completion marker"
                    );
                    linked.1 = true;
                }
            }
        }
        Ok(())
    }

    fn scan(root: &Path, new: Option<&Manifest>) -> Result<Self> {
        let mut inventory = Self::default();
        let mut pending = vec![root.to_owned()];
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::MetadataExt;
        #[cfg(target_os = "linux")]
        let dev = root.metadata()?.dev();
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                let meta = entry.metadata()?;
                #[cfg(target_os = "linux")]
                ensure!(
                    meta.dev() == dev && (!meta.is_file() || meta.nlink() == 1),
                    "mount or hard link in budget: {}",
                    path.display()
                );
                ensure!(
                    entry.file_name() != MARKER || dir == root,
                    "nested budget root"
                );
                if meta.is_dir() {
                    pending.push(path);
                } else {
                    ensure!(
                        meta.is_file(),
                        "link or special file in budget: {}",
                        path.display()
                    );
                    inventory.bytes = add(inventory.bytes, meta.len())?;
                    if entry.file_name() == "manifest.json" {
                        inventory.record(&path, root)?;
                    }
                }
            }
        }
        if let Some(m) = new {
            inventory.register_shared(m)?;
        }
        for (path, (id, complete)) in &inventory.linked {
            let plan = inventory
                .plans
                .get_mut(path)
                .context("missing referenced budget plan")?;
            ensure!(plan.id == *id, "different referenced budget plan");
            plan.complete = *complete;
        }

        // A shared executable, adjacent receipt or G05 directory may live
        // outside the measurement tree. Count each actual path only once.
        let mut visited = BTreeSet::new();
        while let Some(path) = inventory.shared.pop_first() {
            let path =
                existing(&path).with_context(|| format!("shared file {}", path.display()))?;
            if path.starts_with(root) || !visited.insert(path.clone()) {
                continue;
            }
            let meta = path.metadata()?;
            if meta.is_dir() {
                ensure!(
                    !root.starts_with(&path),
                    "evidence directory contains measurement root"
                );
                for entry in fs::read_dir(path)? {
                    inventory.shared.insert(entry?.path());
                }
            } else {
                ensure!(meta.is_file(), "invalid shared file");
                inventory.external_bytes = add(inventory.external_bytes, meta.len())?;
            }
        }
        inventory.bytes = add(inventory.bytes, inventory.external_bytes)?;
        Ok(inventory)
    }

    fn pending(&self, except: Option<&Path>) -> Result<u64> {
        self.plans
            .iter()
            .filter(|(dir, plan)| !plan.complete && Some(dir.as_path()) != except)
            .try_fold(0, |n, (_, plan)| add(n, plan.estimated_bytes))
    }
}

// Lock before reading or regenerating the schedule and probing worker CPUs.
// Defer creation of the marker until the new plan has been validated.
pub struct RootLock {
    root: PathBuf,
    file: File,
}

impl RootLock {
    pub fn acquire(root: &Path) -> Result<Self> {
        let root = existing(root)?;
        let file = File::open(&root)?;
        file.try_lock().context("storage budget busy")?;
        Ok(Self { root, file })
    }

    pub fn for_input(path: &Path) -> Result<Option<Self>> {
        enclosing(path)?.as_deref().map(Self::acquire).transpose()
    }
}

struct Session {
    // The directory lock lives across all measurement and publication phases.
    lock: File,
    inventory: Inventory,
    written: Cell<u64>,
    limit: u64,
    #[cfg(test)]
    free: Cell<Option<u64>>,
}

impl Session {
    fn acquire(guard: RootLock, new: Option<&Manifest>) -> Result<Self> {
        let root = &guard.root;
        let marker = root.join(MARKER);
        let initialize = !marker.try_exists()?;
        if initialize {
            ensure!(
                new.is_some() && enclosing(root)?.is_none(),
                "missing or nested budget root"
            );
        } else {
            ensure!(
                marker.symlink_metadata()?.is_file(),
                "invalid budget marker"
            );
        }
        let inventory = Inventory::scan(root, new)?;
        if initialize {
            File::create_new(marker)?;
        }
        Ok(Self {
            lock: guard.file,
            inventory,
            written: Cell::new(0),
            limit: LIMIT,
            #[cfg(test)]
            free: Cell::new(None),
        })
    }

    fn available(&self) -> Result<u64> {
        #[cfg(test)]
        if let Some(bytes) = self.free.get() {
            return Ok(bytes);
        }
        free_space(&self.lock)
    }

    fn check(&self, amount: u64, reserve: u64) -> Result<()> {
        let needed = add(amount, reserve)?;
        let used = add(self.inventory.bytes, self.written.get())?;
        ensure!(
            add(used, needed)? <= self.limit,
            "storage budget exceeded: {used} used, {needed} required, limit {}",
            self.limit
        );
        ensure!(
            needed <= self.available()?,
            "insufficient free space for {needed} bytes"
        );
        Ok(())
    }
}

pub fn report(root: &Path) -> Result<()> {
    let session = Session::acquire(RootLock::acquire(root)?, None)?;
    let inv = &session.inventory;
    let pending = inv.pending(None)?;
    let estimated = inv
        .plans
        .values()
        .try_fold(0, |n, p| add(n, p.estimated_bytes))?;
    let wall = inv
        .plans
        .values()
        .flat_map(|p| &p.estimates)
        .try_fold(0, |n, e| add(n, e.wall_us))?;
    let projected = add(add(inv.bytes, pending)?, FAILURE)?;
    let report = serde_json::json!({
        "limit_bytes": LIMIT, "used_bytes": inv.bytes, "external_bytes": inv.external_bytes,
        "free_bytes": session.available()?, "failure_reserve_bytes": FAILURE,
        "estimated_bytes": estimated, "pending_bytes": pending, "projected_bytes": projected,
        "wall_us": wall, "plans": inv.plans
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    session.check(pending, FAILURE)
}

#[derive(Default)]
pub struct Budget(Option<Session>);

impl Budget {
    pub fn open(guard: Option<RootLock>, m: &Manifest, output: &Path, new: bool) -> Result<Self> {
        let Some(binding) = &m.budget else {
            ensure!(
                !m.config.full && enclosing(output)?.is_none(),
                "output requires --budget-root"
            );
            return Ok(Self::default());
        };
        let root = existing(&binding.root)?;
        let output = absolute(output)?;
        ensure!(
            output.starts_with(&root)
                && output != root
                && !output
                    .strip_prefix(&root)?
                    .iter()
                    .any(|name| name == MARKER),
            "output outside budget root or reserved path"
        );
        let guard = guard.context("missing budget lock")?;
        ensure!(guard.root == root, "budget root changed");
        let session = Session::acquire(guard, new.then_some(m))?;
        ensure!(
            enclosing(&output)?.as_ref() == Some(&root),
            "output budget root mismatch"
        );
        Ok(Self(Some(session)))
    }

    pub fn preflight(&self, m: &Manifest, estimate: u64) -> Result<()> {
        if let Some(session) = &self.0 {
            let except = m.budget.as_ref().and_then(|b| b.plan.as_deref());
            let pending = session.inventory.pending(except)?;
            session.check(add(pending, estimate)?, FAILURE)?;
        }
        Ok(())
    }

    pub fn check(&self, bytes: u64) -> Result<()> {
        if let Some(session) = &self.0 {
            session.check(bytes, FAILURE)?;
        }
        Ok(())
    }

    pub fn create(&self, path: &Path) -> Result<Output<'_>> {
        self.check(0)?;
        Ok(Output {
            file: File::create_new(path)?,
            budget: self,
            reserve: FAILURE,
        })
    }

    pub fn publish<T>(
        &self,
        path: &Path,
        write: impl FnOnce(Output<'_>) -> Result<T>,
    ) -> Result<T> {
        let tmp = path.with_added_extension("tmp");
        let result = write(self.create(&tmp)?)?;
        fs::rename(tmp, path)?;
        Ok(result)
    }

    pub fn save(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.publish(path, |mut file| Ok(file.write_all(bytes)?))
    }

    pub fn record_failures(&self, out: &Path, action: impl FnOnce() -> Result<()>) -> Result<()> {
        let result = action();
        if let Err(error) = &result {
            self.failure(out, error)
                .with_context(|| format!("recording failure after {error:#}"))?;
        }
        result
    }

    fn failure(&self, out: &Path, error: &anyhow::Error) -> Result<()> {
        let message = crate::bounded_message(format_args!("{error:#}"));
        let mut file = Output {
            file: File::create_new(out.join("failure.txt"))?,
            budget: self,
            reserve: 0,
        };
        file.write_all(format!("{message}\n").as_bytes())?;
        Ok(())
    }
}

pub struct Output<'a> {
    file: File,
    budget: &'a Budget,
    reserve: u64,
}

impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(session) = &self.budget.0 else {
            return self.file.write(bytes);
        };
        session
            .check(bytes.len() as u64, self.reserve)
            .map_err(io::Error::other)?;
        let n = self.file.write(bytes)?;
        // check() already proved that the entire input length would fit.
        session.written.set(session.written.get() + n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn checked_capacity_and_failure_reserve_survive_free_space_loss() -> Result<()> {
        assert!(add(u64::MAX, 1).is_err());
        assert!(multiply(u64::MAX, 2).is_err());
        let root = std::env::temp_dir().join(format!("stm-budget-unit-{}", std::process::id()));
        fs::create_dir(&root)?;
        File::create_new(root.join(MARKER))?;
        let mut session = Session::acquire(RootLock::acquire(&root)?, None)?;
        session.limit = FAILURE + 10;
        session.free.set(Some(FAILURE + 10));
        let b = Budget(Some(session));
        b.check(10)?;
        assert!(b.check(11).is_err());
        assert!(b.check(u64::MAX).is_err());
        let session = b.0.as_ref().unwrap();
        let archive = root.join("workers.zst");
        let error = b
            .publish(&archive, |mut writer| {
                writer.write_all(b"abc")?;
                session.free.set(Some(FAILURE + 6));
                writer.write_all(b"1234567")?;
                Ok(())
            })
            .unwrap_err();
        assert!(error.to_string().contains("free space"));
        assert!(!archive.exists());
        assert_eq!(fs::read(archive.with_added_extension("tmp"))?, b"abc");
        session.free.set(Some(FAILURE + 7));
        b.save(&root.join("other"), b"1234567")?;
        assert!(b.check(1).is_err());
        b.failure(&root, &error)?;
        assert!(fs::read_to_string(root.join("failure.txt"))?.contains("free space"));
        drop(b);
        let restart = Session::acquire(RootLock::acquire(&root)?, None)?;
        assert_eq!(
            restart.inventory.bytes,
            10 + root.join("failure.txt").metadata()?.len()
        );
        drop(restart);
        for name in ["config.toml", "manifest.json", "complete"] {
            let dir = root.join(format!("stage-{name}"));
            fs::create_dir(&dir)?;
            let budget = Budget(Some(Session::acquire(RootLock::acquire(&root)?, None)?));
            budget.0.as_ref().unwrap().free.set(Some(FAILURE));
            let failure = budget
                .record_failures(&dir, || budget.save(&dir.join(name), b"metadata"))
                .unwrap_err();
            assert!(failure.to_string().contains("free space"));
            assert!(!dir.join(name).exists());
            assert!(fs::read_to_string(dir.join("failure.txt"))?.contains("free space"));
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
