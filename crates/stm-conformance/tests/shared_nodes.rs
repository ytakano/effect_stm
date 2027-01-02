//! C09 for shared pools. Check every slot, dead payload and free-list entry
//! between requests, without adding inspection handles to the public API.
#![forbid(unsafe_code)]
#[path = "support/backends.rs"]
mod backends;
#[path = "sequential/inspect.rs"]
mod inspect;

use inspect::Inspect;
use stm::{Backend, Fault, Policy, containers::Failure};
use stm_reference::containers::{Failure as RefFailure, Model, Value};
use stm_workloads::graph;

#[test]
fn removing_one_of_two_edges_rolls_back_the_cut() {
    use graph::*;
    type B = Inspect<stm_backends::SsStm>;
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    let policy = Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(setup::K.max(remove_b::K));
    setup::bind(&db)
        .unwrap()
        .run(&mut cx, policy)
        .result
        .unwrap();
    let before = B::snapshot::<CELLS>();
    assert_eq!(before, [0, 3, 2, 42, 0, 3, 1, 1, 5, 3, 1, 3, 5, 6, 7]);
    let failed = remove_b::bind(&db, false).unwrap().run(&mut cx, policy);
    assert_eq!(failed.result, Err(Failure::StillReferenced));
    assert_eq!((failed.attempts, failed.conflicts), (1, 0));
    assert_eq!(B::snapshot::<CELLS>(), before);
    assert_eq!(
        remove_b::bind(&db, true)
            .unwrap()
            .run_metered(&mut cx, policy)
            .result,
        Ok(42)
    );
    assert_eq!(
        B::snapshot::<CELLS>(),
        [1, 2, 0, 42, 0, 3, 1, 1, 0, 3, 1, 3, 0, 6, 7]
    );
}

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fixture! {
    pub mod network {
        pub struct Node { a: Ref<Node>, data: u64, b: Ref<Node> }
        pub shared { x: Ref<p>, y: Ref<p>, z: Ref<p>, p: Pool<Node,3> }
        fn root(i:u32) -> Ref<p> {
            if i == 0 { return read(x); }
            if i == 1 { return read(y); }
            if i == 2 { return read(z); }
            null(p)
        }
        fn set(i:u32, r:Ref<p>) -> bool {
            if i == 0 { write(x,r); return true; }
            if i == 1 { write(y,r); return true; }
            write(z,r);
            true
        }
        pub transaction change(op:u32, i:u32, j:u32, data:u64) -> u64 {
            let src = root(i);
            if op == 0 {
                if !is_null(src) { abort(1); }
                let fresh = alloc(p);
                write(p[fresh].data, data);
                let ok = set(i, fresh);
                return read(p[fresh].data);
            }
            let dst = root(j);
            if op == 1 { write(p[src].a,dst); }
            if op == 2 { write(p[src].b,dst); }
            if op == 3 {
                let old = read(p[src]);
                write(p[src],Node { a:old.b, data:old.data, b:old.a });
            }
            if op == 4 { write(p[src],read(p[dst])); }
            if op == 5 {
                let ok = set(i,null(p));
                free(p,src);
                return 0u64;
            }
            if op == 6 { write(p[src],Node {a:dst,data,b:dst}); }
            if op == 7 { write(p[src].data,data); }
            read(p[src].data)
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Slot {
    generation: u32,
    live: bool,
    edges: [Option<usize>; 2],
    data: u64,
}

#[derive(Clone, Default)]
struct Graph {
    roots: [Option<usize>; 3],
    slots: [Slot; 3],
    free: Vec<usize>,
}

impl Graph {
    fn incoming(&self, target: usize) -> u32 {
        self.roots
            .iter()
            .chain(self.slots.iter().filter(|s| s.live).flat_map(|s| &s.edges))
            .filter(|r| **r == Some(target))
            .count() as u32
    }

    fn change(&mut self, op: u32, i: usize, j: usize, data: u64) -> Result<u64, Failure> {
        if op == 0 {
            if self.roots[i].is_some() {
                return Err(Failure::Stm(Fault::Aborted(1)));
            }
            let index = self.free.pop().unwrap();
            self.roots[i] = Some(index);
            self.slots[index] = Slot {
                generation: self.slots[index].generation + 1,
                live: true,
                data,
                edges: [None; 2],
            };
            return Ok(data);
        }
        let invalid = Failure::Stm(Fault::InvalidRef);
        let src = self.roots[i].ok_or(invalid)?;
        let dst = self.roots.get(j).copied().flatten();
        match op {
            1 | 2 => self.slots[src].edges[op as usize - 1] = dst,
            3 => self.slots[src].edges.swap(0, 1),
            4 => {
                let other = self.slots[dst.ok_or(invalid)?];
                self.slots[src].edges = other.edges;
                self.slots[src].data = other.data;
            }
            5 => {
                if self.incoming(src) != 1 {
                    return Err(Failure::StillReferenced);
                }
                self.roots[i] = None;
                self.slots[src].edges = [None; 2];
                self.slots[src].live = false;
                self.free.push(src);
                return Ok(0);
            }
            6 => {
                self.slots[src].edges = [dst; 2];
                self.slots[src].data = data;
            }
            7 => self.slots[src].data = data,
            _ => unreachable!(),
        }
        Ok(self.slots[src].data)
    }

    fn image(&self) -> [u32; network::CELLS] {
        let id = |r: Option<usize>| {
            r.map_or(0, |i| {
                assert!(self.slots[i].live);
                (self.slots[i].generation << 2) + i as u32 + 1
            })
        };
        let mut words = [0; 22];
        words[..3].copy_from_slice(&self.roots.map(id));
        let mut head = 0;
        for &i in &self.free {
            words[5 + i * 6] = head;
            head = i as u32 + 1;
        }
        words[3] = head;
        for (i, slot) in self.slots.iter().enumerate() {
            let pos = 4 + i * 6;
            words[pos] = 2 * slot.generation + u32::from(slot.live);
            if slot.live {
                words[pos + 1] = self.incoming(i);
            }
            words[pos + 2] = id(slot.edges[0]);
            words[pos + 3] = slot.data as u32;
            words[pos + 4] = (slot.data >> 32) as u32;
            words[pos + 5] = id(slot.edges[1]);
        }
        words
    }
}

fn convert(err: RefFailure) -> Failure {
    match err {
        RefFailure::StillReferenced => Failure::StillReferenced,
        RefFailure::Full => Failure::Full,
        RefFailure::Stm(f) => Failure::Stm(f),
        _ => panic!("unexpected failure {err:?}"),
    }
}

fn replay<B: Backend>(module: &stm_compiler::containers::Module) {
    use network::*;
    let tx = &module.transactions[0];
    assert_eq!(tx.program_hash(&module.store), change::PROGRAM_HASH);
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(change::K);
    for seed in 1..=100u64 {
        let mut state = seed;
        let mut model = Model::new(&module.store);
        let mut plain = Graph {
            free: vec![2, 1, 0],
            ..Graph::default()
        };
        let db = Stm::<Inspect<B>>::new().unwrap();
        let mut cx = Context::<Inspect<B>>::new();
        for step in 0..1000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let op = (state % 8) as u32;
            let i = ((state >> 8) % 3) as u32;
            let j = ((state >> 16) % 4) as u32;
            let expected = plain.change(op, i as usize, j as usize, state);
            let result = model.run(
                &tx.args,
                &tx.code,
                &[
                    Value::U32(op),
                    Value::U32(i),
                    Value::U32(j),
                    Value::U64(state),
                ],
            );
            assert_eq!(
                result.map_err(convert),
                expected.map(Value::U64),
                "model {seed}/{step}"
            );
            let call = change::bind(&db, op, i, j, state).unwrap();
            let result = if step % 2 == 0 {
                call.run(&mut cx, policy)
            } else {
                call.run_metered(&mut cx, policy)
            };
            assert_eq!(result.result, expected, "{} {seed}/{step}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot_with_clock_retry::<CELLS>(
                    B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-")
                ),
                plain.image(),
                "{} {seed}/{step}",
                B::ID
            );
        }
    }
}

#[test]
fn c09_every_cell_matches_recounted_incoming_edges() {
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    backends::for_backends!(fixed B => replay::<B>(&module));
}

#[path = "shared_nodes/costs.rs"]
mod costs;
#[path = "or_else/logged.rs"]
mod logged;

mod unreachable_graph {
    use super::*;

    fixture! {
        pub mod isolated {
            pub struct Node { next: Ref<Node> }
            pub shared { p: Pool<Node, 2>, root: Ref<p> }
            pub transaction run(mode: u32) -> bool {
                if mode == 0 {
                    let b = alloc(p);
                    let a = alloc(p);
                    write(root,b);
                    write(p[a].next,b);
                    return true;
                }
                if mode == 1 { return is_null(alloc(p)); }
                let b = read(root);
                write(root,null(p));
                free(p,b);
                true
            }
        }
    }

    #[test]
    fn unreachable_nodes_keep_their_slot_and_edges() {
        type B = Inspect<stm_backends::Tl2>;
        let db = isolated::Stm::<B>::new().unwrap();
        let mut cx = isolated::Context::<B>::new();
        let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let tx = &module.transactions[0];
        let mut model = Model::new(&module.store);
        for (mode, expected) in [
            (0, Ok(true)),
            (1, Err(Failure::Full)),
            (2, Err(Failure::StillReferenced)),
        ] {
            let report = isolated::run::bind(&db, mode)
                .unwrap()
                .run(&mut cx, Policy::max_attempts(1).unwrap());
            assert_eq!(report.result, expected);
            let result = model.run(&tx.args, &tx.code, &[Value::U32(mode)]);
            assert_eq!(result.map_err(convert), expected.map(Value::Bool));
            assert_eq!(B::snapshot::<8>(), [0, 3, 2, 0, 3, 0, 5, 5]);
        }
    }
}

#[test]
fn cut_a_cycle_before_freeing_its_nodes() {
    use network::*;
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = &module.transactions[0];
    let mut model = Model::new(&module.store);
    let db = Stm::<stm_backends::SsStm>::new().unwrap();
    let mut cx = Context::<stm_backends::SsStm>::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(change::K);
    let blocked = Err(Failure::StillReferenced);
    for (op, i, j, expected) in [
        (0, 0, 0, Ok(42)),
        (0, 1, 0, Ok(42)),
        (1, 0, 1, Ok(42)), // X -> Y
        (1, 1, 0, Ok(42)), // Y -> X
        (5, 0, 0, blocked),
        (5, 1, 0, blocked),
        (1, 1, 3, Ok(42)), // Cut Y -> X.
        (5, 0, 0, Ok(0)),  // Release X and its edge to Y.
        (2, 1, 1, Ok(42)), // Y -> Y
        (5, 1, 0, blocked),
        (2, 1, 3, Ok(42)),
        (5, 1, 0, Ok(0)),
    ] {
        let args = [Value::U32(op), Value::U32(i), Value::U32(j), Value::U64(42)];
        let logical = model.run(&tx.args, &tx.code, &args);
        assert_eq!(logical.map_err(convert), expected.map(Value::U64));
        let actual = change::bind(&db, op, i, j, 42)
            .unwrap()
            .run(&mut cx, policy);
        assert_eq!(actual.result, expected);
    }
}
