//! G02-G04 for the segmented lowering. A contiguous logical image makes even
//! malformed metadata reproducible. Replay the typed list with real segments too.
use super::backends;
use super::{Action, Case, Definition, Event, History, Script, aot, model};
use std::{cell::RefCell, marker::PhantomData};
use stm::{
    Attempt, Backend, ConflictReason, Fault, FreeList, Policy, PoolOwner, SegmentedError,
    SegmentedPool, SegmentedReport,
};
use stm_backends::GlobalLock;
use stm_reference::{Input, Output, Scalar, SegmentedFailure, SegmentedOutcome};
use stm_spi::{BeginError, SegmentGuard, SegmentedBackend, SegmentedStore};

include!("../segmented/program.rs");

#[path = "float_nodes_segmented.rs"]
mod float_nodes_segmented;

const OWNER: usize = 47;

trait Image<const N: usize>: SegmentedStore {
    fn init(initial: [u32; N], published: usize) -> Self;
    fn recover(self, initial: [u32; N]) -> [u32; N];
}

struct Flat<const N: usize>(<GlobalLock as Backend>::Store<N>);

impl<const N: usize> Image<N> for Flat<N> {
    fn init(initial: [u32; N], _: usize) -> Self {
        Self(GlobalLock::init(initial))
    }
    fn recover(self, _: [u32; N]) -> [u32; N] {
        GlobalLock::into_values(self.0)
    }
}

impl<const N: usize> SegmentedStore for Flat<N> {
    type Backend = GlobalLock;
    type Tx<'a, const R: usize, const W: usize> = <GlobalLock as Backend>::Tx<'a, N, R, W>;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut <GlobalLock as Backend>::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        GlobalLock::begin(&self.0, scratch).map_err(BeginError::Fault)
    }
}

// Only the published prefix is materialized. Its length comes from the
// fixture, independently of the (possibly malformed) logical header.
struct Physical<B: SegmentedBackend> {
    fixed: B::Store<14>,
    segments: Vec<Vec<B::Cell>>,
}

struct Guard<'a, C>(&'a [Vec<C>]);
impl<C> SegmentGuard<C> for Guard<'_, C> {
    type Cell<'a>
        = &'a C
    where
        Self: 'a,
        C: 'a;
    fn cell(&self, offset: usize) -> Option<&C> {
        self.0.get(offset / 4)?.get(offset % 4)
    }
}

impl<B: SegmentedBackend> Image<22> for Physical<B> {
    fn init(initial: [u32; 22], published: usize) -> Self {
        assert!(published <= 2);
        Self {
            fixed: B::init(initial[..14].try_into().unwrap()),
            segments: initial[14..14 + 4 * published]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|words| words.iter().copied().map(B::init_cell).collect())
                .collect(),
        }
    }
    fn recover(self, mut initial: [u32; 22]) -> [u32; 22] {
        // Leave the reference image's inaccessible padding unchanged.
        initial[..14].copy_from_slice(&B::into_values(self.fixed));
        for (i, cell) in self.segments.into_iter().flatten().enumerate() {
            initial[14 + i] = B::into_value(cell);
        }
        initial
    }
}

impl<B: SegmentedBackend> SegmentedStore for Physical<B> {
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize>
        = B::SegmentTx<'a, 14, R, W, Guard<'a, B::Cell>>
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut B::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        B::begin_with_segments(&self.fixed, scratch, Guard(&self.segments))
            .map_err(BeginError::Fault)
    }
}

struct Fixture<'a, P, S> {
    store: S,
    pool: PhantomData<P>,
    base: usize,
    script: &'a Script,
    log: RefCell<Vec<History>>,
}

struct Recorded<'a, T> {
    tx: T,
    log: &'a RefCell<Vec<History>>,
    script: &'a Script,
}

fn inject(log: &RefCell<Vec<History>>, script: &Script) -> Result<(), Fault> {
    let history = log.borrow();
    let key = (history.len(), history.last().unwrap().events.len());
    match script.get(&key) {
        Some(Action::Conflict(reason)) => Err(Fault::Conflict(*reason)),
        _ => Ok(()),
    }
}

