#![forbid(unsafe_code)]
//! Compare the two generated budget paths with independently interpreted
//! logical operations. Both the compiler and the macro see the same DSL.
use stm::{Backend, Fault, Policy, containers::Failure};
use stm_backends::*;
use stm_compiler::containers::{Module, compile};
use stm_reference::containers::{Failure as ReferenceFailure, Model, Value};
use stm_spi::SegmentedBackend;

macro_rules! fixture {
    ($source:ident, $($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const $source: &str = stringify!($($dsl)*);
    };
}

fixture! { FIXED,
    pub mod batch {
        pub struct Record { id: u32, amount: i64 }
        pub shared {
            total: u32 = 0,
            latest: [Record; 1] = [Record { id: 0, amount: 0 }],
            q: Queue<u32, 12>, d: Deque<u32, 12>, l: List<u32, 12>,
            m: Map<u32, u32, 12>, s: Set<u32, 12>,
            q1: Queue<u32, 1>, d1: Deque<u32, 1>, l1: List<u32, 1>,
            m1: Map<u32, u32, 1>, s1: Set<u32, 1>,
        }
        fn magnitude(x: i64) -> u32 {
            if x < 0i64 { return cast::<u32>(-x); }
            cast::<u32>(x)
        }
        pub transaction update(x: i64) -> u32 {
            write(latest[0], Record { amount: x, id: 0 });
            write(latest[0].id, magnitude(read(latest[0].amount)));
            let current = read(latest[0]);
            write(total, read(total) + current.id);
            read(total)
        }
        pub transaction add(k: u32, single: bool) -> u32 {
            if single {
                q1.push_back(k);
                d1.push_front(k);
                l1.insert(0,k,1);
                check(m1.insert(k,k));
                check(s1.insert(k));
                return s1.len();
            }
            q.push_back(k);
            d.push_front(k);
            l.push_back(k);
            check(m.insert(k,k));
            check(s.insert(k));
            s.len()
        }
        pub transaction extra(which: u32) -> u32 {
            if which == 0 { q.push_back(99); }
            if which == 1 { d.push_back(99); }
            if which == 2 { l.insert(0,99,1); }
            if which == 3 { m.insert(99,99); }
            if which == 4 { s.insert(99); }
            if which == 5 { q1.push_back(99); }
            if which == 6 { d1.push_front(99); }
            if which == 7 { l1.push_back(99); }
            if which == 8 { m1.insert(99,99); }
            if which == 9 { s1.insert(99); }
            0
        }
        pub transaction replace(k: u32) -> u32 {
            check(!m.insert(k,42));
            check(!s.insert(k));
            check(!m1.insert(17,42));
            check(!s1.insert(17));
            m.get(k) + m1.get(17)
        }
        pub transaction rollback() -> u32 {
            let k = q.pop_front();
            d.pop_back();
            l.remove(0,1);
            m.remove(k);
            s.remove(k);
            write(total,99);
            q1.push_back(k);
            0
        }
        pub transaction take() -> u32 {
            let k = q.pop_front();
            check(d.pop_back() == k);
            check(l.pop_front() == k);
            check(s.at(0,1) == k);
            s.remove(k);
            m.remove(k)
        }
        pub transaction count() -> u32 { read(total) }
    }
}

fixture! { MIXED,
    pub mod exchange {
        pub shared {
            pending: List<u32, 3>,
            #[growable(initial = 1)]
            completed: Deque<u32, 1>,
        }
        pub transaction load(k: u32) -> u32 { pending.push_back(k); pending.len() }
        pub transaction send(i: u32) -> u32 {
            pending.move_to(completed, i, 2);
            completed.peek_back()
        }
        pub transaction restore() -> u32 {
            completed.move_to(pending);
            pending.peek_back()
        }
    }
}

fn convert(e: ReferenceFailure) -> Failure {
    match e {
        ReferenceFailure::Invalid => Failure::Invalid,
        ReferenceFailure::Empty => Failure::Empty,
        ReferenceFailure::Full => Failure::Full,
        ReferenceFailure::StillReferenced => Failure::StillReferenced,
        ReferenceFailure::Missing => Failure::Missing,
        ReferenceFailure::Limit => Failure::Limit,
        ReferenceFailure::PoolExhausted => Failure::PoolExhausted,
        ReferenceFailure::Stm(f) => Failure::Stm(f),
    }
}

struct Case<'a, D, C> {
    module: &'a Module,
    model: Model<'a>,
    db: D,
    cx: C,
    metered: bool,
}

