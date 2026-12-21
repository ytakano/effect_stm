//! Compare the measured programs with the original explicit declarations.
//! Record the physical accesses, including writes discarded on abort.
use super::*;
use std::cell::RefCell;
use stm::{Attempt, Error, Fault};
use stm_workloads::explicit as old;

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Begin,
    Read(usize, u32),
    Write(usize, u32),
    Abort,
    Commit,
}

thread_local! {
    static TRACE: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

struct Recorder;
struct Logged<T>(T);
impl Backend for Recorder {
    const ID: &'static str = "migration";
    type Store<const L: usize> = <GlobalLock as Backend>::Store<L>;
    type Scratch<const R: usize, const W: usize> = <GlobalLock as Backend>::Scratch<R, W>;
    type Tx<'a, const L: usize, const R: usize, const W: usize> =
        Logged<<GlobalLock as Backend>::Tx<'a, L, R, W>>;

    fn init<const L: usize>(values: [u32; L]) -> Self::Store<L> {
        GlobalLock::init(values)
    }
    fn into_values<const L: usize>(store: Self::Store<L>) -> [u32; L] {
        GlobalLock::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        GlobalLock::scratch()
    }
    fn begin<'a, const L: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<L>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, L, R, W>, Fault> {
        // Give both APIs one deterministic conflict per request.
        TRACE.with_borrow_mut(|events| {
            events.push(Event::Begin);
            if events.len() == 1 {
                return Err(Fault::Conflict(ConflictReason::Begin));
            }
            GlobalLock::begin(store, scratch).map(Logged)
        })
    }
}

impl<T: Attempt> Attempt for Logged<T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let value = self.0.read(slot)?;
        TRACE.with_borrow_mut(|events| events.push(Event::Read(slot, value)));
        Ok(value)
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        TRACE.with_borrow_mut(|events| events.push(Event::Write(slot, value)));
        self.0.write(slot, value)
    }
    fn abort(self) {
        TRACE.with_borrow_mut(|events| events.push(Event::Abort));
        self.0.abort();
    }
    fn commit(self) -> Result<(), Fault> {
        TRACE.with_borrow_mut(|events| events.push(Event::Commit));
        self.0.commit()
    }
}

fn compare(before: stm::Report<u32>, run: impl FnOnce() -> stm::containers::Report<u32>) {
    let trace = TRACE.take();
    let after = run();
    assert_eq!(trace, TRACE.take());
    assert_eq!((before.attempts, before.conflicts), (2, 1));
    assert_eq!((after.attempts, after.conflicts), (2, 1));
    let expected = before.result.map_err(|e| {
        Failure::Stm(match e {
            Error::WouldBlock => Fault::WouldBlock,
            Error::Aborted(code) => Fault::Aborted(code),
            Error::Arithmetic => Fault::Arithmetic,
            other => panic!("unexpected baseline failure {other:?}"),
        })
    });
    assert_eq!(after.result, expected);
}

macro_rules! compare_call {
    (bank, $tx:ident, $legacy:expr, $current:expr) => {
        compare_call!(R, bank, $tx, $legacy, $current)
    };
    ($m:ident, $tx:ident, $legacy:expr, $current:expr) => {
        compare_call!(EXTENDED_R, $m, $tx, $legacy, $current)
    };
    ($cap:ident, $m:ident, $tx:ident, $legacy:expr, $current:expr) => {{
        use old::$m::$tx as baseline;
        use $m::$tx as shared;
        assert_eq!(shared::READ_BOUND, baseline::READ_BOUND);
        assert_eq!(shared::WRITE_BOUND, baseline::WRITE_BOUND);
        assert_ne!(shared::PROGRAM_HASH, baseline::PROGRAM_HASH);
        let policy = Policy::max_attempts(2).unwrap();
        compare(
            ($legacy)
                .unwrap()
                .run(&mut old::$m::Context::<_, $cap, W>::new(), policy),
            || {
                ($current).unwrap().run_metered(
                    &mut $m::Context::<_, $cap, W>::new(),
                    policy.with_instruction_budget(shared::K),
                )
            },
        );
    }};
}

