//! Interpret dispatch TIR with two independent stores. The standard collection
//! model determines every operand; the observer checks each operation's result
//! and expands it into metered word accesses on a private array.
use super::*;
use Value::{Bool, U32, Unit};
use std::cell::RefCell;
use stm::{
    Attempt, ConflictReason,
    containers::{Deque, Report, Ring, Tree as BPlus, Tx},
};
use stm_compiler::containers::Transaction;
use stm_ir::containers::{Kind, Method, Operation, Store};
use stm_reference::containers::{Failure as RefError, Model, Observer, Value};

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Begin,
    Read(usize, u32),
    Write(usize, u32),
    Commit,
    Abort,
}

#[derive(Default)]
struct Trace {
    inject: Option<usize>,
    events: Vec<Event>,
}

impl Trace {
    fn record(&mut self, event: Event) -> Result<(), Fault> {
        let reason = match event {
            Event::Begin => ConflictReason::Begin,
            Event::Read(..) => ConflictReason::Read,
            Event::Write(..) => ConflictReason::WriteLock,
            Event::Commit => ConflictReason::Validation,
            Event::Abort => unreachable!(),
        };
        let position = self.events.len();
        self.events.push(event);
        if self.inject == Some(position) {
            Err(Fault::Conflict(reason))
        } else {
            Ok(())
        }
    }
}

// AOT executes on the real GlobalLock backend. Initialize each run from the
// same pre-request snapshot, including free lists and generations.
thread_local! {
    static INITIAL: RefCell<Vec<u32>> = const {RefCell::new(Vec::new())};
    static LOG: RefCell<Trace> = RefCell::default();
}
struct Logged;
struct Recording<T>(T);
impl Backend for Logged {
    const ID: &'static str = "logged-global";
    type Store<const N: usize> = <GlobalLock as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = <GlobalLock as Backend>::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Recording<<GlobalLock as Backend>::Tx<'a, N, R, W>>;
    fn init<const N: usize>(_: [u32; N]) -> Self::Store<N> {
        GlobalLock::init(INITIAL.take().try_into().unwrap())
    }
    fn into_values<const N: usize>(db: Self::Store<N>) -> [u32; N] {
        GlobalLock::into_values(db)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        GlobalLock::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        db: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        LOG.with_borrow_mut(|t| t.record(Event::Begin))?;
        GlobalLock::begin(db, cx).map(Recording)
    }
}
impl<T: Attempt> Attempt for Recording<T> {
    fn read(&mut self, i: usize) -> Result<u32, Fault> {
        let v = self.0.read(i)?;
        LOG.with_borrow_mut(|t| t.record(Event::Read(i, v)))?;
        Ok(v)
    }
    fn write(&mut self, i: usize, v: u32) -> Result<(), Fault> {
        LOG.with_borrow_mut(|t| t.record(Event::Write(i, v)))?;
        self.0.write(i, v)
    }
    fn commit(self) -> Result<(), Fault> {
        if let Err(f) = LOG.with_borrow_mut(|t| t.record(Event::Commit)) {
            self.0.abort();
            Err(f)
        } else {
            self.0.commit()
        }
    }
    fn abort(self) {
        LOG.with_borrow_mut(|t| t.events.push(Event::Abort));
        self.0.abort();
    }
}

struct Mock<'a> {
    trace: &'a mut Trace,
    committed: &'a mut Vec<u32>,
    staged: Vec<u32>,
}
impl Attempt for Mock<'_> {
    fn read(&mut self, i: usize) -> Result<u32, Fault> {
        let value = self.staged[i];
        self.trace.record(Event::Read(i, value))?;
        Ok(value)
    }
    fn write(&mut self, i: usize, v: u32) -> Result<(), Fault> {
        self.trace.record(Event::Write(i, v))?;
        self.staged[i] = v;
        Ok(())
    }
    fn abort(self) {
        self.trace.events.push(Event::Abort);
    }
    fn commit(self) -> Result<(), Fault> {
        self.trace.record(Event::Commit)?;
        *self.committed = self.staged;
        Ok(())
    }
}