macro_rules! compare {
    ($case:ident, $module:ident::$op:ident, $expected:expr $(,$kind:ident($arg:expr))* $(=> $field:ident)?) => {{
        let tx = $case.module.transactions.iter().find(|t|t.name == stringify!($op)).unwrap();
        use $module::$op as op;
        assert_eq!(tx.program_hash(&$case.module.store), op::PROGRAM_HASH);
        assert_eq!((tx.bounds.ticks,tx.bounds.reads,tx.bounds.writes,tx.bounds.temp_words),
            (op::K,op::READ_BOUND,op::WRITE_BOUND,op::TEMP_WORDS));
        let inputs = [$(Value::$kind($arg)),*];
        let logical = $case.model.run(&tx.args,&tx.code,&inputs).map_err(convert);
        let policy = Policy::max_attempts(2).unwrap().with_instruction_budget(op::K);
        let call = op::bind(&$case.db,$($arg),*).unwrap();
        let report = if $case.metered {
            call.run_metered(&mut $case.cx,policy)
        } else {
            call.run(&mut $case.cx,policy)
        };
        assert_eq!(report.attempts,1);
        assert_eq!(report.result.map(Value::U32),logical,"{} {inputs:?}",tx.name);
        assert_eq!(report.result,$expected,"{} {inputs:?}",tx.name);
        $(report.$field)?
    }};
}

fn fixed<B: Backend>(module: &Module, metered: bool) {
    let record = Value::Struct {
        id: 0,
        fields: vec![Value::U32(0), Value::I64(0)],
    };
    let mut case = Case {
        module,
        model: Model::new(&module.store)
            .with_initial(vec![vec![Value::U32(0)], vec![record]])
            .unwrap(),
        db: batch::Stm::<B>::new().unwrap(),
        cx: batch::Context::<B>::new(),
        metered,
    };
    compare!(case, batch::update, Ok(6), I64(-6));
    compare!(case, batch::update, Ok(11), I64(5));
    for bad in [i64::MIN, i64::from(u32::MAX) + 1] {
        compare!(
            case,
            batch::update,
            Err(Failure::Stm(Fault::Arithmetic)),
            I64(bad)
        );
    }
    compare!(case, batch::add, Ok(1), U32(17), Bool(true));
    for i in 0..12 {
        compare!(case, batch::add, Ok(i + 1), U32(i), Bool(false));
    }
    for which in 0..10 {
        compare!(case, batch::extra, Err(Failure::Full), U32(which));
    }
    compare!(case, batch::replace, Ok(84), U32(5));
    compare!(case, batch::rollback, Err(Failure::Full));
    compare!(case, batch::count, Ok(11));
    for i in 0..12 {
        compare!(case, batch::take, Ok(if i == 5 { 42 } else { i }));
    }
    compare!(case, batch::take, Err(Failure::Empty));
    assert_eq!(case.model.used_nodes(), 3);
    let values = case.db.into_values();
    assert_eq!(values.total, 11);
    assert_eq!(values.latest, [batch::Record { id: 5, amount: 5 }]);
    assert!(values.q().eq([]) && values.d().eq([]) && values.l().eq([]));
    assert!(values.m().eq([]) && values.s().eq([]));
    assert!(values.q1().eq([17]) && values.d1().eq([17]) && values.l1().eq([17]));
    assert!(values.m1().eq([(17, 42)]) && values.s1().eq([17]));
}

