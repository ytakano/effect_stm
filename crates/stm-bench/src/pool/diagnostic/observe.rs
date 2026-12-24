//! Only the I20 segmented workload is observed. No additional STM accesses.
use super::{Attempt, Conflict, Scratch, Site, WORDS};
use anyhow::{Context, Result, ensure};
use std::{cell::RefCell, marker::PhantomData};
use stm::{
    Backend, ConflictReason, Counters, Fault,
    segmented::{Layout, header},
    spi::{self, SegmentGuard, SegmentedBackend},
};

#[derive(Clone, Copy)]
struct Geometry {
    layout: Layout,
    preferred: Option<usize>,
}

impl Geometry {
    fn site(self, slot: usize, root: Option<usize>) -> Site {
        let prefix = self.layout.header_words();
        if slot < prefix {
            return match slot {
                header::FREE => Site::Free,
                header::HEAD if self.layout.head(0, 0).is_some() => Site::Head,
                header::WORDS.. => Site::Head,
                _ => Site::Header,
            };
        }
        // Each of 64 nodes holds state, ID and seven references. A trailing
        // band is either the free index or the bitmap words of this segment.
        let offset = (slot - prefix) % self.layout.segment_words();
        if offset >= 64 * 9 {
            if self.layout.levels() == 0 {
                Site::Index
            } else {
                Site::Bitmap
            }
        } else if offset.is_multiple_of(9) {
            Site::State
        } else if root.is_some_and(|state| (state + 2..=state + 8).contains(&slot)) {
            Site::StackHead
        } else {
            Site::Payload
        }
    }
}

struct Batch {
    last_root: Option<usize>,
    geometry: Geometry,
    records: Vec<Attempt>,
    start: usize,
    overflow: bool,
}

thread_local! {
    static BATCH: RefCell<Option<Batch>> = const { RefCell::new(None) };
}

pub fn begin(worker: usize, layout: Layout, capacity: usize) {
    stm_host::take_pool_begin_failures();
    // First-touch the actual worker buffer before signaling readiness.
    let mut records = vec![Attempt::default(); capacity];
    std::hint::black_box(&mut records);
    records.clear();
    BATCH.replace(Some(Batch {
        last_root: None,
        geometry: Geometry {
            layout,
            preferred: layout
                .head(0, 1)
                .and_then(|_| layout.head(0, worker as u32)),
        },
        records,
        start: 0,
        overflow: false,
    }));
}

pub fn take() -> Vec<Attempt> {
    BATCH.take().map_or_else(Vec::new, |batch| batch.records)
}

impl Batch {
    fn record(&mut self, attempt: Attempt) {
        if self.records.len() < self.records.capacity() {
            self.records.push(attempt);
        } else {
            self.overflow = true;
        }
    }

    // The table pin CAS precedes the backend. Failed pins use no backend
    // resources. Leave unsupported counters missing even on this path.
    fn pins(&mut self, native: Option<Counters>) {
        let c = native.unwrap_or_default();
        let failed = stm_host::take_pool_begin_failures() as usize;
        let room = self.records.capacity() - self.records.len();
        self.overflow |= failed > room;
        for _ in 0..failed.min(room) {
            self.record(Attempt {
                conflict: Some(Conflict::Pin),
                cas_attempts: c.cas_attempts.map(|_| 0),
                validations: c.validations.map(|_| 0),
                scanned_entries: c.scanned_entries.map(|_| 0),
                ..Attempt::default()
            });
        }
    }
}

pub fn end(native: Option<Counters>, attempts: u32, push: bool) -> Result<()> {
    BATCH.with_borrow_mut(|batch| {
        let batch = batch.as_mut().context("inactive pool diagnostic")?;
        batch.pins(native);
        ensure!(!batch.overflow, "pool diagnostic buffer full");
        let records = &mut batch.records[batch.start..];
        ensure!(
            records.len() == attempts as usize,
            "pool attempt count mismatch"
        );
        if !push {
            for a in records {
                a.local_shortage = None;
                a.other_list = None;
                a.search_nodes = 0;
                a.search_lists = 0;
                a.search_words = 0;
            }
        }
        batch.start = batch.records.len();
        Ok(())
    })
}

fn record(attempt: Attempt, root: Option<usize>) {
    BATCH.with_borrow_mut(|batch| {
        if let Some(batch) = batch {
            batch.last_root = root;
            batch.record(attempt);
        }
    });
}

pub struct Measured<B>(PhantomData<B>);

