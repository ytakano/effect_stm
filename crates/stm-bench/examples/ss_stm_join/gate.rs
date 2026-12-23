//! Match failed requests immediately before their first retry.
//! All workers share a database, mode and limit. Each has one pending call.
use super::{Mode, Request, Workload};
use std::{
    hint::spin_loop,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst},
    },
    thread,
};
use stm::{ConflictReason, Error, Report};

const SPINS: usize = 32;
const WORKERS: usize = 18;

// The width experiment packs the leader then each follower into a single
// lane, five bits per worker ID plus one, starting at the low end.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Group(usize);

impl Group {
    const BITS: usize = 5;

    pub(super) fn start(id: usize) -> Self {
        Self(id + 1)
    }

    pub(super) fn len(self) -> usize {
        ((usize::BITS - self.0.leading_zeros()) as usize).div_ceil(Self::BITS)
    }

    fn full(self, width: usize) -> bool {
        self.0 >> ((width - 1) * Self::BITS) != 0
    }

    pub(super) fn append(self, id: usize) -> Self {
        Self(self.0 | ((id + 1) << (self.len() * Self::BITS)))
    }

    pub(super) fn ids(self) -> impl Iterator<Item = usize> {
        (0..self.len()).map(move |i| ((self.0 >> (i * Self::BITS)) & 31) - 1)
    }
}

// Three 18-bit follower masks fit in one 64-bit word. The follower
// records supply each turn's exact append order during verification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Turns(usize);

impl Turns {
    pub(super) fn record(&mut self, turn: usize, followers: usize) {
        self.0 |= followers << (turn * WORKERS);
    }

    pub(super) fn masks(mut self) -> impl Iterator<Item = usize> {
        std::iter::from_fn(move || {
            if self.0 == 0 {
                return None;
            }
            let mask = self.0 & ((1 << WORKERS) - 1);
            self.0 >>= WORKERS;
            Some(mask)
        })
    }
}

struct Recruitment<'a> {
    lane: &'a AtomicUsize,
    owner: Group,
    remaining: usize,
}

impl Recruitment<'_> {
    fn take(&mut self, observed: Group) -> Option<Group> {
        self.remaining -= 1;
        if observed == self.owner {
            self.remaining = 0;
        }
        // A join racing an empty observation belongs to this final group.
        // Only the exchange determines the requests we must answer.
        let next = if self.remaining == 0 { 0 } else { self.owner.0 };
        let group = Group(self.lane.swap(next, SeqCst));
        (group != self.owner).then_some(group)
    }

    fn next(&mut self) -> Option<Group> {
        if self.remaining == 0 {
            return None;
        }
        self.take(Group(self.lane.load(SeqCst)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Role {
    Solo,
    Leader(usize),
    Joined(usize),
    // The leader records the closed group. Each follower records the
    // prefix through its own successful CAS, including the leader.
    Group(Group),
    Member(Group),
    Retained(Turns),
}

// In pair modes a lane is idle (0), recruiting (2 * leader + 1), or matched
// (2 * follower + 2). Only the recruiting leader can reset it.
#[derive(Default)]
#[repr(align(128))]
struct Lane(AtomicUsize);

#[derive(Default)]
#[repr(align(128))]
struct Slot {
    from: AtomicUsize,
    amount: AtomicU32,
    result: Mutex<Option<Report<u32>>>,
    ready: AtomicBool,
}

impl Slot {
    fn send(&self, report: Report<u32>) {
        // The follower cannot touch the mutex until notification. The
        // previous result was consumed before the next offer from this ID.
        *self.result.try_lock().unwrap() = Some(report);
        self.ready.store(true, SeqCst);
    }

    fn receive(&self, failed: &AtomicBool) -> Report<u32> {
        loop {
            for _ in 0..SPINS {
                if self.ready.load(SeqCst) {
                    let report = self.result.try_lock().unwrap().take().unwrap();
                    self.ready.store(false, SeqCst);
                    return report;
                }
                spin_loop();
            }
            assert!(!failed.load(SeqCst), "worker panicked after admission");
            thread::yield_now();
        }
    }
}

struct PanicFlag<'a>(&'a AtomicBool);

impl Drop for PanicFlag<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(true, SeqCst);
        }
    }
}

