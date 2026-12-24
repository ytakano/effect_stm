//! Reduce one row before pairing. Never pool latency samples across seeds.
use super::*;
use crate::stats::quantile;
use serde_json::json;
use std::io::BufWriter;

fn ratio(a: f64, b: f64) -> Option<f64> {
    (b > 0.).then(|| a / b)
}

mod management;
mod steady;
use management::Management;
use steady::Steady;

// The interpolated ranks have denominator 100. Defer the conversion to
// floating point until the same reporting step for live and saved results.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Times {
    count: u32,
    hundredths_ns: Option<[u128; 3]>,
}
impl Times {
    fn new(mut values: Vec<u64>) -> Self {
        values.sort_unstable();
        Self {
            count: values.len() as u32,
            hundredths_ns: (!values.is_empty()).then(|| {
                [50, 95, 99]
                    .map(|p| crate::stats::scaled_quantile(&values, p, 100).unwrap() as u128)
            }),
        }
    }
    fn check(&self, count: u32, bound: u64) -> Result<()> {
        ensure!(
            self.count == count
                && self.hundredths_ns.is_some() == (count > 0)
                && self.hundredths_ns.is_none_or(|q| q.is_sorted()
                    && q[2] <= 100 * u128::from(bound)
                    && (count != 1 || (q[0] == q[2] && q[0] % 100 == 0))),
            "invalid latency distribution"
        );
        Ok(())
    }
    fn report(&self) -> [Option<f64>; 3] {
        self.hundredths_ns
            .map_or([None; 3], |q| q.map(|v| Some(v as f64 / 100.)))
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Aggregate {
    Steady(Box<Steady>),
    Management(Box<Management>),
}

impl Aggregate {
    pub(super) fn collect(g: &Group, inputs: &Inputs, row: &Row) -> Result<Self> {
        Ok(if g.condition.kind == Kind::Steady {
            Self::Steady(Box::new(Steady::collect(g, inputs, row)?))
        } else {
            Self::Management(Box::new(Management::collect(g, row)?))
        })
    }
    pub(super) fn check(
        &self,
        g: &Group,
        policy: Policy,
        elapsed: u64,
        resources: &Value,
    ) -> Result<()> {
        match self {
            Self::Steady(s) if g.condition.kind == Kind::Steady => s.check(g, policy, elapsed),
            Self::Management(m) if g.condition.kind != Kind::Steady => {
                m.check(g, elapsed, resources)
            }
            _ => bail!("wrong pool series"),
        }
    }
    fn report(&self, g: &Group, policy: Policy, elapsed: u64, resources: &Value) -> Metrics {
        let seconds = (g.mode == Mode::Throughput).then(|| elapsed as f64 / 1e9);
        let (n, success, times, released, details) = match self {
            Self::Steady(s) => s.report(g, seconds),
            Self::Management(m) => m.report(g),
        };
        let [p50, p95, p99] = if g.mode == Mode::Latency {
            times.report()
        } else {
            [None; 3]
        };
        Metrics {
            policy,
            rate: seconds.map(|s| success as f64 / s),
            success: ratio(success as f64, n as f64),
            p95,
            p99,
            released,
            details: json!({"operations":details,"p50_ns":p50,"resources":resources,"elapsed_ns":elapsed}),
        }
    }
}

type Report<'a> = (u32, u32, &'a Times, Option<f64>, Value);

#[derive(Debug, Serialize)]
struct Metrics {
    policy: Policy,
    rate: Option<f64>,
    success: Option<f64>,
    p95: Option<f64>,
    p99: Option<f64>,
    released: Option<f64>,
    details: Value,
}

#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd, Serialize)]
struct Key {
    writer_id_bits: Option<u32>,
    condition: Condition,
    mode: Mode,
    backend: String,
    policy: Policy,
}

#[derive(Debug, Clone, Copy, Serialize)]
struct Pair {
    rate_ratio: Option<f64>,
    success_delta: f64,
    p95_ratio: Option<f64>,
    p99_delta_ns: Option<f64>,
}
impl Pair {
    fn new(m: &Metrics, base: &Metrics) -> Option<Self> {
        Some(Self {
            rate_ratio: m.rate.zip(base.rate).and_then(|(a, b)| ratio(a, b)),
            success_delta: m.success? - base.success?,
            p95_ratio: m.p95.zip(base.p95).and_then(|(a, b)| ratio(a, b)),
            p99_delta_ns: m.p99.zip(base.p99).map(|(a, b)| a - b),
        })
    }
}
type Pairs = BTreeMap<Key, BTreeMap<u64, Pair>>;

#[derive(Serialize)]
struct Range {
    n: usize,
    q1: Option<f64>,
    median: Option<f64>,
    q3: Option<f64>,
    iqr: Option<f64>,
}
fn range(iter: impl Iterator<Item = f64>) -> Range {
    let mut v: Vec<_> = iter.collect();
    v.sort_by(f64::total_cmp);
    let [q1, median, q3] = [0.25, 0.5, 0.75].map(|f| quantile(&v, f));
    Range {
        n: v.len(),
        q1,
        median,
        q3,
        iqr: q1.zip(q3).map(|(a, b)| b - a),
    }
}

fn qualifies(key: &Key, rate: &Range, latency: &Range, success: &Range) -> bool {
    let metric = match (key.condition.kind, key.mode) {
        (Kind::Steady, Mode::Throughput) => rate,
        (Kind::Grow | Kind::Trim, Mode::Latency) => latency,
        _ => return false,
    };
    let epsilon = 8. * f64::EPSILON;
    success.n == 10
        && (success.median.is_some_and(|x| x.abs() + epsilon >= 0.05)
            || (metric.n == 10
                && metric
                    .median
                    .is_some_and(|x| (x - 1.).abs() + epsilon >= 0.10)))
}

fn aggregates(backends: BackendSet, out: &Path, pairs: &Pairs, stage: Stage) -> Result<()> {
    let mut table = BufWriter::new(File::create_new(out.join("summary.jsonl"))?);
    let mut cross = BufWriter::new(File::create_new(out.join("backends.jsonl"))?);
    let mut selection: BTreeMap<_, Vec<String>> = BTreeMap::new();
    for (key, records) in pairs {
        let planned = match stage {
            Stage::Smoke => 1,
            Stage::Pilot => 2,
            Stage::Main | Stage::Detail => 10,
        };
        let rate = range(records.values().filter_map(|p| p.rate_ratio));
        let success = range(records.values().map(|p| p.success_delta));
        let latency = range(records.values().filter_map(|p| p.p95_ratio));
        let p99 = range(records.values().filter_map(|p| p.p99_delta_ns));
        let selected = stage == Stage::Main && qualifies(key, &rate, &latency, &success);
        if selected {
            selection
                .entry((key.backend.clone(), key.condition.clone()))
                .or_default()
                .push(format!(
                    "{:?}: rate={:?} p95={:?} success_delta={:?}",
                    key.policy, rate.median, latency.median, success.median
                ));
        }
        writeln!(
            table,
            "{}",
            json!({"key":key,"planned":planned,"valid":records.len(),"missing":planned-records.len(),"rate_ratio":rate,"success_delta":success,
            "p95_ratio":latency,"p99_delta_ns":p99,"selected":selected})
        )?;
        for &backend in backends.names() {
            if backend <= key.backend.as_str() {
                continue;
            }
            let Some(other) = pairs.get(&Key {
                backend: backend.into(),
                writer_id_bits: crate::writer::bits(backend, 64),
                ..key.clone()
            }) else {
                continue;
            };
            let common = records
                .iter()
                .filter_map(|(seed, p)| Some((p, other.get(seed)?)));
            let ratios = range(
                common
                    .clone()
                    .filter_map(|(p, q)| ratio(p.rate_ratio?, q.rate_ratio?)),
            );
            let deltas = range(common.map(|(p, q)| p.success_delta - q.success_delta));
            writeln!(
                cross,
                "{}",
                json!({"left":key,"right":backend,"right_writer_id_bits":crate::writer::bits(backend, 64),"ratio_of_ratios":ratios,"difference_of_deltas":deltas})
            )?;
        }
    }
    table.flush()?;
    cross.flush()?;
    if stage == Stage::Main {
        let choices: Vec<_> = selection
            .into_iter()
            .map(|((backend, condition), reasons)| schedule::Selection {
                backends,
                version_bits: 64,
                writer_id_bits: crate::writer::bits(&backend, 64),
                backend,
                condition,
                reasons,
            })
            .collect();
        serde_json::to_writer_pretty(File::create_new(out.join("selection.json"))?, &choices)?;
    }
    Ok(())
}

pub(super) fn write(dirs: &[String], out: &Path) -> Result<()> {
    ensure!(!dirs.is_empty(), "missing results");
    let mut experiment = None;
    let mut binaries = BTreeMap::new();
    let mut plans = BTreeMap::new();
    for dir in dirs {
        let dir = Path::new(dir);
        storage::separate(dir, out)?;
        let p = storage::load(dir)?;
        storage::check_tree(dir, &p)?;
        let key = (
            p.stage,
            p.backends,
            p.env.placement_id()?,
            p.build.clone(),
            hash(&p.selection)?,
        );
        ensure!(
            experiment.get_or_insert_with(|| key.clone()) == &key,
            "incompatible stages, backends, placements, selections or builds"
        );
        ensure!(
            binaries
                .entry(p.mode == Mode::Diagnostic)
                .or_insert_with(|| p.binary.clone())
                == &p.binary,
            "mixed binaries"
        );
        ensure!(plans.insert(p.mode, (dir, p)).is_none(), "duplicate mode");
    }
    let (stage, backends, ..) = experiment.context("missing results")?;
    storage::create(out)?;
    let mut table = BufWriter::new(File::create_new(out.join("paired.jsonl"))?);
    let mut report = File::create_new(out.join("report.md"))?;
    writeln!(report, "# I20 {stage:?} {backends:?}\n")?;
    let mut pairs = Pairs::new();
    let mut excluded = 0;
    let mut valid = 0;
    for (dir, p) in plans.values() {
        let id = hash(p)?;
        for (i, g) in p.groups.iter().enumerate() {
            for policy in POLICIES {
                pairs
                    .entry(Key {
                        condition: g.condition.clone(),
                        mode: g.mode,
                        backend: g.backend.clone(),
                        writer_id_bits: g.writer_id_bits,
                        policy,
                    })
                    .or_default();
            }
            let path = dir.join(format!("group-{i:04}"));
            let rows = match storage::inspect(&path, &id, i, g, None) {
                Ok(rows) => rows
                    .into_iter()
                    .map(|record| {
                        record.metrics.report(
                            g,
                            record.policy,
                            record.elapsed_ns,
                            &record.resources,
                        )
                    })
                    .collect::<Vec<_>>(),
                Err(e) => {
                    excluded += 1;
                    writeln!(
                        report,
                        "- Excluded {:?} group-{i:04} {} seed {} {:?} {e:#}",
                        g.mode, g.backend, g.seed, g.condition
                    )?;
                    continue;
                }
            };
            valid += 1;
            let comparable = rows.iter().all(|m| m.success.is_some());
            if !comparable {
                writeln!(
                    report,
                    "- Unpaired {:?} group-{i:04} {} seed {} (no confirmed overlap for at least one policy)",
                    g.mode, g.backend, g.seed
                )?;
            }
            let base = rows
                .iter()
                .find(|m| m.policy == Policy::FreeList)
                .context("missing baseline")?;
            for m in &rows {
                let key = Key {
                    condition: g.condition.clone(),
                    mode: g.mode,
                    backend: g.backend.clone(),
                    writer_id_bits: g.writer_id_bits,
                    policy: m.policy,
                };
                let pair = Pair::new(m, base).filter(|_| comparable);
                let zero = base.rate == Some(0.) || base.p95 == Some(0.);
                writeln!(
                    table,
                    "{}",
                    json!({"key":key,"seed":g.seed,"values":m,"pair":pair,"zero_baseline":zero})
                )?;
                let Some(pair) = pair else { continue };
                ensure!(
                    pairs.entry(key).or_default().insert(g.seed, pair).is_none(),
                    "duplicate seed"
                );
            }
        }
    }
    table.flush()?;
    aggregates(backends, out, &pairs, stage)?;
    writeln!(
        report,
        "\n{valid} valid groups, {excluded} excluded groups."
    )?;
    println!("{valid} valid groups, {excluded} excluded groups");
    Ok(())
}

// Native counters that are unavailable (e.g. on the global lock) remain
// absent, distinct from observed zero counts.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Probes {
    attempts: u32,
    committed: u32,
    conflicts: BTreeMap<diagnostic::Conflict, u32>,
    sites: BTreeMap<diagnostic::Site, u32>,
    read_slots: u64,
    write_slots: u64,
    max_read_slots: usize,
    max_write_slots: usize,
    search_nodes: u64,
    search_lists: u64,
    search_words: u64,
    free: diagnostic::Access,
    head: diagnostic::Access,
    index: diagnostic::Access,
    bitmap: diagnostic::Access,
    stack_head: diagnostic::Access,
    cas_attempts: Option<u64>,
    validations: Option<u64>,
    scanned_entries: Option<u64>,
}
impl Probes {
    fn record(&mut self, a: &diagnostic::Attempt) -> Result<()> {
        self.attempts += 1;
        self.committed += u32::from(a.committed);
        if let Some(reason) = a.conflict {
            *self.conflicts.entry(reason).or_default() += 1;
        }
        if let Some(site) = a.conflict_site {
            *self.sites.entry(site).or_default() += 1;
        }
        self.max_read_slots = self.max_read_slots.max(a.read_slots);
        self.max_write_slots = self.max_write_slots.max(a.write_slots);
        self.read_slots = self
            .read_slots
            .checked_add(a.read_slots as u64)
            .context("read slots overflow")?;
        self.write_slots = self
            .write_slots
            .checked_add(a.write_slots as u64)
            .context("write slots overflow")?;
        self.search_nodes += u64::from(a.search_nodes);
        self.search_lists += u64::from(a.search_lists);
        self.search_words += u64::from(a.search_words);
        for (total, value) in [
            (&mut self.free, a.free),
            (&mut self.head, a.head),
            (&mut self.index, a.index),
            (&mut self.bitmap, a.bitmap),
            (&mut self.stack_head, a.stack_head),
        ] {
            total.reads = total
                .reads
                .checked_add(value.reads)
                .context("reads overflow")?;
            total.writes = total
                .writes
                .checked_add(value.writes)
                .context("writes overflow")?;
        }
        for (total, value) in [
            (&mut self.cas_attempts, a.cas_attempts),
            (&mut self.validations, a.validations),
            (&mut self.scanned_entries, a.scanned_entries),
        ] {
            if let Some(v) = value {
                *total = Some(
                    total
                        .unwrap_or(0)
                        .checked_add(v)
                        .context("counter overflow")?,
                );
            }
        }
        Ok(())
    }

