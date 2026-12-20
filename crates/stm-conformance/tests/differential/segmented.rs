//! G02-G04 for the segmented lowering. A contiguous logical image makes even
//! malformed metadata reproducible. Physical allocation is tested separately.
use super::{Action, Case, Definition, Event, History, Script, aot, model};
use std::{cell::RefCell, marker::PhantomData};
use stm::{
    Attempt, Backend, ConflictReason, Fault, FreeList, Policy, PoolOwner, SegmentedError,
    SegmentedPool, SegmentedReport,
};
use stm_backends::GlobalLock;
use stm_reference::{Input, Output, Scalar, SegmentedFailure, SegmentedOutcome};
use stm_spi::{BeginError, SegmentedStore};

include!("../segmented/program.rs");

const OWNER: usize = 47;

struct Fixture<'a, P, const N: usize> {
    store: <GlobalLock as Backend>::Store<N>,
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

impl<P, const N: usize> SegmentedStore for Fixture<'_, P, N> {
    type Backend = GlobalLock;
    type Tx<'a, const R: usize, const W: usize>
        = Recorded<'a, <GlobalLock as Backend>::Tx<'a, N, R, W>>
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut <Self::Backend as Backend>::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        self.log.borrow_mut().push(History::default());
        let result =
            inject(&self.log, self.script).and_then(|()| GlobalLock::begin(&self.store, scratch));
        self.log
            .borrow_mut()
            .last_mut()
            .unwrap()
            .events
            .push(Event::Begin(result.as_ref().map(|_| ()).map_err(|&e| e)));
        Ok(Recorded {
            tx: result.map_err(BeginError::Fault)?,
            log: &self.log,
            script: self.script,
        })
    }
}

impl<P, const N: usize> PoolOwner for Fixture<'_, P, N> {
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
        &Fixture<'_, P, N>,
        &mut grow::Context<GlobalLock, 32, 32>,
        Policy,
    ) -> SegmentedReport<T>,
    encode: impl Fn(T) -> Output,
) {
    sweep_with(d, initial, grow::Context::new(), run, encode);
}

