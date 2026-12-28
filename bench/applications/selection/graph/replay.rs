//! Replay a single worker's logical accesses directly through the fixed-store SPI.
#![forbid(unsafe_code)]

use std::{fs::File, io::Read, time::Instant};
use stm_backends::{SS_COMPACT, SS_ORDERED, SS_PICK, SS_REREAD, SsStm, SsStmWithCounters};
use stm_spi::{Attempt, Backend};

const N: usize = 1024;
const W: usize = 256;
const WRITE: u32 = 1 << 31;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_COUNT: usize = 1_000_000;

// Choose one monomorphization before starting the timer.
const NORMAL: u8 = 0;
const MARKED: u8 = 1;
const LINKED: u8 = 2;
const ALLOW_LINKED: bool = SS_ORDERED && !SS_PICK && !SS_COMPACT;

struct Op {
    slot: u16,
    write: bool,
    value: u32,
}

struct Transaction {
    ops: Vec<Op>,
    split: usize,
}

struct Trace {
    transactions: Vec<Transaction>,
    initial: [u32; N],
    checksum: u64,
}

fn parse(bytes: &[u8]) -> Result<Trace, String> {
    let (words, tail) = bytes.as_chunks::<4>();
    if bytes.len() > MAX_BYTES || !tail.is_empty() {
        return Err("invalid trace size".into());
    }
    let mut words = words.iter().copied().map(u32::from_le_bytes);
    let count = words.next().ok_or("missing transaction count")? as usize;
    if !(1..=MAX_COUNT).contains(&count) || count > words.len() / 2 {
        return Err("invalid transaction count".into());
    }
    let mut transactions = Vec::with_capacity(count);
    let mut initial = std::array::from_fn(|i| i as u32 + 1);
    // The file bound keeps every write ID unique and the read sum below 2^64.
    let mut id = N as u32;
    for _ in 0..count {
        let len = words.next().ok_or("missing operation count")? as usize;
        let split = words.next().ok_or("missing split")?;
        if len > words.len() || (split != u32::MAX && split as usize >= len) {
            return Err("invalid operation count or split".into());
        }
        let mut ops = Vec::with_capacity(len);
        let mut written = [false; N];
        let mut distinct = 0;
        for word in words.by_ref().take(len) {
            id += 1;
            let slot = (word & !WRITE) as usize;
            if slot >= N {
                return Err("slot outside fixed store".into());
            }
            let write = word & WRITE != 0;
            if write {
                if !written[slot] {
                    written[slot] = true;
                    distinct += 1;
                    if distinct > W {
                        return Err("write capacity exceeded".into());
                    }
                }
                initial[slot] = id;
            }
            ops.push(Op {
                slot: slot as u16,
                write,
                value: id,
            });
        }
        if split != u32::MAX && ops[split as usize..].iter().all(|op| op.write) {
            return Err("split without subsequent read".into());
        }
        transactions.push(Transaction {
            ops,
            split: split as usize,
        });
    }
    if words.next().is_some() {
        return Err("trailing data".into());
    }

    // Each round starts at the fixed point of the deterministic writes.
    // Simulate every operation sequentially, independently of splits and hints.
    let mut values = initial;
    let mut checksum = 0;
    for op in transactions.iter_mut().flat_map(|tx| &mut tx.ops) {
        let cell = &mut values[usize::from(op.slot)];
        if op.write {
            *cell = op.value;
        } else {
            op.value = *cell;
            checksum += u64::from(*cell);
        }
    }
    Ok(Trace {
        transactions,
        initial,
        checksum,
    })
}

fn body<const CHECK: bool, const MODE: u8>(
    tx: &mut impl Attempt,
    record: &Transaction,
) -> Result<u64, String> {
    // Both linked configurations saturate the cursor. An out-of-range hint
    // records the actual read position without predicting a revisit.
    let mut cursor = if MODE == LINKED { usize::MAX } else { 0 };
    let (mut last, mut previous_read) = (usize::MAX, usize::MAX);
    let mut sum = 0;
    for (i, op) in record.ops.iter().enumerate() {
        let slot = usize::from(op.slot);
        let positioned = MODE == LINKED || (MODE == MARKED && i >= record.split);
        if op.write {
            if !SS_COMPACT && positioned && previous_read == slot {
                tx.write_revisit(slot, op.value, last)
            } else {
                tx.write(slot, op.value)
            }
            .map_err(|fault| format!("write {slot}: {fault:?}"))?;
            previous_read = usize::MAX;
        } else {
            let value = if positioned {
                tx.read_revisit_at(slot, &mut cursor, &mut last)
            } else {
                tx.read(slot)
            }
            .map_err(|fault| format!("read {slot}: {fault:?}"))?;
            if CHECK && value != op.value {
                return Err(format!("read {slot}: expected {}, got {value}", op.value));
            }
            previous_read = slot;
            sum += u64::from(value);
        }
    }
    Ok(sum)
}