fn mixed<B: SegmentedBackend>(module: &Module, metered: bool) {
    let builder = exchange::Stm::<B>::hosted(stm_host::Host);
    let budget = builder.initial_bytes().unwrap();
    let mut case = Case {
        module,
        model: Model::new(&module.store),
        db: builder.budget(budget).new().unwrap(),
        cx: exchange::Context::<B>::new(),
        metered,
    };
    for i in 1..=3 {
        compare!(case, exchange::load, Ok(i), U32(i));
    }
    compare!(case, exchange::send, Err(Failure::Limit), U32(2));
    compare!(case, exchange::send, Err(Failure::Missing), U32(3));
    compare!(case, exchange::send, Ok(2), U32(1));
    compare!(case, exchange::send, Err(Failure::Full), U32(0));
    compare!(case, exchange::restore, Ok(2));
    compare!(case, exchange::restore, Err(Failure::Empty));
    compare!(case, exchange::send, Ok(1), U32(0));
    let values = case.db.into_values().unwrap();
    assert!(values.pending().eq([3, 2]));
    assert!(values.completed().eq([1]));
}

macro_rules! backend {
    ($name:ident,$ty:ty) => {
        #[test]
        fn $name() {
            let regular = compile(FIXED.parse().unwrap()).unwrap();
            let hosted = compile(MIXED.parse().unwrap()).unwrap();
            for metered in [false, true] {
                fixed::<$ty>(&regular, metered);
                mixed::<$ty>(&hosted, metered);
            }
        }
    };
}

backend!(global, GlobalLock);
backend!(tl2, Tl2);
backend!(norec, Norec);
backend!(dctl, Dctl);
backend!(dcotl, Dcotl);
backend!(two_plsf, TwoPlsf);
backend!(multiverse, Multiverse);

#[cfg(feature = "version32")]
mod narrow {
    use super::*;
    backend!(tl2, stm_backends::v32::Tl2);
    backend!(norec, stm_backends::v32::Norec);
    backend!(dctl, stm_backends::v32::Dctl);
    backend!(dcotl, stm_backends::v32::Dcotl);
    backend!(two_plsf, stm_backends::v32::TwoPlsf);
    backend!(multiverse, stm_backends::v32::Multiverse);
}

fixture! { BOUNDED,
    pub mod bounded_passes {
        pub shared { cells: [u32; 4] = [0; 4], calls: u32 = 0 }
        fn start(n: u32) -> u32 {
            write(calls, read(calls) + 1);
            n
        }
        fn select(n: u32) -> u32 {
            for i in 0..bounded(n, 4) {
                if i == 1 { return i; }
            }
            4
        }
        pub transaction reserve(n: u32, base: u32) -> u32 {
            let expected = 0;
            for i in 0..bounded(start(n), 4) {
                if read(cells[i]) != expected { return 0; }
            }
            for i in 0..bounded(n, 4) {
                write(cells[i], base + i);
            }
            1
        }
        pub transaction selected(n: u32) -> u32 { read(cells[select(n)]) }
        pub transaction restore(n: u32) -> u32 {
            or_else({
                for i in 0..bounded(n, 4) {
                    write(cells[i], i);
                    let v = or_else({ write(cells[i], 99); retry(); }, { read(cells[i]) });
                    check(v < 3);
                }
                0
            }, { read(cells[3]) })
        }
    }
}

