//! One executing worker at a time. A permit covers consecutive events
//! from that worker, ending early at a terminal response. Each atomic
//! access still produces its own event. Disconnecting releases the worker
//! even during guard cleanup.

use super::history::Event;
use std::{
    cell::RefCell,
    marker::PhantomData,
    sync::mpsc::{self, Receiver, Sender},
    time::Duration,
};
use stm::{Attempt, Backend, Fault};
use stm_backends::model::{Observer, Step};

pub struct Gate {
    resume: Sender<usize>,
    events: Receiver<Vec<Event>>,
}

pub struct Port {
    resume: Receiver<usize>,
    events: Sender<Vec<Event>>,
    limit: usize,
    pending: Vec<Event>,
}

// Record generated dispatch separately from the logical history. A hint
// must still look like an ordinary read, write or commit to the checker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Hint {
    Single,
    Pair,
    Commit,
    ReadOnly,
}

pub(super) fn dispatch<T>(run: impl FnOnce() -> T) -> (T, Vec<Hint>) {
    assert!(HINTS.replace(Some(Vec::new())).is_none());
    (run(), HINTS.take().unwrap())
}

pub(super) fn hint(hint: Hint) {
    HINTS.with_borrow_mut(|list| {
        if let Some(list) = list {
            list.push(hint);
        }
    });
}

thread_local! {
    static HINTS: RefCell<Option<Vec<Hint>>> = const { RefCell::new(None) };
    static PORT: RefCell<Option<Port>> = const { RefCell::new(None) };
}

impl Gate {
    pub fn new() -> (Gate, Port) {
        let (go, resume) = mpsc::channel();
        let (send, events) = mpsc::channel();
        (
            Gate { resume: go, events },
            Port {
                resume,
                events: send,
                limit: 0,
                pending: Vec::new(),
            },
        )
    }

    pub fn next(&self) -> Event {
        self.batch(1).pop().unwrap()
    }

    // A terminal event releases the worker without waiting for a permit.
    // In single-step mode the next attempt therefore stops at Begin by itself.
    pub fn expect_retry(&self) {
        let events = self
            .events
            .recv_timeout(Duration::from_secs(10))
            .expect("no retry");
        assert_eq!(events, [Event::Begin]);
    }

    pub fn batch(&self, limit: usize) -> Vec<Event> {
        assert!(limit > 0);
        self.resume.send(limit).unwrap();
        self.events
            .recv_timeout(Duration::from_secs(10))
            .expect("worker did not reach next step")
    }
}

impl Port {
    pub fn run<T>(mut self, f: impl FnOnce() -> T) -> T {
        let Ok(limit) = self.resume.recv() else {
            return f();
        };
        self.limit = limit;
        PORT.set(Some(self));
        let result = f();
        PORT.take();
        result
    }
}

pub(super) fn emit(event: Event) {
    PORT.with_borrow_mut(|slot| {
        let Some(port) = slot else { return };
        port.pending.push(event);
        if !event.terminal() && port.pending.len() < port.limit {
            return;
        }
        if port.events.send(std::mem::take(&mut port.pending)).is_err() {
            *slot = None;
        } else if !event.terminal() {
            match port.resume.recv() {
                Ok(limit) => port.limit = limit,
                Err(_) => *slot = None,
            }
        }
    });
}

pub struct Recorder;

impl Observer for Recorder {
    fn step(step: Step) {
        emit(Event::Atomic(step));
    }
}

pub struct Observed<B>(PhantomData<B>);
pub struct Tx<T>(pub(super) T);

#[path = "branches.rs"]
mod branches;

