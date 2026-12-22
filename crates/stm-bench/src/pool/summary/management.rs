use super::*;

const PHASES: [&str; 7] = [
    "initial", "reserve", "prepare", "publish", "cancel", "resubmit", "trim",
];

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Phase {
    statuses: BTreeMap<String, u32>,
    ns: Times,
    attempts: u32,
    conflicts: u32,
    commit_ns: Times,
    switch_ns: Times,
    diagnostic: Option<Probes>,
}
impl Phase {
    fn collect(samples: &[&Sample], name: &str, diag: bool) -> Result<Self> {
        let mut phase = Self {
            diagnostic: diag.then(Probes::default),
            ..Self::default()
        };
        let mut times = vec![];
        let mut commits = vec![];
        let mut switches = vec![];
        for s in samples {
            let v = &s.phases[name];
            if v.is_null() {
                continue;
            }
            *phase
                .statuses
                .entry(v["status"].as_str().context("missing phase status")?.into())
                .or_default() += 1;
            times.push(v["ns"].as_u64().context("missing phase time")?);
            commits.extend(v["commit_ns"].as_u64());
            switches.extend(v["switch_ns"].as_u64());
            phase.attempts += v["attempts"].as_u64().unwrap_or_default() as u32;
            phase.conflicts += v["conflicts"].as_u64().unwrap_or_default() as u32;
            if let Some(d) = &mut phase.diagnostic {
                for a in Vec::<diagnostic::Attempt>::deserialize(&v["diagnostic"])? {
                    d.record(&a)?;
                }
            }
        }
        phase.ns = Times::new(times);
        phase.commit_ns = Times::new(commits);
        phase.switch_ns = Times::new(switches);
        Ok(phase)
    }
    fn count(&self, status: &str) -> u32 {
        self.statuses.get(status).copied().unwrap_or_default()
    }
    fn check(
        &self,
        g: &Group,
        name: &str,
        n: u32,
        elapsed: u64,
        allocation_pending: u32,
    ) -> Result<()> {
        let allowed: &[&str] = match name {
            "initial" => &["exhausted", "retry_limit"],
            "trim" => &["removed", "retired", "retry_limit"],
            "prepare" => &["success", "allocation"],
            _ => &["success", "retry_limit"],
        };
        ensure!(
            self.statuses.values().map(|&v| u64::from(v)).sum::<u64>() == u64::from(n)
                && self
                    .statuses
                    .iter()
                    .all(|(k, &v)| v > 0 && allowed.contains(&k.as_str())),
            "invalid {name} totals"
        );
        let diag = g.mode == Mode::Diagnostic;
        let limit = g.condition.attempts;
        let transactions = if name == "prepare" {
            self.count("allocation")
        } else {
            n
        };
        let failed = if name == "prepare" {
            allocation_pending
        } else {
            self.count("retry_limit")
        };
        ensure!(
            failed <= transactions
                && (transactions + failed * (limit - 1)..=transactions * limit)
                    .contains(&self.attempts)
                && self.conflicts == self.attempts - (transactions - failed)
                && self.diagnostic.is_some() == diag,
            "invalid {name} attempts"
        );
        let committed = transactions - failed - self.count("exhausted");
        self.ns.check(n, elapsed)?;
        self.commit_ns.check(
            if diag && !matches!(name, "initial" | "resubmit") {
                committed
            } else {
                0
            },
            elapsed,
        )?;
        self.switch_ns.check(
            if diag && matches!(name, "publish" | "trim") {
                committed
            } else {
                0
            },
            elapsed,
        )?;
        if let Some(d) = &self.diagnostic {
            let logs = match name {
                "initial" | "resubmit" => (34, 15),
                "trim" => (532, 261),
                _ => (76, 138),
            };
            d.check(g, self.attempts, self.conflicts, committed, logs)?;
        }
        Ok(())
    }
    fn report(&self, mode: Mode) -> Value {
        json!({"count":self.ns.count,"statuses":self.statuses,
            "p50_p95_p99_ns":(mode==Mode::Latency).then(||self.ns.report()),
            "attempts":self.attempts,"conflicts":self.conflicts,
            "commit_ns":self.commit_ns.report(),"switch_ns":self.switch_ns.report(),"diagnostic":self.diagnostic})
    }
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Readers {
    success: u64,
    failed: u64,
    attempts: u64,
    new_id_reads: u64,
    overlap: u32,
    capped: u32,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Samples {
    ns: Times,
    total_ns: u64,
    success: u32,
    phases: BTreeMap<String, Phase>,
    release_ns: Times,
    wait_ns: Times,
    release_pending: u32,
    retired_bytes: u64,
    reclaims: u32,
    cleanup_cancel: u32,
    readers: Readers,
}

impl Samples {
    fn collect(g: &Group, samples: Vec<&Sample>) -> Result<Self> {
        let mut phases = BTreeMap::new();
        for name in PHASES {
            phases.insert(
                name.into(),
                Phase::collect(&samples, name, g.mode == Mode::Diagnostic)?,
            );
        }
        let times = |key: &str| {
            Times::new(
                samples
                    .iter()
                    .filter_map(|s| s.phases[key].as_u64())
                    .collect(),
            )
        };
        let mut readers = Readers::default();
        for s in &samples {
            for r in s.phases["readers"].as_array().into_iter().flatten() {
                readers.success += r["success"].as_u64().context("reader success")?;
                readers.failed += r["failed"].as_u64().context("reader failure")?;
                readers.attempts += r["attempts"].as_u64().context("reader attempts")?;
                readers.new_id_reads += r["new_id_reads"].as_u64().context("reader ID")?;
                readers.overlap += u32::from(r["overlap"] == true);
                readers.capped += u32::from(r["capped"] == true);
            }
        }
        Ok(Self {
            ns: Times::new(samples.iter().map(|s| s.ns).collect()),
            total_ns: samples.iter().map(|s| s.ns).sum(),
            success: samples.iter().filter(|s| s.success).count() as u32,
            phases,
            release_ns: times("release_ns"),
            wait_ns: times("wait_ns"),
            release_pending: samples.iter().filter(|s| s.released == Some(false)).count() as u32,
            retired_bytes: samples
                .iter()
                .filter_map(|s| s.phases["retired_bytes"].as_u64())
                .sum(),
            reclaims: samples
                .iter()
                .filter_map(|s| s.phases["reclaims"].as_u64())
                .sum::<u64>() as u32,
            cleanup_cancel: samples
                .iter()
                .filter(|s| s.phases["cleanup_cancel"] == true)
                .count() as u32,
            readers,
        })
    }

    fn check(&self, g: &Group, eligible: bool, segment_bytes: u64) -> Result<()> {
        let c = &g.condition;
        let n = self.ns.count;
        ensure!(
            self.success <= n
                && self.phases.len() == PHASES.len()
                && PHASES.iter().all(|&k| self.phases.contains_key(k))
                && (n != 0 || self.total_ns == 0),
            "invalid sample counts"
        );
        self.ns.check(n, self.total_ns)?;
        ensure!(
            n != 1 || self.ns.hundredths_ns == Some([u128::from(self.total_ns) * 100; 3]),
            "single-sample latency disagrees with total"
        );
        let grow = c.kind == Kind::Grow;
        let p = &self.phases;
        let count = |name: &str, status: &str| p[name].count(status);
        let allocation_pending = self
            .cleanup_cancel
            .checked_sub(count("cancel", "retry_limit"))
            .context("missing cancellation")?;
        for (name, expected) in PHASES.into_iter().zip([
            if grow { n } else { 0 },
            count("initial", "exhausted"),
            count("reserve", "success"),
            count("prepare", "success"),
            count("publish", "retry_limit"),
            count("publish", "success"),
            if grow { 0 } else { n },
        ]) {
            ensure!(expected <= n, "unexpected phase count");
            p[name].check(g, name, expected, self.total_ns, allocation_pending)?;
        }
        let retired = count("trim", "retired");
        let removed = count("trim", "removed");
        ensure!(
            self.success == count("resubmit", "success") + retired + removed
                && self.release_pending <= retired
                && self.retired_bytes == u64::from(retired) * segment_bytes
                && (retired + 1023 * self.release_pending..=1024 * retired)
                    .contains(&self.reclaims)
                && (grow || (p["trim"].ns == self.ns && self.cleanup_cancel == 0)),
            "invalid management outcome or cleanup"
        );
        // Reclamation may finish after the end of the response interval.
        let released = retired + removed - self.release_pending;
        self.release_ns.check(released, u64::MAX)?;
        self.wait_ns.check(released, u64::MAX)?;
        let r = &self.readers;
        let readers = n * c.readers as u32;
        let requests = r
            .success
            .checked_add(r.failed)
            .context("reader total overflow")?;
        let cap = u64::from(c.attempts);
        ensure!(
            (u64::from(readers)..=u64::from(readers) * 1_000_000).contains(&requests)
                && (r.success + r.failed * cap..=requests * cap).contains(&r.attempts)
                && r.new_id_reads <= r.success
                && (r.new_id_reads == 0 || grow && self.success > 0)
                && r.overlap <= readers
                && r.capped <= readers
                && requests >= u64::from(readers + r.overlap)
                && requests >= u64::from(r.capped) * 1_000_000
                && if eligible {
                    r.overlap == readers && r.capped == 0
                } else {
                    readers - r.overlap + r.capped >= n
                },
            "invalid reader or overlap totals"
        );
        Ok(())
    }

    fn report(&self, mode: Mode) -> Value {
        let mut phases: BTreeMap<_, _> = self
            .phases
            .iter()
            .map(|(k, p)| (k.as_str(), p.report(mode)))
            .collect();
        for (name, times) in [("release_ns", &self.release_ns), ("wait_ns", &self.wait_ns)] {
            phases.insert(
                name,
                json!({"count":times.count,"statuses":{},
                "p50_p95_p99_ns":(mode==Mode::Latency).then(||times.report()),
                "diagnostic_p50_p95_p99_ns":(mode==Mode::Diagnostic).then(||times.report())}),
            );
        }
        json!({"samples":self.ns.count,"success":self.success,
            "release_completed":self.release_ns.count,"release_pending":self.release_pending,
            "p50_p95_p99_ns":(mode==Mode::Latency).then(||self.ns.report()),
            "phases":phases,"retired_bytes":self.retired_bytes,"reclaims":self.reclaims,
            "cleanup_cancel":self.cleanup_cancel,"readers":self.readers})
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::pool) struct Management {
    eligible: Samples,
    unconfirmed_overlap: Samples,
}

impl Management {
    pub(super) fn collect(g: &Group, row: &Row) -> Result<Self> {
        let (eligible, missed) = row
            .samples
            .iter()
            .partition(|s| g.condition.readers == 0 || s.phases["overlap"] == true);
        Ok(Self {
            eligible: Samples::collect(g, eligible)?,
            unconfirmed_overlap: Samples::collect(g, missed)?,
        })
    }
    pub(super) fn check(&self, g: &Group, elapsed: u64, resources: &Value) -> Result<()> {
        let a = &self.eligible;
        let b = &self.unconfirmed_overlap;
        ensure!(
            u64::from(a.ns.count) + u64::from(b.ns.count) == g.condition.samples as u64
                && a.total_ns.checked_add(b.total_ns) == Some(elapsed),
            "management totals"
        );
        let segment = resources["delta"]
            .as_u64()
            .and_then(|n| n.checked_sub(256))
            .context("invalid segment cost")?;
        a.check(g, true, segment)?;
        b.check(g, false, segment)
    }
    pub(super) fn report(&self, g: &Group) -> Report<'_> {
        let a = &self.eligible;
        let released = if g.condition.kind == Kind::Trim {
            ratio(a.release_ns.count as f64, a.success as f64)
        } else {
            None
        };
        (
            a.ns.count,
            a.success,
            &a.ns,
            released,
            json!({"eligible":a.report(g.mode),"unconfirmed_overlap":self.unconfirmed_overlap.report(g.mode)}),
        )
    }
}
