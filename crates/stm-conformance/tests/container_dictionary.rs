//! The logical reference checks values. An independent one-leaf fixture
//! checks every physical word, including dead payloads and node generations.
#![forbid(unsafe_code)]
mod probe;
type Probe = probe::Probe;
use std::cell::RefCell;
use stm::{
    Attempt, Backend, ConflictReason, Fault, Policy,
    containers::{Codec, Context, Failure, FixedStr, Report, SymbolId, Symbols},
};
use stm_reference::containers::{Model, Value};
mod fixture {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/dictionary.rs");
}
use fixture::dictionary::{self as d, Entry, Status};

type Image = [u32; d::TOTAL];
type Cx = Context<Injected, 128, 128>;
type Key = FixedStr<12>;
const TEXT: &str = "青\0🦀🐈";
const ITEM: Entry = Entry {
    id: u64::MAX,
    amount: i32::MIN,
    flag: true,
};
const SENT: Status = Status::Sent {
    seq: 0x1234_5678_9abc_def0,
};
const PREFIX: usize = 16;
const FIRST: usize = PREFIX + 14;
const STRIDE: usize = 37; // state, count, link, 4*(4+4) data words, owner and free link

#[derive(Default)]
struct Script {
    initial: Vec<u32>,
    inject: Option<usize>,
    events: Vec<ConflictReason>,
    aborts: u32,
}
thread_local! { static SCRIPT:RefCell<Script>=RefCell::default(); }

fn point(why: ConflictReason) -> Result<(), Fault> {
    SCRIPT.with_borrow_mut(|s| {
        let i = s.events.len();
        s.events.push(why);
        if s.inject == Some(i) {
            Err(Fault::Conflict(why))
        } else {
            Ok(())
        }
    })
}

struct Injected;
struct Wrap<T>(T);
impl Backend for Injected {
    const ID: &'static str = "dictionary-probe";
    type Store<const N: usize> = <Probe as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = <Probe as Backend>::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Wrap<<Probe as Backend>::Tx<'a, N, R, W>>;
    fn init<const N: usize>(_: [u32; N]) -> Self::Store<N> {
        Probe::init(
            SCRIPT
                .with_borrow_mut(|s| std::mem::take(&mut s.initial))
                .try_into()
                .unwrap(),
        )
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        Probe::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Probe::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        point(ConflictReason::Begin)?;
        Probe::begin(store, cx).map(Wrap)
    }
}
impl<T: Attempt> Attempt for Wrap<T> {
    fn read(&mut self, i: usize) -> Result<u32, Fault> {
        point(ConflictReason::Read)?;
        self.0.read(i)
    }
    fn write(&mut self, i: usize, v: u32) -> Result<(), Fault> {
        point(ConflictReason::WriteLock)?;
        self.0.write(i, v)
    }
    fn abort(self) {
        SCRIPT.with_borrow_mut(|s| s.aborts += 1);
        self.0.abort();
    }
    fn commit(self) -> Result<(), Fault> {
        if let Err(f) = point(ConflictReason::Validation) {
            self.abort();
            return Err(f);
        }
        self.0.commit()
    }
}

fn entry(e: Entry) -> Value {
    Value::Struct {
        id: 0,
        fields: vec![Value::U64(e.id), Value::I32(e.amount), Value::Bool(e.flag)],
    }
}
fn status(s: Status) -> Value {
    let (tag, fields) = match s {
        Status::Pending => (0, vec![]),
        Status::Sent { seq } => (1, vec![Value::U64(seq)]),
    };
    Value::Enum { id: 1, tag, fields }
}
#[derive(Clone, Copy, Debug)]
enum Op {
    Save,
    First,
    Find,
    Before,
    Mark(Status),
    Status,
    Copy,
    Take,
}