impl<T: Attempt> Attempt for Recorded<'_, T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let mut result = inject(self.log, self.script).and_then(|()| self.tx.read(slot));
        let mut log = self.log.borrow_mut();
        let attempt = log.len();
        let h = log.last_mut().unwrap();
        if result.is_ok()
            && !h.writes.contains_key(&slot)
            && let Some(Action::Read(v)) = self.script.get(&(attempt, h.events.len()))
        {
            result = Ok(*v);
        }
        if let Ok(v) = result
            && !h.writes.contains_key(&slot)
        {
            h.reads.insert(slot, v);
        }
        h.events.push(Event::Read(slot, result));
        result
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        let result = inject(self.log, self.script).and_then(|()| self.tx.write(slot, value));
        let mut log = self.log.borrow_mut();
        let h = log.last_mut().unwrap();
        if result.is_ok() {
            h.writes.insert(slot, value);
        }
        h.events.push(Event::Write(slot, value, result));
        result
    }
    fn abort(self) {
        self.tx.abort();
        self.log
            .borrow_mut()
            .last_mut()
            .unwrap()
            .events
            .push(Event::Abort(None));
    }
    fn commit(self) -> Result<(), Fault> {
        let result = match inject(self.log, self.script) {
            Ok(()) => self.tx.commit(),
            Err(e) => {
                self.tx.abort();
                Err(e)
            }
        };
        self.log
            .borrow_mut()
            .last_mut()
            .unwrap()
            .events
            .push(Event::Commit(result));
        result
    }
}

impl<P, S: SegmentedStore> SegmentedStore for Fixture<'_, P, S> {
    type Backend = S::Backend;
    type Tx<'a, const R: usize, const W: usize>
        = Recorded<'a, S::Tx<'a, R, W>>
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut <Self::Backend as Backend>::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        self.log.borrow_mut().push(History::default());
        let result = inject(&self.log, self.script).and_then(|()| {
            self.store.begin(scratch).map_err(|error| match error {
                BeginError::Fault(fault) => fault,
                BeginError::Poisoned => unreachable!(),
            })
        });
        self.log
            .borrow_mut()
            .last_mut()
            .unwrap()
            .events
            .push(Event::Begin(result.as_ref().map(|_| ()).map_err(|&e| e)));
        let mut tx = Recorded {
            tx: result.map_err(BeginError::Fault)?,
            log: &self.log,
            script: self.script,
        };
        // The fixtures keep an immutable table. Charge the actual SPI
        // generation read, including its fault and cleanup paths.
        if let Err(fault) = tx.read(self.base + 13) {
            tx.abort();
            return Err(BeginError::Fault(fault));
        }
        Ok(tx)
    }
}

impl<P, S: SegmentedStore> PoolOwner for Fixture<'_, P, S> {
    type Pool = P;
    fn owner_id(&self) -> usize {
        OWNER
    }
    fn header_base(&self) -> usize {
        self.base
    }
}

fn sweep<P, const N: usize, T>(
    d: Definition,
    initial: [u32; N],
    run: impl Fn(
        &Fixture<'_, P, Flat<N>>,
        &mut grow::Context<GlobalLock, 32, 32>,
        Policy,
    ) -> SegmentedReport<T>,
    encode: impl Fn(T) -> Output,
) {
    sweep_with::<_, N, _, _, _, 32, 32>(d, initial, 0, 0, grow::Context::new(), run, encode);
}

