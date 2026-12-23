//! Compare one-pass gathering with different maximum commit widths.
use super::*;

#[path = "bitmap.rs"]
pub(crate) mod bitmap;
use bitmap::{Counters, Index, Meter, Search};

#[path = "scale.rs"]
pub(crate) mod scale;

const BATCH: usize = 8;
const TARGET_STRIDE: usize = 64;
const TARGETS: usize = N / TARGET_STRIDE;

#[derive(Clone, Copy)]
enum Width {
    First,
    FeedbackDouble,
    Local64,
    Max(usize),
    High4,
    Fast4,
    Adaptive,
    Always,
}

const TRIALS: [(Width, &str); 10] = [
    (Width::First, "first"),
    (Width::FeedbackDouble, "feedback_double"),
    (Width::Local64, "local64"),
    (Width::Max(2), "max2"),
    (Width::Max(4), "max4"),
    (Width::Max(8), "max8"),
    (Width::Adaptive, "adaptive"),
    (Width::Always, "always8"),
    (Width::High4, "high4"),
    (Width::Fast4, "fast4"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selector {
    cap: usize,
    remaining: u8,
    previous: usize,
}

impl Selector {
    fn new(mode: Width) -> Self {
        let cap = if matches!(mode, Width::Always) { 8 } else { 1 };
        Self {
            cap,
            remaining: 0,
            previous: cap,
        }
    }

    fn advance(&mut self, mode: Width, reports: &[Outcome]) {
        self.previous = self.cap;
        if matches!(mode, Width::Always) {
            return;
        }
        if self.remaining != 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.cap = 1;
            }
            return;
        }
        let total: u32 = reports.iter().map(|r| r.conflicts).sum();
        let threshold = if matches!(mode, Width::High4 | Width::Fast4) {
            640
        } else {
            256
        };
        if total >= threshold {
            self.remaining = 4;
            self.cap = match mode {
                Width::Max(cap) => cap,
                Width::High4 | Width::Fast4 => 4,
                Width::Adaptive if total >= 832 => 8,
                Width::Adaptive if total >= 640 => 4,
                Width::Adaptive => 2,
                _ => unreachable!(),
            };
        }
    }
}

#[derive(Default)]
#[repr(align(128))]
struct Election(AtomicBool);

struct Leader<'a>(&'a Election);

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        self.0.0.store(false, SeqCst);
    }
}

struct Gathering {
    index: Index,
    leader_spins: usize,
    exchange: Exchange,
    targets: Vec<usize>,
    elections: [Election; TARGETS],
}

// The leader records every ticket in commit order, including on exhaustion.
// Every other worker records the identity returned in its own reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Record {
    Direct,
    Solo,
    Batch([Ticket; BATCH], usize),
    Joined(Ticket),
}

type Db = batch::Stm<SsStm, N>;
type Context = batch::Context<SsStm, 16, 16>;

impl Gathering {
    fn new(team: &[Worker], mode: Width) -> (Self, Vec<Receiver<Reply>>) {
        let (exchange, receivers) = Exchange::with_workers(team.len());
        let targets: Vec<_> = team.iter().map(|worker| worker.slots[0]).collect();
        assert!(
            targets
                .iter()
                .all(|&t| t < N && t.is_multiple_of(TARGET_STRIDE))
        );
        (
            Self {
                leader_spins: if matches!(mode, Width::Fast4) { 0 } else { 8 },
                exchange,
                index: Index::new(&targets),
                targets,
                elections: Default::default(),
            },
            receivers,
        )
    }

