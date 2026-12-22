//! One disjoint request per generated I19 entry and its Mutex counterparts.
use std::hint::black_box;
use stm::{Backend, Error, Policy, Report};

#[path = "../../../crates/stm-bench/src/controlled/measure/engines.rs"]
mod engines;
use engines::Engine;

const N: usize = 1024;
const STRIDE: usize = 128;
const BUDGET: u32 = stm_workloads::explicit::batch::mix32768::K;
const _: () = assert!(BUDGET == 98_344);

#[cfg(mutex_single)]
type Selected = engines::Single;
#[cfg(mutex_sharded)]
type Selected = engines::Sharded;
#[cfg(not(any(mutex_single, mutex_sharded)))]
type Selected = stm_workloads::explicit::batch::Stm<super::B, N>;

type Scratch = <Selected as Engine>::Scratch;

#[derive(Clone, Copy)]
struct Condition {
    u: usize,
    w: usize,
    iterations: u32,
}

struct Request {
    ids: [usize; 16],
    salt: u32,
    limit: u32,
}

#[cfg(watermark)]
pub(super) fn buffers() -> (usize, usize) {
    (size_of::<Request>(), size_of::<Report<u32>>())
}

#[inline(never)]
fn initialize(initial: [u32; N]) -> (Selected, Scratch) {
    (<Selected as Engine>::new(initial), Selected::scratch())
}

#[inline(never)]
fn execute(store: &Selected, scratch: &mut Scratch, c: Condition, req: &Request) -> Report<u32> {
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(BUDGET);
    store.execute(scratch, c, req, policy)
}

// With a fresh zero store the sum of all inputs is zero. Use wide arithmetic
// and compare the entire image, including the unused suffix.
#[inline(never)]
fn verify(store: Selected, c: Condition, req: &Request, report: Report<u32>) {
    let salt = u64::from(req.salt);
    let mut x = salt % 65521;
    for _ in 0..c.iterations {
        x = (x * x + salt) % 65521;
    }
    assert_eq!(report.result, Ok(x as u32));
    assert_eq!(report.conflicts, 0);
    assert_eq!(
        report.attempts,
        if cfg!(any(mutex_single, mutex_sharded)) {
            0
        } else {
            1
        }
    );
    let mut expected = [0; N];
    expected[..c.w].fill(1 + x as u32 % 2);
    assert!(Engine::values(store) == expected);
}

pub(super) fn probe() {
    for (u, w, iterations) in [
        (4, 1, 0),
        (8, 1, 0),
        (16, 0, 0),
        (16, 1, 0),
        (16, 16, 0),
        (16, 1, 64),
        (16, 1, 512),
        (16, 1, 4096),
        (16, 1, 32768),
    ] {
        let c = black_box(Condition { u, w, iterations });
        let req = black_box(Request {
            ids: std::array::from_fn(|i| i),
            salt: 17,
            limit: 65520,
        });
        let initial = black_box([0; N]);
        #[cfg(watermark)]
        println!("{}-{}-{}", c.u, c.w, c.iterations);
        super::marker();
        let (store, mut scratch) = initialize(initial);
        super::marker();
        let report = black_box(execute(&store, &mut scratch, c, &req));
        super::marker();
        verify(store, c, &req, report);
    }
}