impl<B: Backend> Backend for Observed<B> {
    const ID: &'static str = B::ID;
    const PREFETCH_READS: bool = B::PREFETCH_READS;
    const READ_ONLY_HINT: bool = B::READ_ONLY_HINT;
    const SINGLE_WORD_HINT: bool = B::SINGLE_WORD_HINT;
    const RETRY_BACKOFF: bool = B::RETRY_BACKOFF;
    fn record_attempt<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
        outcome: stm::spi::AttemptOutcome,
    ) {
        B::record_attempt(scratch, outcome);
    }
    fn retry_backoff<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
        reason: stm::ConflictReason,
        conflicts: u32,
    ) {
        B::retry_backoff(scratch, reason, conflicts);
    }
    fn last_conflict_slot<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<usize> {
        B::last_conflict_slot(scratch)
    }

    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<B::Tx<'a, N, R, W>>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        B::init(initial)
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        B::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        B::scratch()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        emit(Event::Begin);
        let result = B::begin(store, scratch);
        emit(Event::Began(result.as_ref().map(|_| ()).map_err(|e| *e)));
        result.map(Tx)
    }
}

impl<T: Attempt> Attempt for Tx<T> {
    fn begin_read_only(&mut self, elide_log: bool) {
        self.0.begin_read_only(elide_log);
    }

    fn prefetch_reads(&mut self, slots: &[usize]) {
        emit(Event::Prefetch);
        self.0.prefetch_reads(slots);
        emit(Event::Prefetched);
    }

    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.observe_read(slot, |tx| tx.read(slot))
    }

    fn read_single(&mut self, slot: usize) -> Result<u32, Fault> {
        hint(Hint::Single);
        self.observe_read(slot, |tx| tx.read_single(slot))
    }

    fn read_prefix_len(&self) -> usize {
        self.0.read_prefix_len()
    }

    fn read_revisit_next(&mut self, slot: usize, cursor: &mut usize) -> Result<u32, Fault> {
        self.observe_read(slot, |tx| tx.read_revisit_next(slot, cursor))
    }

    fn read_revisit_at(
        &mut self,
        slot: usize,
        cursor: &mut usize,
        last: &mut usize,
    ) -> Result<u32, Fault> {
        self.observe_read(slot, |tx| tx.read_revisit_at(slot, cursor, last))
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.observe_write(slot, value, |tx| tx.write(slot, value))
    }

    fn write_after_single(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        hint(Hint::Pair);
        self.observe_write(slot, value, |tx| tx.write_after_single(slot, value))
    }

    fn write_revisit(&mut self, slot: usize, value: u32, position: usize) -> Result<(), Fault> {
        self.observe_write(slot, value, |tx| tx.write_revisit(slot, value, position))
    }

    fn commit(self) -> Result<(), Fault> {
        hint(Hint::Commit);
        self.observe_commit(T::commit)
    }

    fn commit_read_only(self) -> Result<(), Fault> {
        hint(Hint::ReadOnly);
        self.observe_commit(T::commit_read_only)
    }

    fn abort(self) {
        emit(Event::Abort);
        self.0.abort();
        emit(Event::Aborted);
    }
}

impl<T> Tx<T> {
    fn observe_read(
        &mut self,
        slot: usize,
        read: impl FnOnce(&mut T) -> Result<u32, Fault>,
    ) -> Result<u32, Fault> {
        emit(Event::Read(slot));
        let result = read(&mut self.0);
        emit(Event::ReadOut(result));
        result
    }

    fn observe_write(
        &mut self,
        slot: usize,
        value: u32,
        write: impl FnOnce(&mut T) -> Result<(), Fault>,
    ) -> Result<(), Fault> {
        emit(Event::Write(slot, value));
        let result = write(&mut self.0);
        emit(Event::Wrote(result));
        result
    }

    fn observe_commit(self, commit: impl FnOnce(T) -> Result<(), Fault>) -> Result<(), Fault> {
        emit(Event::Commit);
        let result = commit(self.0);
        emit(Event::Committed(result));
        result
    }
}

/// Record one unscheduled request on the current thread, with no other
/// worker admitted. The ordinary observer flushes at its terminal response.
pub(super) fn capture<T>(request: impl FnOnce() -> T) -> (T, Vec<Event>) {
    let (gate, mut port) = Gate::new();
    port.limit = usize::MAX;
    assert!(PORT.replace(Some(port)).is_none());
    let result = request();
    assert!(PORT.take().unwrap().pending.is_empty());
    let events = gate.events.try_recv().unwrap();
    assert!(gate.events.try_recv().is_err());
    (result, events)
}
