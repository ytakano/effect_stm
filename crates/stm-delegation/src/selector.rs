use crate::{AdaptiveParticipation, Role};
use stm::dispatch::{Failure, Report};

enum Mode {
    Direct { previous_high: bool },
    Active { previous_quiet: bool },
}

// At most 128 completions, each with at most u32::MAX conflicts.
#[derive(Default)]
struct Window {
    completed: u8,
    severe: u8,
    grouped: u8,
    conflicts: u64,
}

/// A worker-local decision about participation in delegation.
///
/// Pass [`enabled`](Self::enabled) to [`Worker::run`](crate::Worker::run),
/// then [`observe`](Self::observe) the returned report and role exactly once.
/// Include reads and failures. A leader observes only its own completion.
/// Each follower observes its own reply.
pub struct Selector {
    mode: Mode,
    window: Window,
}

impl AdaptiveParticipation {
    pub(crate) fn selector(self) -> Selector {
        Selector::default()
    }
}

impl Default for Selector {
    /// Start with direct execution. A 32-request window with at least 64
    /// conflicts enables delegation if the previous window was also that
    /// busy or at least eight requests hit the retry limit or succeeded
    /// after eight or more conflicts.
    ///
    /// Two consecutive 128-request windows with fewer than 32 grouped
    /// requests and fewer than 32 conflicts each restore direct execution.
    fn default() -> Self {
        Self {
            mode: Mode::Direct {
                previous_high: false,
            },
            window: Window::default(),
        }
    }
}

impl Selector {
    /// Whether to allow delegation for the next request.
    pub fn enabled(&self) -> bool {
        matches!(self.mode, Mode::Active { .. })
    }

    /// Record exactly one completion by this issuer. A zero-attempt report
    /// indicates rejection before the first `begin` and leaves history intact.
    pub fn observe<T, E: Failure>(&mut self, report: &Report<T, E>, role: Role) {
        if report.attempts == 0 {
            return;
        }
        let window = &mut self.window;
        window.completed += 1;
        window.conflicts += u64::from(report.conflicts);
        match self.mode {
            Mode::Direct { .. } => {
                window.severe += u8::from(
                    report.result.as_ref().is_err_and(Failure::is_retry_limit)
                        || (report.result.is_ok() && report.conflicts >= 8),
                );
            }
            Mode::Active { .. } => window.grouped += u8::from(role != Role::Solo),
        }
        match self.mode {
            Mode::Direct { previous_high } if window.completed == 32 => {
                let high = window.conflicts >= 64;
                self.mode = if high && (previous_high || window.severe >= 8) {
                    Mode::Active {
                        previous_quiet: false,
                    }
                } else {
                    Mode::Direct {
                        previous_high: high,
                    }
                };
            }
            Mode::Active { previous_quiet } if window.completed == 128 => {
                let quiet = window.grouped < 32 && window.conflicts < 32;
                self.mode = if quiet && previous_quiet {
                    Mode::Direct {
                        previous_high: false,
                    }
                } else {
                    Mode::Active {
                        previous_quiet: quiet,
                    }
                };
            }
            _ => return,
        }
        *window = Window::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BatchLayout, MAX_TURNS, Turns};
    use stm::{ConflictReason, Error};

    fn success(conflicts: u32) -> Report<()> {
        Report {
            result: Ok(()),
            attempts: conflicts + 1,
            conflicts,
        }
    }

    fn limit(conflicts: u32) -> Report<()> {
        Report {
            result: Err(Error::RetryLimit {
                last: ConflictReason::Begin,
            }),
            attempts: conflicts,
            conflicts,
        }
    }

    fn repeat(selector: &mut Selector, n: usize, report: Report<()>) {
        for _ in 0..n {
            selector.observe(&report, Role::Solo);
        }
    }

    #[test]
    fn zero_attempt_rejections_cannot_close_either_window() {
        let mut selector = Selector::default();
        let rejected = Report::<()> {
            result: Err(Error::WouldBlock),
            attempts: 0,
            conflicts: 0,
        };
        repeat(&mut selector, 31, success(8));
        selector.observe(&rejected, Role::Solo);
        assert!(!selector.enabled());
        selector.observe(&success(0), Role::Solo);
        assert!(selector.enabled());
        repeat(&mut selector, 255, success(0));
        selector.observe(&rejected, Role::Solo);
        assert!(selector.enabled());
        selector.observe(&success(0), Role::Solo);
        assert!(!selector.enabled());
    }

    #[test]
    fn direct_needs_consecutive_high_windows_or_eight_severe_completions() {
        let mut selector = Selector::default();
        assert!(!selector.enabled());
        repeat(&mut selector, 32, success(2));
        assert!(!selector.enabled());
        repeat(&mut selector, 31, success(2));
        repeat(&mut selector, 1, success(1));
        repeat(&mut selector, 32, success(2));
        assert!(!selector.enabled());
        repeat(&mut selector, 31, success(3));
        assert!(!selector.enabled());
        repeat(&mut selector, 1, success(0));
        assert!(selector.enabled());

        for (last, enabled) in [
            (success(7), false),
            (success(8), true),
            (limit(1), true),
            (
                Report {
                    result: Err(Error::Aborted(7)),
                    ..success(8)
                },
                false,
            ),
        ] {
            let mut selector = Selector::default();
            repeat(&mut selector, 7, success(8));
            repeat(&mut selector, 24, success(1));
            repeat(&mut selector, 1, last);
            assert_eq!(selector.enabled(), enabled);
        }
    }

    #[test]
    fn severe_count_still_needs_64_conflicts_and_sums_use_u64() {
        for (last, enabled) in [(56, false), (57, true), (u32::MAX, true)] {
            let mut selector = Selector::default();
            repeat(&mut selector, 7, limit(1));
            repeat(&mut selector, 1, limit(last));
            repeat(&mut selector, 24, success(0));
            assert_eq!(selector.enabled(), enabled);
        }
    }

    #[test]
    fn either_active_threshold_interrupts_the_two_quiet_windows() {
        let layout = BatchLayout::new(2).unwrap();
        let batch = layout.start(0).append(1);
        for role in [
            Role::Solo,
            Role::Member(batch),
            Role::Leader(Turns {
                words: [batch.word; MAX_TURNS],
                layout,
            }),
        ] {
            let mut selector = Selector::default();
            repeat(&mut selector, 32, success(8));
            repeat(&mut selector, 128, success(0));
            // Synthetic zero-conflict roles isolate the grouped threshold.
            let report = success(u32::from(role == Role::Solo));
            for n in [32, 31] {
                for _ in 0..n {
                    selector.observe(&report, role);
                }
                repeat(&mut selector, 128 - n, success(0));
                assert!(selector.enabled());
            }
            repeat(&mut selector, 127, success(0));
            assert!(selector.enabled());
            repeat(&mut selector, 1, success(0));
            assert!(!selector.enabled());
        }
    }

    #[test]
    fn transitions_reset_both_streaks() {
        let mut selector = Selector::default();
        for _ in 0..2 {
            repeat(&mut selector, 32, success(2));
            assert!(!selector.enabled());
            repeat(&mut selector, 32, success(2));
            assert!(selector.enabled());
            repeat(&mut selector, 128, success(0));
            assert!(selector.enabled());
            repeat(&mut selector, 128, success(0));
            assert!(!selector.enabled());
        }
    }
}
