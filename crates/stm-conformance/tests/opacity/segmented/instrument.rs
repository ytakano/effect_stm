//! Record both the owner-side begin and the backend's attempt. The last
//! response is delayed until the provisional segment has been recovered
//! or installed and the actual table guard has been released.
use super::*;
use crate::observe::{Hint, Tx, capture, emit, hint};
use std::{cell::Cell, sync::mpsc, time::Duration};
use stm::Backend;
type Pause = (mpsc::Sender<()>, mpsc::Receiver<()>);
use stm_spi::{Attempt, SegmentGuard};

thread_local! {
    static PAUSE:Cell<Option<Pause>>=const{Cell::new(None)};
    static READER:Cell<bool>=const{Cell::new(false)};
    static END: Cell<Option<Event>> = const {Cell::new(None)};
    static FAIL: Cell<bool> = const {Cell::new(false)};
}

pub(super) fn request<R>(fail: bool, run: impl FnOnce() -> R) -> R {
    END.set(None);
    FAIL.set(fail);
    emit(Event::Begin);
    let out = run();
    if let Some(end) = END.take() {
        emit(Event::TableReleased(end == Event::Committed(Ok(()))));
        emit(end);
    } else {
        // Admission failed before reaching the backend.
        emit(Event::Began(Err(Fault::Conflict(ConflictReason::Begin))));
    }
    out
}

// Only the separate deterministic reader can retry. Its snapshot
// has already been dropped when the backend reports its terminal event.
// Publishers must defer their response through the owner's table cleanup.
fn end(event: Event) {
    if READER.get() {
        emit(Event::TableReleased(event == Event::Committed(Ok(()))));
        emit(event);
    } else {
        END.set(Some(event));
    }
}

pub struct Live<T>(Tx<T>);
impl<B: SegmentedBackend> SegmentedBackend for Observed<B> {
    type Cell = B::Cell;
    fn init_cell(v: u32) -> Self::Cell {
        let cell = B::init_cell(v);
        if let Some((paused, resume)) = PAUSE.take() {
            paused.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        cell
    }
    fn into_value(v: Self::Cell) -> u32 {
        B::into_value(v)
    }
    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<B::Cell>> =
        Live<B::SegmentTx<'a, N, R, W, G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<B::Cell>,
    >(
        store: &'a B::Store<N>,
        scratch: &'a mut B::Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        if READER.get() {
            emit(Event::Begin)
        }
        emit(Event::TableAcquired);
        match B::begin_with_segments(store, scratch, guard) {
            Ok(tx) => {
                emit(Event::Began(Ok(())));
                Ok(Live(Tx(tx)))
            }
            Err(fault) => {
                end(Event::Began(Err(fault)));
                Err(fault)
            }
        }
    }
}

impl<T: Attempt> Attempt for Live<T> {
    fn prefetch_reads(&mut self, slots: &[usize]) {
        self.0.prefetch_reads(slots);
    }
    fn read(&mut self, s: usize) -> Result<u32, Fault> {
        self.0.read(s)
    }
    fn read_single(&mut self, slot: usize) -> Result<u32, Fault> {
        self.0.read_single(slot)
    }
    fn read_prefix_len(&self) -> usize {
        self.0.read_prefix_len()
    }
    fn read_revisit_next(&mut self, slot: usize, cursor: &mut usize) -> Result<u32, Fault> {
        self.0.read_revisit_next(slot, cursor)
    }
    fn read_revisit_at(
        &mut self,
        slot: usize,
        cursor: &mut usize,
        last: &mut usize,
    ) -> Result<u32, Fault> {
        self.0.read_revisit_at(slot, cursor, last)
    }
    fn write(&mut self, s: usize, v: u32) -> Result<(), Fault> {
        self.0.write(s, v)
    }
    fn write_after_single(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.0.write_after_single(slot, value)
    }
    fn write_revisit(&mut self, slot: usize, value: u32, position: usize) -> Result<(), Fault> {
        self.0.write_revisit(slot, value, position)
    }
    fn commit(self) -> Result<(), Fault> {
        self.finish(Hint::Commit, T::commit)
    }
    fn commit_read_only(self) -> Result<(), Fault> {
        self.finish(Hint::ReadOnly, T::commit_read_only)
    }
    fn abort(self) {
        emit(Event::Abort);
        self.0.0.abort();
        end(Event::Aborted);
    }
}