fn sweep_with<P, const N: usize, T, C, S: Image<N>, const R: usize, const W: usize>(
    d: Definition,
    initial: [u32; N],
    published: usize,
    worker: usize,
    mut cx: C,
    run: impl Fn(&Fixture<'_, P, S>, &mut C, Policy) -> SegmentedReport<T>,
    encode: impl Fn(T) -> Output,
) -> (u32, usize, usize) {
    let program = d.program();
    assert_eq!(d.metadata_mismatch, None);
    let Input::SegmentedPool { base, .. } = d.inputs[0] else {
        unreachable!()
    };
    let mut maxima = (0, 0, 0);
    let mut compare = |case: &Case<N, ()>| {
        let (expected, outcome, cells, steps) =
            model::segmented::<R, W, N>(program, &d.inputs, worker, case);
        let db = Fixture {
            store: S::init(initial, published),
            pool: PhantomData,
            base,
            script: &case.script,
            log: RefCell::default(),
        };
        let policy = Policy::max_attempts(case.limit)
            .unwrap()
            .with_instruction_budget(case.budget);
        let r = run(&db, &mut cx, policy);
        let result = r.result.map(&encode).map_err(|err| match err {
            SegmentedError::Stm(e) => SegmentedFailure::Fault(aot::fault(e)),
            SegmentedError::PoolExhausted { owner, required } => {
                SegmentedFailure::PoolExhausted { owner, required }
            }
            SegmentedError::Poisoned => unreachable!(),
        });
        let actual = SegmentedOutcome {
            result,
            attempts: r.attempts,
            conflicts: r.conflicts,
        };
        assert_eq!(actual, outcome, "{} {} {case:?}", S::Backend::ID, d.name);
        assert_eq!(
            db.store.recover(initial),
            cells,
            "{} {} {case:?}",
            S::Backend::ID,
            d.name
        );
        if actual.result.is_err() {
            assert_eq!(cells, initial);
        }
        let mut history = db.log.into_inner();
        assert_eq!(history.len(), steps.len());
        let terminal = actual.result.err().map(|e| match e {
            SegmentedFailure::Fault(f) => f,
            SegmentedFailure::PoolExhausted { .. } => Fault::WouldBlock,
        });
        for (h, &k) in history.iter_mut().zip(&steps) {
            maxima.0 = k.max(maxima.0);
            maxima.1 = h.reads.len().max(maxima.1);
            maxima.2 = h.writes.len().max(maxima.2);
            assert!(k <= d.k && k <= case.budget);
            assert!(h.reads.len() <= program.effects().read_bound() as usize);
            assert!(h.writes.len() <= program.effects().write_bound() as usize);
            if let Some((Event::Abort(reason), prev)) = h.events.split_last_mut() {
                *reason = match prev.last() {
                    Some(Event::Read(_, Err(f)) | Event::Write(_, _, Err(f))) => Some(*f),
                    _ => terminal,
                };
            }
        }
        assert_eq!(history, expected, "{} {} {case:?}", S::Backend::ID, d.name);
        history
    };
    let mut case = Case::new(initial, ());
    let baseline = compare(&case);
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        compare(&case);
    }
    case.budget = d.k;
    for (index, event) in baseline[0].events.iter().enumerate() {
        let reason = match event {
            Event::Begin(_) => ConflictReason::Begin,
            Event::Read(..) => ConflictReason::Read,
            Event::Write(..) => ConflictReason::WriteLock,
            Event::Commit(_) => ConflictReason::Validation,
            Event::Abort(_) => continue,
        };
        case.script = Script::from([((1, index), Action::Conflict(reason))]);
        for limit in [1, 2] {
            case.limit = limit;
            let attempts = compare(&case);
            assert_eq!(attempts.len(), limit as usize);
            if limit == 2 {
                assert_eq!(attempts[1], baseline[0]);
            }
        }
    }
    // F0=1 followed by a second failed allocation: on the failed first
    // attempt, present F0=2 and conflict at the next management read.
    // The fresh attempt must report required=2, never 3.
    if d.name == "refill"
        && initial[base + 3] == 1
        && d.inputs
            .last()
            .is_some_and(|i| matches!(i, Input::Bool(false)))
    {
        let f = baseline[0]
            .events
            .iter()
            .position(|e| matches!(e,Event::Read(slot,Ok(1)) if *slot==base+3))
            .unwrap();
        assert!(matches!(baseline[0].events[f + 1], Event::Read(..)));
        case.script = Script::from([
            ((1, f), Action::Read(2)),
            ((1, f + 1), Action::Conflict(ConflictReason::Read)),
        ]);
        case.limit = 2;
        let attempts = compare(&case);
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[1], baseline[0]);
        let (_, outcome, _, _) = model::segmented::<R, W, N>(program, &d.inputs, worker, &case);
        assert_eq!(
            outcome.result,
            Err(SegmentedFailure::PoolExhausted {
                owner: OWNER,
                required: 2
            })
        );
    }
    maxima
}