// Drain the preceding attempt only after its exclusive scratch borrow
// ends. Preserve the backend's accumulated take_counters contract.
fn drain<B: Backend, const R: usize, const W: usize>(
    scratch: &mut Scratch<B::Scratch<R, W>>,
) -> Option<Geometry> {
    BATCH.with_borrow_mut(|batch| {
        let batch = batch.as_mut()?;
        // A snapshot extension can fail on an earlier observation. The
        // backend also knows the exact slot of commit-time conflicts.
        if let Some(last) = batch.records[batch.start..].last_mut()
            && matches!(
                last.conflict,
                Some(Conflict::Read | Conflict::WriteLock | Conflict::Validation)
            )
            && let Some(slot) = B::last_conflict_slot(&scratch.inner)
        {
            last.conflict_slot = Some(slot);
            last.conflict_site = Some(batch.geometry.site(slot, batch.last_root));
        }
        let native = B::take_counters(&mut scratch.inner);
        if let Some(c) = native {
            if let Some(last) = batch.records[batch.start..].last_mut() {
                last.cas_attempts = c.cas_attempts;
                last.validations = c.validations;
                last.scanned_entries = c.scanned_entries;
            }
            let add = |a: Option<u64>, b| a.zip(b).map(|(a, b)| a.saturating_add(b));
            scratch.totals = Some(match scratch.totals {
                None => c,
                Some(t) => Counters {
                    cas_attempts: add(t.cas_attempts, c.cas_attempts),
                    validations: add(t.validations, c.validations),
                    scanned_entries: add(t.scanned_entries, c.scanned_entries),
                },
            });
        }
        batch.pins(native);
        Some(batch.geometry)
    })
}

impl<B: Backend> Backend for Measured<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<B::Scratch<R, W>>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        B::init(initial)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        B::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Scratch {
            inner: B::scratch(),
            totals: None,
            reads: [0; WORDS],
            writes: [0; WORDS],
        }
    }
    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        if drain::<B, R, W>(scratch).is_some() {
            scratch.totals.take()
        } else {
            B::take_counters(&mut scratch.inner)
        }
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        B::begin(store, &mut scratch.inner)
    }
}

impl<B: SegmentedBackend> SegmentedBackend for Measured<B> {
    type Cell = B::Cell;
    fn init_cell(value: u32) -> Self::Cell {
        B::init_cell(value)
    }
    fn into_value(cell: Self::Cell) -> u32 {
        B::into_value(cell)
    }
    type SegmentTx<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    > = Tx<'a, B::SegmentTx<'a, N, R, W, G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    >(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        let geometry = drain::<B, R, W>(scratch);
        scratch.reads.fill(0);
        scratch.writes.fill(0);
        match B::begin_with_segments(store, &mut scratch.inner, guard) {
            Ok(inner) => Ok(Tx {
                inner,
                geometry,
                root: None,
                reads: &mut scratch.reads,
                writes: &mut scratch.writes,
                attempt: Attempt::default(),
            }),
            Err(fault) => {
                record(
                    Attempt {
                        conflict: conflict(fault),
                        ..Attempt::default()
                    },
                    None,
                );
                Err(fault)
            }
        }
    }
}

pub struct Tx<'a, T> {
    inner: T,
    geometry: Option<Geometry>,
    root: Option<usize>,
    reads: &'a mut [u64; WORDS],
    writes: &'a mut [u64; WORDS],
    attempt: Attempt,
}

fn conflict(fault: Fault) -> Option<Conflict> {
    let Fault::Conflict(reason) = fault else {
        return None;
    };
    Some(match reason {
        ConflictReason::Begin => Conflict::Begin,
        ConflictReason::Read => Conflict::Read,
        ConflictReason::WriteLock => Conflict::WriteLock,
        ConflictReason::ClockReservation => Conflict::ClockReservation,
        ConflictReason::Validation => Conflict::Validation,
    })
}

