//! Observe a synchronous request on Probe without adding BranchWrites to Probe.
#[path = "../probe/mod.rs"]
mod probe;

use probe::Probe;
use std::cell::RefCell;
use stm::{Attempt, AttemptLog, Backend, BranchWrites, ConflictReason, Fault};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Begin,
    Read(usize, u32),
    Write(usize, u32),
    Save(usize, usize), // Capacity and actual length.
    Restore(usize),
    Select,
    Commit(Vec<usize>, usize),
    Abort(Vec<usize>, usize),
}

#[derive(Default)]
struct Trace {
    events: Vec<Event>,
    inject: Option<usize>,
}

thread_local! {
    static TRACE: RefCell<Trace> = RefCell::default();
}

pub fn capture<T>(request: impl FnOnce() -> T) -> (T, Vec<Event>) {
    run(None, request)
}

pub fn run<T>(inject: Option<usize>, request: impl FnOnce() -> T) -> (T, Vec<Event>) {
    TRACE.set(Trace {
        events: vec![],
        inject,
    });
    let result = request();
    (result, TRACE.take().events)
}

fn record(event: Event) -> bool {
    TRACE.with_borrow_mut(|t| {
        let inject = t.inject == Some(t.events.len());
        t.events.push(event);
        inject
    })
}

pub struct Logged;
pub struct Tx<'a, const N: usize, const R: usize, const W: usize>(probe::Tx<'a, N, R, W>);

impl Backend for Logged {
    const ID: &'static str = "logged-probe";
    type Store<const N: usize> = probe::Store<N>;
    type Scratch<const R: usize, const W: usize> = probe::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        Probe::<0>::init(initial)
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        Probe::<0>::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Probe::<0>::scratch()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        if record(Event::Begin) {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        Probe::<0>::begin(store, scratch).map(Tx)
    }
}

impl<const N: usize, const R: usize, const W: usize> Tx<'_, N, R, W> {
    fn reads(&self) -> Vec<usize> {
        self.0.scratch.log.reads().iter().map(|e| e.slot).collect()
    }
}

impl<const N: usize, const R: usize, const W: usize> AttemptLog for Tx<'_, N, R, W> {
    fn read_count(&self) -> usize {
        self.0.read_count()
    }
    fn write_count(&self) -> usize {
        self.0.write_count()
    }
}

impl<const N: usize, const R: usize, const W: usize> Attempt for Tx<'_, N, R, W> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let value = self.0.read(slot)?;
        if record(Event::Read(slot, value)) {
            return Err(Fault::Conflict(ConflictReason::Read));
        }
        Ok(value)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.0.write(slot, value)?;
        if record(Event::Write(slot, value)) {
            return Err(Fault::Conflict(ConflictReason::WriteLock));
        }
        Ok(())
    }

    fn commit(self) -> Result<(), Fault> {
        if record(Event::Commit(self.reads(), self.write_count())) {
            self.0.abort();
            return Err(Fault::Conflict(ConflictReason::Validation));
        }
        self.0.commit()
    }

    fn abort(self) {
        record(Event::Abort(self.reads(), self.write_count()));
        self.0.abort();
    }
}

impl<const N: usize, const R: usize, const W: usize> BranchWrites for Tx<'_, N, R, W> {
    fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
        let n = self.0.scratch.log.save_writes(dst)?;
        if record(Event::Save(dst.len(), n)) {
            return Some(dst.len() + 1);
        }
        Some(n)
    }

    fn restore_writes(&mut self, saved: &[u32]) -> bool {
        !record(Event::Restore(saved.len())) && self.0.scratch.log.restore_writes(saved)
    }

    fn select_branch(&mut self) {
        record(Event::Select);
    }
}