impl<T: Attempt> Live<T> {
    fn finish(self, mode: Hint, commit: impl FnOnce(T) -> Result<(), Fault>) -> Result<(), Fault> {
        hint(mode);
        emit(Event::Commit);
        let tx = self.0.0;
        let result = if FAIL.get() {
            tx.abort();
            Err(Fault::Conflict(ConflictReason::Validation))
        } else {
            commit(tx)
        };
        end(Event::Committed(result));
        result
    }
}

fn initialize<B: SegmentedBackend>() {
    let mut state = State::new::<Observed<B>>();
    let db = Db::<Observed<B>>::try_new([0; 14], 1, state.budget).unwrap();
    let mut user = Context::new();
    let policy = Policy::max_attempts(1).unwrap();
    let mut manager = Manager::new(policy).unwrap();
    let mut apply = |state: &mut State, op| {
        let result = call(&db, &mut user, op, policy);
        assert_eq!((result.attempts, result.conflicts), (1, 0));
        assert_eq!(result.result, state.apply(op, db.owner_id()));
        assert_eq!(snapshot(&db), state.image());
        result.result
    };
    apply(&mut state, Op::Push(record(40))).unwrap();
    let shortage = apply(&mut state, Op::Push(record(60))).unwrap_err();
    let right = db.reserve(shortage, &mut manager).result.unwrap().unwrap();
    state.reserve();
    assert_eq!(snapshot(&db), state.image());
    let ready = std::thread::scope(|scope| {
        let (paused, wait) = mpsc::channel();
        let (resume, go) = mpsc::channel();
        let worker = scope.spawn(move || {
            PAUSE.set(Some((paused, go)));
            right.prepare(&mut Manager::new(policy).unwrap()).unwrap()
        });
        wait.recv_timeout(Duration::from_secs(10)).unwrap();
        // The first cell is initialized, the rest do not yet exist.
        apply(&mut state, Op::Pop).unwrap();
        apply(&mut state, Op::Push(record(45))).unwrap();
        resume.send(()).unwrap();
        worker.join().unwrap()
    });
    ready.publish(&mut manager).result.unwrap();
    state.publish();
    assert_eq!(snapshot(&db), state.image());
    apply(&mut state, Op::Push(record(55))).unwrap();
    assert_eq!(apply(&mut state, Op::Sum(false)), Ok(Value::Word(100)));
}

#[test]
fn other_worker_can_recycle_while_initializing() {
    initialize::<Global<Recorder>>();
    initialize::<stm_backends::model::SsStm<Recorder>>();
    initialize::<Tl2<Recorder>>();
    initialize::<Norec<Recorder>>();
    initialize::<Dctl<Recorder>>();
    initialize::<Dcotl<Recorder>>();
    initialize::<TwoPlsf<Recorder>>();
    initialize::<Multiverse<Recorder>>();
}

