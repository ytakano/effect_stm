//! Pair-local decisions based on observed conflicts.
use super::*;

pub(super) const WORKERS: usize = 8;
pub(super) const GROUPS: [usize; 9] = [1, 2, 4, 8, 4, 2, 1, 8, 1];
pub(super) const WINDOW: usize = 256;
pub(super) const WINDOWS: usize = 96;
const MAX_CONFLICTS: u32 = 2 * WINDOW as u32 * ATTEMPTS;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    First,
    Pair,
    Feedback,
    Adaptive { threshold: u32, hold: u32 },
}

// Thresholds are totals over both workers' WINDOW requests: 2.5 or 1.0
// conflicts per logical request. The fixed controls skip the count exchange.
const MODES: [(Mode, &str); 7] = [
    (Mode::First, "first"),
    (Mode::Pair, "pair"),
    (
        Mode::Adaptive {
            threshold: 1280,
            hold: 4,
        },
        "adaptive",
    ),
    (
        Mode::Adaptive {
            threshold: 1280,
            hold: 16,
        },
        "long",
    ),
    (
        Mode::Adaptive {
            threshold: 512,
            hold: 16,
        },
        "eager",
    ),
    (Mode::Feedback, "feedback"),
    // Measure the direct-window scans and exchanges alone. Even if every
    // attempt conflicts, two workers can reach only 4096, never 4097.
    (
        Mode::Adaptive {
            threshold: MAX_CONFLICTS + 1,
            hold: 4,
        },
        "probe",
    ),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct State {
    remaining: u32,
    block_conflicts: u32,
    previous: bool,
}

impl State {
    fn paired(self, mode: Mode, eligible: bool) -> bool {
        eligible
            && match mode {
                Mode::First => false,
                Mode::Pair => true,
                Mode::Adaptive { .. } | Mode::Feedback => self.remaining != 0,
            }
    }

    fn advance(&mut self, mode: Mode, eligible: bool, conflicts: u32) {
        if !eligible {
            *self = Self::default();
            return;
        }
        self.previous = self.paired(mode, eligible);
        let (threshold, hold) = match mode {
            Mode::First | Mode::Pair => return,
            Mode::Adaptive { threshold, hold } => (threshold, hold),
            Mode::Feedback => (1280, 4),
        };
        if !self.previous {
            if conflicts >= threshold {
                self.remaining = hold;
            }
            return;
        }
        // Normally perform a direct probe after a fixed residence. Feedback
        // may renew it from the 1,024 combined transactions just observed.
        self.remaining -= 1;
        if matches!(mode, Mode::Feedback) {
            self.block_conflicts += conflicts;
            if self.remaining == 0 {
                if self.block_conflicts >= 128 {
                    self.remaining = hold;
                }
                self.block_conflicts = 0;
            }
        }
    }
}

fn exchanges() -> Vec<(SyncSender<u32>, Receiver<u32>)> {
    (0..WORKERS / 2)
        .flat_map(|_| {
            let (a, b) = mpsc::sync_channel(1);
            let (c, d) = mpsc::sync_channel(1);
            [(a, d), (c, b)]
        })
        .collect()
}

pub(super) fn layout(
    group: usize,
    round: usize,
    windows: usize,
    interleaved: bool,
) -> (Vec<Worker>, [u32; N]) {
    assert!(!interleaved || group == 4);
    assert!((1..=WINDOWS).contains(&windows) && [1, 2, 4, 8].contains(&group));
    let q = windows * WINDOW;
    let team: Vec<_> = (0..WORKERS)
        .map(|id| {
            let mut worker = Worker::new(id, round, q);
            // The lower half is immutable. Only the upper half is written.
            worker.slots = std::array::from_fn(|i| {
                if i == 0 {
                    HOT + 64 * if interleaved { id % 2 } else { id / group }
                } else {
                    id * 64 + i
                }
            });
            worker
        })
        .collect();
    let initial = std::array::from_fn(|i| if i >= HOT { 0 } else { (i % 31 + 1) as u32 });
    (team, initial)
}

pub(super) fn stage<B: Backend>(
    mode: Mode,
    states: &mut [State; WORKERS],
    group: usize,
    round: usize,
    windows: usize,
    interleaved: bool,
) -> (Stats, usize, u128) {
    let (mut team, initial) = layout(group, round, windows, interleaved);
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let eligible: [bool; WORKERS] =
        std::array::from_fn(|id| team[id].slots[0] == team[id ^ 1].slots[0]);
    let before = *states;
    // Disagreement could leave peers waiting on different channels.
    for id in (0..WORKERS).step_by(2) {
        assert_eq!(before[id], before[id + 1], "mismatched pair states");
    }
    let mut trace = vec![vec![false; windows]; WORKERS];
    let inputs = states
        .iter_mut()
        .zip(&mut trace)
        .zip(eligible)
        .zip(roles(Path::Pair, WORKERS))
        .zip(exchanges())
        .collect();
    let ns = timed::<B, _>(&mut team, inputs, |worker, cx, input| {
        let ((((output, choices), eligible), role), (tx, rx)) = input;
        // Keep per-window writes off cache lines shared with other pairs.
        let mut state = *output;
        if !eligible || matches!(mode, Mode::First | Mode::Pair) {
            let paired = state.paired(mode, eligible);
            choices.fill(paired);
            state.advance(mode, eligible, 0);
            *output = state;
            let path = if paired { Path::Pair } else { Path::First };
            return worker.execute(&db, cx, path, role);
        }
        for (index, choice) in choices.iter_mut().enumerate() {
            let range = index * WINDOW..(index + 1) * WINDOW;
            *choice = state.paired(mode, eligible);
            let conflicts = if *choice {
                worker.execute_range(&db, cx, Path::Pair, &role, range.clone());
                // Both receipts carry the same counts; never add them.
                if matches!(mode, Mode::Feedback) {
                    worker.reports[range].iter().map(|r| r.conflicts).sum()
                } else {
                    0
                }
            } else {
                worker.execute_range(&db, cx, Path::First, &role, range.clone());
                let local: u32 = worker.reports[range].iter().map(|r| r.conflicts).sum();
                tx.send(local).unwrap();
                local + receive(&rx)
            };
            state.advance(mode, eligible, conflicts);
        }
        *output = state;
        Instant::now()
    });

    // Replay choices after timing. Include changes across stage boundaries,
    // counting each pair once, and check both workers' final policy states.
    let mut transitions = 0;
    for id in (0..WORKERS).step_by(2) {
        let mut replay = before[id];
        assert_eq!(trace[id], trace[id + 1]);
        for (index, &paired) in trace[id].iter().enumerate() {
            assert_eq!(paired, replay.paired(mode, eligible[id]));
            transitions += usize::from(paired != replay.previous);
            let range = index * WINDOW..(index + 1) * WINDOW;
            let end = if paired { id } else { id + 1 };
            let conflicts = team[id..=end]
                .iter()
                .flat_map(|w| &w.reports[range.clone()])
                .map(|r| r.conflicts)
                .sum();
            replay.advance(mode, eligible[id], conflicts);
        }
        assert_eq!(states[id], replay);
        assert_eq!(states[id + 1], replay);
    }
    let stats = verify(&team, initial, db.into_values(), |id, i| {
        (id % 2 == 1 && trace[id][i / WINDOW]).then(|| (id - 1, i))
    });
    assert_eq!(stats.cold_attempts, 2 * stats.pair_requests as u64);
    if group == 1 {
        assert_eq!(stats.hot_attempts, (WORKERS * windows * WINDOW) as u64);
        assert_eq!(stats.exhausted, 0);
        assert_eq!(stats.pair_requests, 0);
    }
    (stats, transitions, ns)
}

pub(super) fn run() {
    println!(
        "round,stage,group,variant,workers,requests,successes,exhausted,cold_attempts,hot_attempts,hot_commits,pair_requests,pairs,transitions,worst_worker_exhausted,elapsed_ns"
    );
    for round in 0..MODES.len() {
        let mut order = MODES;
        order.rotate_left(round);
        for (mode, name) in order {
            for windows in [8, WINDOWS] {
                let mut states = [State::default(); WORKERS];
                for (index, group) in GROUPS.into_iter().enumerate() {
                    let (s, transitions, ns) =
                        stage::<SsStm>(mode, &mut states, group, round, windows, false);
                    if windows == WINDOWS {
                        println!(
                            "{round},{index},{group},{name},{WORKERS},{},{},{},{},{},{},{},{},{transitions},{},{ns}",
                            WORKERS * WINDOW * windows,
                            s.successes,
                            s.exhausted,
                            s.cold_attempts,
                            s.hot_attempts,
                            s.hot_commits,
                            s.pair_requests,
                            s.pairs,
                            s.worst_worker_exhausted
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_threshold_and_periodic_recovery() {
        for (mode, _) in MODES {
            let Mode::Adaptive { threshold, hold } = mode else {
                continue;
            };
            let mut state = State::default();
            state.advance(mode, true, threshold - 1);
            assert!(!state.paired(mode, true));
            if threshold > MAX_CONFLICTS {
                assert_eq!(threshold, MAX_CONFLICTS + 1);
                continue;
            }
            state.advance(mode, true, threshold);
            for _ in 0..hold {
                assert!(state.paired(mode, true));
                state.advance(mode, true, 0);
            }
            assert!(!state.paired(mode, true));
            state.advance(mode, true, 0);
            assert_eq!(state, State::default());
        }
    }

    #[test]
    fn feedback_renews_at_boundary_and_clears_on_separation() {
        let mode = Mode::Feedback;
        let mut state = State::default();
        state.advance(mode, true, 1279);
        assert!(!state.paired(mode, true));
        state.advance(mode, true, 1280);
        for count in [32, 32, 32, 32, 32, 32, 32, 31] {
            assert!(state.paired(mode, true));
            state.advance(mode, true, count);
        }
        assert!(!state.paired(mode, true));
        state.advance(mode, true, 1280);
        state.advance(mode, true, 128);
        assert!(!state.paired(mode, false));
        state.advance(mode, false, 0);
        assert_eq!(state, State::default());
    }

    #[test]
    #[should_panic(expected = "mismatched pair states")]
    fn rejects_mismatched_states_before_launch() {
        let mut states = [State::default(); WORKERS];
        states[1].remaining = 1;
        stage::<SsStm>(Mode::Feedback, &mut states, 8, 0, 1, false);
    }

    #[test]
    fn switched_stages_replay_and_match_the_serial_model() {
        for (mode, name) in MODES {
            let mut states = [State::default(); WORKERS];
            for group in [1, 8, 2, 1] {
                let (stats, transitions, _) = stage::<SsStm>(mode, &mut states, group, 0, 6, false);
                if name == "probe" {
                    assert_eq!(stats.pair_requests, 0);
                    assert_eq!(transitions, 0);
                }
                if matches!(mode, Mode::Pair) && group > 1 {
                    assert_eq!(stats.pair_requests, WORKERS * 3 * WINDOW);
                }
            }
            assert_eq!(states, [State::default(); WORKERS]);
        }
    }
}
