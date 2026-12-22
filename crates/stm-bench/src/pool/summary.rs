//! Reduce one row before pairing. Never pool latency samples across seeds.
use super::*;
use crate::stats::quantile;
use serde_json::json;
use std::io::BufWriter;

fn ratio(a: f64, b: f64) -> Option<f64> {
    (b > 0.).then(|| a / b)
}

fn percentiles(mut times: Vec<u64>) -> [Option<f64>; 3] {
    times.sort_unstable();
    [50, 95, 99].map(|p| crate::stats::scaled_quantile(&times, p, 100).map(|n| n as f64 / 100.))
}

#[derive(Default)]
struct Counts {
    n: usize,
    success: usize,
    attempts: u64,
    conflicts: u64,
    exhausted: usize,
    blocked: usize,
    limit: usize,
    times: BTreeMap<Terminal, Vec<u64>>,
}

impl Counts {
    fn add(&mut self, o: &Outcome) {
        self.n += 1;
        self.attempts += u64::from(o.attempts);
        self.conflicts += u64::from(o.conflicts);
        match o.terminal {
            Terminal::Success => self.success += 1,
            Terminal::Exhausted => self.exhausted += 1,
            Terminal::WouldBlock => self.blocked += 1,
            Terminal::RetryLimit => self.limit += 1,
        }
        if let Some(ns) = o.ns {
            self.times.entry(o.terminal).or_default().push(ns);
        }
    }
    fn report(self, seconds: Option<f64>) -> Value {
        let distributions: BTreeMap<_, _> = self
            .times
            .into_iter()
            .map(|(k, times)| (k, percentiles(times)))
            .collect();
        json!({"requests":self.n,"success":self.success,"attempts":self.attempts,"conflicts":self.conflicts,
            "pool_exhausted":self.exhausted,"would_block":self.blocked,"retry_limit":self.limit,
            "success_per_second":seconds.map(|s|self.success as f64/s),
            "success_rate":ratio(self.success as f64,self.n as f64),
            "conflict_fraction":ratio(self.conflicts as f64,self.attempts as f64),
            "retry_limit_fraction":ratio(self.limit as f64,self.n as f64),"p50_p95_p99_ns":distributions})
    }
}

#[derive(Default)]
struct Occupancy {
    distribution: [BTreeMap<u32, usize>; 4],
    end: [BTreeMap<usize, u32>; 4],
    local: usize,
    other: usize,
    other_aborts: usize,
}
impl Occupancy {
    fn record(&mut self, o: &Outcome, worker: usize, period: usize) -> Result<()> {
        let attempts = &o.diagnostic;
        ensure!(attempts.len() == o.attempts as usize, "missing diagnostics");
        for a in attempts {
            self.local += usize::from(a.local_shortage == Some(true));
            if a.other_list == Some(true) {
                self.other += 1;
                self.other_aborts += usize::from(!a.committed);
            }
            if let Some(n) = a.free_after {
                *self.distribution[period].entry(n).or_default() += 1;
                self.end[period].insert(worker, n);
            }
        }
        Ok(())
    }
    fn report(self, initial: usize) -> Value {
        let band = if initial == 128 { 64..=192 } else { 0..=12 };
        let fractions = self.distribution.each_ref().map(|dist| {
            let all = dist.values().sum::<usize>();
            let inside = dist.range(band.clone()).map(|(_, n)| n).sum::<usize>();
            ratio(inside as f64, all as f64)
        });
        let sustained = fractions
            .iter()
            .all(Option::is_some)
            .then(|| fractions.iter().all(|f| f.is_some_and(|x| x >= 0.80)));
        json!({"free_by_period":self.distribution,"last_free_by_worker":self.end,"in_band":fractions,"sustained":sustained,
            "local_shortage":self.local,"other_list":self.other,"aborted_after_other_list":self.other_aborts})
    }
}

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

fn management(samples: &[&Sample], mode: Mode) -> Value {
    let mut phases = BTreeMap::new();
    for name in [
        "initial",
        "reserve",
        "prepare",
        "publish",
        "cancel",
        "resubmit",
        "trim",
        "release_ns",
        "wait_ns",
    ] {
        let mut statuses = BTreeMap::new();
        let mut values = vec![];
        for s in samples {
            let v = &s.phases[name];
            if let Some(status) = v["status"].as_str() {
                *statuses.entry(status).or_insert(0usize) += 1;
            }
            if let Some(ns) = v.as_u64().or_else(|| v["ns"].as_u64()) {
                values.push(ns);
            }
        }
        phases.insert(
            name,
            json!({"count":values.len(),"statuses":statuses,
            "p50_p95_p99_ns":(mode==Mode::Latency).then(||percentiles(values))}),
        );
    }
    json!({"samples":samples.len(),"success":samples.iter().filter(|s|s.success).count(),
        "release_completed":samples.iter().filter(|s|s.released==Some(true)).count(),
        "release_pending":samples.iter().filter(|s|s.released==Some(false)).count(),
        "p50_p95_p99_ns":(mode==Mode::Latency).then(||percentiles(samples.iter().map(|s|s.ns).collect())),
        "phases":phases})
}