fn reuse_during_read<B: SegmentedBackend>() {
    use crate::observe::Gate;
    use Event::*;
    use stm_spi::SegmentedStore;
    let mut state = State::new::<Observed<B>>();
    let db = Db::<Observed<B>>::try_new([0; 14], 1, state.budget).unwrap();
    let mut writer = Context::new();
    let policy = Policy::max_attempts(2).unwrap();
    let mut update = |state: &mut State, op| {
        let outcome = call(&db, &mut writer, op, policy);
        assert_eq!((outcome.attempts, outcome.conflicts), (1, 0));
        assert_eq!(outcome.result, state.apply(op, db.owner_id()));
        assert_eq!(snapshot(&db), state.image());
        outcome.result
    };
    update(&mut state, Op::Push(record(40))).unwrap();
    let shortage = update(&mut state, Op::Push(record(60))).unwrap_err();
    let mut manager = Manager::new(policy).unwrap();
    db.reserve(shortage, &mut manager)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut manager)
        .unwrap()
        .publish(&mut manager)
        .result
        .unwrap();
    state.reserve();
    state.publish();
    assert_eq!(snapshot(&db), state.image());
    update(&mut state, Op::Push(record(60))).unwrap();
    let old = state.image();
    assert_eq!(old[0], 6);
    let count = match B::ID {
        stm_backends::GlobalLock::ID => 1,
        id if id.starts_with("2plsf-") => 32,
        _ => 0,
    };
    let mut shared: Vec<_> = (0..count).map(|_| B::scratch::<1, 0>()).collect();
    let holders: Vec<_> = shared.iter_mut().map(|cx| db.begin(cx).unwrap()).collect();
    let result = std::thread::scope(|scope| {
        let db = &db;
        let (gate, port) = Gate::new();
        let child = scope.spawn(move || {
            port.run(|| {
                READER.set(true);
                call(db, &mut Context::new(), Op::Sum(false), policy)
            })
        });
        let mut first = Vec::new();
        let mut root = false;
        loop {
            let e = gate.next();
            first.push((0, e));
            if e.terminal() {
                assert!(count > 0);
                assert_eq!(e, Began(Err(Fault::Conflict(ConflictReason::Begin))));
                break;
            }
            if e == Read(0) {
                root = true
            }
            if root && matches!(e, ReadOut(_)) {
                assert_eq!(count, 0);
                assert_eq!(e, ReadOut(Ok(6)));
                break;
            }
        }
        // A Global Lock or 2PLSF reader would exclude the writer. Fail
        // its first begin instead, then pause before the next admission.
        if count > 0 {
            gate.expect_retry();
            for tx in holders {
                tx.abort();
            }
        }
        assert_eq!(update(&mut state, Op::Pop), Ok(Value::Pair(record(60))));
        update(&mut state, Op::Push(record(80))).unwrap();
        let new = state.image();
        assert_eq!(new[0], 10);
        assert_eq!(new[21], 5);
        if count == 0 {
            loop {
                let e = gate.next();
                first.push((0, e));
                if e.terminal() {
                    assert_eq!(e, Aborted);
                    break;
                }
            }
            let reason = if B::ID.starts_with("norec-") {
                ConflictReason::Validation
            } else {
                ConflictReason::Read
            };
            assert!(first.contains(&(0, ReadOut(Err(Fault::Conflict(reason))))));
            gate.expect_retry();
        }
        assert_eq!(history::failure(old, &first, None), None);
        let mut retry = vec![(0, Begin)];
        let mut versioned = B::ID.starts_with("multiverse-");
        loop {
            let e = gate.next();
            retry.push((0, e));
            if versioned && e == ReadOut(Ok(10)) {
                assert!(retry.contains(&(0, Event::version_cas::<B>(0))));
                // Replace the same node once more while the registered
                // reader still needs the second generation and its value.
                assert_eq!(update(&mut state, Op::Pop), Ok(Value::Pair(record(80))));
                update(&mut state, Op::Push(record(90))).unwrap();
                assert_eq!(state.image()[0], 14);
                versioned = false;
            }
            if e.terminal() {
                assert_eq!(e, Committed(Ok(())));
                break;
            }
        }
        assert!(!versioned);
        assert_eq!(history::failure(new, &retry, None), None);
        for (slot, expected) in [(0, 10), (21, 5), (19, 80), (15, 40)] {
            let i = retry.iter().position(|&e| e == (0, Read(slot))).unwrap();
            let response = retry[i..].iter().find(|(_, e)| matches!(e, ReadOut(_)));
            assert_eq!(response, Some(&(0, ReadOut(Ok(expected)))));
        }
        child.join().unwrap()
    });
    assert_eq!(
        (result.result, result.attempts, result.conflicts),
        (Ok(Value::Word(120)), 2, 1)
    );
    assert_eq!(snapshot(&db), state.image());
}

#[test]
fn generated_retry_reloads_the_recycled_root() {
    reuse_during_read::<Global<Recorder>>();
    reuse_during_read::<stm_backends::model::SsStm<Recorder>>();
    reuse_during_read::<Tl2<Recorder>>();
    reuse_during_read::<Norec<Recorder>>();
    #[cfg(feature = "version32")]
    {
        reuse_during_read::<stm_backends::v32::model::SsStm<Recorder>>();
        reuse_during_read::<stm_backends::v32::model::Tl2<Recorder>>();
        reuse_during_read::<stm_backends::v32::model::Norec<Recorder>>();
    }
    reuse_during_read::<Dctl<Recorder>>();
    reuse_during_read::<Dcotl<Recorder>>();
    reuse_during_read::<TwoPlsf<Recorder>>();
    reuse_during_read::<Multiverse<Recorder>>();
    #[cfg(feature = "version32")]
    {
        reuse_during_read::<stm_backends::v32::model::Dctl<Recorder>>();
        reuse_during_read::<stm_backends::v32::model::Dcotl<Recorder>>();
        reuse_during_read::<stm_backends::v32::model::TwoPlsf<Recorder>>();
        reuse_during_read::<stm_backends::v32::model::Multiverse<Recorder>>();
    }
}