pub(super) struct Gate {
    lanes: Box<[Lane]>,
    slots: Box<[Slot]>,
    failed: AtomicBool,
}

enum Admission {
    Solo,
    Recruiting,
    Joined(usize),
    Member(Group),
}

struct Retry {
    id: usize,
    request: Request,
    mode: Mode,
    remaining: u32,
}

pub(super) fn eligible(first: &Report<u32>, limit: u32) -> bool {
    limit > 1
        && matches!(
            first.result,
            Err(Error::RetryLimit {
                last: ConflictReason::Read | ConflictReason::Validation | ConflictReason::WriteLock
            })
        )
}

impl Gate {
    pub(super) fn new(workers: usize, cells: usize) -> Self {
        assert!((1..=WORKERS).contains(&workers));
        Self {
            lanes: (0..cells).map(|_| Lane::default()).collect(),
            slots: (0..workers).map(|_| Slot::default()).collect(),
            failed: AtomicBool::new(false),
        }
    }

    pub(super) fn run<D: Workload>(
        &self,
        db: &D,
        cx: &mut D::Context,
        id: usize,
        r: Request,
        mode: Mode,
        limit: u32,
    ) -> (Report<u32>, Role) {
        if limit == 0 {
            return (
                Report {
                    result: Err(Error::InvalidMaxAttempts),
                    attempts: 0,
                    conflicts: 0,
                },
                Role::Solo,
            );
        }
        if mode == Mode::Direct || D::read_only(r) {
            return (db.single(cx, r, limit), Role::Solo);
        }
        let first = db.single(cx, r, 1);
        if !D::eligible(&first, limit) {
            return (first, Role::Solo);
        }
        // The failed attempt has already released all STM resources.
        let _guard = PanicFlag(&self.failed);
        let retry = Retry {
            id,
            request: r,
            mode,
            remaining: limit - 1,
        };
        let admission = self.admit(&retry);
        self.finish(db, cx, retry, admission)
    }

    fn admit(&self, retry: &Retry) -> Admission {
        if retry.mode == Mode::Split {
            return Admission::Solo;
        }
        if retry.mode == Mode::Spin {
            // Isolate a fixed delay from the election and handoff costs.
            for _ in 0..SPINS {
                spin_loop();
            }
            return Admission::Solo;
        }
        let id = retry.id;
        let r = retry.request;
        let slot = &self.slots[id];
        let lane = &self.lanes[r.to].0;
        if let Some(width) = retry.mode.width() {
            assert!(width * Group::BITS <= usize::BITS as usize);
            return match lane.compare_exchange(0, Group::start(id).0, SeqCst, SeqCst) {
                Ok(_) => Admission::Recruiting,
                Err(open) => self.join_group(retry, Group(open), width),
            };
        }
        match lane.compare_exchange(0, 2 * id + 1, SeqCst, SeqCst) {
            Ok(_) => Admission::Recruiting,
            Err(open) if open & 1 != 0 => {
                slot.from.store(r.from, SeqCst);
                slot.amount.store(r.amount, SeqCst);
                // A later offer from the same leader is equally eligible.
                // Only this CAS transfers execution rights. A lost race
                // cannot expose the payload to a leader.
                if lane
                    .compare_exchange(open, 2 * id + 2, SeqCst, SeqCst)
                    .is_ok()
                {
                    Admission::Joined(open / 2)
                } else {
                    Admission::Solo
                }
            }
            Err(_) => Admission::Solo,
        }
    }

    fn join_group(&self, retry: &Retry, open: Group, width: usize) -> Admission {
        if open.full(width) {
            return Admission::Solo;
        }
        let slot = &self.slots[retry.id];
        slot.from.store(retry.request.from, SeqCst);
        slot.amount.store(retry.request.amount, SeqCst);
        let lane = &self.lanes[retry.request.to].0;
        let next = open.append(retry.id);
        // No retry on a lost append. An identical later prefix is also
        // eligible: the successful CAS determines the group we joined.
        if lane
            .compare_exchange(open.0, next.0, SeqCst, SeqCst)
            .is_ok()
        {
            Admission::Member(next)
        } else {
            Admission::Solo
        }
    }