macro_rules! definition{
    ($tx:ident,$base:expr $(,$extra:expr)*) => {{
        let d=Definition::compile(include_str!("../segmented/program.rs"),stringify!($tx),grow::$tx::PROGRAM_HASH,grow::$tx::K,vec![Input::SegmentedPool{base:$base,owner:OWNER},$($extra),*]);
        assert_eq!(d.program().effects().read_bound(),grow::$tx::READ_BOUND);
        assert_eq!(d.program().effects().write_bound(),grow::$tx::WRITE_BOUND);
        d
    }};
}

#[test]
fn scalar_attempts_across_every_budget_and_injected_operation() {
    type Shape = SegmentedPool<2, 2, FreeList, grow::Node>;
    let mut empty = [0; 20];
    empty[2..5].copy_from_slice(&[1, 2, 1]);
    empty[16] = 2;
    let mut occupied = empty;
    occupied[0] = 9;
    occupied[2..4].copy_from_slice(&[2, 1]);
    occupied[14..17].copy_from_slice(&[3, 7, 0]);
    macro_rules! scalar {
        ($tx:ident,$initial:expr $(,$val:expr=>$input:expr)*) => {
            sweep::<Shape,_,_>(definition!($tx,0 $(,$input)*),$initial,|db,cx,p|grow::fixture::$tx(db,grow::fixture::pool(db) $(,$val)*).unwrap().run(cx,p),Output::U32);
        };
    }
    scalar!(one,empty,7=>Input::Scalar(7));
    scalar!(pair,empty,8=>Input::Scalar(8));
    scalar!(pair,empty,u32::MAX=>Input::Scalar(u32::MAX));
    scalar!(pair,occupied,8=>Input::Scalar(8));
    scalar!(free_first, occupied);
    scalar!(release_midway, occupied);
    for mode in [0, 1] {
        scalar!(invalid,occupied,mode=>Input::Scalar(mode));
    }
    for flag in [true, false] {
        scalar!(condition,empty,flag=>Input::Bool(flag));
    }
    for (slot, value) in [(16, 3), (14, (u32::MAX >> 3) << 1), (4, u32::MAX), (3, 0)] {
        let mut malformed = empty;
        malformed[slot] = value;
        scalar!(one,malformed,1=>Input::Scalar(1));
    }
}

#[test]
fn typed_cross_segment_access_and_post_rhs_validation() {
    type Shape = SegmentedPool<2, 1, FreeList, grow::DataNode>;
    let mut image = [0; 25];
    image[3..6].copy_from_slice(&[1, 2, 2]);
    image[19] = 2;
    let value = grow::Data {
        ok: true,
        count: u64::MAX,
    };
    let input = Input::Struct {
        id: 0,
        fields: vec![Scalar::Bool(true), Scalar::U64(u64::MAX)],
    };
    sweep::<Shape, _, _>(
        definition!(typed, 1, input, Input::Slot(0)),
        image,
        |db, cx, p| {
            grow::fixture::typed(
                db,
                grow::fixture::pool(db),
                value,
                grow::fixture::prefix(db).at(0).unwrap(),
            )
            .unwrap()
            .run(cx, p)
        },
        |v| Output::Struct {
            id: 0,
            fields: vec![Scalar::Bool(v.ok), Scalar::U64(v.count)],
        },
    );
    image[1] = 5;
    image[3..5].copy_from_slice(&[2, 1]);
    image[15] = 3;
    image[19] = 0;
    for (published, next, status, expected) in [
        (2, 0, 3, Ok(Output::Bool(true))),
        (2, 6, 3, Ok(Output::Bool(false))),
        (1, 6, 3, Err(SegmentedFailure::Fault(Fault::InvalidRef))),
        (2, 10, 3, Err(SegmentedFailure::Fault(Fault::InvalidRef))),
        (2, 6, 5, Err(SegmentedFailure::Fault(Fault::InvalidRef))),
    ] {
        let mut snapshot = image;
        snapshot[3..6].copy_from_slice(&[0, 0, published]);
        snapshot[19] = next;
        snapshot[20] = status;
        let def = definition!(check_embedded, 1);
        let case = Case::new(snapshot, ());
        let (_, outcome, _, _) =
            model::segmented::<32, 32, _>(def.program(), &def.inputs, 0, &case);
        assert_eq!(outcome.result, expected);
        sweep::<Shape, _, _>(
            def,
            snapshot,
            |db, cx, p| {
                grow::fixture::check_embedded(db, grow::fixture::pool(db))
                    .unwrap()
                    .run(cx, p)
            },
            Output::Bool,
        );
    }
    sweep::<Shape, _, _>(
        definition!(stale_target, 1),
        image,
        |db, cx, p| {
            grow::fixture::stale_target(db, grow::fixture::pool(db))
                .unwrap()
                .run(cx, p)
        },
        Output::U32,
    );
}