    fn execute<const TRACK: bool>(
        &self,
        db: &Db,
        cx: &mut Context,
        rx: &Receiver<Reply>,
        request: (Ticket, u32),
        cap: usize,
        meter: &mut Meter<TRACK>,
    ) -> (Record, Outcome) {
        let (me, sum) = request;
        let id = me.position().0;
        let target = self.targets[id];
        let election = &self.elections[target / TARGET_STRIDE];
        let policy = Policy::max_attempts(ATTEMPTS).unwrap();
        let at = || db.values().at(target).unwrap();
        let solo = |cx: &mut Context| {
            (
                Record::Solo,
                batch::update::bind(db, at(), sum, LIMIT)
                    .unwrap()
                    .run(cx, policy),
            )
        };
        if election
            .0
            .compare_exchange(false, true, SeqCst, SeqCst)
            .is_err()
        {
            if !self.offer(me, sum, 64, meter) {
                return solo(cx);
            }
            let reply = self.exchange.wait(rx, me);
            return (Record::Joined(reply.leader), reply.report);
        }

        // The election covers gathering and committing. The actual commit
        // always uses SS-STM, including when a withdrawing worker races us.
        let guard = Leader(election);
        let mut members = [me; BATCH];
        let mut sums = [0; BATCH];
        sums[0] = sum;
        for _ in 0..self.leader_spins {
            std::hint::spin_loop();
        }
        let count = self.gather(id, cap, &mut members, &mut sums, meter);
        if count == 1 {
            return solo(cx);
        }
        let [a, b, c, d, e, f, g, h] = sums;
        let report = batch::combine_many::bind(db, at(), count as u32, a, b, c, d, e, f, g, h)
            .unwrap()
            .run(cx, policy);
        drop(guard);

        // Replay only the already checked arithmetic for the committed prefix.
        // On failure all participants get the same error, with no receipts.
        let mut next = report.result.unwrap_or_default();
        let mut receipt = |partial| Report {
            attempts: report.attempts,
            conflicts: report.conflicts,
            result: report.result.map(|_| {
                let before = next;
                let x = (before + partial) % 65521;
                next = before + 1 + (x & 1);
                batch::Receipt { before, x }
            }),
        };
        let own = receipt(sum);
        for i in 1..count {
            let recipient = members[i];
            self.exchange.replies[recipient.position().0]
                .try_send(Reply {
                    recipient,
                    leader: me,
                    report: receipt(sums[i]),
                })
                .unwrap();
        }
        (Record::Batch(members, count), own)
    }
}

#[derive(Default)]
struct Counts {
    diagnostics: Counters,
    batches: [usize; BATCH],
    chosen: [usize; 4],
    transitions: usize,
}

impl Counts {
    fn controls(stats: &Stats, requests: usize, transitions: usize) -> Self {
        let mut counts = Self {
            transitions,
            ..Self::default()
        };
        counts.batches[0] = requests - 2 * stats.pair_requests;
        counts.batches[1] = stats.pair_requests;
        counts.chosen[0] = requests - stats.cold_attempts as usize;
        counts.chosen[1] = stats.cold_attempts as usize;
        counts
    }

    fn check(&self, stats: &Stats, requests: usize) {
        assert_eq!(self.chosen.iter().sum::<usize>(), requests);
        assert_eq!(self.chosen[0] + stats.cold_attempts as usize, requests);
        assert_eq!(
            self.batches
                .iter()
                .enumerate()
                .map(|(i, n)| (i + 1) * n)
                .sum::<usize>(),
            requests
        );
        assert_eq!(
            self.batches.iter().sum::<usize>(),
            requests - stats.pair_requests
        );
    }
}

fn stage<const TRACK: bool>(
    mode: Width,
    search: Search,
    selectors: &mut [Selector; WORKERS],
    group: usize,
    round: usize,
    windows: usize,
    interleaved: bool,
) -> (Stats, Counts, u128) {
    let (team, initial) = switch::layout(group, round, windows, interleaved);
    measure::<TRACK>(mode, search, selectors, group, team, initial)
}