    fn wait_for_group(&self, to: usize, width: usize) -> Group {
        let lane = &self.lanes[to].0;
        let mut observed = Group(0);
        for _ in 0..SPINS {
            observed = Group(lane.load(SeqCst));
            if observed.full(width) {
                break;
            }
            spin_loop();
        }
        observed
    }

    fn close_group(&self, to: usize, width: usize) -> Role {
        self.wait_for_group(to, width);
        let lane = &self.lanes[to].0;
        let group = Group(lane.swap(0, SeqCst));
        if group.len() == 1 {
            Role::Solo
        } else {
            Role::Group(group)
        }
    }

    fn serve_group<D: Workload>(
        &self,
        db: &D,
        cx: &mut D::Context,
        retry: &Retry,
        group: Group,
    ) -> usize {
        let mut followers = 0;
        for peer in group.ids().skip(1) {
            let slot = &self.slots[peer];
            let other = Request {
                from: slot.from.load(SeqCst),
                to: retry.request.to,
                amount: slot.amount.load(SeqCst),
            };
            followers |= 1 << peer;
            slot.send(db.single(cx, other, retry.remaining));
        }
        followers
    }

    fn retain<D: Workload>(
        &self,
        db: &D,
        cx: &mut D::Context,
        retry: &Retry,
        #[cfg(test)] mut after_turn: impl FnMut(usize),
    ) -> (Report<u32>, Role) {
        let r = retry.request;
        let mut recruitment = Recruitment {
            lane: &self.lanes[r.to].0,
            owner: Group::start(retry.id),
            remaining: retry.mode.turns(),
        };
        let mut group = recruitment.take(self.wait_for_group(r.to, 8));
        let own = db.single(cx, r, retry.remaining);
        let mut turns = Turns::default();
        let mut turn = 0;
        while let Some(current) = group {
            turns.record(turn, self.serve_group(db, cx, retry, current));
            #[cfg(test)]
            after_turn(turn);
            turn += 1;
            group = recruitment.next();
        }
        let role = if turn == 0 {
            Role::Solo
        } else {
            Role::Retained(turns)
        };
        (own, role)
    }

    fn close(&self, to: usize) -> Option<usize> {
        let lane = &self.lanes[to].0;
        for _ in 0..SPINS {
            if lane.load(SeqCst) & 1 == 0 {
                break;
            }
            spin_loop();
        }
        // The swap also arbitrates a join racing the final load. Release the
        // lane before either STM entry point. No admission lock spans a retry.
        let state = lane.swap(0, SeqCst);
        if state & 1 == 0 {
            Some(state / 2 - 1)
        } else {
            None
        }
    }

    fn finish<D: Workload>(
        &self,
        db: &D,
        cx: &mut D::Context,
        retry: Retry,
        admission: Admission,
    ) -> (Report<u32>, Role) {
        let Retry {
            id,
            request: r,
            mode,
            remaining,
        } = retry;
        let mut role = match admission {
            Admission::Solo => Role::Solo,
            Admission::Recruiting if mode.turns() > 1 => Role::Retained(Turns::default()),
            Admission::Recruiting => match mode.width() {
                Some(width) => self.close_group(r.to, width),
                None => self.close(r.to).map_or(Role::Solo, Role::Leader),
            },
            Admission::Joined(leader) => Role::Joined(leader),
            Admission::Member(prefix) => Role::Member(prefix),
        };
        let mut report = match role {
            Role::Solo => db.single(cx, r, remaining),
            Role::Joined(_) | Role::Member(_) => self.slots[id].receive(&self.failed),
            Role::Retained(_) => {
                let (own, final_role) = self.retain(
                    db,
                    cx,
                    &retry,
                    #[cfg(test)]
                    |_| {},
                );
                role = final_role;
                own
            }
            Role::Group(group) => {
                let own = db.single(cx, r, remaining);
                self.serve_group(db, cx, &retry, group);
                own
            }
            Role::Leader(peer) => {
                let slot = &self.slots[peer];
                let other = Request {
                    from: slot.from.load(SeqCst),
                    to: r.to,
                    amount: slot.amount.load(SeqCst),
                };
                let [own, reply] = if mode.fuses() {
                    db.pair(cx, mode, r, other, remaining)
                } else {
                    [db.single(cx, r, remaining), db.single(cx, other, remaining)]
                };
                slot.send(reply);
                own
            }
        };
        // Each caller charges its own failed first attempt exactly once.
        report.attempts += 1;
        report.conflicts += 1;
        (report, role)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CELLS, Context, database};
    use super::*;