fn convert(e: RefError) -> Failure {
    match e {
        RefError::Invalid => Failure::Invalid,
        RefError::Missing => Failure::Missing,
        RefError::Limit => Failure::Limit,
        RefError::PoolExhausted => Failure::PoolExhausted,
        RefError::Full => Failure::Full,
        RefError::StillReferenced => Failure::StillReferenced,
        RefError::Empty => Failure::Empty,
        RefError::Stm(f) => Failure::Stm(f),
    }
}

struct Meter<'a, 'b>(Tx<'a, Mock<'b>, true>);

impl Meter<'_, '_> {
    // Select methods from the checked store declaration and the interpreted
    // operand values, without accessing generated transaction functions.
    fn expand(&mut self, store: &Store, op: Operation, args: &[&Value]) -> Result<Value, Failure> {
        use Kind::*;
        use Method::*;
        let tx = &mut self.0;
        let field = store.fields()[op.field];
        let base = field.base as usize;
        let dst = |i: usize| store.fields()[i].base as usize;
        let arg = |i: usize| match args[i] {
            U32(v) => *v,
            _ => panic!("expected u32"),
        };
        let limit = || op.limit.unwrap();
        let map = BPlus::<u32, u32, 4, 5>::new(base);
        let set = BPlus::<u32, (), 4, 5>::new(base);
        let list = stm::containers::List::<u32>::new(base);
        let history = Deque::<u32, 2>::new(base);
        let incoming = Ring::<u32, 4>::new(base);
        let ends = Ring::<u32, 3>::new(base);
        match (field.kind, op.method) {
            (Var, Read) => return tx.read(base).map(U32),
            (Var, Write) => tx.write(base, arg(0))?,
            (RingQueue(_, 4), PushBack) => incoming.push_back(tx, arg(0))?,
            (RingQueue(_, 4), Len) => return incoming.len(tx).map(U32),
            (RingQueue(_, 4), PeekFront) => return incoming.peek_front(tx).map(U32),
            (RingQueue(_, 4), PopFront) => return incoming.pop_front(tx).map(U32),
            (RingQueue(_, 4), MoveTo(i)) => incoming.move_to(tx, &Ring::<u32, 2>::new(dst(i)))?,
            (RingQueue(_, 2), Len) => return Ring::<u32, 2>::new(base).len(tx).map(U32),
            (RingQueue(_, 2), PopFront) => return Ring::<u32, 2>::new(base).pop_front(tx).map(U32),
            (RingDeque(_, 3), PushFront) => ends.push_front(tx, arg(0))?,
            (RingDeque(_, 3), Len) => return ends.len(tx).map(U32),
            (RingDeque(_, 3), PopBack) => return ends.pop_back(tx).map(U32),
            (VecDeque(_, 2), Len) => return history.len(tx).map(U32),
            (VecDeque(_, 2), PushFront) => history.push_front(tx, arg(0))?,
            (VecDeque(_, 2), PushBack) => history.push_back(tx, arg(0))?,
            (VecDeque(_, 2), PopFront) => return history.pop_front(tx).map(U32),
            (VecDeque(_, 2), PopBack) => return history.pop_back(tx).map(U32),
            (List(_), Len) => return list.len(tx).map(U32),
            (List(_), PushBack) => list.push_back(tx, arg(0))?,
            (List(_), PopFront) => return list.pop_front(tx).map(U32),
            (List(_), MoveTo(i)) => {
                list.move_to(tx, &stm::containers::List::new(dst(i)), arg(0), limit())?
            }
            (List(_), Contains) => return list.contains(tx, arg(0), limit()).map(Bool),
            (Kind::Tree(_, Some(_), 4, 5), Insert) => {
                return map.insert(tx, arg(0), arg(1)).map(Bool);
            }
            (Kind::Tree(_, Some(_), 4, 5), Get) => return map.get(tx, arg(0)).map(U32),
            (Kind::Tree(_, Some(_), 4, 5), Remove) => return map.remove(tx, arg(0)).map(U32),
            (Kind::Tree(_, Some(_), 4, 5), At) => return map.at(tx, arg(0), limit()).map(U32),
            (Kind::Tree(_, Some(_), 4, 5), Range) => {
                return map.range(tx, arg(0), arg(1), limit()).map(U32);
            }
            (Kind::Tree(_, Some(_), 4, 5), RangeAt) => {
                return map.range_at(tx, arg(0), arg(1), arg(2), limit()).map(U32);
            }
            (Kind::Tree(_, None, 4, 5), Insert) => return set.insert(tx, arg(0), ()).map(Bool),
            (Kind::Tree(_, None, 4, 5), Remove) => set.remove(tx, arg(0))?,
            (Kind::Tree(_, None, 4, 5), Len) => return set.len(tx).map(U32),
            _ => panic!("unhandled dispatch operation {op:?}"),
        }
        Ok(Unit)
    }
}

