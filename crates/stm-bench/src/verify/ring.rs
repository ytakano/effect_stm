//! Sequential FIFO replay and order-independent checks for concurrent runs.
use crate::input::backend;
use crate::{
    input::{HEAD, Input, N, Operation, RING_INITIAL, RING_LEN, TAIL},
    measure::{Measurement, Reason, Worker},
};
use anyhow::{Context, Result, ensure};

pub(super) fn check(input: &Input, data: &Measurement, mut cells: Vec<u32>) -> Result<()> {
    ensure!(data.final_cells.len() == N, "ring store length");
    if let [worker] = data.workers.as_slice() {
        // A complete pair always restores the initial length. The common
        // checks have required all requests to commit on their first try.
        for (&op, &value) in input.streams[0].requests.iter().zip(&worker.values) {
            let head = cells[HEAD] as usize;
            let tail = cells[TAIL] as usize;
            match op {
                Operation::Enqueue(_, _, _, id) => {
                    ensure!(value == Some(tail as u32), "sequential ring tail");
                    cells[tail] = id;
                    cells[TAIL] = ((tail + 1) % RING_LEN) as u32;
                }
                Operation::Dequeue(..) => {
                    ensure!(value == Some(cells[head]), "sequential ring FIFO");
                    cells[HEAD] = ((head + 1) % RING_LEN) as u32;
                }
                _ => anyhow::bail!("invalid ring operation"),
            }
        }
        ensure!(data.final_cells == cells, "final cell mismatch");
        return Ok(());
    }
    concurrent(input, data)
}

// Lower bound on the next absolute position in this worker's subsequence.
// Skipped positions have to be explained by commits from other workers.
fn advance(next: &mut usize, slot: usize, end: usize) -> Result<()> {
    *next += (slot + RING_LEN - *next % RING_LEN) % RING_LEN + 1;
    ensure!(*next <= end, "ring cursor order");
    Ok(())
}

#[derive(Clone, Copy, Default)]
struct Item {
    slot: Option<u8>,
    taken: bool,
}

// IDs form one increasing sequence per producer. Every consumer
// observes a subsequence of each, followed by the live queue suffix.
fn producer(id: u32, pairs: usize) -> Option<usize> {
    (id as usize)
        .checked_sub(RING_INITIAL + 1)
        .map(|offset| offset / pairs)
}

fn check_norec(worker: &Worker, peer_enqueues: usize, peer_dequeues: usize) -> Result<()> {
    #[cfg(not(feature = "diagnostic"))]
    let (second, lost) = {
        let lost = worker
            .last_conflicts
            .get(&Reason::WriteLock)
            .copied()
            .unwrap_or(0);
        // Ordinary runs expose only the last conflict of each retry limit.
        (lost, lost)
    };
    #[cfg(feature = "diagnostic")]
    let (second, lost) = {
        // Per-operation checks already excluded any second dequeue CAS.
        let totals = worker.diagnostic.totals;
        let cas: u64 = worker
            .diagnostic
            .native_by_operation
            .values()
            .filter_map(|n| n.cas_attempts)
            .sum();
        let second = cas
            .checked_sub(totals.commits + totals.commit_failures)
            .context("missing NOrec CAS")?;
        (second, totals.conflicts[Reason::WriteLock as usize])
    };
    // Losing CAS #1 and then passing revalidation requires both
    // cursors to wrap. Moving just one by 256 exceeds capacity.
    // Losing CAS #2 requires an additional peer commit. Even if the
    // writer is still odd, publication cannot fail after acquisition,
    // and our next attempt cannot read an even snapshot until then.
    // Thus these peer updates are disjoint across our serial attempts.
    let turns = peer_enqueues.min(peer_dequeues) / RING_LEN;
    ensure!(
        second <= turns as u64
            && second * 2 * RING_LEN as u64 + lost <= (peer_enqueues + peer_dequeues) as u64,
        "NOrec ring second CAS exceeds peer updates"
    );
    Ok(())
}