    fn request(from: usize, amount: u32) -> Request {
        Request {
            from,
            to: 2,
            amount,
        }
    }

    fn retry(id: usize, mode: Mode, amount: u32) -> Retry {
        Retry {
            id,
            request: request(id, amount),
            mode,
            remaining: 1,
        }
    }

    #[test]
    fn only_eligible_conflicts_with_budget_can_join() {
        use ConflictReason::*;
        for last in [Read, WriteLock, Validation, ClockReservation, Begin] {
            let first = Report {
                attempts: 1,
                conflicts: 1,
                result: Err(Error::RetryLimit { last }),
            };
            assert!(!eligible(&first, 1));
            assert_eq!(
                eligible(&first, 2),
                matches!(last, Read | WriteLock | Validation)
            );
        }
        for mode in [
            Mode::Direct,
            Mode::Split,
            Mode::Spin,
            Mode::Delegate,
            Mode::Fuse,
            Mode::Late,
            Mode::Hybrid,
            Mode::W2,
            Mode::W4,
            Mode::W8,
            Mode::Keep2,
            Mode::Keep3,
        ] {
            let gate = Gate::new(1, CELLS);
            let db = database([4; CELLS]);
            let mut cx = Context::new();
            for (amount, limit, result) in [(5, 8, Err(Error::Aborted(2))), (1, 1, Ok(3))] {
                let (report, role) = gate.run(&db, &mut cx, 0, request(0, amount), mode, limit);
                assert_eq!(role, Role::Solo);
                assert_eq!(
                    report,
                    Report {
                        attempts: 1,
                        conflicts: 0,
                        result
                    }
                );
            }
            let mut expected = [4; CELLS];
            expected[0] = 3;
            expected[2] = 5;
            assert_eq!(db.into_values(), expected);
        }
    }

    #[test]
    fn joined_exhaustion_charges_first_conflict_once_and_preserves_last_reason() {
        let gate = Gate::new(2, CELLS);
        let db = database([4; CELLS]);
        let mut cx = Context::new();
        for mode in [Mode::Delegate, Mode::Fuse, Mode::Late, Mode::Hybrid] {
            for limit in [2, 4, 8, 16, u32::MAX] {
                let mut peer = retry(1, mode, 2);
                peer.remaining = limit - 1;
                let result = Err(Error::RetryLimit {
                    last: ConflictReason::Validation,
                });
                gate.slots[1].send(Report {
                    result,
                    attempts: limit - 1,
                    conflicts: limit - 1,
                });
                let (report, role) = gate.finish(&db, &mut cx, peer, Admission::Joined(0));
                assert_eq!(role, Role::Joined(0));
                assert_eq!(
                    report,
                    Report {
                        result,
                        attempts: limit,
                        conflicts: limit
                    }
                );
            }
        }
        assert_eq!(db.into_values(), [4; CELLS]);
    }