struct Fixture {
    table: Symbols<'static, 2>,
    id: SymbolId,
    key: Key,
}
impl Fixture {
    fn new() -> Self {
        let table = Symbols::new(["z", TEXT]).unwrap();
        Self {
            id: table.id(TEXT).unwrap(),
            table,
            key: Key::new(TEXT).unwrap(),
        }
    }
    fn args(&self, op: Op) -> (&'static str, Vec<Value>) {
        let key = Value::FixedStr(TEXT.into());
        let id = Value::SymbolId((self.table.key() >> 32) as u32, 1);
        match op {
            Op::Save => ("save", vec![key, entry(ITEM)]),
            Op::First => ("first", vec![]),
            Op::Find => ("find", vec![key]),
            Op::Before => ("before", vec![Value::FixedStr("青".into()), key]),
            Op::Mark(s) => ("mark", vec![id, status(s)]),
            Op::Status => ("status", vec![id]),
            Op::Copy => ("copy", vec![key]),
            Op::Take => ("take", vec![]),
        }
    }
    fn run(
        &self,
        op: Op,
        initial: &Image,
        cx: &mut Cx,
        policy: Policy,
        metered: bool,
        inject: Option<usize>,
    ) -> (Report<Value>, Image, Script) {
        SCRIPT.set(Script {
            initial: initial.to_vec(),
            inject,
            ..Script::default()
        });
        let db = d::Stm::<Injected>::with_symbols(&self.table);
        macro_rules! call {
            ($name:ident,$map:expr $(,$arg:expr)*)=>{{
                let c=d::$name::bind(&db,$($arg),*).unwrap();
                let r=if metered{c.run_metered(cx,policy)}else{c.run(cx,policy)};
                Report{result:r.result.map($map),attempts:r.attempts,conflicts:r.conflicts,reasons:r.reasons,shortage:r.shortage}
            }}
        }
        let result = match op {
            Op::Save => call!(save, Value::Bool, self.key, ITEM),
            Op::First => call!(first, |k: Key| Value::FixedStr(k.as_str().into())),
            Op::Find => call!(find, entry, self.key),
            Op::Before => call!(before, Value::Bool, Key::new("青").unwrap(), self.key),
            Op::Mark(s) => call!(mark, Value::Bool, self.id, s),
            Op::Status => call!(status, status, self.id),
            Op::Copy => call!(copy, Value::U64, self.key),
            Op::Take => call!(take, entry),
        };
        let scratch = cx.scratch();
        assert_eq!(scratch.acquisitions, scratch.releases);
        (result, db.into_values(), SCRIPT.take())
    }
    // This sequence never holds more than one key per tree. Both the
    // encoded fields and the tick counts below are independent of Codec.
    fn apply(&self, op: Op, w: &mut Image) -> u32 {
        let item = [u32::MAX, u32::MAX, 0x8000_0000, 1];
        let codes = FIRST + STRIDE;
        match op {
            Op::Save | Op::Mark(Status::Sent { .. }) => {
                let (base, n, payload) = if matches!(op, Op::Save) {
                    let mut data = vec![12];
                    data.extend(
                        TEXT.as_bytes()
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .copied()
                            .map(u32::from_le_bytes),
                    );
                    data.extend(item);
                    (0, 1, data)
                } else {
                    (
                        3,
                        2,
                        vec![
                            (self.table.key() >> 32) as u32,
                            1,
                            1,
                            0x9abc_def0,
                            0x1234_5678,
                        ],
                    )
                };
                let slot = FIRST + (n - 1) * STRIDE;
                let generation = (w[slot] >> 1) + 1;
                assert_eq!(w[PREFIX + 2], n as u32);
                w[PREFIX + 2] = w[slot + STRIDE - 1];
                w[PREFIX + 3] -= 1;
                w[slot] = (generation << 1) | 1;
                w[slot + 1..slot + STRIDE - 1].fill(0);
                w[slot + 1] = 1;
                w[slot + 3..slot + 3 + payload.len()].copy_from_slice(&payload);
                w[slot + STRIDE - 2] = base as u32;
                w[base..base + 3].copy_from_slice(&[1, generation << 5 | n as u32, 1]);
                // Root, allocation, resolve, record, count, three header writes, call/return.
                2 + 43 + 3 + payload.len() as u32 + 1 + 3 + 2
            }
            Op::Mark(Status::Pending) => {
                w[codes + 5..codes + 8].fill(0);
                2 + 4 + 1 + 2 * 2 + 3 + 2
            }
            Op::First => 2 + 4 + 1 + 4 + 3,
            Op::Find => 2 + 4 + 1 + 2 * 4 + 4 + 2,
            Op::Before => 2,
            Op::Status => 2 + 4 + 1 + 2 * 2 + 3 + 2,
            Op::Copy => {
                w[..3].fill(0);
                w[FIRST] &= !1;
                w[FIRST + 1] = 0;
                w[FIRST + STRIDE - 1] = w[PREFIX + 2];
                w[PREFIX + 2] = 1;
                w[PREFIX + 3] += 1;
                w[6..8].copy_from_slice(&[1, 1]);
                w[12..16].copy_from_slice(&item);
                // One-key descent, erase, release, push and four SSA steps.
                2 + 4 + 1 + 2 * 4 + 1 + 4 + 1 + 2 + 10 + 1 + 11 + 4
            }
            Op::Take => {
                w[6] = 0;
                2 + 3 + 4 + 1 + 2
            }
        }
    }
}

