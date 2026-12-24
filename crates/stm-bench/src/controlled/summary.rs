//! Reduce each validated measurement before loading the next histogram.
//! Compare within a seed first, giving each seed equal weight afterwards.
use super::storage::Entry;
use super::{Calibration, Condition, Group, Job, MUTEXES, Overlap, Row, check_q};
use crate::{
    input::Mode,
    stats::{quantile, ratio, scaled_quantile},
};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

type Histogram = BTreeMap<u64, u64>;

// Integer rank selection keeps individual percentiles exact in hundredths
// of a nanosecond, even beyond the precision of floating point timestamps.
pub(super) fn percentile(hist: &Histogram, percent: u64) -> Option<i128> {
    let count = hist.values().sum::<u64>();
    let pos = u128::from(count.checked_sub(1)?) * u128::from(percent);
    let rank = |i: u128| {
        let mut end = 0;
        hist.iter().find_map(|(&ns, &freq)| {
            end += u128::from(freq);
            (end > i).then_some(i128::from(ns))
        })
    };
    let lo = rank(pos / 100)?;
    let hi = rank(pos.div_ceil(100))?;
    Some(100 * lo + (hi - lo) * (pos % 100) as i128)
}

// Worker diagnostics have been checked against the engine-specific schema.
// Missing and inapplicable counters stay absent instead of adding zero.
const DIAGNOSTICS: [(&str, &str); 18] = [
    ("read_slots", "/totals/Stm/read_slots"),
    ("write_slots", "/totals/Stm/write_slots"),
    ("cas_attempts", "/totals/Stm/cas_attempts"),
    ("validations", "/totals/Stm/validations"),
    ("scanned_entries", "/totals/Stm/scanned_entries"),
    ("lock_hold_ns", "/totals/Stm/lock_hold_ns"),
    ("mutex_wait_ns", "/totals/Mutex/wait_ns"),
    ("mutex_hold_ns", "/totals/Mutex/hold_ns"),
    ("conflict_begin", "/totals/Stm/conflicts/0"),
    ("conflict_read", "/totals/Stm/conflicts/1"),
    ("conflict_write", "/totals/Stm/conflicts/2"),
    ("conflict_clock", "/totals/Stm/conflicts/3"),
    ("conflict_validation", "/totals/Stm/conflicts/4"),
    ("source_cell", "/conflict_source/cell"),
    ("source_shared_clock", "/conflict_source/shared_clock"),
    ("source_global_lock", "/conflict_source/global_lock"),
    ("source_registration", "/conflict_source/registration"),
    ("source_unknown", "/conflict_source/unknown"),
];

#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct Sample {
    ns: u64,
    bytes: u64,
    requests: u64,
    success: u64,
    rejected: u64,
    limit: u64,
    attempts: Option<u64>,
    conflicts: Option<u64>,
    workers: Vec<(f64, Option<u64>)>,
    latency: [[Option<i128>; 4]; 4],
    diagnostic: [Option<u128>; DIAGNOSTICS.len()],
}

#[derive(Default)]
struct Size(u64);

