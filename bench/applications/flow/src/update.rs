use crate::{
    BATCH, Roles,
    engine::{Machine, Worker},
    groups::{Groups, Parents},
    model::{DETACH, Graph, Stream},
    pin,
    pipeline::{self, Record, Trace},
};
use effect_stm::{Fault, containers::Failure};
use std::{
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
};

// Keep the most serious cause even when lanes report out of order.
#[derive(Ord, PartialOrd, Eq, PartialEq, Clone, Copy)]
enum Severity {
    RetryLimit,
    Capacity,
    Invalid,
}

impl From<Failure> for Severity {
    fn from(error: Failure) -> Self {
        match error {
            Failure::RetryLimit { .. } => Self::RetryLimit,
            Failure::PoolExhausted
            | Failure::Full
            | Failure::Stm(Fault::ReadFull | Fault::WriteFull) => Self::Capacity,
            _ => Self::Invalid,
        }
    }
}

#[derive(Default)]
pub struct Counts {
    pub codes: [usize; 16],
    pub attempts: u64,
    pub conflicts: u64,
    pub failed: usize,
    pub limits: usize,
    pub failure: Option<(usize, Failure)>,
}

impl Counts {
    fn add(&mut self, other: &Self, base: usize) {
        for (a, b) in self.codes.iter_mut().zip(other.codes) {
            *a += b;
        }
        self.attempts += other.attempts;
        self.conflicts += other.conflicts;
        self.limits += other.limits;
        self.failed += other.failed;
        if let Some((i, error)) = other.failure {
            self.fail(base + i, error);
        }
    }

    fn fail(&mut self, id: usize, error: Failure) {
        if self.failure.is_none_or(|(old_id, old)| {
            let old = Severity::from(old);
            let new = Severity::from(error);
            new > old || new == old && id < old_id
        }) {
            self.failure = Some((id, error));
        }
    }

    pub fn status(&self) -> &'static str {
        match self.failure.map(|(_, error)| Severity::from(error)) {
            None => "ok",
            Some(Severity::RetryLimit) => "retry_limit",
            Some(Severity::Capacity) => "capacity",
            Some(Severity::Invalid) => "invalid",
        }
    }

    fn apply(
        &mut self,
        id: usize,
        r: &mut Record,
        worker: &mut Worker<'_>,
        parents: &Parents,
    ) -> bool {
        let d = r.job.event.draw;
        if d.kind == DETACH {
            (r.job.a, r.job.b) = parents.get(d.z);
        }
        let out = worker(r.job);
        self.attempts += u64::from(out.attempts);
        self.conflicts += u64::from(out.conflicts);
        match out.code {
            Ok(code) => {
                parents.publish(r.job, code);
                r.code = code;
                self.codes[code as usize] += 1;
                true
            }
            Err(error) => {
                self.failed += 1;
                self.limits += usize::from(matches!(error, Failure::RetryLimit { .. }));
                self.fail(id, error);
                false
            }
        }
    }

    pub fn committed(&self) -> usize {
        self.codes.iter().sum()
    }
}

pub struct Stats {
    pub counts: Counts,
    pub commits: Vec<usize>,
    pub widths: Vec<usize>,
    pub component_count: usize,
    pub max_component: usize,
    done: usize,
}

impl Stats {
    pub fn new(p: usize) -> Self {
        Self {
            counts: Counts::default(),
            commits: vec![0; p],
            widths: vec![0; BATCH + 1],
            component_count: 0,
            max_component: 0,
            done: 0,
        }
    }
    fn complete(&mut self, n: usize) {
        self.widths[n] += 1;
        self.done += n;
    }
}

// Keep identical chunk sizes in sequential and unpartitioned SS-STM runs.
pub fn single(
    stats: &mut Stats,
    roles: &Roles,
    stream: Stream,
    trace: Trace,
    mut seq: Option<&mut Graph>,
    stm: Option<(&dyn Machine, &Parents)>,
) -> (usize, Trace) {
    let mut stm = stm.map(|(m, p)| (m.worker(), p));
    pipeline::run(stream, trace, roles.draw, roles.trace, |chunk| {
        if let Some((worker, parents)) = &mut stm {
            for (i, r) in chunk.iter_mut().enumerate() {
                if !stats.counts.apply(stats.done + i, r, worker, parents) {
                    return false;
                }
                stats.commits[roles.first] += 1;
            }
        } else {
            let seq = seq.as_deref_mut().unwrap();
            for r in chunk.iter_mut() {
                (r.job, r.code) = seq.step(r.job.event);
                stats.counts.codes[r.code as usize] += 1;
            }
            stats.counts.attempts += chunk.len() as u64;
            stats.commits[roles.first] += chunk.len();
        }
        stats.complete(chunk.len());
        true
    })
}

#[derive(Default)]
struct Packet {
    tasks: Vec<(usize, Record)>,
    counts: Counts,
}

impl Packet {
    fn execute(&mut self, worker: &mut Worker<'_>, parents: &Parents) {
        self.counts = Counts::default();
        for (id, r) in &mut self.tasks {
            if !self.counts.apply(*id, r, worker, parents) {
                break;
            }
        }
    }
}

struct Lane {
    input: SyncSender<Packet>,
    output: Receiver<Packet>,
}