fn measure<const TRACK: bool>(
    mode: Width,
    search: Search,
    selectors: &mut [Selector],
    group: usize,
    mut team: Vec<Worker>,
    initial: [u32; N],
) -> (Stats, Counts, u128) {
    let workers = team.len();
    let q = team[0].salts.len();
    assert!(q.is_multiple_of(WINDOW) && q <= WINDOWS * WINDOW);
    assert_eq!(workers, selectors.len());
    let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let (mut gather, receivers) = Gathering::new(&team, mode);
    gather.index.search = search;
    let mut diagnostics: Vec<_> = (0..workers).map(|_| Counters::default()).collect();
    let mut records = vec![vec![Record::Direct; q]; workers];
    let before = selectors.to_vec();
    let inputs = receivers
        .into_iter()
        .zip(&mut records)
        .zip(selectors.iter_mut().zip(&mut diagnostics))
        .enumerate()
        .collect();
    let ns = timed::<SsStm, _>(
        &mut team,
        inputs,
        |worker, cx, (id, ((rx, log), (output, counters)))| {
            let mut meter = Meter::<TRACK>::default();
            let _notify = Notify(&gather.exchange.failed);
            let mut selector = *output;
            for (index, chunk) in log.as_chunks_mut::<WINDOW>().0.iter_mut().enumerate() {
                let range = index * WINDOW..(index + 1) * WINDOW;
                if selector.cap == 1 {
                    worker.execute_range(&db, cx, Path::First, &Role::Solo, range.clone());
                } else {
                    for (i, record) in range.clone().zip(chunk) {
                        let sum = worker.prepare(&db, cx, i);
                        (*record, worker.reports[i]) = gather.execute(
                            &db,
                            cx,
                            &rx,
                            (Ticket::new(id, i), sum),
                            selector.cap,
                            &mut meter,
                        );
                    }
                }
                selector.advance(mode, &worker.reports[range]);
            }
            *output = selector;
            if TRACK {
                *counters = meter.0;
            }
            Instant::now()
        },
    );
    assert!(gather.exchange.slots.iter().all(|s| s.0.load(SeqCst) == 0));
    assert!(gather.index.empty());
    assert!(gather.elections.iter().all(|e| !e.0.load(SeqCst)));

    // Every non-leader must occur in exactly one roster, with the right
    // leader. Rebuild the predecessor chain even when the batch aborted.
    let mut counts = Counts::default();
    let mut previous = vec![vec![None; q]; workers];
    for (id, log) in records.iter().enumerate() {
        let mut selector = before[id];
        for (window, chunk) in log.as_chunks::<WINDOW>().0.iter().enumerate() {
            let cap = selector.cap;
            counts.chosen[cap.ilog2() as usize] += WINDOW;
            counts.transitions += usize::from(cap != selector.previous);
            for (offset, &record) in chunk.iter().enumerate() {
                let me = Ticket::new(id, window * WINDOW + offset);
                assert_eq!(record == Record::Direct, cap == 1);
                match record {
                    Record::Joined(_) => {}
                    Record::Direct | Record::Solo => counts.batches[0] += 1,
                    Record::Batch(members, count) => {
                        assert!((2..=cap).contains(&count));
                        counts.batches[count - 1] += 1;
                        assert_eq!(members[0], me);
                        let mut seen = [false; MAX_WORKERS];
                        seen[id] = true;
                        for ordinal in 1..count {
                            let (peer, i) = members[ordinal].position();
                            assert!(!seen[peer]);
                            seen[peer] = true;
                            assert_eq!(records[peer][i], Record::Joined(me));
                            assert!(previous[peer][i].replace(members[ordinal - 1]).is_none());
                        }
                    }
                }
            }
            selector.advance(
                mode,
                &team[id].reports[window * WINDOW..(window + 1) * WINDOW],
            );
        }
        assert_eq!(selector, selectors[id]);
    }
    let stats = verify(&team, initial, db.into_values(), |id, i| {
        let predecessor = previous[id][i];
        assert_eq!(
            predecessor.is_some(),
            matches!(records[id][i], Record::Joined(_))
        );
        predecessor.map(Ticket::position)
    });
    if group == 1 {
        assert_eq!(stats.hot_attempts, (workers * q) as u64);
        assert_eq!(stats.exhausted, 0);
    }
    counts.check(&stats, workers * q);
    if TRACK {
        for counters in diagnostics {
            counts.diagnostics.add(counters);
        }
        counts.diagnostics.check(search, stats.pair_requests);
    }
    (stats, counts, ns)
}

pub(crate) fn run() {
    suite::<false, _>(TRIALS.map(|(mode, name)| (mode, Search::Scan, name)));
}

fn suite<const TRACK: bool, const LEN: usize>(trials: [(Width, Search, &str); LEN]) {
    header::<TRACK>();
    for round in 0..LEN {
        let mut order = trials;
        order.rotate_left(round);
        for (mode, search, name) in order {
            for windows in [8, WINDOWS] {
                let requests = windows * WINDOW * WORKERS;
                let mut fixed = [switch::State::default(); WORKERS];
                let mut local = [Local::default(); WORKERS];
                let mut selectors = [Selector::new(mode); WORKERS];
                for (index, group) in GROUPS.into_iter().chain([4]).enumerate() {
                    let interleaved = index == GROUPS.len();
                    let (s, counts, ns) = match mode {
                        Width::First | Width::FeedbackDouble | Width::Local64 => {
                            let (s, changes, ns) = match mode {
                                Width::First => switch::stage::<SsStm>(
                                    Mode::First,
                                    &mut fixed,
                                    group,
                                    round,
                                    windows,
                                    interleaved,
                                ),
                                Width::FeedbackDouble => switch::stage::<SsStmDouble>(
                                    Mode::Feedback,
                                    &mut fixed,
                                    group,
                                    round,
                                    windows,
                                    interleaved,
                                ),
                                _ => dynamic_stage::<SsStm>(
                                    Trial::Local(64),
                                    &mut local,
                                    group,
                                    round,
                                    windows,
                                    interleaved,
                                ),
                            };
                            let counts = Counts::controls(&s, requests, changes);
                            counts.check(&s, requests);
                            (s, counts, ns)
                        }
                        _ => stage::<TRACK>(
                            mode,
                            search,
                            &mut selectors,
                            group,
                            round,
                            windows,
                            interleaved,
                        ),
                    };
                    if windows == WINDOWS {
                        print_row::<TRACK>(
                            (round, index, group),
                            name,
                            WORKERS,
                            requests,
                            (&s, &counts, ns),
                        );
                    }
                }
            }
        }
    }
}

