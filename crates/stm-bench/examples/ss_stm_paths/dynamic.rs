//! Dynamic two-request combining at an exchange indexed by the hot slot.
use super::switch::{GROUPS, Mode, WINDOW, WINDOWS, WORKERS};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use stm_backends::SsStmDouble;

#[path = "width.rs"]
pub(super) mod width;

const SHORT: usize = 8;
const MAX_WORKERS: usize = 64;

#[derive(Clone, Copy)]
enum Trial {
    Fixed(Mode),
    Double(Mode),
    Dynamic(usize),
    Local(usize),
    LocalDouble(usize),
}

const TRIALS: [(Trial, &str); 11] = [
    (Trial::Fixed(Mode::First), "first"),
    (Trial::Fixed(Mode::Pair), "pair"),
    (Trial::Fixed(Mode::Feedback), "feedback"),
    (Trial::Double(Mode::First), "first_double"),
    (Trial::Double(Mode::Feedback), "feedback_double"),
    (Trial::Dynamic(SHORT), "dynamic"),
    (Trial::Dynamic(64), "dynamic64"),
    (Trial::Local(SHORT), "local"),
    (Trial::Local(64), "local64"),
    (Trial::LocalDouble(SHORT), "local_double"),
    (Trial::LocalDouble(64), "local64_double"),
];

// Nonzero and unique for the lifetime of a stage. The high word of an
// exchange carries the partial sum, the low word the request identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket(u32);

impl Ticket {
    fn new(id: usize, index: usize) -> Self {
        const { assert!(WINDOWS * WINDOW * MAX_WORKERS <= u32::MAX as usize) };
        Self((index * MAX_WORKERS + id + 1) as u32)
    }

    fn position(self) -> (usize, usize) {
        let n = self.0 as usize - 1;
        (n % MAX_WORKERS, n / MAX_WORKERS)
    }

    fn encode(self, sum: u32) -> u64 {
        (u64::from(sum) << 32) | u64::from(self.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Match {
    Solo,
    Lead(Ticket, u32),
    Wait,
}

#[derive(Default)]
#[repr(align(128))]
struct Slot(AtomicU64);

impl Slot {
    // Exactly one CAS can remove an offer. A competing claimant or a late
    // withdrawal cannot remove a later offer, even for an identical sum.
    fn remove(&self, token: u64) -> bool {
        self.0.compare_exchange(token, 0, SeqCst, SeqCst).is_ok()
    }

    fn meet(&self, token: u64, spins: usize) -> Match {
        match self.0.compare_exchange(0, token, SeqCst, SeqCst) {
            Err(other) if self.remove(other) => {
                Match::Lead(Ticket(other as u32), (other >> 32) as u32)
            }
            Err(_) => Match::Solo, // Lost a claim race without publishing.
            Ok(_) => {
                for _ in 0..spins {
                    if self.0.load(SeqCst) != token {
                        return Match::Wait;
                    }
                    std::hint::spin_loop();
                }
                if self.remove(token) {
                    Match::Solo
                } else {
                    Match::Wait
                }
            }
        }
    }
}

struct Reply {
    recipient: Ticket,
    leader: Ticket,
    report: Outcome,
}

// All senders live in the stage. Wake claimed workers on unwind even if
// the leader panics before sending, before the final barrier is reached.
struct Notify<'a>(&'a AtomicBool);

impl Drop for Notify<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(true, SeqCst);
        }
    }
}

struct Exchange {
    slots: Vec<Slot>,
    replies: Vec<SyncSender<Reply>>,
    failed: AtomicBool,
}

impl Exchange {
    fn new() -> (Self, Vec<Receiver<Reply>>) {
        Self::with_workers(WORKERS)
    }

    fn with_workers(workers: usize) -> (Self, Vec<Receiver<Reply>>) {
        assert!((1..=MAX_WORKERS).contains(&workers));
        let (replies, receivers) = (0..workers).map(|_| mpsc::sync_channel(1)).unzip();
        (
            Self {
                slots: (0..workers).map(|_| Slot::default()).collect(),
                replies,
                failed: AtomicBool::new(false),
            },
            receivers,
        )
    }

