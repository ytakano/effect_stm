//! Replay a single preemption at each observed boundary. Only one worker
//! runs at a time. The peer may finish or return Pending before switching back.
use super::{Actor, Event, Trace};
use std::{cell::RefCell, marker::PhantomData, sync::mpsc, thread};
use stm_backends::model::{Observer, Step};
use stm_spi::{
    Attempt, AttemptLog, Backend, Fault, SegmentGuard, SegmentedBackend, WaitInterrupt, WaitPort,
};

struct Pause {
    at: usize,
    stopped: mpsc::Sender<()>,
    resume: mpsc::Receiver<()>,
}

struct Recording {
    actor: Actor,
    pause: Option<Pause>,
    trace: Trace,
}

thread_local! {
    static CURRENT: RefCell<Option<Recording>> = const { RefCell::new(None) };
    static IMAGE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn image() -> Vec<u32> {
    IMAGE.take()
}

fn emit(event: Event) {
    CURRENT.with_borrow_mut(|current| {
        let Some(record) = current else { return };
        record.trace.push((record.actor, event));
        if let Some(pause) = &record.pause
            && pause.at == record.trace.len()
        {
            // Disconnection releases either side during unwinding.
            let _ = pause.stopped.send(());
            let _ = pause.resume.recv();
        }
    });
}

fn run<T>(actor: Actor, pause: Option<Pause>, f: impl FnOnce() -> T) -> (T, Trace) {
    CURRENT.set(Some(Recording {
        actor,
        pause,
        trace: Vec::new(),
    }));
    let result = f();
    emit(Event::Done);
    (result, CURRENT.take().unwrap().trace)
}

pub(super) fn resume<T>(f: impl FnOnce() -> T) -> (T, Trace) {
    run(Actor::Take, None, f)
}

pub(super) fn split<A: Send, B>(
    actor: Actor,
    at: usize,
    first: impl FnOnce() -> A + Send,
    peer: impl FnOnce() -> B,
) -> (A, B, Trace) {
    thread::scope(|scope| {
        let (stopped, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let pause = Pause {
            at,
            stopped,
            resume,
        };
        let task = scope.spawn(move || run(actor, Some(pause), first));
        ready.recv().expect("schedule exceeds first trace");
        let (b, events) = run(actor.peer(), None, peer);
        release.send(()).unwrap();
        let (a, mut trace) = task.join().unwrap();
        trace.splice(at..at, events);
        (a, b, trace)
    })
}

pub(super) struct Recorder;
impl Observer for Recorder {
    fn step(step: Step) {
        emit(Event::Atomic(step));
    }
}

#[derive(Default)]
pub(super) struct Port(stm_spi::WaitStorage<1, 256>);
impl WaitPort<1> for Port {
    fn storage(&self) -> stm_spi::WaitStorageRef<'_> {
        emit(Event::Storage);
        self.0.as_ref()
    }
    fn register(&self, _: usize) {
        emit(Event::Register);
    }
    fn unregister(&self, _: usize) {
        emit(Event::Unregister);
    }
    fn wake(&self, _: usize) {
        emit(Event::Wake);
    }
    fn interruption(&self, _: usize) -> Option<WaitInterrupt> {
        emit(Event::Status);
        None
    }
}

pub(super) struct Observed<B>(PhantomData<B>);
pub(super) struct Tx<T>(T);

#[path = "../opacity/branches.rs"]
mod branches;

fn begin<T>(start: impl FnOnce() -> Result<T, Fault>) -> Result<Tx<T>, Fault> {
    emit(Event::Begin);
    let result = start();
    emit(Event::Began(result.as_ref().map(|_| ()).map_err(|e| *e)));
    result.map(Tx)
}

impl<B: Backend> Backend for Observed<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<B::Tx<'a, N, R, W>>;
    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        IMAGE.set(initial.to_vec());
        B::init(initial)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        let final_words = B::into_values(store);
        IMAGE.set(final_words.to_vec());
        final_words
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        B::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a B::Store<N>,
        scratch: &'a mut B::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        begin(|| B::begin(store, scratch))
    }
}

impl<B: SegmentedBackend> SegmentedBackend for Observed<B> {
    type Cell = B::Cell;
    fn init_cell(v: u32) -> Self::Cell {
        IMAGE.with_borrow_mut(|words| words.push(v));
        B::init_cell(v)
    }
    fn into_value(cell: Self::Cell) -> u32 {
        let word = B::into_value(cell);
        IMAGE.with_borrow_mut(|words| words.push(word));
        word
    }
    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<B::Cell>> =
        Tx<B::SegmentTx<'a, N, R, W, G>>;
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
        begin(|| B::begin_with_segments(store, scratch, guard))
    }
}

impl<T: AttemptLog> AttemptLog for Tx<T> {
    fn read_count(&self) -> usize {
        self.0.read_count()
    }
    fn write_count(&self) -> usize {
        self.0.write_count()
    }
    fn access(&self) -> Option<&(impl stm_spi::AttemptAccess + ?Sized)> {
        let log = self.0.access();
        assert!(log.is_some(), "a fixed backend failed to expose its log");
        emit(Event::Summary);
        log
    }
}

impl<T: Attempt> Attempt for Tx<T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        emit(Event::Read(slot));
        let result = self.0.read(slot);
        emit(Event::ReadOut(result));
        result
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        emit(Event::Write(slot, value));
        let result = self.0.write(slot, value);
        emit(Event::Wrote(result));
        result
    }
    fn commit(self) -> Result<(), Fault> {
        emit(Event::Commit);
        let result = self.0.commit();
        emit(Event::Committed(result));
        result
    }
    fn abort(self) {
        emit(Event::Abort);
        self.0.abort();
        emit(Event::Aborted);
    }
}
