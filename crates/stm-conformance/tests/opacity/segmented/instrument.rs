//! Record both the owner-side begin and the backend's attempt. The last
//! response is delayed until the provisional segment has been recovered
//! or installed and the actual table guard has been released.
use super::*;
use crate::observe::{Tx, emit};
use std::{cell::Cell, sync::mpsc, time::Duration};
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
        // try_read/try_write did not reach the backend.
        emit(Event::Began(Err(Fault::Conflict(ConflictReason::Begin))));
    }
    out
}

// Only the separate deterministic reader can retry. Its shared guard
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
    fn read(&mut self, s: usize) -> Result<u32, Fault> {
        self.0.read(s)
    }
    fn write(&mut self, s: usize, v: u32) -> Result<(), Fault> {
        self.0.write(s, v)
    }
    fn commit(self) -> Result<(), Fault> {
        emit(Event::Commit);
        let tx = self.0.0;
        let result = if FAIL.get() {
            tx.abort();
            Err(Fault::Conflict(ConflictReason::Validation))
        } else {
            tx.commit()
        };
        end(Event::Committed(result));
        result
    }
    fn abort(self) {
        emit(Event::Abort);
        self.0.0.abort();
        end(Event::Aborted);
    }
}

fn initialize<B: SegmentedBackend>() {
    let mut state = State::new::<Observed<B>>();
    let db = Db::<Observed<B>>::try_new([0; 13], 1, state.budget).unwrap();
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
    apply(&mut state, Op::Push(record(55))).unwrap();
    assert_eq!(apply(&mut state, Op::Sum(false)), Ok(Value::Word(100)));
}

#[test]
fn other_worker_can_recycle_while_initializing() {
    initialize::<Global<Recorder>>();
    initialize::<Tl2<Recorder>>();
    initialize::<Norec<Recorder>>();
}

fn reuse_during_read<B: SegmentedBackend>(global: bool) {
    use crate::observe::Gate;
    use Event::*;
    use stm_spi::SegmentedStore;
    let mut state = State::new::<Observed<B>>();
    let db = Db::<Observed<B>>::try_new([0; 13], 1, state.budget).unwrap();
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
    update(&mut state, Op::Push(record(60))).unwrap();
    let old = state.image();
    assert_eq!(old[0], 6);
    let mut shared = B::scratch::<0, 0>();
    let holder = global.then(|| db.begin(&mut shared).unwrap());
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
                assert!(global);
                assert_eq!(e, Began(Err(Fault::Conflict(ConflictReason::Begin))));
                break;
            }
            if e == Read(0) {
                root = true
            }
            if root && matches!(e, ReadOut(_)) {
                assert!(!global);
                assert_eq!(e, ReadOut(Ok(6)));
                break;
            }
        }
        // An active Global Lock reader would exclude the writer. Fail
        // its first begin instead, then stop it before its next lock CAS.
        if let Some(tx) = holder {
            gate.expect_retry();
            tx.abort();
        }
        assert_eq!(update(&mut state, Op::Pop), Ok(Value::Pair(record(60))));
        update(&mut state, Op::Push(record(80))).unwrap();
        let new = state.image();
        assert_eq!(new[0], 10);
        assert_eq!(new[20], 5);
        if !global {
            loop {
                let e = gate.next();
                first.push((0, e));
                if e.terminal() {
                    assert_eq!(e, Aborted);
                    break;
                }
            }
            assert!(
                first
                    .iter()
                    .any(|(_, e)| matches!(e, ReadOut(Err(Fault::Conflict(_)))))
            );
            gate.expect_retry();
        }
        assert_eq!(history::failure(old, &first, None), None);
        let mut retry = vec![(0, Begin)];
        loop {
            let e = gate.next();
            retry.push((0, e));
            if e.terminal() {
                assert_eq!(e, Committed(Ok(())));
                break;
            }
        }
        assert_eq!(history::failure(new, &retry, None), None);
        for (slot, expected) in [(0, 10), (20, 5), (18, 80), (14, 40)] {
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
    reuse_during_read::<Global<Recorder>>(true);
    reuse_during_read::<Tl2<Recorder>>(false);
    reuse_during_read::<Norec<Recorder>>(false);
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