impl<T> Tx<'_, T> {
    fn access(&mut self, slot: usize, read: bool, result: Result<u32, Fault>) {
        let Some(g) = self.geometry else { return };
        let site = g.site(slot, self.root);
        let a = &mut self.attempt;
        let calls = match site {
            Site::Free => Some(&mut a.free),
            Site::Head => Some(&mut a.head),
            Site::Bitmap => Some(&mut a.bitmap),
            Site::Index => Some(&mut a.index),
            Site::StackHead => Some(&mut a.stack_head),
            _ => None,
        };
        if let Some(c) = calls {
            if read {
                c.reads += 1;
            } else {
                c.writes += 1;
            }
        }
        let word = slot / 64;
        let bit = 1 << (slot % 64);
        let value = match result {
            Ok(value) => value,
            Err(fault) => {
                a.conflict = conflict(fault);
                if a.conflict.is_some() {
                    a.conflict_site = Some(site);
                    a.conflict_slot = Some(slot);
                }
                // Multiverse logs its first write before checking the
                // transition out of its versioned read path.
                if !read && a.conflict == Some(Conflict::Validation) && self.writes[word] & bit == 0
                {
                    a.write_slots += 1;
                }
                return;
            }
        };
        if read {
            if (self.reads[word] | self.writes[word]) & bit == 0 {
                self.reads[word] |= bit;
                a.read_slots += 1;
            }
            if slot == header::ROOT {
                self.root = g.layout.state(g.layout.header_words(), value & 511);
            } else if site == Site::Free {
                a.free_before = Some(value);
            } else if a.free_before.is_some_and(|n| n > 0) && a.free_after.is_none() {
                match site {
                    Site::State => a.search_nodes += 1,
                    Site::Head => {
                        a.search_lists += 1;
                        if Some(slot) == g.preferred {
                            a.local_shortage = Some(value == 0);
                        }
                    }
                    Site::Index | Site::Bitmap => a.search_words += 1,
                    _ => {}
                }
            }
        } else {
            if self.writes[word] & bit == 0 {
                self.writes[word] |= bit;
                a.write_slots += 1;
            }
            if site == Site::Free {
                // The generated alloc ends with the buffered decrement.
                a.free_after = Some(value);
                a.other_list = a.local_shortage;
            }
        }
    }
}