#[test]
fn retry_reloads_the_pre_attempt_free_count() {
    let mut initial = [0; 20];
    initial[2..5].copy_from_slice(&[2, 1, 1]);
    initial[14] = 3;
    let mut case = Case::new(initial, ());
    // First snapshot has two free cells. A competing allocation conflicts
    // at the head read. The second snapshot has only one free cell.
    case.script = Script::from([
        ((1, 3), Action::Read(2)),
        ((1, 4), Action::Conflict(ConflictReason::Read)),
    ]);
    let d = definition!(pair, 0, Input::Scalar(7));
    let (_, expected, cells, _) = model::segmented::<32, 32, _>(d.program(), &d.inputs, 0, &case);
    assert_eq!(
        expected.result,
        Err(SegmentedFailure::PoolExhausted {
            owner: OWNER,
            required: 2
        })
    );
    assert_eq!((expected.attempts, expected.conflicts), (2, 1));
    assert_eq!(cells, initial);
    let db = Fixture::<SegmentedPool<2, 2, FreeList, grow::Node>, Flat<20>> {
        store: Flat::init(initial, 0),
        pool: PhantomData,
        base: 0,
        script: &case.script,
        log: RefCell::default(),
    };
    let mut cx = grow::Context::<GlobalLock, 32, 32>::new();
    let report = grow::fixture::pair(&db, grow::fixture::pool(&db), 7)
        .unwrap()
        .run(&mut cx, Policy::max_attempts(3).unwrap());
    assert_eq!(
        report.result,
        Err(SegmentedError::PoolExhausted {
            owner: OWNER,
            required: 2
        })
    );
    assert_eq!((report.attempts, report.conflicts), (2, 1));
    assert_eq!(db.store.recover(initial), initial);
}

#[test]
fn mixed_module_reconstructs_fixed_bitmap_and_segmented_free_list() {
    use stm_ir::PoolPolicy::{Bitmap, FreeList};
    // Ask for the Bitmap specialization first, with FreeList enabled for
    // segmented transactions. Both programs must match the generated API.
    macro_rules! check {
        ($name:ident,$policy:ty,$expected:expr) => {{
            type Bounds = grow::$name::Bounds<$policy>;
            let def = Definition::for_policies(
                include_str!("../segmented/program.rs"),
                stringify!($name),
                Bounds::PROGRAM_HASH,
                Bounds::K,
                Vec::new(),
                &[Bitmap.into(), FreeList.into()],
            );
            assert_eq!(def.metadata_mismatch, None);
            assert_eq!(def.program().pool_policy(), $expected);
            assert_eq!(def.program().effects().read_bound(), Bounds::READ_BOUND);
            assert_eq!(def.program().effects().write_bound(), Bounds::WRITE_BOUND);
        }};
    }
    check!(fixed, stm::Bitmap, Bitmap);
    check!(impossible, stm::FreeList, FreeList);

    let mut image = [0; 16];
    image[2..5].copy_from_slice(&[1, 1, 1]);
    sweep::<SegmentedPool<1, 1, stm::FreeList>, _, _>(
        definition!(impossible, 0),
        image,
        |db, cx, p| {
            grow::fixture::impossible(db, grow::fixture::pool(db))
                .unwrap()
                .run(cx, p)
        },
        Output::U32,
    );
}