#[test]
fn bank_old_and_shared_preserve_access_order_and_rollback() {
    let mut initial = [100u32; N];
    initial[N - 1] = u32::MAX;
    let db = bank::Stm::<Recorder>::init(initial).unwrap();
    let legacy =
        old::bank::Stm::<Recorder>::with_layout(old::bank::Layout::fixed(initial)).unwrap();
    let var = |i| legacy.values().at(i).unwrap();
    compare_call!(
        bank,
        read8,
        old::bank::read8::bind(
            &legacy,
            var(1),
            var(9),
            var(5),
            var(8),
            var(1),
            var(4),
            var(6),
            var(7)
        ),
        bank::read8::bind(&db, 1, 9, 5, 8, 1, 4, 6, 7)
    );
    for (to, amount) in [(0, 1), (1, 101), (N - 1, 1), (1, 50)] {
        compare_call!(
            bank,
            transfer,
            old::bank::transfer::bind(&legacy, var(0), var(to), amount),
            bank::transfer::bind(&db, 0, to as u32, amount)
        );
    }
    compare_call!(
        bank,
        increment,
        old::bank::increment::bind(&legacy, var(0)),
        bank::increment::bind(&db, 0)
    );
    assert_eq!(legacy.into_values(), db.into_image());
}

#[test]
fn logical_indices_cover_the_last_bit_and_last_window() {
    let initial = std::array::from_fn::<_, N, _>(|i| i as u32);
    let legacy =
        old::bits::Stm::<Recorder>::with_layout(old::bits::Layout::fixed(initial)).unwrap();
    let db = bits::Stm::<Recorder>::init(initial).unwrap();
    compare_call!(
        bits,
        bit_flip,
        old::bits::bit_flip::bind(&legacy, legacy.values().at(0).unwrap(), 31),
        bits::bit_flip::bind(&db, 0, 31)
    );
    assert_eq!(legacy.into_values(), db.into_image());
    let legacy =
        old::loops::Stm::<Recorder>::with_layout(old::loops::Layout::fixed(initial)).unwrap();
    let db = loops::Stm::<Recorder>::init(initial).unwrap();
    compare_call!(
        loops,
        sum8,
        old::loops::sum8::bind(&legacy, legacy.values().slice(N - 8).unwrap()),
        loops::sum8::bind(&db, (N - 8) as u32)
    );
    assert_eq!(legacy.into_values(), db.into_image());
}

#[test]
fn ring_wrap_and_empty_preserve_would_block() {
    let mut initial = [0; N];
    initial[HEAD] = 255;
    initial[TAIL] = 255;
    let legacy =
        old::ring::Stm::<Recorder>::with_layout(old::ring::Layout::fixed(initial)).unwrap();
    let db = ring::Stm::<Recorder>::init(initial).unwrap();
    let queue = || legacy.values().slice(0).unwrap();
    let head = || legacy.values().at(HEAD).unwrap();
    let tail = || legacy.values().at(TAIL).unwrap();
    compare_call!(
        ring,
        dequeue,
        old::ring::dequeue::bind(&legacy, queue(), head(), tail()),
        ring::dequeue::bind(&db)
    );
    compare_call!(
        ring,
        enqueue,
        old::ring::enqueue::bind(&legacy, queue(), head(), tail(), 1),
        ring::enqueue::bind(&db, 1)
    );
    compare_call!(
        ring,
        dequeue,
        old::ring::dequeue::bind(&legacy, queue(), head(), tail()),
        ring::dequeue::bind(&db)
    );
    assert_eq!(legacy.into_values(), db.into_image());
}

#[test]
fn list_preserves_field_accesses_and_eight_node_limit() {
    for len in [0, 1, 8, 9] {
        let mut initial = [0; N];
        initial[0] = u32::from(len > 0);
        for i in 0..len {
            initial[2 * i + 1] = (i + 1) as u32;
            if i + 1 < len {
                initial[2 * i + 2] = (i + 2) as u32;
            }
        }
        let db = nodes::Stm::<Recorder>::init(initial).unwrap();
        let legacy = old::nodes::Stm::<Recorder>::with_layout(old::nodes::List {
            nodes: old::nodes::ArenaInit {
                root: initial[0].checked_sub(1),
                nodes: std::array::from_fn(|i| old::nodes::ListNodeInit {
                    value: initial[2 * i + 1],
                    next: initial[2 * i + 2].checked_sub(1),
                }),
            },
        })
        .unwrap();
        for key in [8, 9] {
            compare_call!(
                nodes,
                contains8,
                old::nodes::contains8::bind(&legacy, legacy.nodes(), key),
                nodes::contains8::bind(&db, key)
            );
        }
        compare_call!(
            nodes,
            swap_front,
            old::nodes::swap_front::bind(&legacy, legacy.nodes()),
            nodes::swap_front::bind(&db)
        );
        let state = legacy.into_values().nodes;
        initial[0] = state.root.map_or(0, |i| i + 1);
        for (i, node) in state.nodes.into_iter().enumerate() {
            initial[2 * i + 1] = node.value;
            initial[2 * i + 2] = node.next.map_or(0, |j| j + 1);
        }
        assert_eq!(initial, db.into_image());
    }
}
