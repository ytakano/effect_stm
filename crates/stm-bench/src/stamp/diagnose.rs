//! One full diagnostic round on TL2. Its instrumented attempts are never
//! dispatched by the comparison schedule. Inspect live log lengths in O(1).
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use stm::{Attempt, AttemptLog, Backend, Fault};
use stm_backends::Tl2;
use stm_bench_clock::raw_ns;

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
#[repr(align(128))]
pub(super) struct Stats {
    pub attempts: u64,
    pub attempt_ns: u64,
    reads: u64,
    writes: u64,
    max_reads: usize,
    max_writes: usize,
    pub invalid: bool,
}
thread_local! {static LOG:Cell<Stats>=Cell::default();}
pub(super) fn take() -> Stats {
    LOG.take()
}

fn account(start: u64, r: usize, w: usize) {
    let end = raw_ns();
    let mut s = LOG.get();
    s.invalid |= start == 0 || end < start;
    s.attempts += 1;
    s.attempt_ns = s.attempt_ns.saturating_add(end.saturating_sub(start));
    s.reads += r as u64;
    s.writes += w as u64;
    s.max_reads = s.max_reads.max(r);
    s.max_writes = s.max_writes.max(w);
    LOG.set(s);
}

pub(super) struct Instrumented;
pub(super) struct Timed<T>(T, u64);
impl Backend for Instrumented {
    const ID: &'static str = "stamp-tl2-diagnostic";
    type Store<const N: usize> = <Tl2 as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = <Tl2 as Backend>::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Timed<<Tl2 as Backend>::Tx<'a, N, R, W>>;
    fn init<const N: usize>(values: [u32; N]) -> Self::Store<N> {
        Tl2::init(values)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        Tl2::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Tl2::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        let start = raw_ns();
        Tl2::begin(store, cx)
            .map(|t| Timed(t, start))
            .inspect_err(|_| account(start, 0, 0))
    }
}
impl<T: AttemptLog> Attempt for Timed<T> {
    fn read(&mut self, i: usize) -> Result<u32, Fault> {
        self.0.read(i)
    }
    fn write(&mut self, i: usize, v: u32) -> Result<(), Fault> {
        self.0.write(i, v)
    }
    fn commit(self) -> Result<(), Fault> {
        let (r, w) = (self.0.read_count(), self.0.write_count());
        let result = self.0.commit();
        account(self.1, r, w);
        result
    }
    fn abort(self) {
        let (r, w) = (self.0.read_count(), self.0.write_count());
        self.0.abort();
        account(self.1, r, w);
    }
}
