//! A scriptable SPI backend for generated code. Requests run synchronously on
//! one test thread. The generated API deliberately hides the store and scratch.
use super::{Action, Case, Event, History, Request, Script, Trace, paths};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use stm::{Attempt, Backend, Error, Fault, Policy};
use stm_reference::Outcome;
use stm_spi::{Log, Read};
use stm_workloads::explicit::bank;

thread_local! {
    static SCRIPT: RefCell<Script> = const { RefCell::new(Script::new()) };
    static ATTEMPTS: RefCell<Vec<History>> = const { RefCell::new(Vec::new()) };
}

fn injection() -> Result<Option<u32>, Fault> {
    let key =
        ATTEMPTS.with_borrow(|attempts| (attempts.len(), attempts.last().unwrap().events.len()));
    SCRIPT.with_borrow(|script| match script.get(&key) {
        Some(Action::Conflict(reason)) => Err(Fault::Conflict(*reason)),
        Some(Action::Read(value)) => Ok(Some(*value)),
        None => Ok(None),
    })
}

fn record(event: Event) {
    ATTEMPTS.with_borrow_mut(|attempts| attempts.last_mut().unwrap().events.push(event));
}

pub(super) struct Mock;
pub(super) struct Store<const N: usize> {
    cells: [AtomicU32; N],
    busy: AtomicBool,
}
pub(super) struct Tx<'a, const N: usize, const R: usize, const W: usize> {
    store: &'a Store<N>,
    log: &'a mut Log<R, W>,
}

impl Backend for Mock {
    const ID: &'static str = "differential";
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Log<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W>;
    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(AtomicU32::new),
            busy: AtomicBool::new(false),
        }
    }
    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        assert!(!store.busy.into_inner());
        store.cells.map(AtomicU32::into_inner)
    }
    fn scratch<const R: usize, const W: usize>() -> Log<R, W> {
        Log::new()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        log: &'a mut Log<R, W>,
    ) -> Result<Tx<'a, N, R, W>, Fault> {
        ATTEMPTS.with_borrow_mut(|attempts| attempts.push(History::default()));
        let result = injection().and_then(|_| {
            store
                .busy
                .compare_exchange(false, true, SeqCst, SeqCst)
                .map_err(|_| Fault::Conflict(stm::ConflictReason::Begin))?;
            Ok(Tx { store, log })
        });
        record(Event::Begin(
            result.as_ref().map(|_| ()).map_err(|&fault| fault),
        ));
        result
    }
}

impl<const N: usize, const R: usize, const W: usize> Tx<'_, N, R, W> {
    fn finish(&self, event: Event) {
        ATTEMPTS.with_borrow_mut(|attempts| {
            let history = attempts.last_mut().unwrap();
            history.reads = self.log.reads().iter().map(|e| (e.slot, e.value)).collect();
            history.writes = self
                .log
                .writes()
                .iter()
                .map(|e| (e.slot, e.value))
                .collect();
            history.events.push(event);
        });
    }
}

impl<const N: usize, const R: usize, const W: usize> Drop for Tx<'_, N, R, W> {
    fn drop(&mut self) {
        self.log.reset();
        self.store.busy.store(false, SeqCst);
    }
}

impl<const N: usize, const R: usize, const W: usize> Attempt for Tx<'_, N, R, W> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let result = injection().and_then(|response| {
            let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
            match self.log.read(slot)? {
                Read::Pending(value) => Ok(value),
                Read::Shared(shared) => {
                    shared.record(response.unwrap_or_else(|| cell.load(SeqCst)), ())
                }
            }
        });
        record(Event::Read(slot, result));
        result
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        let result = injection().and_then(|_| {
            self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
            self.log.write(slot, value, ())
        });
        record(Event::Write(slot, value, result));
        result
    }
    fn abort(self) {
        self.finish(Event::Abort(None));
    }
    fn commit(self) -> Result<(), Fault> {
        let result = injection().map(|_| ());
        self.finish(Event::Commit(result));
        result?;
        for entry in self.log.writes() {
            self.store.cells[entry.slot].store(entry.value, SeqCst);
        }
        Ok(())
    }
}