#[test]
fn two_plsf_root_reader_prevents_reuse_until_it_finishes() {
    use stm_spi::SegmentedStore;
    type B = Observed<TwoPlsf<Recorder>>;
    let mut state = State::new::<B>();
    let mut db = Db::<B>::try_new([0; 14], 1, state.budget).unwrap();
    let policy = Policy::max_attempts(1).unwrap();
    let mut manager = Manager::new(policy).unwrap();
    let case = cases().into_iter().find(|c| c.0 == "sum-pop").unwrap();
    assert!(setup(case, &db, &mut state, &mut manager).is_none());
    let mut scratch = B::scratch::<3, 0>();
    let mut reader = db.begin(&mut scratch).unwrap();
    assert_eq!(reader.read(0), Ok(6));
    let mut cx = Context::new();
    let (blocked, events) = capture(|| request(false, || call(&db, &mut cx, Op::Pop, policy)));
    assert_eq!((blocked.attempts, blocked.conflicts), (1, 1));
    assert_eq!(
        blocked.result,
        Err(SegmentedError::Stm(Error::RetryLimit {
            last: ConflictReason::WriteLock
        }))
    );
    assert!(events.contains(&Event::Wrote(Ok(()))));
    assert!(events.contains(&Event::Atomic(Step::Store64(1))));
    assert_eq!(snapshot(&db), state.image());
    assert_eq!(reader.read(21), Ok(5));
    reader.commit().unwrap();
    for op in [Op::Pop, Op::Push(record(80))] {
        let r = call(&db, &mut cx, op, policy);
        assert_eq!(
            (r.result, r.attempts, r.conflicts),
            (state.apply(op, db.owner_id()), 1, 0)
        );
        assert_eq!(snapshot(&db), state.image());
    }
    let mut reader = db.begin(&mut scratch).unwrap();
    assert_eq!(reader.read(0), Ok(10));
    reader.commit().unwrap();
    // All participant, announcement and cell lock words must now be clear.
    db.rebase().unwrap();
    assert_eq!(snapshot(&db), state.image());
}

#[test]
fn same_tick_inspector_conflicts_then_observes_every_new_cell() {
    use Event::*;
    fn run<B: SegmentedBackend>() {
        let case = cases().into_iter().find(|c| c.0 == "inspect").unwrap();
        let mut state = State::new::<Observed<B>>();
        let db = Db::<Observed<B>>::try_new([0; 14], 1, state.budget).unwrap();
        let mut manager = Manager::new(Policy::max_attempts(1).unwrap()).unwrap();
        let ready = setup(case, &db, &mut state, &mut manager).unwrap();
        let before = snapshot(&db);
        assert_eq!(before, state.image());
        let mut scratch = B::scratch::<6, 0>();
        let (published, events) = capture(|| request(false, || ready.publish(&mut manager)));
        assert_eq!((published.attempts, published.conflicts), (1, 0));
        published.result.unwrap();
        state.publish();
        // No extra probe between publishing and the two attempts of the
        // same inspector. Only its own first conflict advances the clock.
        let mut read = || capture(|| request(false, || inspect(&db, &mut scratch)));
        let (first, rejected) = read();
        assert_eq!((first.attempts, first.conflicts), (1, 1));
        assert_eq!(
            first.result,
            Err(SegmentedError::Stm(Error::RetryLimit {
                last: ConflictReason::Read
            }))
        );
        assert!(rejected.contains(&ReadOut(Err(Fault::Conflict(ConflictReason::Read)))));
        assert_eq!(rejected.last(), Some(&Aborted));
        let trace: Vec<_> = events
            .into_iter()
            .map(|e| (0, e))
            .chain(rejected.into_iter().map(|e| (1, e)))
            .collect();
        assert_eq!(check::table(case, before, &trace), None);
        assert_eq!(history::failure(before, &trace, Some(state.image())), None);
        let (second, accepted) = read();
        assert_eq!(
            (second.result, second.attempts, second.conflicts),
            (Ok(Value::Word(2)), 1, 0)
        );
        let trace: Vec<_> = accepted.into_iter().map(|e| (1, e)).collect();
        assert_eq!(trace.last(), Some(&(1, Committed(Ok(())))));
        assert_eq!(check::table(case, state.image(), &trace), None);
        assert_eq!(history::failure(state.image(), &trace, None), None);
        assert_eq!(snapshot(&db), state.image());
    }
    run::<Dctl<Recorder>>();
    run::<Dcotl<Recorder>>();
}

impl<B: stm_spi::Rebase> stm_spi::Rebase for Observed<B> {
    fn rebase<const N: usize>(store: &mut B::Store<N>) -> Result<(), stm::RebaseError> {
        B::rebase(store)
    }
}