fn concurrent(input: &Input, data: &Measurement) -> Result<()> {
    // Input IDs are dense. Never allocate or index directly by a saved result.
    let pairs = input.streams[0].requests.len() / 2;
    let mut items = vec![Item::default(); 1 + RING_INITIAL + pairs * data.workers.len()];
    for (slot, item) in items[1..=RING_INITIAL].iter_mut().enumerate() {
        item.slot = Some(slot as u8);
    }
    let cells = &data.final_cells;
    let mut writes = [0; RING_LEN];
    let (mut head, mut tail) = (0, RING_INITIAL);
    let (mut minimum, mut maximum) = (RING_INITIAL as i64, RING_INITIAL as i64);
    let mut ranges = Vec::with_capacity(data.workers.len());
    for (stream, worker) in input.streams.iter().zip(&data.workers) {
        let (mut delta, mut low, mut high) = (0i64, 0, 0);
        let mut last = [0; RING_LEN];
        for (&op, &value) in stream.requests.iter().zip(&worker.values) {
            match (op, value) {
                (Operation::Enqueue(_, _, _, id), Some(slot)) => {
                    let slot = u8::try_from(slot).context("ring enqueue index")?;
                    items[id as usize].slot = Some(slot);
                    let slot = slot as usize;
                    // A later write by the same worker rules out an older
                    // value even at a slot outside the final live interval.
                    ensure!(
                        last[slot] == 0 || cells[slot] != last[slot],
                        "stale ring slot"
                    );
                    last[slot] = id;
                    writes[slot] += 1;
                    tail += 1;
                    delta += 1;
                }
                (Operation::Dequeue(..), Some(_)) => {
                    head += 1;
                    delta -= 1;
                }
                _ => (),
            }
            low = low.min(delta);
            high = high.max(delta);
        }
        minimum += low;
        maximum += high;
        ranges.push((low, high));
    }
    ensure!((head..head + RING_LEN).contains(&tail), "ring occupancy");
    ensure!(
        cells[HEAD] as usize == head % RING_LEN && cells[TAIL] as usize == tail % RING_LEN,
        "ring positions"
    );
    ensure!(
        cells[TAIL + 1..] == input.initial[TAIL + 1..],
        "unused ring cells"
    );

    // Every dequeued ID must have been issued exactly once. Preserve the
    // order of each worker's visits without imposing a global worker order.
    let mut reads = [0; RING_LEN];
    let mut last_taken = vec![0; data.workers.len()];
    let mut last_seen = vec![0; data.workers.len()];
    for ((stream, worker), (low, high)) in input.streams.iter().zip(&data.workers).zip(ranges) {
        last_seen.fill(0);
        let mut last_issued = 0;
        let (mut enqueues, mut dequeues) = (0, 0);
        let (mut next_head, mut next_tail) = (0, RING_INITIAL);
        let mut delta = 0i64;
        for (i, &op) in stream.requests.iter().enumerate() {
            if worker.terminal[i].is_blocked() {
                // At the failed check other workers could be at any prefix.
                let target = if matches!(op, Operation::Enqueue(..)) {
                    RING_LEN as i64 - 1
                } else {
                    0
                };
                ensure!(
                    (minimum - low + delta..=maximum - high + delta).contains(&target),
                    "unreachable ring WouldBlock"
                );
            }
            match (op, worker.values[i]) {
                (Operation::Enqueue(_, _, _, id), Some(slot)) => {
                    last_issued = id;
                    enqueues += 1;
                    advance(&mut next_tail, slot as usize, tail)?;
                    delta += 1;
                }
                (Operation::Dequeue(..), Some(id)) => {
                    let item = items.get_mut(id as usize).context("ring dequeue ID")?;
                    let slot = item.slot.context("unissued ring ID")? as usize;
                    ensure!(!item.taken, "duplicate ring dequeue");
                    item.taken = true;
                    dequeues += 1;
                    if let Some(source) = producer(id, pairs) {
                        ensure!(
                            source != stream.worker || id <= last_issued,
                            "ring dequeue before own enqueue"
                        );
                        ensure!(id > last_seen[source], "ring producer FIFO");
                        last_seen[source] = id;
                        last_taken[source] = last_taken[source].max(id);
                        // Even if peers took every initial item, this
                        // dequeue must follow the entire initial prefix.
                        next_head = next_head.max(RING_INITIAL);
                    } else {
                        ensure!(next_head <= slot, "ring initial FIFO order");
                    }
                    advance(&mut next_head, slot, head)?;
                    reads[slot] += 1;
                    delta -= 1;
                }
                _ => (),
            }
        }
        if data.backend == backend::NOREC {
            check_norec(worker, tail - RING_INITIAL - enqueues, head - dequeues)?;
        }
    }
    // Count visits by whole turns and the final partial turn. Each slot
    // has at most one ID left after removing all successful dequeues.
    for slot in 0..RING_LEN {
        let visits = |end: usize| end / RING_LEN + usize::from(slot < end % RING_LEN);
        let initial = usize::from(slot < RING_INITIAL);
        ensure!(
            writes[slot] + initial == visits(tail) && reads[slot] == visits(head),
            "ring slot counts"
        );
        if initial == 1 {
            ensure!(items[slot + 1].taken == (slot < head), "ring initial FIFO");
        }
        let id = cells[slot] as usize;
        if writes[slot] == 0 {
            ensure!(cells[slot] == input.initial[slot], "untouched ring slot");
            continue;
        }
        let item = items.get(id).context("ring final ID")?;
        let live = visits(tail) > visits(head);
        ensure!(
            id > RING_INITIAL && item.slot == Some(slot as u8) && item.taken != live,
            "ring final membership"
        );
    }
    // IDs and membership have now been checked for every live slot.
    for position in head..tail {
        let id = cells[position % RING_LEN];
        if let Some(source) = producer(id, pairs) {
            ensure!(id > last_taken[source], "ring remaining FIFO");
            last_taken[source] = id;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        input::{Group, Kind, Mode, Workload},
        measure::{Terminal, lookup},
    };

    // Build independent observations in a known FIFO order. Only the
    // per-worker operation results and final cells enter concurrent().
    fn serialized(count: usize) -> (Input, Measurement) {
        let group = Group {
            workload: Workload::Ring,
            workers: 2,
            seed: 11,
            rotation: 0,
        };
        let input = group.generate(count);
        let mut cells = input.initial.clone();
        let mut workers = vec![];
        for stream in &input.streams {
            let mut worker = Worker {
                worker: stream.worker,
                ..Worker::default()
            };
            for op in &stream.requests {
                let result = match *op {
                    Operation::Enqueue(_, _, _, id) => {
                        let t = cells[257];
                        cells[t as usize] = id;
                        cells[257] = (t + 1) % 256;
                        t
                    }
                    Operation::Dequeue(..) => {
                        let h = cells[256];
                        cells[256] = (h + 1) % 256;
                        cells[h as usize]
                    }
                    _ => unreachable!(),
                };
                worker.terminal.push(Terminal::Committed);
                worker.values.push(Some(result));
            }
            workers.push(worker);
        }
        let data = Measurement {
            mode: Mode::Throughput,
            backend: "global-try".into(),
            measured_id: String::new(),
            version_bits: 64,
            backend_version_bits: None,
            writer_id_bits: None,
            run_id: String::new(),
            input_hash: String::new(),
            build_id: String::new(),
            environment_id: String::new(),
            elapsed_ns: 1,
            layout: lookup("global-try", 64)
                .unwrap()
                .layout(group, 4, 64)
                .unwrap(),
            workers,
            final_cells: cells,
        };
        concurrent(&input, &data).unwrap();
        (input, data)
    }

    #[test]
    fn ring_rejects_future_and_reordered_ids_even_at_the_same_physical_slot() {
        let (input, mut data) = serialized(1000);
        let indices = input.streams[0]
            .requests
            .iter()
            .enumerate()
            .filter_map(|(i, op)| (op.kind() == Kind::Dequeue).then_some(i))
            .collect::<Vec<_>>();
        for (a, b, reason) in [
            (0, 256, "before own enqueue"),
            (0, 1, "initial FIFO order"),
            (128, 129, "producer FIFO"),
        ] {
            data.workers[0].values.swap(indices[a], indices[b]);
            let error = concurrent(&input, &data).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
            data.workers[0].values.swap(indices[a], indices[b]);
        }
        // First dequeue precedes the enqueue in this very pair.
        data.workers[0].values[0] = Some(129);
        assert!(
            concurrent(&input, &data)
                .unwrap_err()
                .to_string()
                .contains("before own enqueue")
        );
        data.workers[0].values[0] = Some(1);
        // Exchange adjacent live IDs and their matching enqueue returns.
        // This preserves slot counts and membership, but reverses FIFO.
        let last_two = input.streams[1]
            .requests
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(i, op)| (op.kind() == Kind::Enqueue).then_some(i))
            .take(2)
            .collect::<Vec<_>>();
        data.workers[1].values.swap(last_two[0], last_two[1]);
        let tail = data.final_cells[TAIL] as usize;
        data.final_cells.swap(tail - 1, tail - 2);
        assert!(
            concurrent(&input, &data)
                .unwrap_err()
                .to_string()
                .contains("remaining FIFO")
        );
    }

    #[test]
    fn ring_norec_write_lock_requires_a_peer_update_after_both_cursors_wrap() {
        let backend = lookup(backend::NOREC, 64).unwrap();
        for (workers, count, possible) in [
            (2, 100, false),
            (2, 512, false),
            (2, 514, true),
            (3, 256, false),
            (3, 258, true),
        ] {
            let allowed = backend.expected_terminals(Workload::Ring, workers, Kind::Enqueue, count);
            assert_eq!(
                allowed.contains(&Terminal::RetryLimit(Reason::WriteLock)),
                possible
            );
        }
        for count in [100, 512, 514, 1000] {
            let (input, mut data) = serialized(count);
            data.backend = backend::NOREC.into();
            let worker = &mut data.workers[0];
            worker.last_conflicts.insert(Reason::WriteLock, 1);
            #[cfg(feature = "diagnostic")]
            {
                worker.diagnostic.native_by_operation.insert(
                    Kind::Enqueue,
                    crate::diagnostic::Native {
                        cas_attempts: Some(2),
                        validations: Some(1),
                        scanned_entries: Some(4),
                    },
                );
                worker.diagnostic.totals.commit_failures = 1;
                worker.diagnostic.totals.conflicts[2] = 1;
            }
            assert_eq!(concurrent(&input, &data).is_ok(), count >= 514);
            let worker = &mut data.workers[0];
            worker.last_conflicts.insert(Reason::WriteLock, 2);
            #[cfg(feature = "diagnostic")]
            {
                worker
                    .diagnostic
                    .native_by_operation
                    .get_mut(&Kind::Enqueue)
                    .unwrap()
                    .cas_attempts = Some(4);
                worker.diagnostic.totals.commit_failures = 2;
                worker.diagnostic.totals.conflicts[2] = 2;
            }
            assert!(concurrent(&input, &data).is_err());
        }
    }

    #[cfg(feature = "diagnostic")]
    #[test]
    fn ring_norec_successful_second_cas_needs_a_full_turn_of_peer_commits() {
        use stm::{Attempt, Backend};
        use stm_backends::NorecWithCounters as B;

        // Keep an enqueue open while the peer advances both cursors
        // exactly one turn. The sequence has changed, but both cursor
        // values match, so commit must really execute a second CAS.
        let mut initial = [0; N];
        for (i, slot) in initial[..128].iter_mut().enumerate() {
            *slot = i as u32 + 1;
        }
        initial[TAIL] = 128;
        let store = B::init(initial);
        let mut scratch = B::scratch::<17, 8>();
        let mut peer = B::scratch::<17, 8>();
        let mut pending = B::begin(&store, &mut scratch).unwrap();
        assert_eq!(pending.read(HEAD), Ok(0));
        assert_eq!(pending.read(TAIL), Ok(128));
        pending.write(128, 129).unwrap();
        pending.write(TAIL, 129).unwrap();
        for id in 130..386 {
            let mut enqueue = B::begin(&store, &mut peer).unwrap();
            let head = enqueue.read(HEAD).unwrap();
            let tail = enqueue.read(TAIL).unwrap();
            assert_ne!((tail + 1) % 256, head);
            enqueue.write(tail as usize, id).unwrap();
            enqueue.write(TAIL, (tail + 1) % 256).unwrap();
            enqueue.commit().unwrap();

            let mut dequeue = B::begin(&store, &mut peer).unwrap();
            let head = dequeue.read(HEAD).unwrap();
            assert_ne!(dequeue.read(TAIL), Ok(head));
            assert_ne!(dequeue.read(head as usize).unwrap(), 0);
            dequeue.write(HEAD, (head + 1) % 256).unwrap();
            dequeue.commit().unwrap();
        }
        pending.commit().unwrap();
        let counters = B::take_counters(&mut scratch).unwrap();
        assert_eq!(counters.cas_attempts, Some(2));
        assert_eq!(counters.validations, Some(1));
        assert_eq!(counters.scanned_entries, Some(4));
        let mut worker = Worker::default();
        worker.diagnostic.totals.commits = 1;
        worker.diagnostic.native_by_operation.insert(
            Kind::Enqueue,
            crate::diagnostic::Native {
                cas_attempts: counters.cas_attempts,
                validations: counters.validations,
                scanned_entries: counters.scanned_entries,
            },
        );
        for (enqueues, dequeues) in [(50, 50), (255, 257), (257, 255)] {
            assert!(check_norec(&worker, enqueues, dequeues).is_err());
        }
        check_norec(&worker, 256, 256).unwrap();
    }
}