impl<T: spi::Attempt> spi::Attempt for Tx<'_, T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let result = self.inner.read(slot);
        self.access(slot, true, result);
        result
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        let result = self.inner.write(slot, value);
        self.access(slot, false, result.map(|_| value));
        result
    }
    fn commit(mut self) -> Result<(), Fault> {
        let result = self.inner.commit();
        self.attempt.committed = result.is_ok();
        if let Err(fault) = result {
            self.attempt.conflict = conflict(fault);
            self.attempt.free_after = None;
        }
        record(self.attempt, self.root);
        result
    }
    fn abort(mut self) {
        self.inner.abort();
        self.attempt.free_after = None;
        record(self.attempt, self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm::{
        Policy, SegmentedError,
        segmented::Policy as Kind,
        spi::{Attempt as _, SegmentedStore},
    };
    use stm_backends::{GlobalLock, Tl2WithCounters};
    use stm_host::spi::Store;
    use stm_workloads::explicit::pool_eval as dsl;

    #[test]
    fn worker_list_fallback_global_exhaustion_and_reuse_are_distinct() {
        type D = Measured<GlobalLock>;
        let db = dsl::Stm::<D>::with_layout(stm_host::segmented(
            dsl::ListWorkers::new()
                .initial_segments(1)
                .byte_budget(u64::MAX),
        ))
        .unwrap();
        let mut cx = dsl::Context::<D, 34, 15>::new();
        let policy = Policy::max_attempts(1).unwrap();
        dsl::init::bind(&db, db.nodes())
            .unwrap()
            .run(&mut cx, policy)
            .result
            .unwrap();
        begin(
            0,
            Layout::new(Kind::WorkerFreeList(7), 4, 64, 8).unwrap(),
            65,
        );
        for id in 1..=64 {
            let report = dsl::push0::bind(&db, db.pool_for_worker(0), id)
                .unwrap()
                .run(&mut cx, policy);
            if id < 64 {
                assert_eq!(report.result, Ok(id));
            } else {
                assert!(matches!(
                    report.result,
                    Err(SegmentedError::PoolExhausted { .. })
                ));
            }
            end(cx.take_counters(), report.attempts, true).unwrap();
        }
        let pop = dsl::pop0::bind(&db, db.nodes())
            .unwrap()
            .run(&mut cx, policy);
        end(cx.take_counters(), pop.attempts, false).unwrap();
        assert_eq!(pop.result, Ok(63));
        let data = take();
        let [local, fallback, exhausted, pop] = [data[8], data[9], data[63], data[64]];
        assert_eq!(local.local_shortage, Some(false));
        assert_eq!(local.search_lists, 1);
        assert_eq!(fallback.local_shortage, Some(true));
        assert_eq!(fallback.other_list, Some(true));
        assert_eq!((fallback.search_nodes, fallback.search_lists), (1, 2));
        assert_eq!(
            (fallback.stack_head.reads, fallback.stack_head.writes),
            (1, 1)
        );
        assert_eq!(
            (fallback.free_before, fallback.free_after),
            (Some(54), Some(53))
        );
        assert!(fallback.committed && fallback.cas_attempts.is_none());
        assert_eq!(
            (exhausted.free_before, exhausted.free_after),
            (Some(0), None)
        );
        assert_eq!(exhausted.local_shortage, None);
        assert_eq!(exhausted.search_lists, 0);
        assert_eq!((pop.free_after, pop.local_shortage), (Some(1), None));
        assert_eq!(pop.search_nodes, 0);
        let json = serde_json::to_string(&data).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Attempt>>(&json).unwrap(), data);
    }

    #[test]
    fn ss_stm_reports_the_invalidated_observation_and_commit_slot() {
        type D = Measured<stm_backends::SsStmWithCounters>;
        let layout = Layout::new(Kind::WorkerFreeList(7), 4, 64, 8).unwrap();
        let db = Store::<D, 20, 4>::try_new([0; 20], layout.segment_words(), &[]).unwrap();
        let mut cx = D::scratch::<2, 1>();
        begin(0, layout, 3);
        for reason in [Conflict::Read, Conflict::Validation, Conflict::WriteLock] {
            let mut tx = db.begin(&mut cx).unwrap();
            tx.read(header::FREE).unwrap();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut other = D::scratch::<0, 1>();
                    let mut writer = db.begin(&mut other).unwrap();
                    writer.write(header::FREE, 1).unwrap();
                    writer.commit().unwrap();
                });
            });
            if reason == Conflict::Read {
                assert!(tx.read(header::HEAD).is_err());
                tx.abort();
            } else {
                let slot = if reason == Conflict::Validation {
                    header::HEAD
                } else {
                    header::FREE
                };
                tx.write(slot, 2).unwrap();
                assert!(tx.commit().is_err());
            }
            end(D::take_counters(&mut cx), 1, true).unwrap();
        }
        let records = take();
        for (a, reason) in
            records
                .iter()
                .zip([Conflict::Read, Conflict::Validation, Conflict::WriteLock])
        {
            assert_eq!(a.conflict, Some(reason));
            assert_eq!(a.conflict_slot, Some(header::FREE));
            assert_eq!(a.conflict_site, Some(Site::Free));
        }
    }

    #[test]
    fn stale_fallback_and_retry_keep_separate_native_counters_and_distinct_log_lengths() {
        type D = Measured<Tl2WithCounters>;
        let layout = Layout::new(Kind::WorkerFreeList(7), 4, 64, 8).unwrap();
        let mut values = [0; 20];
        values[header::FREE] = 1;
        values[header::WORDS] = 2;
        let db = Store::<D, 20, 4>::try_new(values, layout.segment_words(), &[]).unwrap();
        let mut cx = D::scratch::<3, 2>();
        begin(0, layout, 2);
        let mut tx = db.begin(&mut cx).unwrap();
        assert_eq!(tx.read(header::FREE), Ok(1));
        assert_eq!(tx.read(header::HEAD), Ok(0));
        assert_eq!(tx.read(header::WORDS), Ok(2));
        tx.write(header::WORDS, 0).unwrap();
        tx.write(header::FREE, 0).unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut writer = D::scratch::<0, 1>();
                    let mut tx = db.begin(&mut writer).unwrap();
                    tx.write(header::FREE, 0).unwrap();
                    tx.commit().unwrap();
                })
                .join()
                .unwrap()
        });
        assert!(matches!(tx.commit(), Err(Fault::Conflict(_))));
        let mut tx = db.begin(&mut cx).unwrap();
        assert_eq!(tx.read(header::FREE), Ok(0));
        assert_eq!(tx.read(header::FREE), Ok(0));
        tx.abort();
        let counters = D::take_counters(&mut cx).unwrap();
        end(Some(counters), 2, true).unwrap();
        let data = take();
        let a = data[0];
        assert_eq!(a.other_list, Some(true));
        assert!(a.conflict.is_some() && !a.committed && a.free_after.is_none());
        assert_eq!((a.read_slots, a.write_slots), (3, 2));
        assert_eq!(a.cas_attempts, counters.cas_attempts);
        assert!(a.cas_attempts.unwrap() >= 1);
        assert_eq!(data[1].cas_attempts, Some(0));
        assert_eq!((data[1].read_slots, data[1].free.reads), (1, 2));
        assert_eq!(data[1].local_shortage, None);
        assert_eq!(D::take_counters(&mut cx).unwrap().cas_attempts, Some(0));
    }
}