impl<B: stm_spi::SegmentedRebase> stm_spi::SegmentedRebase for Observed<B> {
    fn fixed_word<const N: usize>(store: &mut B::Store<N>, slot: usize) -> Option<u32> {
        B::fixed_word(store, slot)
    }

    fn check_segment(cells: &[B::Cell], prepared: bool) -> Result<(), stm::RebaseError> {
        B::check_segment(cells, prepared)
    }

    fn reset_segment(cells: &mut [B::Cell]) {
        B::reset_segment(cells)
    }
}

stm::stm_module! {
    pub mod guarded {
        pub layout Storage {
            markers: Fixed<2,u32>,
            nodes: SegmentedPool<1,1,u32,FreeList>,
        }
        pub transaction add(p:SegmentedPool<1,1,u32>, x:Var<u32>) -> u32 {
            let n=read(x);
            check(n>0);
            write(x,n+1);
            n+1
        }
        pub transaction get(p:SegmentedPool<1,1,u32>, x:Var<u32>) -> u32 {
            let n=read(x);
            if n==0 {retry();}
            n
        }
    }
}

#[test]
fn generated_segmented_pair_retries_and_read_only_dispatch_releases_the_table() {
    use crate::{observe::dispatch, ss_hints::race};
    use Hint::*;
    use guarded::*;
    fn check<B: stm_spi::SegmentedRebase>() {
        let mut db =
            Stm::<Observed<B>>::with_layout(stm_host::segmented(Storage::new([10, 20]))).unwrap();
        let mut cx = guarded::Context::<Observed<B>, 2, 1>::new();
        let add = || add::bind(&db, db.nodes(), db.markers().at(1).unwrap()).unwrap();
        let once = Policy::max_attempts(1).unwrap();
        let (report, recorded) = race(
            Event::Commit,
            2,
            || {
                READER.set(true);
                add().run(&mut cx, Policy::max_attempts(2).unwrap())
            },
            || {
                let mut peer = guarded::Context::<Observed<B>, 2, 1>::new();
                assert_eq!(request(false, || add().run(&mut peer, once)).result, Ok(21));
            },
        );
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Ok(22), 2, 1)
        );
        assert_eq!(recorded.hints, [Single, Pair, Commit].repeat(2));
        // The trace accesses only marker 1 and table generation 15.
        let image = |value| {
            let mut cells = [0; 16];
            cells[..2].copy_from_slice(&[10, value]);
            cells
        };
        recorded.check(image(20), image(21), image(22));

        let short = once.with_instruction_budget(add::K - 1);
        let ((failed, aborted), hints) =
            dispatch(|| capture(|| request(false, || add().run(&mut cx, short))));
        assert_eq!(failed.result, Err(SegmentedError::Stm(Error::Budget)));
        assert_eq!(hints, [Single, Pair]);
        assert!(aborted.ends_with(&[Event::Abort, Event::TableReleased(false), Event::Aborted]));
        let get = || get::bind(&db, db.nodes(), db.markers().at(1).unwrap()).unwrap();
        for fail in [true, false] {
            let ((report, events), hints) =
                dispatch(|| capture(|| request(fail, || get().run(&mut cx, once))));
            assert_eq!(hints, [Single, ReadOnly]);
            assert_eq!(
                report.result,
                if fail {
                    Err(SegmentedError::Stm(Error::RetryLimit {
                        last: ConflictReason::Validation,
                    }))
                } else {
                    Ok(22)
                }
            );
            assert!(events.contains(&Event::TableReleased(!fail)));
            let trace: Vec<_> = aborted
                .iter()
                .copied()
                .map(|e| (0, e))
                .chain(events.into_iter().map(|e| (1, e)))
                .collect();
            assert_eq!(history::failure(image(22), &trace, Some(image(22))), None);
        }
        // Exclusive maintenance also checks the owner's real table borrows.
        db.rebase().unwrap();
        assert_eq!(db.into_values().unwrap().markers, [10, 22]);
    }

    check::<SsStm<Recorder>>();
    #[cfg(feature = "version32")]
    check::<stm_backends::v32::model::SsStm<Recorder>>();
    #[cfg(feature = "version-groups")]
    {
        struct Siblings;
        impl stm_spi::VersionGroups for Siblings {
            const FIXED: &'static [(usize, usize)] = &[(1, 0)];
        }
        check::<<stm_backends::GroupedSsStm<Siblings> as stm_backends::model::FixedFixture>::Instrumented<Recorder>>();
    }
}