impl Observer for Meter<'_, '_> {
    fn tick(&mut self) -> Result<(), RefError> {
        self.0.tick().map_err(|e| {
            assert_eq!(e, Failure::Stm(Fault::Budget));
            RefError::Stm(Fault::Budget)
        })
    }
    fn operation(
        &mut self,
        store: &Store,
        op: Operation,
        args: &[&Value],
        logical: &Result<Value, RefError>,
    ) -> Result<(), RefError> {
        let actual = self.expand(store, op, args);
        if let Err(Failure::Stm(f @ (Fault::Budget | Fault::Conflict(_)))) = actual {
            return Err(RefError::Stm(f));
        }
        assert_eq!(actual, logical.clone().map_err(convert), "{op:?}");
        Ok(())
    }
}

// Retrying and committing the logical model and array are independent of
// stm::containers::execute. Even at K and above the reference charges ticks.
#[derive(Clone)]
struct Snapshot<'a> {
    model: Model<'a>,
    words: Vec<u32>,
}
impl Snapshot<'_> {
    fn attempt(
        &mut self,
        t: &Transaction,
        inputs: &[Value],
        trace: &mut Trace,
        budget: u32,
    ) -> Result<Value, Failure> {
        trace.record(Event::Begin)?;
        let mut mock = Mock {
            trace,
            staged: self.words.clone(),
            committed: &mut self.words,
        };
        let mut meter = Meter(Tx::new(&mut mock, d::LAYOUT, budget));
        let mut pending = self.model.clone();
        match pending.run_observed(&t.args, &t.code, inputs, &mut meter) {
            Ok(v) => {
                mock.commit()?;
                self.model = pending;
                Ok(v)
            }
            Err(e) => {
                mock.abort();
                Err(convert(e))
            }
        }
    }

    fn interpret(
        &mut self,
        t: &Transaction,
        inputs: &[Value],
        trace: &mut Trace,
        budget: u32,
        limit: u32,
    ) -> Report<Value> {
        let mut report = Report {
            result: Err(Failure::Invalid),
            attempts: 0,
            conflicts: 0,
            reasons: [0; 5],
            shortage: None,
        };
        for attempt in 1..=limit {
            report.attempts = attempt;
            match self.attempt(t, inputs, trace, budget) {
                Err(Failure::Stm(Fault::Conflict(last))) => {
                    report.conflicts += 1;
                    report.reasons[last as usize] += 1;
                    report.result = Err(Failure::RetryLimit { last });
                }
                terminal => {
                    report.result = terminal;
                    break;
                }
            }
        }
        report
    }

    fn check(
        &mut self,
        t: &Transaction,
        inputs: &[Value],
        run: impl Fn(&d::Stm<Logged>, Policy) -> Report<Value>,
    ) {
        let k = t.bounds.ticks;
        let compare = |budget, limit, inject| {
            let mut expected = self.clone();
            let mut trace = Trace {
                inject,
                ..Trace::default()
            };
            let want = expected.interpret(t, inputs, &mut trace, budget, limit);
            INITIAL.set(self.words.clone());
            LOG.set(Trace {
                inject,
                ..Trace::default()
            });
            let db = d::Stm::<Logged>::new();
            let got = run(
                &db,
                Policy::max_attempts(limit)
                    .unwrap()
                    .with_instruction_budget(budget),
            );
            let context = || {
                format!(
                    "{} {inputs:?} budget={budget} attempts={limit} inject={inject:?}",
                    t.name
                )
            };
            assert_eq!(got, want, "{}", context());
            assert_eq!(LOG.take().events, trace.events, "{}", context());
            assert_eq!(db.into_values().as_slice(), expected.words, "{}", context());
            (expected, want.result, trace.events)
        };
        let (after, baseline, events) = compare(k, 1, None);
        assert_ne!(baseline, Err(Failure::Stm(Fault::Budget)));
        assert_eq!(compare(k + 1, 1, None).1, baseline);
        let (_, metered, prefix) = compare(k - 1, 1, None);
        // Sweep all budget prefixes, stopping at the first complete path.
        for budget in 0..=k {
            let (_, result, _) = compare(budget, 1, None);
            if result != Err(Failure::Stm(Fault::Budget)) {
                assert_eq!(result, baseline);
                break;
            }
        }
        // A tight K may leave the metered attempt one tick short of commit.
        for (budget, trace, terminal) in [(k - 1, prefix, metered), (k, events, baseline)] {
            for (i, event) in trace.iter().enumerate() {
                if *event == Event::Abort {
                    continue;
                }
                let (_, once, _) = compare(budget, 1, Some(i));
                assert!(matches!(once, Err(Failure::RetryLimit { .. })));
                let (_, twice, _) = compare(budget, 2, Some(i));
                assert_eq!(twice, terminal);
            }
        }
        *self = after;
    }
}