    #[test]
    fn deterministic_match_limits_replies_and_slot_reuse() {
        for mode in [Mode::Delegate, Mode::Fuse, Mode::Late, Mode::Hybrid] {
            let gate = Gate::new(3, CELLS);
            let db = database([10; CELLS]);
            let mut cx = Context::new();
            // Stage the retries after one failed attempt in each caller.
            // Both have exactly one attempt left. No timing assumptions.
            for (left, right, expected) in [
                (3, 11, [Ok(7), Err(Error::Aborted(2))]),
                (8, 4, [Err(Error::Aborted(2)), Ok(6)]),
                (7, 6, [Ok(0), Ok(0)]),
            ] {
                let leader = retry(0, mode, left);
                let peer = retry(1, mode, right);
                let open = gate.admit(&leader);
                let joined = gate.admit(&peer);
                assert!(matches!(open, Admission::Recruiting));
                assert!(matches!(joined, Admission::Joined(0)));
                assert!(matches!(gate.admit(&retry(2, mode, 0)), Admission::Solo));
                let (a, role) = gate.finish(&db, &mut cx, leader, open);
                assert_eq!(role, Role::Leader(1));
                assert_eq!(gate.lanes[2].0.load(SeqCst), 0);
                assert!(gate.slots[1].ready.load(SeqCst));
                let (b, role) = gate.finish(&db, &mut Context::new(), peer, joined);
                assert_eq!(role, Role::Joined(0));
                assert!(!gate.slots[1].ready.load(SeqCst));
                for (report, result) in [a, b].into_iter().zip(expected) {
                    assert_eq!(
                        report,
                        Report {
                            attempts: 2,
                            conflicts: 1,
                            result
                        }
                    );
                }
            }
            let mut expected = [10; CELLS];
            expected[..3].copy_from_slice(&[0, 0, 30]);
            assert_eq!(db.into_values(), expected);
        }
    }

    #[test]
    fn groups_close_at_capacity_and_reuse_slots_in_admission_order() {
        // Every request is staged immediately after one initial conflict.
        let order = [17, 14, 0, 13, 1, 12, 2, 11];
        for mode in [Mode::W2, Mode::W4, Mode::W8] {
            let width = mode.width().unwrap();
            let gate = Gate::new(18, CELLS);
            let mut expected = [10; CELLS];
            // Leave room for all but the last request on the second pass.
            expected[31] = u32::MAX - (width * (width + 1) / 2 + width - 1) as u32;
            let db = database(expected);
            let mut cx = Context::new();
            for pass in 0..2 {
                let mut prefix = Group::start(order[0]);
                let mut calls = Vec::new();
                for (pos, &id) in order[..width].iter().enumerate() {
                    let amount = if pass == 0 { pos as u32 + 1 } else { 1 };
                    let mut call = retry(id, mode, amount);
                    call.request.to = 31;
                    let admission = gate.admit(&call);
                    if pos == 0 {
                        assert!(matches!(admission, Admission::Recruiting));
                    } else {
                        prefix = prefix.append(id);
                        assert!(matches!(admission, Admission::Member(group) if group == prefix));
                    }
                    let result = if pass == 1 && pos + 1 == width {
                        Err(Error::Arithmetic)
                    } else {
                        expected[id] -= amount;
                        expected[31] += amount;
                        Ok(expected[id])
                    };
                    calls.push((call, admission, result, prefix));
                }
                let mut extra = retry(9, mode, 1);
                extra.request.to = 31;
                assert!(matches!(gate.admit(&extra), Admission::Solo));
                assert_eq!(prefix.ids().collect::<Vec<_>>(), &order[..width]);
                for (pos, (call, admission, result, accepted)) in calls.into_iter().enumerate() {
                    let (report, role) = gate.finish(&db, &mut cx, call, admission);
                    assert_eq!(gate.lanes[31].0.load(SeqCst), 0);
                    assert_eq!(
                        role,
                        if pos == 0 {
                            Role::Group(prefix)
                        } else {
                            Role::Member(accepted)
                        }
                    );
                    assert_eq!(
                        report,
                        Report {
                            attempts: 2,
                            conflicts: 1,
                            result
                        }
                    );
                }
                assert!(gate.slots.iter().all(|slot| !slot.ready.load(SeqCst)));
            }
            assert_eq!(db.into_values(), expected);
        }
    }

