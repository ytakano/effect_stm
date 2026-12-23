use crate::Role;
use stm::{Error, Report};

enum Mode {
    Direct { previous_high: bool },
    Active { previous_quiet: bool },
}

// At most 128 completions, each with at most u32::MAX conflicts.
#[derive(Default)]
struct Window {
    completed: u8,
    updates: u8,
    severe: u8,
    grouped: u8,
    conflicts: u64,
}

/// A worker-local decision about participation in K3.
///
/// Pass [`enabled`](Self::enabled) to [`Worker::run`](crate::Worker::run),
/// then [`observe`](Self::observe) the returned report and role exactly once.
/// Include reads and failures. A leader observes only its own completion.
/// Each follower observes its own reply.
pub struct Selector {
    check_ratio: bool,
    mode: Mode,
    window: Window,
}

impl Selector {
    /// Start with direct execution. A 32-request window with at least 64
    /// conflicts enables delegation if the previous window was also that
    /// busy or at least eight requests hit the retry limit or succeeded
    /// after eight or more conflicts.
    ///
    /// Two consecutive 128-request windows with fewer than 32 grouped
    /// requests and fewer than 32 conflicts each restore direct execution.
    pub fn uniform() -> Self {
        Self {
            check_ratio: false,
            mode: Mode::Direct {
                previous_high: false,
            },
            window: Window::default(),
        }
    }

    /// Apply the [uniform](Self::uniform) rules and check every 32 requests,
    /// even while participating. If at most 16 could write, return to direct
    /// execution immediately and discard all history.
    pub fn ratio() -> Self {
        Self {
            check_ratio: true,
            ..Self::uniform()
        }
    }

    /// Whether to allow delegation for the next request.
    pub fn enabled(&self) -> bool {
        matches!(self.mode, Mode::Active { .. })
    }

    /// Record one completion with the generated transaction's `WRITE_BOUND`.
    /// Any positive bound counts as one update, even if the request failed.
    pub fn observe<T>(&mut self, write_bound: u32, report: &Report<T>, role: Role) {
        let window = &mut self.window;
        window.completed += 1;
        window.conflicts += u64::from(report.conflicts);
        match self.mode {
            Mode::Direct { .. } => {
                window.severe += u8::from(
                    matches!(report.result, Err(Error::RetryLimit { .. }))
                        || (report.result.is_ok() && report.conflicts >= 8),
                );
            }
            Mode::Active { .. } => window.grouped += u8::from(role != Role::Solo),
        }
        if self.check_ratio {
            window.updates += u8::from(write_bound > 0);
            if window.completed.is_multiple_of(32) {
                if window.updates <= 16 {
                    *self = Self::ratio();
                    return;
                }
                window.updates = 0;
            }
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
    use stm::ConflictReason;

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
            selector.observe(1, &report, Role::Solo);
        }
    }

    #[test]
    fn direct_needs_consecutive_high_windows_or_eight_severe_completions() {
        let mut selector = Selector::uniform();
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
            let mut selector = Selector::uniform();
            repeat(&mut selector, 7, success(8));
            repeat(&mut selector, 24, success(1));
            repeat(&mut selector, 1, last);
            assert_eq!(selector.enabled(), enabled);
        }
    }

    #[test]
    fn severe_count_still_needs_64_conflicts_and_sums_use_u64() {
        for (last, enabled) in [(56, false), (57, true), (u32::MAX, true)] {
            let mut selector = Selector::uniform();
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
            let mut selector = Selector::uniform();
            repeat(&mut selector, 32, success(8));
            repeat(&mut selector, 128, success(0));
            // Synthetic zero-conflict roles isolate the grouped threshold.
            let report = success(u32::from(role == Role::Solo));
            for n in [32, 31] {
                for _ in 0..n {
                    selector.observe(1, &report, role);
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

    fn mixed(selector: &mut Selector, updates: usize) {
        for i in 0..32 {
            let bound = if i < updates { u32::MAX } else { 0 };
            selector.observe(bound, &limit(2), Role::Solo);
        }
    }

    #[test]
    fn ratio_counts_requests_including_failures_and_forgets_direct_history() {
        let mut selector = Selector::ratio();
        mixed(&mut selector, 16);
        assert!(!selector.enabled());
        repeat(&mut selector, 32, success(2));
        assert!(!selector.enabled());
        mixed(&mut selector, 16);
        assert!(!selector.enabled());
        repeat(&mut selector, 32, success(2));
        assert!(!selector.enabled());
        mixed(&mut selector, 17);
        assert!(selector.enabled());
    }

    #[test]
    fn ratio_can_stop_mid_window_and_recover_without_stale_quiet_history() {
        for preceding in 0..4 {
            let mut selector = Selector::ratio();
            mixed(&mut selector, 17);
            repeat(&mut selector, 128, success(0));
            for _ in 0..preceding {
                mixed(&mut selector, 17);
            }
            repeat(&mut selector, 16, limit(8));
            for _ in 0..15 {
                selector.observe(0, &limit(8), Role::Solo);
            }
            assert!(selector.enabled());
            selector.observe(0, &limit(8), Role::Solo);
            assert!(!selector.enabled());
            mixed(&mut selector, 17);
            assert!(selector.enabled());
            repeat(&mut selector, 255, success(0));
            assert!(selector.enabled());
            repeat(&mut selector, 1, success(0));
            assert!(!selector.enabled());
        }
    }

    #[test]
    fn update_only_stream_matches_uniform_at_every_completion() {
        let mut uniform = Selector::uniform();
        let mut ratio = Selector::ratio();
        for (n, report, enabled) in [
            (32, success(2), false),
            (32, success(2), true),
            (128, limit(u32::MAX), true),
            (256, success(0), false),
            (32, limit(2), true),
            (256, success(0), false),
        ] {
            for i in 0..n {
                uniform.observe(1, &report, Role::Solo);
                ratio.observe(i + 1, &report, Role::Solo);
                assert_eq!(ratio.enabled(), uniform.enabled());
            }
            assert_eq!(uniform.enabled(), enabled);
        }
    }
}