pub(super) fn fault(error: Error) -> Fault {
    match error {
        Error::RetryLimit { last } => Fault::Conflict(last),
        Error::Aborted(code) => Fault::Aborted(code),
        Error::WouldBlock => Fault::WouldBlock,
        Error::ReadFull => Fault::ReadFull,
        Error::WriteFull => Fault::WriteFull,
        Error::Arithmetic => Fault::Arithmetic,
        Error::Budget => Fault::Budget,
        Error::VersionExhausted => Fault::VersionExhausted,
        Error::WriterIdExhausted => Fault::WriterIdExhausted,
        Error::InvalidRef => Fault::InvalidRef,
        Error::GenerationExhausted => Fault::GenerationExhausted,
        Error::OutOfBounds => Fault::OutOfBounds,
        Error::InvalidMaxAttempts | Error::ForeignStore => {
            panic!("unexpected input error {error:?}")
        }
    }
}

pub(super) fn execute<const R: usize, const W: usize>(case: &Case) -> Trace {
    capture(case, |policy| run::<Mock, R, W>(case, policy))
}

pub(super) fn compare<B: Backend, const R: usize, const W: usize>(case: &Case, reference: &Trace) {
    let actual = capture(case, |policy| run::<B, R, W>(case, policy));
    assert_eq!(
        (&actual.outcome, actual.cells),
        (&reference.outcome, reference.cells),
        "{} R={R} W={W} {case:?}",
        B::ID,
    );
}

fn run<B: Backend, const R: usize, const W: usize>(
    case: &Case,
    policy: Policy,
) -> (stm::Report<u32>, [u32; super::N]) {
    if let Request::Probe(i, n, j) = case.request {
        let store =
            paths::Stm::<B>::with_layout(paths::Layout::fixed::<u32, _>(case.initial)).unwrap();
        let mut cx = paths::Context::<B, R, W>::new();
        let call = paths::probe::bind(
            &store,
            store.values().at(i).unwrap(),
            n,
            store.values().at(j).unwrap(),
        )
        .unwrap();
        (call.run(&mut cx, policy), store.into_values())
    } else {
        let store =
            bank::Stm::<B>::with_layout(bank::Layout::fixed::<u32, _>(case.initial)).unwrap();
        let mut cx = bank::Context::<B, R, W>::new();
        let slot = |i| store.values().at(i).unwrap();
        let report = match case.request {
            Request::Increment(i) => bank::increment::bind(&store, slot(i))
                .unwrap()
                .run(&mut cx, policy),
            Request::Read8(slots) => {
                let [a, b, c, d, e, f, g, h] = slots.map(slot);
                bank::read8::bind(&store, a, b, c, d, e, f, g, h)
                    .unwrap()
                    .run(&mut cx, policy)
            }
            Request::Transfer(i, j, n) => bank::transfer::bind(&store, slot(i), slot(j), n)
                .unwrap()
                .run(&mut cx, policy),
            Request::Probe(..) => unreachable!(),
        };
        (report, store.into_values())
    }
}

pub(super) fn capture<const S: usize, T>(
    case: &Case<S, impl std::fmt::Debug>,
    run: impl FnOnce(Policy) -> (stm::Report<T>, [u32; S]),
) -> Trace<S, T> {
    SCRIPT.set(case.script.clone());
    ATTEMPTS.set(Vec::new());
    let policy = Policy::max_attempts(case.limit)
        .unwrap()
        .with_instruction_budget(case.budget);
    let (report, cells) = run(policy);
    let outcome = Outcome {
        result: report.result.map_err(fault),
        attempts: report.attempts,
        conflicts: report.conflicts,
    };
    let mut attempts = ATTEMPTS.take();
    // SPI abort has no argument. A failed operation supplies the cause, and
    // a terminal DSL failure is visible only through the public report.
    let count = attempts.len();
    for (i, history) in attempts.iter_mut().enumerate() {
        if let Some((Event::Abort(reason), preceding)) = history.events.split_last_mut() {
            *reason = match preceding.last() {
                Some(Event::Read(_, Err(f)) | Event::Write(_, _, Err(f))) => Some(*f),
                _ if i + 1 == count => outcome.result.as_ref().err().copied(),
                _ => None,
            };
        }
    }
    Trace {
        attempts,
        outcome,
        cells,
    }
}
