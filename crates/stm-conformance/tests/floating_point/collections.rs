//! Exercise the same sequence, list and map operations in both storage APIs.
use super::{backends::for_backends, budget, inspect::Inspect};
use stm::{
    Fault,
    containers::{Context, Failure, Layout, List, Ring, Tree},
    segmented::header,
};
use stm_backends::Tl2;
use stm_reference::containers::{Failure as RefFailure, Model, Value};

type Backend = Inspect<Tl2>;

macro_rules! fixture {
    ($source:ident, $($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const $source: &str = stringify!($($dsl)*);
    };
}

macro_rules! stores {
    ([$($types:tt)*] $($operations:tt)*) => {
        fixture! { SHARED,
            pub mod shared {
                $($types)*
                pub shared {
                    fifo: Queue<f32, 2>, deque: Deque<f64, 2>,
                    samples: List<Sample, 2>, index: Map<u32, f64, 2>,
                    last_x: f32 = 0f32, last_y: f64 = 0f64,
                }
                $($operations)*
            }
        }
        fixture! { EXPLICIT,
            pub mod explicit {
                $($types)*
                pub store {
                    fifo: RingQueue<f32, 2>, deque: RingDeque<f64, 2>,
                    samples: List<Sample>, index: TreeMap<u32, f64, 4, 3>,
                    last_x: Var<f32>, last_y: Var<f64>,
                    pool: Pool<4, ContainerNode>,
                }
                $($operations)*
            }
        }
    };
}

stores! {
    [
        pub enum Sample { Empty, Point { x: f32, y: f64 } }
        pub struct Reading { queued: f32, front: f64, mapped: f64, x: f32, y: f64 }
    ]
    pub transaction put(x: f32, y: f64, cancel: bool) -> bool {
        write(last_x, x);
        write(last_y, y);
        fifo.push_back(x);
        deque.push_front(y);
        samples.push_back(Sample::Point { x, y });
        let inserted = index.insert(7, y);
        if cancel { abort(11); }
        inserted
    }
    pub transaction last() -> Sample {
        Sample::Point { x: read(last_x), y: read(last_y) }
    }
    pub transaction contains(x: f32, y: f64) -> bool {
        let needle = Sample::Point { x, y };
        let found = samples.contains(needle, 2);
        check((samples.peek_front() == needle) == found);
        check(samples.peek_front() != Sample::Empty);
        found
    }
    pub transaction replace(y: f64) -> f64 {
        check(!index.insert(7, y));
        index.get(7)
    }
    pub transaction take(cancel: bool) -> Reading {
        let queued = fifo.pop_front();
        let front = deque.pop_back();
        let mapped = index.remove(7);
        let sample = samples.pop_front();
        if cancel { abort(12); }
        match sample {
            Sample::Empty => { retry(); }
            Sample::Point { x, y } => { Reading { queued, front, mapped, x, y } }
        }
    }
}

struct Trial<'a, D, C> {
    schema: &'a stm_compiler::containers::Module,
    model: Model<'a>,
    db: D,
    cx: C,
    metered: bool,
}

macro_rules! check {
    ($t:ident, $m:ident::$op:ident, $expected:expr, $encode:expr $(, $arg:expr => $logical:expr)*) => {{
        use $m::$op as op;
        let tx = $t.schema.transactions.iter().find(|t| t.name == stringify!($op)).unwrap();
        assert_eq!(tx.program_hash(&$t.schema.store), op::PROGRAM_HASH);
        let bounds = tx.bounds;
        assert_eq!((bounds.ticks, bounds.reads, bounds.writes, bounds.temp_words),
            (op::K, op::READ_BOUND, op::WRITE_BOUND, op::TEMP_WORDS));
        let reference = $t.model.run(&tx.args, &tx.code, &[$($logical),*]).map_err(|e| {
            let RefFailure::Stm(f) = e else { panic!("{e:?}") };
            Failure::Stm(f)
        });
        let call = op::bind(&$t.db, $($arg),*).unwrap();
        let report = if $t.metered {
            call.run_metered(&mut $t.cx, budget(op::K))
        } else {
            call.run(&mut $t.cx, budget(op::K))
        };
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        assert_eq!(reference, $expected, "{}", tx.name);
        assert_eq!(report.result.map($encode), reference, "{}", tx.name);
    }};
}

fn float(x: f64) -> Value {
    Value::F64Bits(x.to_bits())
}

fn point(x: u32, y: u64) -> Value {
    Value::Enum {
        id: 0,
        tag: 1,
        fields: vec![Value::F32Bits(x), Value::F64Bits(y)],
    }
}

fn check_words(image: &[u32], fields: &[stm_ir::containers::Field], a: u32, b: u64) {
    let base = |i: usize| fields[i].base as usize;
    let front = |i: usize, words| base(i) + 2 + image[base(i) + 1] as usize * words;
    let wide = [b as u32, (b >> 32) as u32];
    assert_eq!(image[front(0, 1)], a);
    assert_eq!(image[front(1, 2)..][..2], wide);
    assert_eq!(image[base(4)], a);
    assert_eq!(image[base(5)..][..2], wide);
}

