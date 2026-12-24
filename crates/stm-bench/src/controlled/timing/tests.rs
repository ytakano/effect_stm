use super::*;

#[test]
fn masks_are_exact_reproducible_and_independent_of_the_workload() {
    for q in [8, 1429, 4096, 100_000] {
        for stride in [0, 1, 8] {
            let mask = sample_mask(301, 0, q, stride);
            assert_eq!(mask.len(), q);
            assert_eq!(
                mask.iter().filter(|&&x| x).count(),
                q.checked_div(stride).unwrap_or(0)
            );
            assert_eq!(mask, sample_mask(301, 0, q, stride));
        }
    }
    assert_ne!(sample_mask(301, 0, 4096, 8), sample_mask(301, 1, 4096, 8));
}

#[test]
fn series_match_the_plan() {
    let args = ["--out", "x", "--suite", "compare"].map(String::from);
    let (mut settings, _, _) = Settings::parse(&args).unwrap();
    let cases = settings.cases().unwrap();
    assert_eq!(cases.len(), 3 * 6);
    for case in cases {
        let targets = case.targets();
        assert_eq!(targets.len(), 18);
        for (i, t) in targets.iter().enumerate() {
            assert!(!targets[..i].contains(t));
        }
        assert_eq!(
            targets
                .iter()
                .filter(|t| matches!(t,Target::Batch(job) if job.backend=="ss-stm"))
                .count(),
            2
        );
    }
    settings.suite = Suite::Matrix;
    assert_eq!(settings.cases().unwrap().len(), 54 * 6);
    settings.suite = Suite::Pool;
    settings.q = 2048;
    if cfg!(feature = "pool-evaluation") {
        assert_eq!(settings.cases().unwrap().len(), 7 * 6);
    } else {
        assert!(settings.cases().is_err());
    }
}

#[test]
fn reject_inconsistent_clock_options() {
    for options in [
        "--backends all",
        "--clock auto",
        "--clock instant --interval-ms 5",
        "--interval-ms 0",
        "--requests 7",
        "--workers 8",
        "--repetitions 7",
        "--control-cpu 0",
        "--clock tsc --clock tsc",
    ] {
        let args = format!("--out x {options}")
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>();
        assert!(Settings::parse(&args).is_err(), "{options}");
    }
}

#[cfg(feature = "pool-evaluation")]
#[test]
fn pool_clock_profiles_cover_only_the_requested_backends() {
    for (name, size) in [("legacy", 7), ("ss-stm", 1), ("all", 8)] {
        let args = ["--out", "x", "--suite", "pool", "--backends", name].map(String::from);
        let (settings, _, _) = Settings::parse(&args).unwrap();
        let cases = settings.cases().unwrap();
        assert_eq!(cases.len(), size * 6);
        assert_eq!(
            cases
                .iter()
                .filter(|c| c.backend.as_deref() == Some("ss-stm"))
                .count(),
            if name == "legacy" { 0 } else { 6 },
        );
    }
}