fn sweep_with<P, const N: usize, T, C>(
    d: Definition,
    initial: [u32; N],
    mut cx: C,
    run: impl Fn(&Fixture<'_, P, N>, &mut C, Policy) -> SegmentedReport<T>,
    encode: impl Fn(T) -> Output,
) -> (u32, usize, usize) {
    let program = d.program();
    assert_eq!(d.metadata_mismatch, None);
    let Input::SegmentedPool { base, .. } = d.inputs[0] else {
        unreachable!()
    };
    let mut maxima = (0, 0, 0);
    let mut compare = |case: &Case<N, ()>| {
        let (expected, outcome, cells, steps) = model::segmented(program, &d.inputs, case);
        let db = Fixture {
            store: GlobalLock::init(initial),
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
        assert_eq!(actual, outcome, "{} {case:?}", d.name);
        assert_eq!(GlobalLock::into_values(db.store), cells);
        if actual.result.is_err() {
            assert_eq!(cells, initial);
        }
        let mut history = db.log.into_inner();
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
        assert_eq!(history, expected, "{} {case:?}", d.name);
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
    type Shape = SegmentedPool<2, 2, 1, FreeList>;
    let mut empty = [0; 19];
    empty[2..5].copy_from_slice(&[1, 2, 1]);
    empty[15] = 2;
    let mut occupied = empty;
    occupied[0] = 9;
    occupied[2..4].copy_from_slice(&[2, 1]);
    occupied[13..16].copy_from_slice(&[3, 7, 0]);
    macro_rules! scalar {
        ($tx:ident,$initial:expr $(,$val:expr=>$input:expr)*) => {
            sweep::<Shape,_,_>(definition!($tx,0 $(,$input)*),$initial,|db,cx,p|grow::$tx::bind(db,db.pool() $(,$val)*).unwrap().run(cx,p),Output::U32);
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
    for (slot, value) in [(15, 3), (13, (u32::MAX >> 3) << 1), (4, u32::MAX), (3, 0)] {
        let mut malformed = empty;
        malformed[slot] = value;
        scalar!(one,malformed,1=>Input::Scalar(1));
    }
}

#[test]
fn typed_cross_segment_access_and_post_rhs_validation() {
    type Shape = SegmentedPool<2, 1, 2, FreeList, grow::Data>;
    let mut image = [0; 26];
    image[3..6].copy_from_slice(&[1, 2, 2]);
    image[18] = 2;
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
            grow::typed::bind(db, db.pool(), value, db.tvar(0).unwrap())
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
    image[14] = 3;
    image[18] = 0;
    sweep::<Shape, _, _>(
        definition!(stale_target, 1),
        image,
        |db, cx, p| grow::stale_target::bind(db, db.pool()).unwrap().run(cx, p),
        Output::U32,
    );
}

#[test]
fn retry_reloads_the_pre_attempt_free_count() {
    let mut initial = [0; 19];
    initial[2..5].copy_from_slice(&[2, 1, 1]);
    initial[13] = 3;
    let mut case = Case::new(initial, ());
    // First snapshot has two free cells. A competing allocation conflicts
    // at the head read. The second snapshot has only one free cell.
    case.script = Script::from([
        ((1, 2), Action::Read(2)),
        ((1, 3), Action::Conflict(ConflictReason::Read)),
    ]);
    let d = definition!(pair, 0, Input::Scalar(7));
    let (_, expected, cells, _) = model::segmented(d.program(), &d.inputs, &case);
    assert_eq!(
        expected.result,
        Err(SegmentedFailure::PoolExhausted {
            owner: OWNER,
            required: 2
        })
    );
    assert_eq!((expected.attempts, expected.conflicts), (2, 1));
    assert_eq!(cells, initial);
    let db = Fixture::<SegmentedPool<2, 2, 1, FreeList>, 19> {
        store: GlobalLock::init(initial),
        pool: PhantomData,
        base: 0,
        script: &case.script,
        log: RefCell::default(),
    };
    let mut cx = grow::Context::<GlobalLock, 32, 32>::new();
    let report = grow::pair::bind(&db, db.pool(), 7)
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
    assert_eq!(GlobalLock::into_values(db.store), initial);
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
    sweep::<SegmentedPool<1, 1, 1, stm::FreeList>, _, _>(
        definition!(impossible, 0),
        image,
        |db, cx, p| grow::impossible::bind(db, db.pool()).unwrap().run(cx, p),
        Output::U32,
    );
}

#[test]
fn seglist_bounds_all_budgets_and_retry_positions() {
    use stm_workloads::seglist::{self, Record};
    type Shape = SegmentedPool<2, 1, 1, FreeList, Record>;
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
            let d=Definition::compile(include_str!("../../../stm-workloads/src/seglist.rs"),stringify!($name),seglist::$name::PROGRAM_HASH,seglist::$name::K,vec![Input::SegmentedPool{base:0,owner:OWNER},$($input),*]);
            let bounds=(d.k,d.program().effects().read_bound(),d.program().effects().write_bound());
            assert_eq!(bounds,(seglist::$name::K,seglist::$name::READ_BOUND,seglist::$name::WRITE_BOUND));
            let actual=sweep_with::<Shape,_,_,_>(d,$state,seglist::Context::<GlobalLock,13,10>::new(),
                |db,cx,p|seglist::$name::bind(db,db.pool() $(,$arg)*).unwrap().run(cx,p),$out);
            eprintln!("seglist {} line={} K/R/W={bounds:?} observed={actual:?}",stringify!($name),line!());
        }};
    }
    let mut empty = [0; 21];
    empty[2..5].copy_from_slice(&[1, 1, 1]);
    let mut single = empty;
    single[0] = 5;
    single[2..4].fill(0);
    single[13..17].copy_from_slice(&[3, 40, 40, 0]);
    let mut grown = single;
    grown[2..5].copy_from_slice(&[2, 1, 2]);
    let mut pair = single;
    pair[0] = 6;
    pair[4] = 2;
    pair[17..21].copy_from_slice(&[3, 60, 60, 5]);
    for image in [empty, single, grown, pair] {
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
        (20, 9),
        (20, 0),
        (14, 41),
        (19, 1),
        (4, u32::MAX),
    ] {
        let mut malformed = pair;
        malformed[slot] = value;
        check!(sum,malformed,Output::U32,false=>Input::Bool(false));
        check!(replace_pair,malformed,Output::U32,x=>input(x),y=>input(y),false=>Input::Bool(false));
    }
    pair[14..16].fill(u32::MAX);
    check!(sum,pair,Output::U32,false=>Input::Bool(false));
}