    fn check(
        &self,
        g: &Group,
        attempts: u32,
        conflicts: u32,
        committed: u32,
        logs: (usize, usize),
    ) -> Result<()> {
        use super::diagnostic::Conflict;
        let count =
            |reason: Conflict| u64::from(self.conflicts.get(&reason).copied().unwrap_or_default());
        let located = count(Conflict::Read)
            ..=count(Conflict::Read) + count(Conflict::WriteLock) + count(Conflict::Validation);
        let native = g.backend != "global-try" && attempts > 0;
        let widen = |&n: &u32| u64::from(n);
        ensure!(
            self.attempts == attempts
                && self.committed == committed
                && self.conflicts.values().map(widen).sum::<u64>() == u64::from(conflicts)
                && located.contains(&self.sites.values().map(widen).sum::<u64>())
                && self
                    .conflicts
                    .keys()
                    .all(|reason| reason.allowed(&g.backend))
                && self
                    .conflicts
                    .values()
                    .chain(self.sites.values())
                    .all(|&v| v > 0)
                && [self.cas_attempts, self.validations, self.scanned_entries]
                    .iter()
                    .all(|v| v.is_some() == native)
                && self.max_read_slots <= logs.0
                && self.max_write_slots <= logs.1
                && (self.max_read_slots as u64..=u64::from(attempts) * self.max_read_slots as u64)
                    .contains(&self.read_slots)
                && (self.max_write_slots as u64
                    ..=u64::from(attempts) * self.max_write_slots as u64)
                    .contains(&self.write_slots),
            "inconsistent attempt totals"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use steady::Occupancy;
    #[test]
    fn thresholds_require_complete_pairs() {
        let mut key = Key {
            condition: Condition {
                kind: Kind::Steady,
                initial_free: 4,
                requests: vec![16],
                readers: 0,
                samples: 0,
                attempts: 1,
            },
            mode: Mode::Throughput,
            backend: "global-try".into(),
            writer_id_bits: None,
            policy: Policy::Bitmap,
        };
        let range10 = |x| range(std::iter::repeat_n(x, 10));
        let missing = range(std::iter::empty());
        assert!(qualifies(&key, &range10(0.90), &missing, &range10(0.)));
        assert!(!qualifies(
            &key,
            &range10(1.0999),
            &missing,
            &range10(0.049)
        ));
        assert!(!qualifies(
            &key,
            &range10(1.2),
            &missing,
            &range(std::iter::repeat_n(0.1, 9))
        ));
        assert!(qualifies(&key, &missing, &missing, &range10(-0.05)));
        key.condition.kind = Kind::Trim;
        key.mode = Mode::Latency;
        assert!(qualifies(&key, &missing, &range10(1.10), &range10(0.)));
        assert_eq!(ratio(1., 0.), None);
        assert_eq!(
            Times::new(vec![10, 1, 4, 2]).report(),
            [Some(3.), Some(9.1), Some(9.82)]
        );
    }
    #[test]
    fn a_missing_overlap_cannot_enter_the_latency_or_success_pair() -> Result<()> {
        let group = Group {
            condition: Condition {
                kind: Kind::Grow,
                initial_free: 0,
                requests: vec![],
                readers: 1,
                samples: 2,
                attempts: 1,
            },
            mode: Mode::Latency,
            seed: 1,
            backend: "dctl-bounded".into(),
            writer_id_bits: Some(64),
            policies: POLICIES,
            input_hash: String::new(),
        };
        let sample = |overlap: bool, ns: u64, success: bool, reads: u64| Sample {
            success,
            ns,
            phases: json!({
                "overlap":overlap,
                "readers":[{"overlap":overlap,"success":reads,"failed":1,"attempts":reads+1,"new_id_reads":0,"capped":false}],
                "initial":{"status":"exhausted","ns":4,"attempts":1,"conflicts":0},
                "reserve":{"status":"success","ns":2,"attempts":1,"conflicts":0},
                "prepare":{"status":"success","ns":2,"attempts":0,"conflicts":0},
                "publish":{"status":"success","ns":5,"attempts":1,"conflicts":0},
                "resubmit":{"status":if success {"success"} else {"retry_limit"},"ns":2,"attempts":1,"conflicts":u32::from(!success)}
            }),
            ..Sample::default()
        };
        let mut row = Row {
            elapsed_ns: 1000,
            samples: vec![sample(true, 100, false, 2), sample(false, 900, true, 9)],
            resources: json!({"delta":512}),
            ..Row::default()
        };
        let aggregate = Aggregate::collect(&group, &vec![], &row)?;
        let check =
            |a: &Aggregate| a.check(&group, Policy::FreeList, row.elapsed_ns, &row.resources);
        check(&aggregate)?;
        let mut changed = serde_json::to_value(&aggregate)?;
        changed["management"]["eligible"]["ns"]["hundredths_ns"] = json!([0, 0, 0]);
        assert!(check(&serde_json::from_slice(&serde_json::to_vec(&changed)?)?).is_err());
        let m = aggregate.report(&group, Policy::FreeList, row.elapsed_ns, &row.resources);
        assert_eq!((m.success, m.p95), (Some(0.), Some(100.)));
        let report = &m.details["operations"];
        assert_eq!(report["unconfirmed_overlap"]["success"], 1);
        assert_eq!(
            report["eligible"]["readers"],
            json!({"overlap":1,"success":2,"failed":1,"attempts":3,"new_id_reads":0,"capped":0})
        );
        assert_eq!(report["unconfirmed_overlap"]["readers"]["success"], 9);
        assert_eq!(report["eligible"]["phases"]["resubmit"]["conflicts"], 1);
        assert_eq!(
            report["eligible"]["phases"]["publish"]["p50_p95_p99_ns"],
            json!([5., 5., 5.])
        );
        assert_eq!(
            report["eligible"]["phases"]["publish"]["statuses"]["success"],
            1
        );
        assert_eq!(
            report["eligible"]["phases"]["resubmit"]["statuses"]["retry_limit"],
            1
        );
        // The 10% boundary must give the same decision after a round trip.
        row.samples[0].ns = 110;
        let candidate = Aggregate::collect(&group, &vec![], &row)?;
        let restored: Aggregate = serde_json::from_slice(&serde_json::to_vec(&candidate)?)?;
        let key = Key {
            condition: group.condition.clone(),
            mode: group.mode,
            backend: group.backend.clone(),
            writer_id_bits: group.writer_id_bits,
            policy: Policy::Bitmap,
        };
        let root = std::env::temp_dir().join(format!("pool-selection-{}", std::process::id()));
        fs::create_dir(&root)?;
        let mut selections = Vec::new();
        for (name, a) in [("live", candidate), ("restored", restored)] {
            let out = root.join(name);
            fs::create_dir(&out)?;
            let metrics = a.report(&group, key.policy, row.elapsed_ns, &row.resources);
            let pair = Pair::new(&metrics, &m).unwrap();
            let records = (1..=10).map(|seed| (seed, pair)).collect();
            aggregates(
                BackendSet::Legacy,
                &out,
                &Pairs::from([(key.clone(), records)]),
                Stage::Main,
            )?;
            let bytes = fs::read(out.join("selection.json"))?;
            let choices: Vec<schedule::Selection> = serde_json::from_slice(&bytes)?;
            assert_eq!(choices.len(), 1);
            assert_eq!(choices[0].version_bits, 64);
            assert_eq!(choices[0].writer_id_bits, Some(64));
            selections.push(bytes);
        }
        assert_eq!(selections[0], selections[1]);
        fs::remove_dir_all(root)?;
        row.samples[0].phases["overlap"] = json!(false);
        let missing = Aggregate::collect(&group, &vec![], &row)?.report(
            &group,
            Policy::Bitmap,
            row.elapsed_ns,
            &row.resources,
        );
        assert!(Pair::new(&missing, &m).is_none());
        Ok(())
    }

    #[test]
    fn occupancy_needs_four_nonempty_periods() {
        let mut o = Occupancy::default();
        for period in 0..3 {
            o.distribution[period].insert(4, 3);
        }
        assert!(o.report(4)["sustained"].is_null());
        let mut o = Occupancy::default();
        for dist in &mut o.distribution {
            dist.insert(64, 4);
            dist.insert(63, 1);
        }
        assert_eq!(o.report(128)["sustained"], true);
    }
}