    // The spin limit applies to matching only. A claimed request cannot
    // fall back: its leader may already have committed. Progress from this
    // point assumes the leader will be scheduled again.
    fn wait(&self, rx: &Receiver<Reply>, me: Ticket) -> Reply {
        loop {
            for _ in 0..64 {
                match rx.try_recv() {
                    Ok(reply) => {
                        assert_eq!(reply.recipient, me);
                        return reply;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => panic!("reply disconnected"),
                    Err(mpsc::TryRecvError::Empty) => std::hint::spin_loop(),
                }
            }
            assert!(!self.failed.load(SeqCst), "worker panicked after claim");
            thread::yield_now();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    Direct,
    Fallback,
    Leader(Ticket),
    Partner(Ticket),
}

struct Client<'a> {
    exchange: &'a Exchange,
    id: usize,
    rx: Receiver<Reply>,
    links: &'a mut [Link],
    spins: usize,
}

impl Worker {
    pub(super) fn prepare<B: Backend>(
        &mut self,
        db: &batch::Stm<B, N>,
        cx: &mut batch::Context<B, 16, 16>,
        i: usize,
    ) -> u32 {
        let at = |j| db.values().at(self.slots[j]).unwrap();
        let cold = batch::prepare::bind(
            db,
            at(1),
            at(2),
            at(3),
            at(4),
            at(5),
            at(6),
            at(7),
            at(8),
            at(9),
            at(10),
            at(11),
            at(12),
            at(13),
            at(14),
            at(15),
            self.salts[i],
        )
        .unwrap()
        .run(cx, Policy::max_attempts(1).unwrap());
        self.cold_attempts += u64::from(cold.attempts);
        cold.result.unwrap()
    }
}

impl Client<'_> {
    fn collect<B: Backend>(
        &mut self,
        worker: &mut Worker,
        db: &batch::Stm<B, N>,
        cx: &mut batch::Context<B, 16, 16>,
        range: std::ops::Range<usize>,
    ) {
        let policy = Policy::max_attempts(ATTEMPTS).unwrap();
        let dest = worker.slots[0];
        let hot = || db.values().at(dest).unwrap();
        let slot = &self.exchange.slots[(worker.slots[0] - HOT) / 64];
        for i in range {
            let me = Ticket::new(self.id, i);
            let sum = worker.prepare(db, cx, i);
            let (link, report) = match slot.meet(me.encode(sum), self.spins) {
                Match::Solo => (
                    Link::Fallback,
                    batch::update::bind(db, hot(), sum, LIMIT)
                        .unwrap()
                        .run(cx, policy),
                ),
                Match::Wait => {
                    let reply = self.exchange.wait(&self.rx, me);
                    (Link::Partner(reply.leader), reply.report)
                }
                Match::Lead(other, right) => {
                    let (left, report) = unpack(
                        batch::combine::bind(db, hot(), sum, right, LIMIT)
                            .unwrap()
                            .run(cx, policy),
                    );
                    // Exactly one outstanding request per worker, so a full
                    // mailbox would indicate an invalid duplicate response.
                    self.exchange.replies[other.position().0]
                        .try_send(Reply {
                            recipient: other,
                            leader: me,
                            report,
                        })
                        .unwrap();
                    (Link::Leader(other), left)
                }
            };
            self.links[i] = link;
            worker.reports[i] = report;
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Local {
    remaining: u8,
    previous: bool,
}

impl Local {
    fn advance(&mut self, reports: &[Outcome]) {
        self.previous = self.remaining != 0;
        if self.previous {
            self.remaining -= 1;
        } else if reports.iter().map(|r| r.conflicts).sum::<u32>() >= 640 {
            self.remaining = 4;
        }
    }
}

fn dynamic_stage<B: Backend>(
    trial: Trial,
    states: &mut [Local; WORKERS],
    group: usize,
    round: usize,
    windows: usize,
    interleaved: bool,
) -> (Stats, usize, u128) {
    let (mut team, initial) = switch::layout(group, round, windows, interleaved);
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let (exchange, receivers) = Exchange::new();
    let mut links = vec![vec![Link::Direct; windows * WINDOW]; WORKERS];
    let before = *states;
    let inputs = receivers
        .into_iter()
        .zip(&mut links)
        .zip(states.iter_mut())
        .enumerate()
        .collect();
    let ns = timed::<B, _>(
        &mut team,
        inputs,
        |worker, cx, (id, ((rx, links), output))| {
            let _notify = Notify(&exchange.failed);
            let spins = match trial {
                Trial::Dynamic(spins) | Trial::Local(spins) | Trial::LocalDouble(spins) => spins,
                _ => unreachable!(),
            };
            let mut client = Client {
                exchange: &exchange,
                id,
                rx,
                links,
                spins,
            };
            let mut state = *output;
            for index in 0..windows {
                let range = index * WINDOW..(index + 1) * WINDOW;
                if matches!(trial, Trial::Dynamic(_)) || state.remaining != 0 {
                    client.collect(worker, &db, cx, range.clone());
                } else {
                    worker.execute_range(&db, cx, Path::First, &Role::Solo, range.clone());
                }
                if matches!(trial, Trial::Local(_) | Trial::LocalDouble(_)) {
                    state.advance(&worker.reports[range]);
                }
            }
            *output = state;
            Instant::now()
        },
    );
    assert!(exchange.slots.iter().all(|slot| slot.0.load(SeqCst) == 0));
    let mut transitions = 0;
    let mut fallbacks = 0;
    for (id, worker) in team.iter().enumerate() {
        let mut replay = before[id];
        for (window, reports) in worker.reports.as_chunks::<WINDOW>().0.iter().enumerate() {
            let matching = matches!(trial, Trial::Dynamic(_)) || replay.remaining != 0;
            for offset in 0..WINDOW {
                let i = window * WINDOW + offset;
                let me = Ticket::new(id, i);
                let link = links[id][i];
                assert_eq!(link != Link::Direct, matching);
                match link {
                    Link::Direct => {}
                    Link::Fallback => fallbacks += 1,
                    Link::Leader(other) | Link::Partner(other) => {
                        let (peer, index) = other.position();
                        let inverse = if matches!(link, Link::Leader(_)) {
                            Link::Partner(me)
                        } else {
                            Link::Leader(me)
                        };
                        assert_eq!(links[peer][index], inverse);
                    }
                }
            }
            if matches!(trial, Trial::Local(_) | Trial::LocalDouble(_)) {
                transitions += usize::from(matching != replay.previous);
                replay.advance(reports);
            }
        }
        assert_eq!(replay, states[id]);
    }
    let stats = verify(&team, initial, db.into_values(), |id, i| {
        if let Link::Partner(leader) = links[id][i] {
            Some(leader.position())
        } else {
            None
        }
    });
    assert_eq!(
        stats.cold_attempts,
        (2 * stats.pair_requests + fallbacks) as u64
    );
    if group == 1 {
        assert_eq!(stats.pair_requests, 0);
        assert_eq!(stats.hot_attempts, (WORKERS * WINDOW * windows) as u64);
        assert_eq!(stats.exhausted, 0);
    }
    (stats, transitions, ns)
}

pub(super) fn run() {
    println!(
        "round,stage,group,variant,workers,requests,successes,exhausted,cold_attempts,hot_attempts,hot_commits,pair_requests,pairs,transitions,worst_worker_exhausted,elapsed_ns,match_requests,fallbacks"
    );
    for round in 0..TRIALS.len() {
        let mut order = TRIALS;
        order.rotate_left(round);
        for (trial, name) in order {
            for windows in [8, WINDOWS] {
                let mut fixed = [switch::State::default(); WORKERS];
                let mut local = [Local::default(); WORKERS];
                // The final stage keeps four writers per target but splits
                // every fixed pair across the two destinations.
                for (index, group) in GROUPS.into_iter().chain([4]).enumerate() {
                    let interleaved = index == GROUPS.len();
                    let (s, transitions, ns) = match trial {
                        Trial::Fixed(mode) => switch::stage::<SsStm>(
                            mode,
                            &mut fixed,
                            group,
                            round,
                            windows,
                            interleaved,
                        ),
                        Trial::Double(mode) => switch::stage::<SsStmDouble>(
                            mode,
                            &mut fixed,
                            group,
                            round,
                            windows,
                            interleaved,
                        ),
                        Trial::Local(_) | Trial::Dynamic(_) => dynamic_stage::<SsStm>(
                            trial,
                            &mut local,
                            group,
                            round,
                            windows,
                            interleaved,
                        ),
                        Trial::LocalDouble(_) => dynamic_stage::<SsStmDouble>(
                            trial,
                            &mut local,
                            group,
                            round,
                            windows,
                            interleaved,
                        ),
                    };
                    if windows == WINDOWS {
                        let (matching, fallbacks) = match trial {
                            Trial::Dynamic(_) | Trial::Local(_) | Trial::LocalDouble(_) => (
                                s.cold_attempts,
                                s.cold_attempts - 2 * s.pair_requests as u64,
                            ),
                            _ => (0, 0),
                        };
                        println!(
                            "{round},{index},{group},{name},{WORKERS},{},{},{},{},{},{},{},{},{transitions},{},{ns},{matching},{fallbacks}",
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
    fn withdrawal_and_claim_are_exclusive_even_when_the_sum_repeats() {
        let slot = Slot::default();
        let first = Ticket::new(0, 0);
        let next = Ticket::new(0, 1);
        let challenger = Ticket::new(1, 0);
        assert_eq!(slot.meet(first.encode(5), 0), Match::Solo);
        assert!(!slot.remove(first.encode(5)));
        slot.0.store(next.encode(5), SeqCst);
        assert!(!slot.remove(first.encode(5)));
        assert_eq!(slot.meet(challenger.encode(7), SHORT), Match::Lead(next, 5));
        assert!(!slot.remove(next.encode(5)));
        assert_eq!(slot.0.load(SeqCst), 0);
    }

    #[test]
    fn panic_after_claim_stops_waiters() {
        let (exchange, receivers) = Exchange::new();
        let offer = Ticket::new(0, 0);
        exchange.slots[0].0.store(offer.encode(42), SeqCst);
        thread::scope(|scope| {
            let leader = scope.spawn(|| {
                let _notify = Notify(&exchange.failed);
                assert_eq!(
                    exchange.slots[0].meet(Ticket::new(1, 0).encode(7), SHORT),
                    Match::Lead(offer, 42)
                );
                panic!("before reply")
            });
            assert!(leader.join().is_err());
            assert!(exchange.failed.load(SeqCst));
            let exchange = &exchange;
            assert!(
                scope
                    .spawn(move || exchange.wait(&receivers[0], offer))
                    .join()
                    .is_err()
            );
        });
    }

    #[test]
    fn local_selector_probes_after_four_windows() {
        let mut reports: Vec<_> = (0..WINDOW)
            .map(|_| Outcome {
                result: Ok(batch::Receipt { before: 0, x: 0 }),
                attempts: 3,
                conflicts: 2,
            })
            .collect();
        for report in &mut reports[..127] {
            report.conflicts += 1;
            report.attempts += 1;
        }
        let mut state = Local::default();
        state.advance(&reports);
        assert_eq!(state.remaining, 0);
        reports[127].conflicts += 1;
        reports[127].attempts += 1;
        state.advance(&reports);
        for n in (1..=4).rev() {
            assert_eq!(state.remaining, n);
            state.advance(&reports);
        }
        assert_eq!(state.remaining, 0);
        assert!(state.previous);
    }

    #[test]
    fn interleaving_separates_neighbors_and_still_allows_dynamic_claims() {
        let (mut team, initial) = switch::layout(4, 0, 1, true);
        assert_eq!(team[0].slots[0], team[2].slots[0]);
        assert_ne!(team[0].slots[0], team[1].slots[0]);
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(initial)).unwrap();
        let (exchange, mut receivers) = Exchange::new();
        let other = Ticket::new(2, 0);
        let me = Ticket::new(0, 0);
        exchange.slots[0].0.store(other.encode(7), SeqCst);
        let mut links = [Link::Direct];
        let mut client = Client {
            exchange: &exchange,
            id: 0,
            rx: receivers.remove(0),
            links: &mut links,
            spins: SHORT,
        };
        client.collect(&mut team[0], &db, &mut batch::Context::new(), 0..1);
        assert_eq!(links[0], Link::Leader(other));
        let reply = receivers[1].try_recv().unwrap();
        assert_eq!(reply.recipient, other);
        assert_eq!(reply.leader, me);
        let left = team[0].reports[0].result.unwrap();
        let right = reply.report.result.unwrap();
        assert_eq!(right.before, 1 + (left.x & 1));
        assert_eq!(right.x, right.before + 7);
        assert_eq!(db.into_values()[HOT], right.before + 1 + (right.x & 1));
    }

    #[test]
    fn concurrent_stages_match_model_and_private_requests_always_fall_back() {
        for (trial, _) in TRIALS {
            let stage = match trial {
                Trial::Dynamic(_) | Trial::Local(_) => dynamic_stage::<SsStm>,
                Trial::LocalDouble(_) => dynamic_stage::<SsStmDouble>,
                _ => continue,
            };
            let mut state = [Local::default(); WORKERS];
            for (group, interleaved) in [(8, false), (1, false), (4, true)] {
                let (stats, _, _) = stage(trial, &mut state, group, 1, 6, interleaved);
                if matches!(trial, Trial::Dynamic(_)) && group == 1 {
                    assert_eq!(stats.cold_attempts, (6 * WINDOW * WORKERS) as u64);
                    assert_eq!(stats.pair_requests, 0);
                }
            }
        }
        let mut states = [switch::State::default(); WORKERS];
        let (stats, _, _) = switch::stage::<SsStmDouble>(Mode::Pair, &mut states, 4, 1, 6, true);
        assert_eq!(stats.pair_requests, 0);
    }
}