fn reduce(g: &Group, policy: Policy, inputs: &Inputs, row: &Row) -> Result<Metrics> {
    let c = &g.condition;
    let seconds = (g.mode == Mode::Throughput).then(|| row.elapsed_ns as f64 / 1e9);
    let (n, success, times, released, details) = if c.kind == Kind::Steady {
        let mut counts = [Counts::default(), Counts::default(), Counts::default()];
        let mut times = Vec::new();
        let mut occupancy = Occupancy::default();
        for (w, (worker, ops)) in row.workers.iter().zip(inputs).enumerate() {
            for (i, (o, op)) in worker.outcomes.iter().zip(ops).enumerate() {
                counts[0].add(o);
                counts[if matches!(op, Op::Push(_)) { 1 } else { 2 }].add(o);
                times.extend(o.ns);
                if g.mode == Mode::Diagnostic {
                    occupancy.record(o, w, 4 * i / ops.len())?;
                }
            }
        }
        let n = counts[0].n;
        let success = counts[0].success;
        let [all, push, pop] = counts.map(|c| c.report(seconds));
        (
            n,
            success,
            times,
            None,
            json!({"all":all,"push":push,"pop":pop,
            "occupancy":(g.mode==Mode::Diagnostic).then(||occupancy.report(c.initial_free))}),
        )
    } else {
        let (eligible, missed): (Vec<_>, Vec<_>) = row
            .samples
            .iter()
            .partition(|s| c.readers == 0 || s.phases["overlap"] == true);
        let n = eligible.len();
        let success = eligible.iter().filter(|s| s.success).count();
        let released = eligible.iter().filter(|s| s.released == Some(true)).count();
        let times = if g.mode == Mode::Latency {
            eligible.iter().map(|s| s.ns).collect()
        } else {
            vec![]
        };
        (
            n,
            success,
            times,
            if c.kind == Kind::Trim {
                ratio(released as f64, success as f64)
            } else {
                None
            },
            json!({"eligible":management(&eligible,g.mode),"unconfirmed_overlap":management(&missed,g.mode)}),
        )
    };
    let [p50, p95, p99] = percentiles(times);
    ensure!(seconds != Some(0.), "invalid row duration or sample count");
    Ok(Metrics {
        policy,
        rate: seconds.map(|s| success as f64 / s),
        success: ratio(success as f64, n as f64),
        p95,
        p99,
        released,
        details: json!({"operations":details,"p50_ns":p50,"resources":row.resources}),
    })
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

fn aggregates(out: &Path, pairs: &Pairs, stage: Stage) -> Result<()> {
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
        for &backend in &schedule::BACKENDS {
            if backend <= key.backend.as_str() {
                continue;
            }
            let Some(other) = pairs.get(&Key {
                backend: backend.into(),
                writer_id_bits: crate::writer::bits(backend, 32),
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
                json!({"left":key,"right":backend,"right_writer_id_bits":crate::writer::bits(backend, 32),"ratio_of_ratios":ratios,"difference_of_deltas":deltas})
            )?;
        }
    }
    table.flush()?;
    cross.flush()?;
    if stage == Stage::Main {
        let choices: Vec<_> = selection
            .into_iter()
            .map(|((backend, condition), reasons)| schedule::Selection {
                writer_id_bits: crate::writer::bits(&backend, 32),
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
            p.env.placement_id()?,
            p.build.clone(),
            hash(&p.selection)?,
        );
        ensure!(
            experiment.get_or_insert_with(|| key.clone()) == &key,
            "incompatible stages, placements, selections or builds"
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
    let stage = experiment.context("missing results")?.0;
    storage::create(out)?;
    let mut table = BufWriter::new(File::create_new(out.join("paired.jsonl"))?);
    let mut report = File::create_new(out.join("report.md"))?;
    writeln!(report, "# I20 {stage:?}\n")?;
    let mut pairs = Pairs::new();
    let mut excluded = 0;
    let mut valid = 0;
    let mut initial_images = BTreeMap::new();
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
            let rows = match storage::inspect(&path, &id, i, g, None, |policy, inputs, row| {
                // Charged bytes depend on the backend cell size. Every other
                // word of an identical prefill must match across backends.
                let mut initial: Vec<u32> = Vec::deserialize(&row.state["initial"])?;
                let used = stm::segmented::header::USED_BYTES;
                initial[used..used + 2].fill(0);
                let digest = hash(&initial)?;
                let key = (
                    g.condition.kind,
                    g.condition.initial_free,
                    g.condition.requests.len(),
                    policy,
                );
                ensure!(
                    initial_images.entry(key).or_insert_with(|| digest.clone()) == &digest,
                    "inconsistent initial image"
                );
                reduce(g, policy, inputs, row)
            }) {
                Ok(rows) => rows,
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
    aggregates(out, &pairs, stage)?;
    writeln!(
        report,
        "\n{valid} valid groups, {excluded} excluded groups."
    )?;
    println!("{valid} valid groups, {excluded} excluded groups");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
            percentiles(vec![10, 1, 4, 2]),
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
            writer_id_bits: Some(32),
            policies: POLICIES,
            input_hash: String::new(),
        };
        let mut row = Row {
            elapsed_ns: 1000,
            samples: vec![
                Sample {
                    success: false,
                    ns: 100,
                    phases: json!({"overlap":true,"publish":{"status":"success","ns":5},
                "resubmit":{"status":"retry_limit","ns":2}}),
                    ..Sample::default()
                },
                Sample {
                    success: true,
                    ns: 900,
                    phases: json!({"overlap":false}),
                    ..Sample::default()
                },
            ],
            ..Row::default()
        };
        let m = reduce(&group, Policy::FreeList, &vec![], &row)?;
        assert_eq!((m.success, m.p95), (Some(0.), Some(100.)));
        let report = &m.details["operations"];
        assert_eq!(report["unconfirmed_overlap"]["success"], 1);
        assert_eq!(
            report["eligible"]["phases"]["publish"]["statuses"]["success"],
            1
        );
        assert_eq!(
            report["eligible"]["phases"]["resubmit"]["statuses"]["retry_limit"],
            1
        );
        row.samples[0].phases["overlap"] = json!(false);
        let missing = reduce(&group, Policy::Bitmap, &vec![], &row)?;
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