fn replay<B: Backend, const CHECK: bool, const MODE: u8>(
    trace: &Trace,
    db: &B::Store<N>,
    scratch: &mut B::Scratch<N, W>,
) -> Result<u64, String> {
    let mut checksum = 0;
    for record in &trace.transactions {
        let mut tx = B::begin(db, scratch).map_err(|fault| format!("begin: {fault:?}"))?;
        match body::<CHECK, MODE>(&mut tx, record) {
            Ok(sum) => checksum += sum,
            Err(error) => {
                tx.abort();
                return Err(error);
            }
        }
        tx.commit().map_err(|fault| format!("commit: {fault:?}"))?;
    }
    Ok(checksum)
}

fn run<B: Backend, const MODE: u8>(
    trace: &Trace,
    diag: bool,
    rounds: usize,
) -> Result<String, String> {
    let mut scratch = B::scratch::<N, W>();
    let warm = B::init(trace.initial);
    let checksum = replay::<B, true, MODE>(trace, &warm, &mut scratch)?;
    if checksum != trace.checksum || B::into_values(warm) != trace.initial {
        return Err("checked replay mismatch".into());
    }
    if !diag {
        let db = B::init(trace.initial);
        let mut sums = vec![0; rounds];
        let start = Instant::now();
        for sum in &mut sums {
            *sum = replay::<B, false, MODE>(trace, &db, &mut scratch)?;
        }
        let elapsed = start.elapsed().as_nanos();
        if sums.iter().any(|&sum| sum != checksum) || B::into_values(db) != trace.initial {
            return Err("timed replay mismatch".into());
        }
        return Ok(format!(r#""elapsed_ns":{elapsed}"#));
    }

    let d = B::scan_details(&scratch).ok_or("no scan details")?;
    let stats = B::take_counters(&mut scratch).ok_or("no counters")?;
    if stats.scanned_entries != Some(d.scanned_entries())
        || stats.validations != Some(d.revalidate.calls + d.finalize.calls)
    {
        return Err("inconsistent scan totals".into());
    }
    Ok(format!(
        r#""slot_first":{},"slot_hits":{},"slot":{},"position_hits":{},"rereads":{},"pending":{},"link":{},"revalidate":{},"revalidate_calls":{},"finalize":{},"loop_prepared":{},"loop_extensions":{},"prefetched":{},"cas_attempts":{},"scanned_entries":{}"#,
        d.slot_first,
        d.slot_hits,
        d.slot.entries,
        d.position_hits,
        d.rereads,
        d.pending.entries,
        d.link.entries,
        d.revalidate.entries,
        d.revalidate.calls,
        d.finalize.entries,
        d.loop_prepared,
        d.loop_extensions,
        d.prefetched,
        stats.cas_attempts.ok_or("no CAS counter")?,
        d.scanned_entries()
    ))
}

fn dispatch<const MODE: u8>(trace: &Trace, diag: bool, rounds: usize) -> Result<String, String> {
    if diag {
        run::<SsStmWithCounters, MODE>(trace, true, rounds)
    } else {
        run::<SsStm, MODE>(trace, false, rounds)
    }
}

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [file, mode, kind, count] = args.as_slice() else {
        return Err("usage: replay FILE normal|marked|linked diag|time ROUNDS".into());
    };
    let mode = mode.to_str().ok_or("invalid mode")?;
    let measure = match mode {
        "normal" => dispatch::<NORMAL>,
        "marked" => dispatch::<MARKED>,
        "linked" if ALLOW_LINKED => dispatch::<LINKED>,
        _ => return Err("invalid or unsupported mode".into()),
    };
    let rounds = count
        .to_str()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=MAX_COUNT).contains(n))
        .ok_or("invalid rounds")?;
    let diag = match kind.to_str() {
        Some("diag") if rounds == 1 => true,
        Some("time") => false,
        _ => return Err("expected time or diag with one round".into()),
    };
    let mut bytes = Vec::new();
    File::open(file)
        .map_err(|e| e.to_string())?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let trace = parse(&bytes)?;
    drop(bytes);
    let metrics = measure(&trace, diag, rounds)?;
    let transactions = trace.transactions.len();
    let checksum = trace.checksum;
    println!(
        r#"{{"ordered":{SS_ORDERED},"compact":{SS_COMPACT},"pick":{SS_PICK},"reread":{SS_REREAD},"mode":"{mode}","transactions":{transactions},"rounds":{rounds},"checksum":{checksum},{metrics}}}"#
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: u32 = u32::MAX;

    fn decode(words: &[u32]) -> Result<Trace, String> {
        parse(
            &words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn rejects_invalid_counts_slots_splits_and_trailing_data() {
        assert!(parse(&[1, 0]).is_err());
        for words in [
            &[][..],
            &[0],
            &[NONE, 0, NONE],
            &[1, NONE, NONE],
            &[2, 2, NONE, 0, 1],
            &[1, 1, NONE, N as u32],
            &[1, 1, NONE, WRITE | N as u32],
            &[1, 0, 0],
            &[1, 1, 1, 0],
            &[1, 1, 0, WRITE],
            &[1, 0, NONE, 0],
        ] {
            assert!(decode(words).is_err(), "{words:?}");
        }
    }

    #[test]
    fn capacities_count_distinct_slots() {
        let mut words = vec![1, (N + W + 1) as u32, NONE];
        words.extend(0..N as u32);
        words.extend((0..W as u32).map(|slot| WRITE | slot));
        words.push(WRITE);
        let trace = decode(&words).unwrap();
        dispatch::<NORMAL>(&trace, false, 2).unwrap();
        words[N + W + 3] |= W as u32;
        assert_eq!(
            decode(&words).err().as_deref(),
            Some("write capacity exceeded")
        );
    }

    #[test]
    fn missed_prediction_pending_overwrites_and_stale_entries() {
        // Slots 0 and 64 collide in the presence filter. The first prediction
        // for 64 points at 0. After the empty transaction the old log is stale.
        let w = WRITE | 64;
        let trace = decode(&[
            4, 5, 2, 0, 64, 64, w, 64, 0, NONE, 5, 0, 64, w, 64, w, 64, 1, NONE, 64,
        ])
        .unwrap();
        assert_eq!(trace.initial[64], 1033);
        assert_eq!(
            trace.checksum,
            1 + 1033 + 1033 + 1028 + 1028 + 1031 + 1033 + 1033
        );
        for measure in [dispatch::<NORMAL>, dispatch::<MARKED>] {
            measure(&trace, false, 3).unwrap();
            let stats = measure(&trace, true, 1).unwrap();
            assert!(stats.contains(r#""slot_first":4,"slot_hits":1,"#));
            assert!(stats.contains(r#""position_hits":0,"#));
            assert!(stats.contains(r#""cas_attempts":2,"#));
        }
    }

    fn scans<const MODE: u8>(trace: &Trace) -> stm_spi::ScanDetails {
        let db = SsStmWithCounters::init(trace.initial);
        let mut scratch = SsStmWithCounters::scratch::<N, W>();
        let sum = replay::<SsStmWithCounters, true, MODE>(trace, &db, &mut scratch).unwrap();
        assert_eq!(sum, trace.checksum);
        assert_eq!(SsStmWithCounters::into_values(db), trace.initial);
        SsStmWithCounters::scan_details(&scratch).unwrap()
    }

    #[test]
    fn only_marked_suffix_uses_position_predictions() {
        let trace = decode(&[1, 5, 2, 0, 1, 0, 1, WRITE | 1]).unwrap();
        let normal = scans::<NORMAL>(&trace);
        let marked = scans::<MARKED>(&trace);
        assert_eq!((normal.position_hits, normal.link.entries), (0, 2));
        assert_eq!(marked.position_hits, 2);
        assert_eq!(marked.link.entries, if SS_ORDERED { 1 } else { 2 });
    }

    #[test]
    fn linked_skips_predictions_and_shortens_only_adjacent_matching_writes() {
        if !ALLOW_LINKED {
            return;
        }
        // Check writes before and after a split, a pending read, an empty
        // transaction, mismatched and consecutive writes, and a stale log.
        let words = [
            &[4][..],
            &[8, 5, 0, 1, 2, WRITE | 2, 2, 0, 1, WRITE | 1],
            &[0, NONE],
            &[8, NONE, 0, 1, 1, WRITE, WRITE | 1, 1, WRITE | 1, 64],
            &[4, NONE, 0, 64, 64, WRITE | 64],
        ]
        .concat();
        let trace = decode(&words).unwrap();
        let mut expected = scans::<NORMAL>(&trace);
        let linked = scans::<LINKED>(&trace);
        assert_eq!(linked.position_hits, 0);
        assert_eq!(linked.revalidate, expected.revalidate);
        assert_eq!(expected.link.entries, 10);
        expected.link.entries = 6;
        assert_eq!(linked, expected);
    }

    #[test]
    fn mismatched_read_aborts_before_publication_and_scratch_is_reusable() {
        let mut trace = decode(&[1, 3, 0, WRITE, 0, WRITE]).unwrap();
        let db = SsStm::init(trace.initial);
        let mut scratch = SsStm::scratch::<N, W>();
        trace.transactions[0].ops[1].value = 0;
        let error = replay::<SsStm, true, MARKED>(&trace, &db, &mut scratch).unwrap_err();
        assert_eq!(error, "read 0: expected 0, got 1025");
        let mut tx = SsStm::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0).unwrap(), 1027);
        tx.commit().unwrap();
        assert_eq!(SsStm::into_values(db), trace.initial);
    }
}