fn passes<B: Backend>(module: &Module, metered: bool)
where
    for<'a> B::Tx<
        'a,
        { bounded_passes::CELLS },
        { bounded_passes::READ_BOUND },
        { bounded_passes::WRITE_BOUND },
    >: stm::BranchWrites,
{
    use bounded_passes::*;
    let mut case = Case {
        module,
        model: Model::new(&module.store)
            .with_initial(vec![vec![Value::U32(0); 4], vec![Value::U32(0)]])
            .unwrap(),
        db: Stm::<B>::new().unwrap(),
        cx: Context::<B>::new(),
        metered,
    };
    compare!(case, bounded_passes::reserve, Ok(1), U32(0), U32(9));
    compare!(
        case,
        bounded_passes::reserve,
        Err(Failure::Stm(Fault::OutOfBounds)),
        U32(5),
        U32(9)
    );
    compare!(
        case,
        bounded_passes::reserve,
        Err(Failure::Stm(Fault::Arithmetic)),
        U32(4),
        U32(u32::MAX - 2)
    );
    let call = reserve::bind(&case.db, 4, 7).unwrap();
    let low = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(reserve::K - 1);
    assert_eq!(
        call.run(&mut case.cx, low).result,
        Err(Failure::Stm(Fault::Budget))
    );
    compare!(case, bounded_passes::reserve, Ok(1), U32(4), U32(7));
    compare!(case, bounded_passes::reserve, Ok(0), U32(4), U32(1));
    compare!(case, bounded_passes::selected, Ok(8), U32(2));
    compare!(
        case,
        bounded_passes::selected,
        Err(Failure::Stm(Fault::OutOfBounds)),
        U32(1)
    );
    compare!(case, bounded_passes::restore, Ok(10), U32(4));
    let state = case.db.into_values();
    assert_eq!((state.cells, state.calls), ([7, 8, 9, 10], 3));
}

#[test]
fn bounded_passes_match_the_reference_and_restore_prior_iterations() {
    let module = compile(BOUNDED.parse().unwrap()).unwrap();
    let restore = module
        .transactions
        .iter()
        .find(|t| t.name == "restore")
        .unwrap();
    assert_eq!(restore.branch_writes, [0, 4]);
    for metered in [false, true] {
        passes::<GlobalLock>(&module, metered);
        passes::<Tl2>(&module, metered);
        passes::<SsStm>(&module, metered);
        #[cfg(feature = "version-groups")]
        passes::<GroupedSsStm<bounded_passes::__VersionGroups>>(&module, metered);
    }
}

#[cfg(feature = "version-groups")]
mod grouped_pool {
    use super::*;
    use stm_spi::VersionGroups;

    fixture! { SOURCE,
        pub mod work {
            pub struct Record { id: u32, amount: u64 }
            pub shared {
                latest: Record = Record { id: 0, amount: 4294967296 },
                incoming: Queue<Record, 1>,
                #[growable] pending: List<Record, 65>,
                #[growable] active: List<Record, 1>,
                #[growable] fifo: Queue<Record, 2>,
                #[growable] buffer: Deque<Record, 2>,
                #[growable] entries: Map<u64, Record, 12>,
                #[growable] keys: Set<u64, 12>,
            }
            fn amount(id: u32) -> u64 { 0x100000000u64 + cast::<u64>(id) }
            pub transaction add(id: u32) -> u32 {
                let item = Record { id: id, amount: amount(id) };
                write(latest, item);
                incoming.push_back(item);
                incoming.move_to(pending);
                pending.len()
            }
            pub transaction last() -> u32 {
                let item = read(latest);
                check(item.amount == amount(item.id));
                item.id
            }
            pub transaction stage() -> u32 {
                pending.move_to(active, 0, 1);
                active.move_to(fifo, 0, 1);
                fifo.move_to(buffer);
                let item = buffer.peek_front();
                check(item.amount == amount(item.id));
                item.id
            }
            pub transaction save() -> u32 {
                let item = buffer.pop_front();
                check(entries.insert(item.amount, item));
                check(keys.insert(item.amount));
                entries.len()
            }
            pub transaction replace(id: u32, new_id: u32) -> u32 {
                let item = Record { id: new_id, amount: amount(new_id) };
                check(!entries.insert(amount(id), item));
                let found = entries.get(amount(id));
                found.id
            }
            pub transaction remove(id: u32, extra: u32) -> u32 {
                let key = keys.at(0, 1);
                check(key == amount(id));
                keys.remove(key);
                let item = entries.remove(key);
                check(item.amount == amount(item.id));
                write(latest, item);
                item.id + extra
            }
        }
    }

