//! Worker-local admission rules for different update retry limits.
use super::*;

pub(super) const METHODS: &[(Method, &str)] = &[
    (Method::Double, "double"),
    (Method::Confirm, "confirm"),
    (Method::Surge, "surge"),
    (Method::Ratio, "ratio"),
    (Method::Learn, "learn"),
    (Method::Fixed96, "fixed96"),
    (Method::Work, "work"),
];

pub(super) const PRESSURE: &[(Method, &str)] = &[
    (Method::Surge, "surge"),
    (Method::Ratio, "ratio"),
    (Method::Fixed96, "fixed96"),
    (Method::Loss, "loss"),
    (Method::Breadth, "breadth"),
];

pub(super) const LOSS_A: &[(Method, &str)] = &[
    (Method::Loss, "loss"),
    (Method::Fixed96, "fixed96"),
    (Method::Deep, "deep"),
];

pub(super) const LOSS_B: &[(Method, &str)] = &[
    (Method::Loss, "loss"),
    (Method::Fixed96, "fixed96"),
    (Method::Uniform, "uniform"),
    (Method::Recent, "recent"),
];

pub(super) const LOSS_C: &[(Method, &str)] = &[
    (Method::Loss, "loss"),
    (Method::Fixed96, "fixed96"),
    (Method::Queued, "queued"),
];

pub(super) const DIRECT: usize = 32;

fn exhausted(report: &Outcome) -> bool {
    matches!(report.result, Err(Error::RetryLimit { .. }))
}

fn loss(reports: &[Outcome]) -> bool {
    reports.iter().filter(|r| exhausted(r)).count() >= 8
}

impl Selector {
    pub(super) fn enter_pressure(
        &mut self,
        method: Method,
        conflicts: usize,
        reports: &[Outcome],
        counts: &mut Decisions,
    ) {
        // Only a first high window can benefit from the additional scan.
        if self.pending_high || conflicts < 64 || reports.len() != DIRECT {
            self.confirm(conflicts);
            return;
        }
        let fast = match method {
            Method::Loss => loss(reports),
            Method::Breadth => reports.iter().filter(|r| r.conflicts > 0).count() >= 16,
            _ => unreachable!(),
        };
        if fast {
            self.route = Route::Wide;
            counts.fast += 1;
        } else {
            self.confirm(conflicts);
        }
    }

    pub(super) fn enter_loss_variant(
        &mut self,
        method: Method,
        conflicts: usize,
        reports: &[Outcome],
        queued: impl FnOnce() -> usize,
        counts: &mut Decisions,
    ) {
        if reports.len() != DIRECT {
            return;
        }
        if conflicts == 0 || (self.pending_high && conflicts >= 64) {
            self.confirm(conflicts);
            return;
        }

        // Compare with loss on this same window, before changing the route.
        counts.adjusted += 1;
        let (baseline, fast) = if method == Method::Queued {
            let baseline = conflicts >= 64 && loss(reports);
            (baseline, baseline || queued() >= 4)
        } else if conflicts < 64 {
            (false, false)
        } else {
            let include_success = method != Method::Deep || conflicts >= 96;
            let mut losses = 0;
            let mut score = 0;
            for (i, report) in reports.iter().enumerate() {
                let failed = exhausted(report);
                losses += usize::from(failed);
                if failed || (include_success && report.result.is_ok() && report.conflicts >= 8) {
                    score += if method == Method::Recent {
                        [0, 1, 1, 2][i / 8]
                    } else {
                        1
                    };
                }
            }
            (losses >= 8, score >= 8)
        };
        counts.changed += usize::from(fast != baseline);
        if fast {
            self.pending_high = false;
            self.route = Route::Wide;
            counts.fast += 1;
        } else {
            self.confirm(conflicts);
        }
    }
}

// Only the direct admission decision depends on these estimates. A zero
// work estimate means no complete combining window has yet been observed.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct History {
    bias: i8,
    work: u16,
}

impl History {
    pub(super) fn threshold(self, method: Method, attempts: u32) -> Option<usize> {
        let eighth = DIRECT / 8 * attempts as usize;
        match method {
            Method::Ratio => Some(4 * eighth),
            Method::Learn => Some((4 + self.bias) as usize * eighth),
            Method::Work if self.work != 0 => Some((self.work as usize * DIRECT).div_ceil(WINDOW)),
            Method::Work | Method::Fixed96 => Some(3 * DIRECT),
            _ => method.fast_threshold(),
        }
    }

    pub(super) fn learn(&mut self, wide_ok: usize, pairs: usize, withdrawals: usize) {
        if withdrawals >= WINDOW / 8 || pairs >= WINDOW / 2 {
            self.bias = (self.bias + 1).min(2);
        } else if wide_ok >= WINDOW / 2 {
            self.bias = (self.bias - 1).max(-2);
        }
    }

    // Count hot attempts at their executor. Estimate coordination using
    // election/release, publication/withdrawal and per-follower delivery.
    // This proxy counts logical work, not elapsed time or exact atomic ops.
    pub(super) fn observe_work(&mut self, records: &[Record], reports: &[Outcome]) {
        debug_assert_eq!(records.len(), WINDOW);
        debug_assert_eq!(reports.len(), WINDOW);
        let total: usize = records
            .iter()
            .zip(reports)
            .map(|(record, report)| {
                let attempts = report.attempts as usize;
                match record {
                    Record::Solo | Record::Withdrawn => 2 + attempts,
                    Record::Batch(_, n) => 2 + attempts + (n - 1),
                    Record::Joined(..) => 1,
                    Record::Direct => unreachable!(),
                }
            })
            .sum();
        // At most 128 * (2 + 16 + 7) for the supported budgets.
        self.work = u16::try_from(total).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learned_threshold_saturates_and_recovers() {
        for a in [4, 8, 16] {
            let mut h = History::default();
            let threshold = |h: History| h.threshold(Method::Learn, a).unwrap();
            let unit = a as usize * DIRECT / 8;
            assert_eq!(threshold(h), 4 * unit);
            h.learn(63, 63, 15);
            assert_eq!(threshold(h), 4 * unit);
            for i in [3, 2, 2, 2] {
                h.learn(64, 0, 15);
                assert_eq!(threshold(h), i * unit);
            }
            for i in [3, 4, 5, 6, 6] {
                h.learn(64, 0, 16);
                assert_eq!(threshold(h), i * unit);
            }
            h.learn(64, 0, 0);
            h.learn(0, 64, 0);
            assert_eq!(threshold(h), 6 * unit);
        }
    }

    #[test]
    fn work_never_double_charges_joined_attempts() {
        let mut h = History::default();
        let reports: Vec<Outcome> = (0..WINDOW)
            .map(|_| Report {
                attempts: 16,
                conflicts: 16,
                result: Err(Error::RetryLimit {
                    last: stm::ConflictReason::WriteLock,
                }),
            })
            .collect();
        assert_eq!(h.threshold(Method::Work, 16), Some(96));
        for (record, units) in [
            (Record::Batch([0; 8], 8), 25),
            (Record::Joined(1, 8), 1),
            (Record::Solo, 18),
            (Record::Withdrawn, 18),
        ] {
            h.observe_work(&[record; WINDOW], &reports);
            assert_eq!(h.threshold(Method::Work, 16), Some(units * DIRECT));
        }
    }
}