macro_rules! exercise {
    ($t:ident, $m:ident, $cells:expr) => {{
        use Value::{Bool, F32Bits, F64Bits};
        let encode = |v| match v {
            $m::Sample::Point { x, y } => point(x.to_bits(), y.to_bits()),
            $m::Sample::Empty => panic!("missing sample"),
        };
        let read = |v: $m::Reading| Value::Struct {
            id: 1,
            fields: vec![
                F32Bits(v.queued.to_bits()), float(v.front), float(v.mapped),
                F32Bits(v.x.to_bits()), float(v.y),
            ],
        };
        let snapshot = || Backend::snapshot::<$cells>();
        check!($t, $m::last, Ok(point(0, 0)), encode);
        for (a, b, expected) in [
            (1 << 31, 1 << 63, true),
            (0xff80_0021, 0, false),
            (0, 0x7ff8_7654_0000_0011, false),
            (0x3f80_0000, 0xfff0_0022_0000_0022, false),
        ] {
            let (x, y) = (f32::from_bits(a), f64::from_bits(b));
            let before = snapshot();
            check!($t, $m::put, Err(Failure::Stm(Fault::Aborted(11))), Bool,
                x => F32Bits(a), y => F64Bits(b), true => Bool(true));
            assert_eq!(snapshot(), before);
            check!($t, $m::put, Ok(Bool(true)), Bool,
                x => F32Bits(a), y => F64Bits(b), false => Bool(false));
            check_words(&snapshot(), $t.schema.store.fields(), a, b);
            check!($t, $m::last, Ok(point(a, b)), encode);
            let (u, v) = if expected { (0, 0) } else { (a, b) };
            check!($t, $m::contains, Ok(Bool(expected)), Bool,
                f32::from_bits(u) => F32Bits(u), f64::from_bits(v) => F64Bits(v));
            let replacement = b ^ (1 << 63);
            check!($t, $m::replace, Ok(F64Bits(replacement)), float,
                f64::from_bits(replacement) => F64Bits(replacement));
            let filled = snapshot();
            check!($t, $m::take, Err(Failure::Stm(Fault::Aborted(12))), read, true => Bool(true));
            assert_eq!(snapshot(), filled);
            let reading = Value::Struct {
                id: 1,
                fields: vec![F32Bits(a), F64Bits(b), F64Bits(replacement), F32Bits(a), F64Bits(b)],
            };
            check!($t, $m::take, Ok(reading), read, false => Bool(false));
            assert_eq!($t.model.used_nodes(), 0);
            let (prefix, capacity, width) = $t.schema.store.layout();
            let image = snapshot();
            assert_eq!(image[prefix as usize + header::FREE], capacity);
            for node in image[prefix as usize + header::WORDS..].chunks_exact(width as usize + 3) {
                assert_eq!(node[0] & 1, 0);
            }
        }
    }};
}

fn recover<B: stm::Backend>() {
    let pairs = [(0xff80_0031, 1 << 63), (1 << 31, 0x7ff0_0123_4567_89ab)];
    let db = shared::Stm::<B>::new().unwrap();
    let mut cx = shared::Context::<B>::new();
    for (i, (a, b)) in pairs.into_iter().enumerate() {
        let report = shared::put::bind(&db, f32::from_bits(a), f64::from_bits(b), false)
            .unwrap()
            .run(&mut cx, budget(shared::put::K));
        assert_eq!(report.result, Ok(i == 0), "{}", B::ID);
    }
    let values = db.into_values();
    let xs = values.fifo().map(f32::to_bits).collect::<Vec<_>>();
    let ys = values.deque().map(f64::to_bits).collect::<Vec<_>>();
    let samples = values
        .samples()
        .map(|sample| {
            let shared::Sample::Point { x, y } = sample else {
                panic!("missing sample")
            };
            (x.to_bits(), y.to_bits())
        })
        .collect::<Vec<_>>();
    let entries = values
        .index()
        .map(|(k, y)| (k, y.to_bits()))
        .collect::<Vec<_>>();
    assert_eq!(xs, [pairs[0].0, pairs[1].0]);
    assert_eq!(ys, [pairs[1].1, pairs[0].1]);
    assert_eq!(samples, pairs);
    assert_eq!(entries, [(7, pairs[1].1)]);
    assert_eq!((values.last_x.to_bits(), values.last_y.to_bits()), pairs[1]);
}

#[test]
fn recovery_preserves_nan_payloads_and_negative_zero_after_replacement() {
    for_backends!(B => recover::<B>());
}

#[test]
fn shared_sequences_and_map() {
    let schema = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
    for metered in [false, true] {
        let mut trial = Trial {
            schema: &schema,
            model: Model::new(&schema.store)
                .with_initial(vec![vec![Value::F32Bits(0)], vec![Value::F64Bits(0)]])
                .unwrap(),
            db: shared::Stm::<Backend>::new().unwrap(),
            cx: shared::Context::<Backend>::new(),
            metered,
        };
        exercise!(trial, shared, { shared::CELLS });
        let values = trial.db.into_values();
        assert_eq!((values.fifo().len(), values.deque().len()), (0, 0));
        assert_eq!((values.samples().len(), values.index().len()), (0, 0));
    }
}

#[test]
fn explicit_rings_list_and_tree_map() {
    type Index = Tree<u32, f64, 4, 3>;
    const PREFIX: usize = Ring::<f32, 2>::HEADER
        + Ring::<f64, 2>::HEADER
        + List::<explicit::Sample>::HEADER
        + Index::HEADER
        + 3;
    const N: usize = Layout::new(PREFIX, 4, Index::NODE).words();
    let schema = stm_compiler::containers::compile(EXPLICIT.parse().unwrap()).unwrap();
    for metered in [false, true] {
        let mut trial = Trial {
            schema: &schema,
            model: Model::new(&schema.store),
            db: explicit::Stm::<Backend>::new(),
            cx: Context::<Backend, N, N>::new(),
            metered,
        };
        exercise!(trial, explicit, N);
    }
}
