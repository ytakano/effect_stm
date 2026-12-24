//! Compute the ratio within each seed before aggregating across seeds.
use super::*;
use crate::stats::{quantile, ratio};
use std::fmt::Write;

fn number(value: Option<f64>) -> String {
    value.map_or_else(|| "NA".into(), |v| format!("{v:.9}"))
}

fn quartiles(mut values: Vec<f64>) -> String {
    values.sort_by(f64::total_cmp);
    [0.25, 0.5, 0.75]
        .map(|q| number(quantile(&values, q)))
        .join(",")
}

fn tables(schedule: &Schedule, entries: &[storage::Entry]) -> Result<[String; 3]> {
    ensure!(schedule.pairs.len() == entries.len(), "missing pair status");
    let mut paired = String::from(
        "workload,seed,first,requests,generated_ns,handwritten_ns,generated_ns_per_request,handwritten_ns_per_request,ratio,exclusion\n",
    );
    let mut summary = String::from(
        "workload,planned,valid,excluded,missing_ratios,generated_ns_per_request_q1,generated_ns_per_request_median,generated_ns_per_request_q3,handwritten_ns_per_request_q1,handwritten_ns_per_request_median,handwritten_ns_per_request_q3,ratio_q1,ratio_median,ratio_q3\n",
    );
    let mut report = String::from(
        "| Workload | Planned | Valid | Excluded | Missing ratios | Median ratio |\n|---|---:|---:|---:|---:|---:|\n",
    );
    let mut exclusions = String::new();
    let mut offset = 0;
    for group in schedule.pairs.chunk_by(|a, b| a.workload == b.workload) {
        let name = group[0].workload.name();
        let (mut generated, mut manual, mut ratios) = (vec![], vec![], vec![]);
        for pair in group {
            write!(
                paired,
                "{name},{},{},{},",
                pair.seed,
                pair.order[0].name(),
                pair.requests
            )?;
            match &entries[offset] {
                Ok(times) => {
                    let [g, h] = *times;
                    let a = g as f64 / pair.requests as f64;
                    let b = h as f64 / pair.requests as f64;
                    // Both sides used the exact same nonzero request count.
                    let r = ratio(g, h);
                    generated.push(a);
                    manual.push(b);
                    ratios.extend(r);
                    writeln!(paired, "{g},{h},{a:.9},{b:.9},{},", number(r))?;
                }
                Err(reason) => {
                    let reason = reason.replace(['\n', '\r'], " ");
                    writeln!(paired, "NA,NA,NA,NA,NA,\"{}\"", reason.replace('"', "\"\""))?;
                    writeln!(exclusions, "- {name} seed {} — {reason}", pair.seed)?;
                }
            }
            offset += 1;
        }
        let planned = group.len();
        let valid = generated.len();
        let excluded = planned - valid;
        let missing = planned - ratios.len();
        ratios.sort_by(f64::total_cmp);
        writeln!(
            report,
            "| {name} | {planned} | {valid} | {excluded} | {missing} | {} |",
            number(quantile(&ratios, 0.5))
        )?;
        writeln!(
            summary,
            "{name},{planned},{valid},{excluded},{missing},{},{},{}",
            quartiles(generated),
            quartiles(manual),
            quartiles(ratios)
        )?;
    }
    if !exclusions.is_empty() {
        write!(report, "\n## Exclusions\n\n{exclusions}")?;
    }
    Ok([paired, summary, report])
}

pub(super) fn write(p: &Plan, entries: &[storage::Entry], dir: &Path, out: &Path) -> Result<()> {
    storage::separate(dir, out)?;
    let [paired, summary, table] = tables(&p.schedule, entries)?;
    let status = if p.g05.is_some() {
        "pass"
    } else {
        "unreviewed"
    };
    let report = format!(
        "# RQ1 · {:?}\n\nTL2, 64-bit SeqCst, one worker, one attempt, {} requests per body. G05 {status}.\n\nThe ratio divides generated time per request by handwritten time per request. Values above one indicate slower generated code. Missing ratios include excluded pairs and zero denominators. Only the full stage is intended for performance evaluation.\n\nPlan `{}`\n\nBinary `{}`\n\n{table}",
        p.stage,
        p.schedule.pairs[0].requests,
        hash(p)?,
        p.build.binary_sha256
    );
    storage::create(out)?;
    for (name, text) in [
        ("paired.csv", paired),
        ("summary.csv", summary),
        ("report.md", report),
    ] {
        storage::save(&out.join(name), text.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratios_are_paired_before_interpolation_and_missing_seeds_stay_visible() -> Result<()> {
        let schedule = Schedule::resolve(super::super::tests::SOURCE, Stage::Smoke)?;
        let mut entries = vec![Err("missing".into()); 60];
        entries[..4].clone_from_slice(&[
            Ok([2000, 1000]),
            Ok([100, 400]),
            Ok([10, 0]),
            Err("wrong, \"body\"".into()),
        ]);
        let [paired, summary, report] = tables(&schedule, &entries)?;
        assert!(
            paired.contains(
                "transfer,2,handwritten,1000,100,400,0.100000000,0.400000000,0.250000000,"
            )
        );
        assert!(paired.contains("transfer,3,generated,1000,10,0,0.010000000,0.000000000,NA,"));
        assert!(paired.contains("\"wrong, \"\"body\"\"\""));
        let transfer = summary.lines().nth(1).unwrap();
        assert!(summary.contains("generated_ns_per_request_median"));
        assert!(transfer.starts_with("transfer,12,3,9,10,0.055000000,0.100000000,"));
        assert!(transfer.ends_with(",0.687500000,1.125000000,1.562500000"));
        assert!(summary.contains("ring,12,0,12,12,NA,NA,NA,NA,NA,NA,NA,NA,NA"));
        assert!(report.contains("transfer seed 4"));
        Ok(())
    }
}