    #[test]
    fn losing_group_append_executes_once_without_a_reply() {
        let gate = Gate::new(4, CELLS);
        let db = database([10; CELLS]);
        let mut cx = Context::new();
        let leader = retry(0, Mode::W4, 1);
        let winner = retry(1, Mode::W4, 2);
        let loser = retry(3, Mode::W4, 3);
        let open = gate.admit(&leader);
        let stale = Group(gate.lanes[2].0.load(SeqCst));
        let joined = gate.admit(&winner);
        let lost = gate.join_group(&loser, stale, 4);
        assert!(matches!(lost, Admission::Solo));
        let group = Group::start(0).append(1);
        for (call, admission, role, result) in [
            (leader, open, Role::Group(group), Ok(9)),
            (winner, joined, Role::Member(group), Ok(8)),
            (loser, lost, Role::Solo, Ok(7)),
        ] {
            let (report, actual) = gate.finish(&db, &mut cx, call, admission);
            assert_eq!(actual, role);
            assert_eq!(
                report,
                Report {
                    attempts: 2,
                    conflicts: 1,
                    result
                }
            );
        }
        assert!(!gate.slots[3].ready.load(SeqCst));
        let mut expected = [10; CELLS];
        expected[..4].copy_from_slice(&[9, 8, 16, 7]);
        assert_eq!(db.into_values(), expected);
    }

    #[test]
    fn separate_destinations_timeout_and_split_and_spin_stay_solo() {
        for mode in [
            Mode::Split,
            Mode::Spin,
            Mode::Delegate,
            Mode::Fuse,
            Mode::Late,
            Mode::Hybrid,
            Mode::W2,
            Mode::W4,
            Mode::W8,
            Mode::Keep2,
            Mode::Keep3,
        ] {
            let gate = Gate::new(2, CELLS);
            let db = database([4; CELLS]);
            let a = retry(0, mode, 1);
            let mut b = retry(1, mode, 1);
            b.request.to = 3;
            let first = gate.admit(&a);
            let second = gate.admit(&b);
            let solo = matches!(mode, Mode::Split | Mode::Spin);
            assert_eq!(matches!(first, Admission::Solo), solo);
            assert_eq!(matches!(second, Admission::Solo), solo);
            if solo {
                assert!(gate.lanes.iter().all(|lane| lane.0.load(SeqCst) == 0));
            }
            for (r, entry) in [(a, first), (b, second)] {
                let (report, role) = gate.finish(&db, &mut Context::new(), r, entry);
                assert_eq!(role, Role::Solo);
                assert_eq!(
                    report,
                    Report {
                        attempts: 2,
                        conflicts: 1,
                        result: Ok(3)
                    }
                );
            }
            let mut expected = [4; CELLS];
            expected[..4].copy_from_slice(&[3, 3, 5, 5]);
            assert_eq!(db.into_values(), expected);
        }
    }

    #[test]
    fn retained_owner_runs_once_and_the_same_peer_can_rejoin_after_reply() {
        for mode in [Mode::Keep2, Mode::Keep3] {
            let gate = Gate::new(18, CELLS);
            let mut image = [10; CELLS];
            image[2] = u32::MAX - 6;
            let db = database(image);
            let leader = retry(17, mode, 1);
            assert!(matches!(gate.admit(&leader), Admission::Recruiting));
            let amounts = [2, 4, 3];
            let mut peer = Some(retry(0, mode, amounts[0]));
            let mut entry = Some(gate.admit(peer.as_ref().unwrap()));
            let mut cx = Context::new();
            let (own, role) = gate.retain(&db, &mut cx, &leader, |turn| {
                let (report, role) = gate.finish(
                    &db,
                    &mut Context::new(),
                    peer.take().unwrap(),
                    entry.take().unwrap(),
                );
                assert_eq!(role, Role::Member(Group::start(17).append(0)));
                assert_eq!((report.attempts, report.conflicts), (2, 1));
                assert_eq!(report.result, [Ok(8), Err(Error::Arithmetic), Ok(5)][turn]);
                if turn + 1 < mode.turns() {
                    assert_eq!(gate.lanes[2].0.load(SeqCst), Group::start(17).0);
                    let next = retry(0, mode, amounts[turn + 1]);
                    entry = Some(gate.admit(&next));
                    peer = Some(next);
                } else {
                    assert_eq!(gate.lanes[2].0.load(SeqCst), 0);
                }
            });
            assert_eq!((own.result, own.attempts, own.conflicts), (Ok(9), 1, 0));
            let Role::Retained(turns) = role else {
                panic!("missing turns")
            };
            assert_eq!(turns.masks().collect::<Vec<_>>(), vec![1; mode.turns()]);
            image[17] -= 1;
            image[0] -= if mode == Mode::Keep3 { 5 } else { 2 };
            image[2] += 1 + (10 - image[0]);
            assert_eq!(db.into_values(), image);
        }
    }