impl Write for Size {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn reduce(row: &Row) -> Result<Sample> {
    let mut bytes = Size::default();
    serde_json::to_writer(&mut bytes, row)?;
    let mut s = Sample {
        ns: row.elapsed_ns,
        diagnostic: DIAGNOSTICS.map(|(_, path)| {
            row.workers
                .iter()
                .map(|w| Some(u128::from(w.diagnostic.as_ref()?.pointer(path)?.as_u64()?)))
                .sum()
        }),
        bytes: bytes.0,
        attempts: row.workers.iter().map(|w| w.attempts).sum(),
        conflicts: row.workers.iter().map(|w| w.conflicts).sum(),
        ..Sample::default()
    };
    let mut all = Histogram::new();
    for w in &row.workers {
        let q = w.success + w.rejected + w.retry_limit;
        ensure!(q > 0, "worker without requests");
        s.requests += q;
        s.success += w.success;
        s.rejected += w.rejected;
        s.limit += w.retry_limit;
        s.workers.push((w.success as f64 / q as f64, w.max_streak));
    }
    for (i, reason) in ["success", "rejected", "retry_limit"].iter().enumerate() {
        let mut hist = Histogram::new();
        for w in &row.workers {
            if let Some(bins) = w.histogram.get(*reason) {
                for (&ns, &count) in bins {
                    *hist.entry(ns).or_default() += count;
                    *all.entry(ns).or_default() += count;
                }
            }
        }
        s.latency[i + 1] = [50, 95, 99, 100].map(|p| percentile(&hist, p));
    }
    s.latency[0] = [50, 95, 99, 100].map(|p| percentile(&all, p));
    Ok(s)
}

#[derive(Clone, Copy)]
enum Value {
    Number(f64),
    // Units of 1/400 ns allow exact interquartile ranges across seeds.
    Time(i128),
}

fn display(value: Option<Value>) -> String {
    match value {
        None => "NA".into(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Time(t)) => {
            let sign = if t < 0 { "-" } else { "" };
            let ticks = t.unsigned_abs();
            format!("{sign}{}.{:04}", ticks / 400, ticks % 400 * 25)
        }
    }
}

fn quartiles(values: &[Value]) -> [Option<Value>; 4] {
    match values.first() {
        None => [None; 4],
        Some(Value::Time(_)) => {
            let mut values: Vec<_> = values
                .iter()
                .map(|v| match v {
                    Value::Time(t) => *t / 4,
                    _ => unreachable!(),
                })
                .collect();
            values.sort_unstable();
            let [l, m, h] = [1, 2, 3].map(|i| scaled_quantile(&values, i, 4).unwrap());
            [l, m, h, h - l].map(|t| Some(Value::Time(t)))
        }
        Some(Value::Number(_)) => {
            let mut values: Vec<_> = values
                .iter()
                .map(|v| match v {
                    Value::Number(n) => *n,
                    _ => unreachable!(),
                })
                .collect();
            values.sort_unstable_by(f64::total_cmp);
            let [l, m, h] = [0.25, 0.5, 0.75].map(|p| quantile(&values, p).unwrap());
            [l, m, h, h - l].map(|n| Some(Value::Number(n)))
        }
    }
}

type Metrics = BTreeMap<String, Option<Value>>;

fn metrics(g: &Group, job: &Job, rows: &[Sample]) -> Metrics {
    let get = |name: &str, attempts| {
        g.jobs
            .iter()
            .position(|j| j.backend == name && j.attempts == attempts)
            .and_then(|i| rows.get(i))
    };
    let row = get(&job.backend, job.attempts);
    let stm = job.attempts.is_some();
    let mut result = Metrics::new();
    let mut number = |name: &str, v: Option<f64>| {
        result.insert(name.into(), v.map(Value::Number));
    };
    let rate =
        |s: &Sample| (g.mode == Mode::Throughput).then(|| s.success as f64 * 1e9 / s.ns as f64);
    for (i, (key, _)) in DIAGNOSTICS.iter().enumerate() {
        number(key, row.and_then(|s| s.diagnostic[i]).map(|n| n as f64));
    }
    number("elapsed_ns", row.map(|s| s.ns as f64));
    number("success_per_second", row.and_then(rate));
    number(
        "success_rate",
        row.and_then(|s| ratio(s.success, s.requests)),
    );
    number(
        "rejected_rate",
        row.and_then(|s| ratio(s.rejected, s.requests)),
    );
    number(
        "retry_limit_rate",
        row.filter(|_| stm).and_then(|s| ratio(s.limit, s.requests)),
    );
    number(
        "unsuccessful_rate",
        row.and_then(|s| ratio(s.requests - s.success, s.requests)),
    );
    number(
        "conflict_rate",
        row.and_then(|s| ratio(s.conflicts?, s.attempts?)),
    );
    number(
        "attempts_per_request",
        row.and_then(|s| ratio(s.attempts?, s.requests)),
    );
    number("attempts", row.and_then(|s| s.attempts).map(|n| n as f64));
    number("conflicts", row.and_then(|s| s.conflicts).map(|n| n as f64));
    number(
        "min_success_rate",
        row.and_then(|s| s.workers.iter().map(|v| v.0).reduce(f64::min)),
    );
    number(
        "max_retry_streak",
        row.and_then(|s| s.workers.iter().filter_map(|v| v.1).max())
            .map(|n| n as f64),
    );
    for i in 0..7 {
        let worker = row.and_then(|s| s.workers.get(i));
        number(&format!("worker_{i}_success_rate"), worker.map(|v| v.0));
        number(
            &format!("worker_{i}_max_retry_streak"),
            worker.and_then(|v| v.1).map(|n| n as f64),
        );
    }
    for (i, label) in ["all", "success", "rejected", "retry_limit"]
        .iter()
        .enumerate()
    {
        let applicable = row.filter(|_| i != 3 || stm);
        result.insert(
            format!("{label}_count"),
            applicable
                .map(|s| Value::Number([s.requests, s.success, s.rejected, s.limit][i] as f64)),
        );
        for (j, p) in ["p50", "p95", "p99", "max"].iter().enumerate() {
            result.insert(
                format!("{label}_{p}_ns"),
                applicable
                    .and_then(|s| s.latency[i][j])
                    .map(|t| Value::Time(t * 4)),
            );
        }
    }
    for (name, base) in [
        (MUTEXES[0], get(MUTEXES[0], None)),
        (MUTEXES[1], get(MUTEXES[1], None)),
        (
            "limit1",
            get(&job.backend, Some(1)).filter(|_| job.attempts == Some(8)),
        ),
    ] {
        let pair = row.zip(base).filter(|_| stm);
        result.insert(
            format!("{name}_throughput_ratio"),
            pair.and_then(|(a, b)| {
                let d = rate(b)?;
                (d > 0.).then_some(Value::Number(rate(a)? / d))
            }),
        );
        result.insert(
            format!("{name}_success_delta"),
            pair.map(|(a, b)| {
                Value::Number((a.success as f64 - b.success as f64) / a.requests as f64)
            }),
        );
        result.insert(
            format!("{name}_p99_delta_ns"),
            pair.and_then(|(a, b)| Some(Value::Time(4 * (a.latency[0][2]? - b.latency[0][2]?)))),
        );
    }
    result
}

#[derive(Default)]
struct Point {
    ratio: Option<f64>,
    success: Option<f64>,
    p99: Option<i128>,
}

type Points<'a> = BTreeMap<(Condition, &'a Job, &'static str), Point>;

fn record(point: &mut Point, mode: Mode, name: &str, median: Option<Value>) {
    match (mode, name, median) {
        (Mode::Throughput, "throughput_ratio", Some(Value::Number(n))) => point.ratio = Some(n),
        (Mode::Throughput, "success_delta", Some(Value::Number(n))) => point.success = Some(n),
        (Mode::Latency, "p99_delta_ns", Some(Value::Time(n))) => point.p99 = Some(n),
        _ => {}
    }
}

fn crosses(a: f64, b: f64) -> bool {
    (a < 1. && b > 1.) || (a > 1. && b < 1.)
}

fn choose_anchor(points: &Points<'_>) -> Option<Condition> {
    let mut best = None;
    for (&(c, job, mutex), p) in points {
        if c.w != 1
            || c.u != 16
            || c.iterations != 0
            || c.workers < 2
            || c.overlap == Overlap::Disjoint
            || (c.workers == 7 && c.overlap == Overlap::Ww && c.percent == 100)
        {
            continue;
        }
        let Some(base) = points.get(&(
            Condition {
                overlap: Overlap::Disjoint,
                percent: 0,
                ..c
            },
            job,
            mutex,
        )) else {
            continue;
        };
        let (Some((a, b)), Some((x, y))) = (p.ratio.zip(base.ratio), p.success.zip(base.success))
        else {
            continue;
        };
        if !crosses(a, b) {
            continue;
        }
        // The pilot uses the same q for all 2, 4 and 7 worker cases.
        // Medians are multiples of 1/(2 * 28 * q). Avoid breaking exact
        // ties due to rounding in either subtraction.
        let change = (x - y).abs();
        // Condition order breaks ties by worker count, RW before WW, then percentage.
        if best.is_none_or(|(score, _)| change > score + 8. * f64::EPSILON) {
            best = Some((change, c));
        }
    }
    best.map(|(_, c)| c)
}

// Construct the preceding design point explicitly, so missing measurements
// never bridge a gap or connect the RW and WW series.
fn previous(c: Condition) -> Vec<(&'static str, Condition)> {
    let mut result = Vec::new();
    if c.u == 16 && c.iterations == 0 {
        if let Some(workers) = match c.workers {
            2 if c.percent == 0 => Some(1),
            4 => Some(2),
            7 => Some(4),
            _ => None,
        } {
            result.push(("workers", Condition { workers, ..c }));
        }
        if let Some(w) = match c.w {
            1 if c.percent == 0 => Some(0),
            16 => Some(1),
            _ => None,
        } {
            result.push(("writes", Condition { w, ..c }));
        }
        match c.percent {
            50 => result.push((
                "overlap",
                Condition {
                    percent: 0,
                    overlap: Overlap::Disjoint,
                    ..c
                },
            )),
            100 => result.push(("overlap", Condition { percent: 50, ..c })),
            _ => {}
        }
    }
    if c.w == 1 && c.iterations == 0 && c.u > 4 {
        result.push(("cells", Condition { u: c.u / 2, ..c }));
    }
    if c.iterations > 0 {
        result.push((
            "iterations",
            Condition {
                iterations: if c.iterations == 64 {
                    0
                } else {
                    c.iterations / 8
                },
                ..c
            },
        ));
    }
    result
}

fn crossings(report: &mut impl Write, points: &Points<'_>) -> Result<()> {
    writeln!(
        report,
        "\n## Adjacent intervals\n\nStrict crossings of 1 by median paired throughput ratio. Endpoint values are ratio, success fraction difference (throughput mode), and all-request p99 difference in ns (latency mode). Each mode uses its own valid seeds. See summary.csv for quartiles and counts. No ranking or extrapolation.\n"
    )?;
    let mut counts = BTreeMap::<_, [usize; 3]>::new();
    for (&(c, job, mutex), b) in points {
        for (axis, prev) in previous(c) {
            let Some(a) = points.get(&(prev, job, mutex)) else {
                continue;
            };
            let count = counts.entry(axis).or_default();
            let Some((x, y)) = a.ratio.zip(b.ratio) else {
                count[2] += 1;
                continue;
            };
            if !crosses(x, y) {
                count[1] += 1;
                continue;
            }
            count[0] += 1;
            let endpoint = |p: &Point| {
                format!(
                    "({}, {}, {})",
                    display(p.ratio.map(Value::Number)),
                    display(p.success.map(Value::Number)),
                    display(p.p99.map(Value::Time))
                )
            };
            writeln!(
                report,
                "- {axis} {} / {} vs {mutex}, {} → {} {} → {}",
                job.backend,
                limit(job),
                label(prev),
                label(c),
                endpoint(a),
                endpoint(b)
            )?;
        }
    }
    writeln!(
        report,
        "\n| Axis | Crossings | No crossing | Missing ratio |\n|---|---:|---:|---:|"
    )?;
    for (axis, [yes, no, missing]) in counts {
        writeln!(report, "| {axis} | {yes} | {no} | {missing} |")?;
    }
    Ok(())
}

fn recommend(c: Condition, q: usize, elapsed: &mut [u64]) -> Result<(usize, usize)> {
    elapsed.sort_unstable();
    let twice_ns = scaled_quantile(elapsed, 1, 2).unwrap() as u128;
    let step = if c.percent == 50 { 2 } else { 1 };
    let unit = twice_ns * step as u128;
    ensure!(unit > 0, "zero elapsed time");
    let units = ((q as u128 * 2_000_000_000 + unit / 2) / unit).max(1);
    let target = usize::try_from(units)?
        .checked_mul(step)
        .ok_or_else(|| anyhow::anyhow!("request count overflow"))?;
    let (mut low, mut high) = (1, target / step);
    check_q(c, step)?;
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if check_q(c, mid * step).is_ok() {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    Ok((target, low * step))
}

fn label(c: Condition) -> String {
    format!(
        "{},{},{},{},{:?},{}",
        c.workers, c.u, c.w, c.iterations, c.overlap, c.percent
    )
}

fn limit(job: &Job) -> String {
    job.attempts.map_or_else(|| "NA".into(), |n| n.to_string())
}

pub(super) fn write(out: &Path, groups: &[Entry], class: &str) -> Result<()> {
    let pilot = class == "pilot";
    let create = |name: &str| File::create_new(out.join(name)).map(BufWriter::new);
    let mut pairs = create("paired.csv")?;
    let mut summary = create("summary.csv")?;
    let mut report = create("report.md")?;
    let keys = "workers,u,w,iterations,overlap,percent,mode,q,backend,max_attempts,writer_id_bits";
    writeln!(
        summary,
        "{keys},metric,planned,valid,common_seeds,n,na,q1,median,q3,iqr"
    )?;
    let mut header = true;
    let mut by_mode = BTreeMap::<_, Vec<_>>::new();
    let mut seeds = BTreeMap::<_, BTreeSet<_>>::new();
    let mut totals = BTreeMap::<_, (u128, u128)>::new();
    let mut points = Points::new();
    let mut counts = Vec::new();
    let mut forecasts = Vec::new();
    writeln!(
        report,
        "# Controlled evaluation ({})\n\nConditions list workers, U, w, iterations, overlap, percent. Paired differences subtract the named baseline. Ratios divide by it. NA includes inapplicable metrics, zero denominators, absent samples and excluded seeds. Common seeds count valid throughput and latency groups in both modes.\n\n## Excluded groups\n",
        class
    )?;
    for (g, result) in groups {
        let key = (g.condition, g.mode);
        by_mode.entry(key).or_default().push((g, result));
        let total = totals.entry(g.mode).or_default();
        match result {
            Ok(rows) => {
                ensure!(
                    rows.len() == 16 && g.jobs.len() == 16,
                    "invalid comparison group"
                );
                seeds.entry(key).or_default().insert(g.seed);
                for s in rows {
                    total.0 += s.ns as u128;
                    total.1 += s.bytes as u128;
                }
            }
            Err(reason) => writeln!(
                report,
                "- {} {:?} seed {} — {reason}",
                label(g.condition),
                g.mode,
                g.seed
            )?,
        }
    }
    writeln!(
        report,
        "\n## Coverage\n\n| Condition | Mode | Planned | Valid | Common seeds | Pilot q target | Bounded q |\n|---|---|---:|---:|---:|---:|---:|"
    )?;
    for ((c, mode), mut entries) in by_mode {
        entries.sort_by_key(|(g, _)| g.seed);
        let planned = entries.len();
        let valid = seeds.get(&(c, mode)).map_or(0, BTreeSet::len);
        let common = seeds
            .get(&(c, Mode::Throughput))
            .zip(seeds.get(&(c, Mode::Latency)))
            .map_or(0, |(a, b)| a.intersection(b).count());
        let first = entries[0].0;
        let q = first.q;
        let name = label(c);
        let mut recommendation = "NA | NA".to_owned();
        if pilot && mode == Mode::Throughput && valid > 0 {
            let mut times: Vec<_> = entries
                .iter()
                .filter_map(|(_, r)| r.as_ref().ok())
                .flatten()
                .map(|s| s.ns)
                .collect();
            let (target, bounded) = recommend(c, q, &mut times)?;
            recommendation = format!("{target} | {bounded}");
            counts.push((c, bounded));
        }
        if pilot && valid > 0 {
            // Extrapolate only the measured part, using the same condition's
            // calibrated throughput count for all modes.
            let ns: u128 = entries
                .iter()
                .filter_map(|(_, rows)| rows.as_ref().ok())
                .flatten()
                .map(|s| u128::from(s.ns))
                .sum();
            forecasts.push((c, mode, ns, valid, q));
        }
        writeln!(
            report,
            "| {name} | {mode:?} | {planned} | {valid} | {common} | {recommendation} |"
        )?;
        for job in first.jobs.iter().collect::<BTreeSet<_>>() {
            let bits = job
                .writer_id_bits
                .map_or_else(|| "NA".to_owned(), |bits| bits.to_string());
            let prefix = format!("{name},{mode:?},{q},{},{},{bits}", job.backend, limit(job));
            let mut columns = BTreeMap::<String, Vec<Value>>::new();
            for &(g, result) in &entries {
                let row = metrics(g, job, result.as_deref().unwrap_or_default());
                if header {
                    writeln!(
                        pairs,
                        "{keys},seed,valid,{}",
                        row.keys().cloned().collect::<Vec<_>>().join(",")
                    )?;
                    header = false;
                }
                write!(pairs, "{prefix},{},{}", g.seed, result.is_ok())?;
                for (metric, v) in row {
                    write!(pairs, ",{}", display(v))?;
                    columns.entry(metric).or_default().extend(v);
                }
                writeln!(pairs)?;
            }
            for (metric, values) in columns {
                let n = values.len();
                let stats = quartiles(&values);
                let [l, m, h, iqr] = stats.map(display);
                writeln!(
                    summary,
                    "{prefix},{metric},{planned},{valid},{common},{n},{},{l},{m},{h},{iqr}",
                    planned - n
                )?;
                if job.attempts.is_some() && mode != Mode::Diagnostic {
                    for mutex in MUTEXES {
                        if let Some(suffix) =
                            metric.strip_prefix(mutex).and_then(|s| s.strip_prefix('_'))
                        {
                            record(
                                points.entry((c, job, mutex)).or_default(),
                                mode,
                                suffix,
                                stats[1],
                            );
                        }
                    }
                }
            }
        }
    }
    crossings(&mut report, &points)?;
    writeln!(
        report,
        "\n## Observed valid rows\n\nSum of measurement intervals and logical JSON payloads with absolute latency keys. For actual compressed sizes see compression.compressed_bytes in each complete.json.\n"
    )?;
    for (mode, (ns, bytes)) in totals {
        writeln!(report, "- {mode:?} {ns} ns, {bytes} bytes")?;
    }
    if pilot {
        let anchor = choose_anchor(&points);
        writeln!(
            report,
            "\n## Pilot calibration\n\nTarget one second using the median elapsed time over valid throughput rows, rounded to a positive whole count (even at 50%), then capped by preflight checks. Missing throughput groups provide no estimate. Optional anchor {:?}.",
            anchor.map(label)
        )?;
        writeln!(
            report,
            "\n### Projected timed intervals for 16 seeds\n\nScale each valid pilot group's elapsed time by the proposed request count, average within the condition and multiply by 16. These estimates exclude warmup, persistence, retries of invalid groups and all unobserved conditions.\n"
        )?;
        let mut sums = BTreeMap::new();
        for (c, mode, ns, n, initial) in forecasts {
            if let Some((_, q)) = counts.iter().find(|(case, _)| *case == c) {
                let total = sums.entry(mode).or_insert((0, 0.0));
                total.0 += 1;
                total.1 += 16.0 * ns as f64 * (*q as f64) / (initial as f64 * n as f64 * 1e9);
            }
        }
        for (mode, (n, seconds)) in sums {
            writeln!(report, "- {mode:?}, {n} conditions, {seconds:.3} s")?;
        }
        let mut file = create("calibration.json")?;
        serde_json::to_writer_pretty(
            &mut file,
            &Calibration {
                version_bits: 64,
                counts,
                anchor,
                writer_id_bits: 64,
            },
        )?;
        file.flush()?;
    }
    pairs.flush()?;
    summary.flush()?;
    report.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{BACKENDS, Worker};
    use super::*;
    use std::fs;

    const BASE: Condition = Condition {
        workers: 2,
        u: 16,
        w: 1,
        iterations: 0,
        overlap: Overlap::Disjoint,
        percent: 0,
    };
    const SHARED: Condition = Condition {
        overlap: Overlap::Rw,
        percent: 50,
        ..BASE
    };

    #[test]
    fn exact_latency_includes_zero_and_failures_without_expanding_counts() {
        let mut a = Worker {
            success: 2,
            ..Worker::default()
        };
        a.histogram
            .insert("success".into(), BTreeMap::from([(0, 2)]));
        let mut b = Worker {
            success: 1,
            retry_limit: 1,
            ..Worker::default()
        };
        b.histogram
            .insert("success".into(), BTreeMap::from([(10, 1)]));
        b.histogram
            .insert("retry_limit".into(), BTreeMap::from([(u64::MAX, 1)]));
        let row = Row {
            workers: vec![a, b],
            elapsed_ns: 4,
            ..Row::default()
        };
        let s = reduce(&row).unwrap();
        for (k, p) in [50, 95, 99, 100].into_iter().enumerate() {
            assert_eq!(
                s.latency[0][k],
                scaled_quantile(&[0, 0, 10, u64::MAX], p, 100)
            );
            assert_eq!(s.latency[1][k], scaled_quantile(&[0u64, 0, 10], p, 100));
        }
        assert_eq!(s.latency[2], [None; 4]);
        assert_eq!(s.workers, [(1., None), (0.5, None)]);
        assert_eq!(s.bytes as usize, serde_json::to_vec(&row).unwrap().len());
        let stats = quartiles(&[Value::Time(-4), Value::Time(0)]);
        assert_eq!(
            stats.map(display),
            ["-0.0075", "-0.0050", "-0.0025", "0.0050"]
        );
    }

    #[test]
    fn calibration_caps_even_candidates_and_orders_ties() {
        assert_eq!(
            recommend(SHARED, 100, &mut [1_000_000_000, 2_000_000_000]).unwrap(),
            (66, 66)
        );
        let (target, capped) = recommend(SHARED, 100_000, &mut [1]).unwrap();
        assert!(target > capped);
        check_q(SHARED, capped).unwrap();
        assert!(check_q(SHARED, capped + 2).is_err());
        let job = Job {
            backend: BACKENDS[0].into(),
            writer_id_bits: None,
            attempts: Some(1),
        };
        let key = |c| (c, &job, MUTEXES[0]);
        let mut points = Points::new();
        let point = |ratio, success| Point {
            ratio: Some(ratio),
            success: Some(success),
            p99: None,
        };
        points.insert(key(BASE), point(1.5, -0.2));
        let high = Condition {
            percent: 100,
            ..SHARED
        };
        points.insert(key(high), point(0.5, -0.3));
        let mut report = Vec::new();
        crossings(&mut report, &points).unwrap();
        assert!(!String::from_utf8(report).unwrap().contains("- overlap"));
        points.insert(key(SHARED), point(0.7, -0.1));
        points.insert(
            key(Condition {
                overlap: Overlap::Ww,
                ..SHARED
            }),
            point(0.5, -0.3),
        );
        assert_eq!(choose_anchor(&points), Some(SHARED));
        points.insert(key(high), point(0.5, -0.4));
        assert_eq!(choose_anchor(&points), Some(high));
        points.insert(key(BASE), point(0.5, 0.));
        assert_eq!(choose_anchor(&points), None);
    }

    fn entry(condition: Condition, mode: Mode, seed: u64) -> Entry {
        let mut jobs: Vec<_> = BACKENDS
            .into_iter()
            .flat_map(|backend| {
                [1, 8].map(|n| Job {
                    backend: backend.into(),
                    writer_id_bits: crate::writer::bits(backend, 64),
                    attempts: Some(n),
                })
            })
            .chain(MUTEXES.map(|backend| Job {
                backend: backend.into(),
                writer_id_bits: crate::writer::bits(backend, 64),
                attempts: None,
            }))
            .collect();
        jobs.rotate_left(seed as usize);
        let rows = jobs
            .iter()
            .map(|job| {
                let mut s = Sample {
                    requests: 200,
                    success: 200,
                    ns: 100,
                    ..Sample::default()
                };
                if job.attempts.is_some() {
                    s.ns = if condition == BASE { 50 } else { 200 };
                    s.success = 150;
                    s.limit = 50;
                } else if job.backend == MUTEXES[1] {
                    s.success = 0;
                    s.rejected = 200;
                }
                if mode == Mode::Latency {
                    s.latency[0][2] = Some(if job.attempts.is_some() { 200 } else { 300 });
                }
                s
            })
            .collect();
        (
            Group {
                condition,
                mode,
                seed,
                jobs,
                q: 100,
                latency_row_bytes: super::super::schedule::DEFAULT_LATENCY_BYTES,
                input_hash: String::new(),
            },
            Ok(rows),
        )
    }

    #[test]
    fn paired_by_job_across_rotations_with_missing_seeds_and_zero_denominator() {
        let mut groups: Vec<_> = [BASE, SHARED]
            .into_iter()
            .flat_map(|c| {
                [
                    entry(c, Mode::Throughput, 1),
                    entry(c, Mode::Throughput, 2),
                    entry(c, Mode::Latency, 1),
                    entry(c, Mode::Latency, 2),
                ]
            })
            .collect();
        groups[3].1 = Err("missing measurement".into());
        let dir = std::env::temp_dir().join(format!("controlled-summary-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        write(&dir, &groups, "pilot").unwrap();
        let text = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
        let csv = text("summary.csv");
        let report = text("report.md");
        let pairs = text("paired.csv");
        let calibration: Calibration = serde_json::from_str(&text("calibration.json")).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            (calibration.version_bits, calibration.writer_id_bits),
            (64, 64)
        );
        assert_eq!(calibration.anchor, Some(SHARED));
        assert_eq!(pairs.lines().count(), 1 + groups.len() * 16);
        assert!(csv.contains("mutex-single_throughput_ratio,2,2,1,2,0,1.5,1.5,1.5,0"));
        assert!(csv.contains("mutex-sharded_throughput_ratio,2,2,1,0,2,NA,NA,NA,NA"));
        assert!(csv.contains("mutex-single_p99_delta_ns,2,1,1,1,1,-1.0000"));
        assert!(report.contains("missing measurement"));
        assert!(report.contains("(1.5, -0.25, -1.0000) → (0.375, -0.25, -1.0000)"));
    }
}