fn header<const TRACK: bool>() {
    print!(
        "round,stage,group,variant,workers,requests,successes,exhausted,cold_attempts,hot_attempts,hot_commits,transitions,worst_worker_exhausted,elapsed_ns,batches1,batches2,batches3,batches4,batches5,batches6,batches7,batches8,chosen1,chosen2,chosen4,chosen8"
    );
    if TRACK {
        print!(",slot_loads,claim_ops,claim_hits,claimed,bitmap_updates");
    }
    println!();
}

fn print_row<const TRACK: bool>(
    (round, index, group): (usize, usize, usize),
    name: &str,
    workers: usize,
    requests: usize,
    (s, counts, ns): (&Stats, &Counts, u128),
) {
    print!(
        "{round},{index},{group},{name},{workers},{requests},{},{},{},{},{},{},{},{ns}",
        s.successes,
        s.exhausted,
        s.cold_attempts,
        s.hot_attempts,
        s.hot_commits,
        counts.transitions,
        s.worst_worker_exhausted
    );
    for count in counts.batches.into_iter().chain(counts.chosen) {
        print!(",{count}");
    }
    if TRACK {
        counts.diagnostics.print();
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_requests_commit_together_or_all_fail_and_reuse() {
        let (team, initial) = switch::layout(8, 0, 1, false);
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(initial)).unwrap();
        let (gather, receivers) = Gathering::new(&team, Width::Always);
        let mut cx = Context::new();
        for i in 0..2 {
            let members = std::array::from_fn(|id| Ticket::new(id, i));
            for (id, ticket) in members.iter().enumerate().skip(1) {
                // Fail only the final step in the first batch.
                let sum = if i == 0 && id == 7 {
                    u32::MAX
                } else {
                    id as u32
                };
                gather.exchange.slots[id]
                    .0
                    .store(ticket.encode(sum), SeqCst);
            }
            let (record, first) = gather.execute(
                &db,
                &mut cx,
                &receivers[0],
                (members[0], 0),
                8,
                &mut Meter::<false>::default(),
            );
            assert_eq!(record, Record::Batch(members, 8));
            assert!(!gather.elections[HOT / TARGET_STRIDE].0.load(SeqCst));
            assert!(gather.exchange.slots.iter().all(|s| s.0.load(SeqCst) == 0));
            let mut before = 0;
            for (id, report) in std::iter::once(first)
                .chain(receivers[1..].iter().map(|rx| {
                    let reply = rx.try_recv().unwrap();
                    assert_eq!(reply.leader, members[0]);
                    reply.report
                }))
                .enumerate()
            {
                assert_eq!(report.attempts, 1);
                assert_eq!(report.conflicts, 0);
                if i == 0 {
                    assert_eq!(report.result, Err(Error::Arithmetic));
                } else {
                    let x = before + id as u32;
                    assert_eq!(report.result, Ok(batch::Receipt { before, x }));
                    before += 1 + (x & 1);
                }
            }
        }
        assert_eq!(db.into_values()[HOT], 8);
    }

    #[test]
    fn every_valid_count_uses_exactly_the_requested_prefix() {
        let mut cx = Context::new();
        for count in 2..=8 {
            let mut initial = [0; N];
            initial[HOT] = 65519;
            let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(initial)).unwrap();
            let mut sums = [u32::MAX; 8];
            // The first two steps span the modulo boundary. Evaluating
            // even one unused sum would instead cause checked overflow.
            let mut expected = initial;
            for (i, sum) in sums[..count].iter_mut().enumerate() {
                *sum = [1, 1, 4, 3, 12, 11, 8, 7][i];
                let x = (expected[HOT] + *sum) % 65521;
                expected[HOT] += 1 + (x & 1);
            }
            let [a, b, c, d, e, f, g, h] = sums;
            let report = batch::combine_many::bind(
                &db,
                db.values().at(HOT).unwrap(),
                count as u32,
                a,
                b,
                c,
                d,
                e,
                f,
                g,
                h,
            )
            .unwrap()
            .run(&mut cx, Policy::max_attempts(ATTEMPTS).unwrap());
            assert_eq!(report.result, Ok(initial[HOT]));
            assert_eq!(report.attempts, 1);
            assert_eq!(db.into_values(), expected);
        }
    }

    #[test]
    fn invalid_count_is_rejected_before_publication() {
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([0; N])).unwrap();
        let mut cx = Context::new();
        for count in [0, 1, 9] {
            let result = batch::combine_many::bind(
                &db,
                db.values().at(HOT).unwrap(),
                count,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            )
            .unwrap()
            .run(&mut cx, Policy::max_attempts(ATTEMPTS).unwrap());
            assert_eq!(result.result, Err(Error::Aborted(2)));
        }
        assert_eq!(db.into_values(), [0; N]);
    }

    #[test]
    fn withdrawn_and_excess_offers_are_not_included() {
        let (team, initial) = switch::layout(8, 0, 1, false);
        let (gather, receivers) = Gathering::new(&team, Width::Max(2));
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(initial)).unwrap();
        assert!(!gather.offer(Ticket::new(1, 0), 2, 0, &mut Meter::<false>::default()));
        for id in [2, 3] {
            gather.exchange.slots[id]
                .0
                .store(Ticket::new(id, 0).encode(1), SeqCst);
        }
        let (record, report) = gather.execute(
            &db,
            &mut Context::new(),
            &receivers[0],
            (Ticket::new(0, 0), 0),
            2,
            &mut Meter::<false>::default(),
        );
        let Record::Batch(members, 2) = record else {
            panic!("expected two members")
        };
        assert_eq!(members[1], Ticket::new(2, 0));
        assert!(gather.exchange.slots[3].remove(Ticket::new(3, 0).encode(1)));
        assert_eq!(report.result.unwrap().before, 0);
        assert_eq!(db.into_values()[HOT], 2);
    }

    #[test]
    fn thresholds_and_residence_use_only_direct_windows() {
        let (team, _) = switch::layout(8, 0, 1, false);
        for (total, cap) in [(255, 1), (256, 2), (639, 2), (640, 4), (831, 4), (832, 8)] {
            let reports: Vec<Outcome> = (0..WINDOW as u32)
                .map(|i| {
                    let conflicts = total / WINDOW as u32 + u32::from(i < total % WINDOW as u32);
                    Report {
                        result: Ok(batch::Receipt { before: 0, x: 0 }),
                        attempts: conflicts + 1,
                        conflicts,
                    }
                })
                .collect();
            let high = if total < 640 { 1 } else { 4 };
            let low = if total < 256 { 1 } else { 4 };
            for (mode, expected, spins) in [
                (Width::Adaptive, cap, 8),
                (Width::Max(4), low, 8),
                (Width::High4, high, 8),
                (Width::Fast4, high, 0),
            ] {
                assert_eq!(Gathering::new(&team, mode).0.leader_spins, spins);
                let mut state = Selector::new(mode);
                state.advance(mode, &reports);
                for _ in 0..4 {
                    assert_eq!(state.cap, expected);
                    state.advance(mode, &reports);
                }
                assert_eq!(state.cap, 1);
            }
        }
    }

    #[test]
    fn concurrent_batches_replay_on_shared_private_and_interleaved_targets() {
        for mode in [
            Width::Max(2),
            Width::Max(4),
            Width::Max(8),
            Width::Adaptive,
            Width::Always,
            Width::High4,
            Width::Fast4,
        ] {
            let mut selectors = [Selector::new(mode); WORKERS];
            for (group, interleaved) in [(8, false), (1, false), (4, true)] {
                let (_, counts, _) =
                    stage::<false>(mode, Search::Scan, &mut selectors, group, 1, 6, interleaved);
                assert!(counts.batches[group..].iter().all(|&n| n == 0));
                if matches!(mode, Width::Always) {
                    assert_eq!(counts.chosen[3], 6 * WINDOW * WORKERS);
                    assert_eq!(counts.transitions, 0);
                }
            }
        }
    }
}