    #[test]
    fn append_after_empty_observation_is_served_in_the_final_exchange() {
        let gate = Gate::new(2, CELLS);
        let db = database([10; CELLS]);
        let leader = retry(0, Mode::Keep3, 1);
        assert!(matches!(gate.admit(&leader), Admission::Recruiting));
        let lane = &gate.lanes[2].0;
        let mut recruitment = Recruitment {
            lane,
            owner: Group::start(0),
            remaining: 2,
        };
        let observed = Group(lane.load(SeqCst));
        let peer = retry(1, Mode::Keep3, 3);
        let entry = gate.admit(&peer);
        let group = recruitment.take(observed).unwrap();
        assert_eq!(lane.load(SeqCst), 0);
        let mut cx = Context::new();
        assert_eq!(gate.serve_group(&db, &mut cx, &leader, group), 1 << 1);
        let (reply, role) = gate.finish(&db, &mut cx, peer, entry);
        assert_eq!(role, Role::Member(group));
        assert_eq!(reply.result, Ok(7));
        // The old leader cannot close a new recruitment after its last swap.
        assert!(matches!(gate.admit(&leader), Admission::Recruiting));
        assert!(recruitment.next().is_none());
        assert_eq!(lane.load(SeqCst), Group::start(0).0);
        let mut expected = [10; CELLS];
        expected[1] -= 3;
        expected[2] += 3;
        assert_eq!(db.into_values(), expected);
    }

    #[test]
    fn panic_after_one_reply_releases_all_unanswered_members() {
        for mode in [Mode::W8, Mode::Keep2, Mode::Keep3] {
            let gate = Gate::new(5, CELLS);
            let db = database([10; CELLS]);
            let leader = retry(0, mode, 1);
            let open = gate.admit(&leader);
            for id in [1, 3, 4] {
                let mut peer = retry(id, mode, 2);
                if id == 3 {
                    // Fail binding after the first reply has been sent.
                    peer.request.from = CELLS;
                }
                assert!(matches!(gate.admit(&peer), Admission::Member(_)));
            }
            assert!(
                std::panic::catch_unwind(|| {
                    let _guard = PanicFlag(&gate.failed);
                    gate.finish(&db, &mut Context::new(), leader, open)
                })
                .is_err()
            );
            assert!(gate.failed.load(SeqCst));
            assert_eq!(gate.slots[1].receive(&gate.failed).result, Ok(8));
            for id in [3, 4] {
                assert!(std::panic::catch_unwind(|| gate.slots[id].receive(&gate.failed)).is_err());
            }
            let mut expected = [10; CELLS];
            expected[..3].copy_from_slice(&[9, 8, 13]);
            assert_eq!(db.into_values(), expected);
        }
    }

    #[test]
    fn panic_after_match_ends_reply_wait_without_fallback() {
        for mode in [Mode::Fuse, Mode::Late, Mode::Hybrid] {
            let gate = Gate::new(2, CELLS);
            let peer = retry(1, mode, 1);
            let leader = retry(0, mode, 1);
            assert!(matches!(gate.admit(&leader), Admission::Recruiting));
            assert!(matches!(gate.admit(&peer), Admission::Joined(0)));
            assert!(
                std::panic::catch_unwind(|| {
                    let _guard = PanicFlag(&gate.failed);
                    assert_eq!(gate.close(2), Some(1));
                    panic!("injected after taking the request");
                })
                .is_err()
            );
            assert!(gate.failed.load(SeqCst));
            assert!(std::panic::catch_unwind(|| gate.slots[1].receive(&gate.failed)).is_err());
        }
    }
}