fn policy(n: u32, budget: u32) -> Policy {
    Policy::max_attempts(n)
        .unwrap()
        .with_instruction_budget(budget)
}

fn initial() -> Image {
    let mut w = [0; d::TOTAL];
    w[PREFIX + 2..PREFIX + 5].copy_from_slice(&[1, 16, 1]);
    for n in 1..16 {
        w[FIRST + n * STRIDE - 1] = n as u32 + 1;
    }
    assert_eq!(d::Stm::<stm_backends::GlobalLock>::new().into_values(), w);
    w
}

#[test]
fn all_dictionary_calls_match_tir_budget_and_conflict_boundaries() {
    let program = include_str!("../../stm-workloads/src/dictionary.rs");
    let module = stm_compiler::containers::compile(
        program
            .split_once('{')
            .unwrap()
            .1
            .trim_end()
            .strip_suffix('}')
            .unwrap()
            .parse()
            .unwrap(),
    )
    .unwrap();
    macro_rules! compiled {
        ($($op:ident),+) => {
            [$( (stringify!($op), d::$op::PROGRAM_HASH, d::$op::K) ),+]
        };
    }
    let generated = compiled!(save, first, find, before, mark, status, copy, take);
    assert_eq!(module.transactions.len(), generated.len());
    for (name, hash, bound) in generated {
        let tx = module.transactions.iter().find(|t| t.name == name).unwrap();
        assert_eq!(tx.program_hash(&module.store), hash, "{name}");
        assert_eq!(tx.bounds.ticks, bound, "{name}");
    }
    let fixture = Fixture::new();
    let mut model = Model::new(&module.store).with_symbols(fixture.table.key());
    let mut cx = Cx::new();
    let mut words = initial();
    use Op::*;
    for op in [
        Save,
        First,
        Find,
        Before,
        Mark(SENT),
        Status,
        Mark(d::Status::Pending),
        Status,
        Copy,
        Take,
        Save,
    ] {
        let (name, args) = fixture.args(op);
        let tx = module.transactions.iter().find(|t| t.name == name).unwrap();
        let expected = model.run(&tx.args, &tx.code, &args).unwrap();
        let before = words;
        let k = fixture.apply(op, &mut words);
        assert_eq!(model.used_nodes() + words[PREFIX + 3] as usize, 16);
        let bound = tx.bounds.ticks;
        assert!(k <= bound);
        let (report, after, trace) =
            fixture.run(op, &before, &mut cx, policy(1, bound), false, None);
        assert_eq!(report.result, Ok(expected.clone()), "{op:?}");
        assert_eq!(after, words, "{op:?}");
        for budget in [0, k - 1, k, k + 1, bound - 1, bound, bound + 1] {
            for metered in [false, true] {
                let (r, image, s) =
                    fixture.run(op, &before, &mut cx, policy(2, budget), metered, None);
                assert_eq!(
                    (r.attempts, r.conflicts, r.reasons, r.shortage),
                    (1, 0, [0; 5], None)
                );
                if budget < k {
                    assert_eq!(
                        r.result,
                        Err(Failure::Stm(Fault::Budget)),
                        "{op:?} budget={budget}"
                    );
                    assert_eq!(image, before);
                    assert!(trace.events.starts_with(&s.events));
                    assert_eq!(s.aborts, 1);
                } else {
                    assert_eq!(r.result, Ok(expected.clone()), "{op:?} budget={budget}");
                    assert_eq!(image, words);
                    assert_eq!(s.events, trace.events);
                }
            }
        }
        for (i, &reason) in trace.events.iter().enumerate() {
            for attempts in [1, 2] {
                let (r, image, s) =
                    fixture.run(op, &before, &mut cx, policy(attempts, k), true, Some(i));
                let mut reasons = [0; 5];
                reasons[reason as usize] = 1;
                assert_eq!(
                    (r.attempts, r.conflicts, r.reasons, r.shortage),
                    (attempts, 1, reasons, None)
                );
                assert_eq!(s.aborts, u32::from(reason != ConflictReason::Begin));
                assert_eq!(s.events[..=i], trace.events[..=i]);
                if attempts == 1 {
                    assert_eq!(r.result, Err(Failure::RetryLimit { last: reason }));
                    assert_eq!(image, before);
                } else {
                    assert_eq!(r.result, Ok(expected.clone()));
                    assert_eq!(image, words);
                    assert_eq!(s.events[i + 1..], trace.events);
                }
            }
        }
    }
}