    #[test]
    fn grouped_prefix_and_recycled_nodes_match_the_model_across_segments() {
        use work::*;
        type B = GroupedSsStmWithCounters<__VersionGroups>;
        assert_eq!((INITIAL_SEGMENTS, SEGMENTS, PER_SEGMENT), (0, 2, 64));
        assert_eq!(__VersionGroups::FIXED, [(0, 0), (1, 0), (2, 0)]);
        // The first map value uses a singleton child slot and a paired suffix.
        assert_eq!(&__VersionGroups::NODE_HEADS[5..8], [5, 6, 6]);
        let module = compile(SOURCE.parse().unwrap()).unwrap();
        for metered in [false, true] {
            let builder = Stm::<B>::hosted(stm_host::Host);
            let budget = builder.maximum_bytes().unwrap();
            let mut case = Case {
                module: &module,
                model: Model::new(&module.store)
                    .with_initial(vec![vec![Value::Struct {
                        id: 0,
                        fields: vec![Value::U32(0), Value::U64(1 << 32)],
                    }]])
                    .unwrap(),
                db: builder.budget(budget).new().unwrap(),
                cx: Context::<B>::new(),
                metered,
            };
            let policy = Policy::max_attempts(2)
                .unwrap()
                .with_instruction_budget(u32::MAX);
            let mut manager = stm_host::Manager::<B>::new(policy).unwrap();
            for id in 1..=65 {
                if id == 1 || id == 65 {
                    let shortage = compare!(case, work::add, Err(Failure::PoolExhausted),
                        U32(id) => shortage)
                    .unwrap();
                    compare!(case, work::last, Ok(id - 1));
                    case.db
                        .management()
                        .reserve(shortage, &mut manager)
                        .result
                        .unwrap()
                        .unwrap()
                        .prepare(&mut manager)
                        .unwrap()
                        .publish(&mut manager)
                        .result
                        .unwrap();
                    case.model.publish(1).unwrap();
                }
                compare!(case, work::add, Ok(id), U32(id));
            }
            compare!(case, work::add, Err(Failure::Full), U32(66));
            compare!(case, work::last, Ok(65));

            // Relink a live list node, then free and reuse it for blocks
            // and pages. Keep the second segment live through tree repair.
            for id in 1..=12 {
                compare!(case, work::stage, Ok(id));
                compare!(case, work::save, Ok(id));
                if id == 1 {
                    case.cx.take_counters().unwrap();
                    compare!(case, work::replace, Ok(42), U32(1), U32(42));
                    assert_eq!(case.cx.take_counters().unwrap().cas_attempts, Some(2));
                }
            }
            // The first deletion merges pages before the arithmetic fault.
            compare!(
                case,
                work::remove,
                Err(Failure::Stm(Fault::Arithmetic)),
                U32(1),
                U32(u32::MAX)
            );
            compare!(case, work::last, Ok(65));
            for id in 1..=12 {
                compare!(
                    case,
                    work::remove,
                    Ok(if id == 1 { 42 } else { id }),
                    U32(id),
                    U32(0)
                );
            }
            assert_eq!(case.model.used_nodes(), 53);
            let values = case.db.into_values().unwrap();
            assert_eq!(
                values.latest,
                Record {
                    id: 12,
                    amount: (1 << 32) + 12
                }
            );
            assert!(values.pending().eq((13..=65).map(|id| Record {
                id,
                amount: (1 << 32) + u64::from(id)
            })));
            assert!(values.incoming().eq([]) && values.active().eq([]));
            assert!(values.fifo().eq([]) && values.buffer().eq([]));
            assert!(values.entries().eq([]) && values.keys().eq([]));
        }
    }
}

#[path = "shared_model/growing.rs"]
mod growing;