#[test]
fn seglist_bounds_all_budgets_and_retry_positions() {
    seglist_sweep::<Flat<22>>();
    backends::for_backends!(segmented B => seglist_sweep::<Physical<B>>());
}

fn seglist_sweep<S: Image<22>>() {
    use crate::images::seglist::{self, Record};
    type Shape = SegmentedPool<2, 1, FreeList, crate::images::seglist::Node>;
    let x = Record {
        left: 30,
        right: 30,
    };
    let y = Record {
        left: 70,
        right: 70,
    };
    let input = |v: Record| Input::Struct {
        id: 0,
        fields: vec![Scalar::U32(v.left), Scalar::U32(v.right)],
    };
    let output = |v: Record| Output::Struct {
        id: 0,
        fields: vec![Scalar::U32(v.left), Scalar::U32(v.right)],
    };
    macro_rules! check {
        ($name:ident,$state:expr,$out:expr $(,$arg:expr=>$input:expr)*)=>{{
            let d = Definition::compile(
                include_str!("../../../stm-workloads/src/seglist.rs"),
                stringify!($name), seglist::$name::PROGRAM_HASH, seglist::$name::K,
                vec![Input::SegmentedPool { base: 0, owner: OWNER }, $($input),*],
            );
            let effects = d.program().effects();
            let bounds = (d.k, effects.read_bound(), effects.write_bound());
            assert_eq!(bounds, (seglist::$name::K, seglist::$name::READ_BOUND, seglist::$name::WRITE_BOUND));
            let (words, published) = $state;
            let actual = sweep_with::<Shape, _, _, _, S, 14, 10>(
                d, words, published, 0, seglist::Context::<S::Backend, 14, 10>::new(),
                |db, cx, p| seglist::fixture::$name(db, seglist::fixture::pool(db) $(, $arg)*).unwrap().run(cx, p),
                $out,
            );
            eprintln!("seglist {} line={} K/R/W={bounds:?} observed={actual:?} store={}",
                stringify!($name), line!(), std::any::type_name::<S>());
        }};
    }
    let mut empty = [0; 22];
    empty[2..5].copy_from_slice(&[1, 1, 1]);
    let mut single = empty;
    single[0] = 5;
    single[2..4].fill(0);
    single[14..18].copy_from_slice(&[3, 40, 40, 0]);
    let mut grown = single;
    grown[2..5].copy_from_slice(&[2, 1, 2]);
    let mut pair = single;
    pair[0] = 6;
    pair[4] = 2;
    pair[18..22].copy_from_slice(&[3, 60, 60, 5]);
    for image in [(empty, 1), (single, 1), (grown, 2), (pair, 2)] {
        check!(push,image,Output::U32,x=>input(x));
        check!(pop, image, output);
        for cancel in [false, true] {
            check!(replace_pair,image,Output::U32,x=>input(x),y=>input(y),cancel=>Input::Bool(cancel));
            check!(sum,image,Output::U32,cancel=>Input::Bool(cancel));
        }
    }
    for (slot, value) in [
        (0, 10),
        (4, 1),
        (21, 9),
        (21, 0),
        (15, 41),
        (20, 1),
        (4, u32::MAX),
    ] {
        let mut malformed = pair;
        malformed[slot] = value;
        check!(sum,(malformed,2),Output::U32,false=>Input::Bool(false));
        check!(replace_pair,(malformed,2),Output::U32,x=>input(x),y=>input(y),false=>Input::Bool(false));
    }
    pair[15..17].fill(u32::MAX);
    check!(sum,(pair,2),Output::U32,false=>Input::Bool(false));
}

#[path = "segmented/policies.rs"]
mod policies;

#[path = "segmented/states.rs"]
mod state_cases;

#[path = "segmented/pool_eval.rs"]
mod pool_eval;