#[test]
fn dispatch_traces_retries_and_budget_boundaries() {
    let source = include_str!("../../../stm-workloads/src/dispatch.rs");
    let module = stm_compiler::containers::compile(
        source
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
    let mut snapshot = Snapshot {
        model: Model::new(&module.store),
        words: d::Stm::<GlobalLock>::new().into_values().to_vec(),
    };
    let mut covered = std::collections::BTreeSet::new();
    macro_rules! check {
        ($op:ident,$out:ident $(,$ty:ident($arg:expr))*)=>{{
            let t=module.transactions.iter().find(|t|t.name==stringify!($op)).unwrap();
            covered.insert(stringify!($op));
            assert_eq!(t.bounds.ticks,d::$op::K);
            assert_eq!(t.program_hash(&module.store), d::$op::PROGRAM_HASH, "{}", t.name);
            snapshot.check(t,&[$($ty($arg)),*],|db,policy|{
                let r=d::$op::bind(db,$($arg),*).unwrap().run(&mut Context::<Logged,192,192>::new(),policy);
                Report{result:r.result.map($out),attempts:r.attempts,conflicts:r.conflicts,reasons:r.reasons,shortage:r.shortage}
            });
        }}
    }
    check!(first, U32);
    check!(enqueue, U32, U32(17));
    check!(move_job, U32);
    check!(receive, U32);
    check!(enqueue, U32, U32(0));
    check!(first, U32);
    check!(register, U32, U32(17), Bool(true));
    check!(register, U32, U32(17), Bool(false));
    check!(completed, U32);
    for i in 1..=10 {
        check!(put, Bool, U32(i), U32(i + 10));
    }
    check!(put, Bool, U32(6), U32(55));
    check!(lookup, U32, U32(6));
    check!(scan, U32, U32(3), U32(9));
    check!(nth, U32, U32(8));
    check!(select, U32, U32(2), U32(9), U32(5));
    check!(erase, U32, U32(0));
    check!(lookup, U32, U32(0));
    check!(add_key, Bool, U32(12));
    check!(del_key, U32, U32(12));
    check!(front, U32, U32(1));
    check!(back, U32, U32(2));
    check!(roll, U32, U32(3));
    check!(roll, U32, U32(u32::MAX));
    check!(pop, U32);
    check!(shift, U32);
    check!(append, U32, U32(42));
    check!(append, U32, U32(19));
    check!(found, Bool, U32(19));
    check!(move_node, U32, U32(1));
    check!(finish, U32);
    check!(left, U32, U32(79));
    check!(right, U32);
    assert_eq!(covered.len(), module.transactions.len());
}