#[test]
fn canonical_payloads_and_frozen_symbol_identity() {
    assert_eq!(Key::new(&format!("{TEXT}!")), Err(Failure::Full));
    for s in ["", "\0", "a\0", "青", TEXT] {
        let key = Key::new(s).unwrap();
        let mut words = [u32::MAX; 4];
        key.encode(&mut words);
        assert_eq!(Key::decode(&words).unwrap().as_str(), s);
    }
    for bad in [
        [13, 0, 0, 0],
        [0, 0, 0, 1],
        [1, 0xff, 0, 0],
        [1, 0x6100, 0, 0],
    ] {
        assert_eq!(Key::decode(&bad), Err(Failure::Invalid));
    }
    assert_eq!(Entry::decode(&[0, 0, 0, 2]), Err(Failure::Invalid));
    assert_eq!(
        Entry::decode(&[0, 0, 0x7fff_ffff, 0]),
        Ok(Entry {
            id: 0,
            amount: i32::MAX,
            flag: false
        })
    );
    assert_eq!(Status::decode(&[0, 1, 0]), Err(Failure::Invalid));
    assert_eq!(Status::decode(&[2, 0, 0]), Err(Failure::Invalid));
    assert_eq!(
        Status::decode(&[1, u32::MAX, u32::MAX]),
        Ok(Status::Sent { seq: u64::MAX })
    );
    assert!(matches!(Symbols::new(["a", "a"]), Err(Failure::Invalid)));
    let fixture = Fixture::new();
    let foreign = Fixture::new();
    assert_eq!(fixture.table.id("absent"), Err(Failure::Missing));
    assert_eq!(SymbolId::decode(&[0, 0]), Err(Failure::Invalid));
    let db = d::Stm::<probe::Probe<0, false>>::with_symbols(&fixture.table);
    assert!(d::status::bind(&db, fixture.id).is_ok());
    for bad in [
        foreign.id,
        SymbolId::decode(&[(fixture.table.key() >> 32) as u32, 2]).unwrap(),
    ] {
        assert_eq!(fixture.table.get(bad), Err(Failure::Invalid));
        assert!(matches!(d::status::bind(&db, bad), Err(Failure::Invalid)));
        assert!(matches!(
            d::mark::bind(&db, bad, SENT),
            Err(Failure::Invalid)
        ));
    }
}

#[test]
fn final_generation_cannot_wrap_or_change_reservation_metadata() {
    let f = Fixture::new();
    let mut cx = Cx::new();
    let mut w = initial();
    // Sixteen slots require five low bits in a non-null reference.
    w[FIRST] = ((u32::MAX >> 5) - 1) << 1;
    w[PREFIX + 6] = u32::MAX;
    w[PREFIX + 13] = u32::MAX;
    for op in [Op::Save, Op::Copy] {
        let (report, image, _) = f.run(op, &w, &mut cx, policy(2, u32::MAX), false, None);
        assert!(report.result.is_ok());
        f.apply(op, &mut w);
        assert_eq!(image, w);
    }
    assert_eq!(w[FIRST], (u32::MAX >> 5) << 1);
    for metered in [false, true] {
        let (r, image, s) = f.run(Op::Save, &w, &mut cx, policy(2, d::save::K), metered, None);
        assert_eq!(r.result, Err(Failure::Stm(Fault::GenerationExhausted)));
        assert_eq!((r.attempts, r.conflicts, s.aborts), (1, 0, 1));
        assert_eq!(image, w);
    }
    let (r, _, _) = f.run(Op::Take, &w, &mut cx, policy(1, d::take::K), true, None);
    assert_eq!(r.result, Ok(entry(ITEM)));
}