impl Lane {
    fn spawn<'scope>(
        scope: &'scope thread::Scope<'scope, '_>,
        cpu: usize,
        machine: &'scope dyn Machine,
        parents: &'scope Parents,
    ) -> Self {
        let (send, rx) = sync_channel::<Packet>(1);
        let (tx, recv) = sync_channel(1);
        scope.spawn(move || {
            pin(cpu);
            let mut worker = machine.worker();
            while let Ok(mut packet) = rx.recv() {
                packet.execute(&mut worker, parents);
                if tx.send(packet).is_err() {
                    break;
                }
            }
        });
        Self {
            input: send,
            output: recv,
        }
    }
}

fn dispatch(
    lanes: &[Lane],
    packets: &mut [Packet],
    chunk: &mut [Record],
    local: &mut Worker<'_>,
    parents: &Parents,
    stats: &mut Stats,
    first: usize,
) {
    // An unassigned lane has zero load. Ties go to the lowest index,
    // so occupied lanes form a prefix. Ignore old counters in idle lanes.
    let n = packets.partition_point(|p| !p.tasks.is_empty());
    debug_assert!(packets[n..].iter().all(|p| p.tasks.is_empty()));
    let packets = &mut packets[..n];
    for (lane, p) in lanes.iter().zip(&mut packets[1..]) {
        lane.input.send(std::mem::take(p)).expect("worker exited");
    }
    packets[0].execute(local, parents);
    for (lane, p) in lanes.iter().zip(&mut packets[1..]) {
        *p = lane.output.recv().expect("worker exited");
    }
    for (i, p) in packets.iter_mut().enumerate() {
        stats.counts.add(&p.counts, stats.done);
        stats.commits[first + i] += p.counts.committed();
        for (id, r) in p.tasks.drain(..) {
            chunk[id] = r;
        }
    }
}

pub fn parallel(
    stats: &mut Stats,
    roles: &Roles,
    stream: Stream,
    trace: Trace,
    machine: &dyn Machine,
    parents: &Parents,
) -> (usize, Trace) {
    let workers = roles.update.len();
    let mut groups = Groups::new(stream.n as usize, workers);
    let mut packets: Vec<Packet> = (0..workers).map(|_| Packet::default()).collect();
    let result = thread::scope(|scope| {
        let lanes: Vec<_> = roles.update[1..]
            .iter()
            .map(|&cpu| Lane::spawn(scope, cpu, machine, parents))
            .collect();
        let mut local = machine.worker();
        pipeline::run(stream, trace, roles.draw, roles.trace, |chunk| {
            groups.clear();
            for r in chunk.iter() {
                groups.connect(r.job.event, parents);
            }
            for (i, &r) in chunk.iter().enumerate() {
                let lane = groups.assign(r.job.event);
                packets[lane].tasks.push((i, r));
            }
            dispatch(
                &lanes,
                &mut packets,
                chunk,
                &mut local,
                parents,
                stats,
                roles.first,
            );
            if stats.counts.failure.is_some() {
                return false;
            }
            stats.complete(chunk.len());
            true
        })
    });
    stats.component_count = groups.total;
    stats.max_component = groups.largest;
    result
}

#[test]
fn merge_keeps_strongest_failure_in_any_lane_order() {
    let limit = Failure::RetryLimit {
        last: effect_stm::spi::ConflictReason::Read,
    };
    let capacity = Failure::Stm(Fault::WriteFull);
    let invalid = Failure::Stm(Fault::Aborted(2));
    let merge = |errors: &[Failure]| {
        let mut counts = Counts::default();
        for (id, &error) in errors.iter().enumerate() {
            let lane = Counts {
                failure: Some((id, error)),
                ..Counts::default()
            };
            counts.add(&lane, 1024);
        }
        counts
    };
    for errors in [[limit, capacity], [capacity, limit]] {
        assert_eq!(merge(&errors).status(), "capacity");
        for i in 0..3 {
            let mut sequence = errors.to_vec();
            sequence.insert(i, invalid);
            let combined = merge(&sequence);
            assert_eq!(combined.status(), "invalid");
            assert_eq!(combined.failure, Some((1024 + i, invalid)));
        }
    }
}

#[test]
fn idle_lane_keeps_its_buffer_without_recounting_the_previous_batch() {
    let initial = Graph::hand("branch");
    let machine = crate::engine::create(&initial, "ss-cell");
    let parents = Parents::new(&initial);
    let mut stats = Stats::new(2);
    let mut packets = [Packet::default(), Packet::default()];
    let mut local = machine.worker();
    let cpu = nix::sched::sched_getcpu().unwrap();
    thread::scope(|scope| {
        let lanes = [Lane::spawn(scope, cpu, &*machine, &parents)];
        for (round, active) in [2, 1, 2].into_iter().enumerate() {
            let mut chunk = vec![Record::default(); active];
            for i in 0..active {
                chunk[i].job.event.draw.kind = DETACH;
                chunk[i].job.event.draw.z = if i == 0 { 0 } else { 2 };
                packets[i].tasks.push((i, chunk[i]));
            }
            dispatch(
                &lanes,
                &mut packets,
                &mut chunk,
                &mut local,
                &parents,
                &mut stats,
                0,
            );
            assert_eq!(packets[1].counts.committed(), 1);
            assert_eq!(stats.commits, [round + 1, if round == 2 { 2 } else { 1 }]);
            assert_eq!(chunk[0].code, 13);
            if active == 2 {
                assert_eq!(chunk[1].code, 14);
            }
        }
    });
    assert_eq!(stats.counts.attempts, 5);
    assert_eq!(stats.counts.committed(), 5);
}
