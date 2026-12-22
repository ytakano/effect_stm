//! Deterministic one-worker samples for the fixed workloads and the RQ1 pair.
use super::{B, marker};
use std::hint::black_box;
use stm::{Policy, containers::Failure};

#[cfg(rq1)]
use crate::bodies as workloads;
#[cfg(not(rq1))]
use stm_workloads as workloads;

#[cfg(any(
    workload = "private-inc",
    workload = "hot-inc",
    workload = "read8",
    workload = "mixed",
    workload = "transfer"
))]
use workloads::bank as db;
#[cfg(workload = "bit-flip")]
use workloads::bits as db;
#[cfg(workload = "array-sum8")]
use workloads::loops as db;
#[cfg(all(not(rq1), workload = "list8"))]
use workloads::measured::nodes as db;
#[cfg(all(not(rq1), workload = "ring"))]
use workloads::measured::ring as db;
#[cfg(all(rq1, workload = "list8"))]
use workloads::nodes as db;
#[cfg(all(rq1, workload = "ring"))]
use workloads::ring as db;

const R: usize = if cfg!(any(
    workload = "bit-flip",
    workload = "array-sum8",
    workload = "list8",
    workload = "ring"
)) {
    17
} else {
    16
};
const COUNT: usize = if cfg!(workload = "ring") { 514 } else { 10 };
const POLICY: Policy = match Policy::max_attempts(1) {
    Ok(policy) => policy.with_instruction_budget(256),
    Err(_) => panic!("invalid probe policy"),
};
const _: () = assert!(db::FIXED_CELLS == 1024);
type State = (db::Stm<B>, db::Context<B, R, 8>);
type Record = (Result<u32, Failure>, u32, u32);

#[derive(Clone, Copy)]
enum Request {
    #[cfg(any(workload = "private-inc", workload = "hot-inc"))]
    Increment(u32),
    #[cfg(any(workload = "read8", workload = "mixed"))]
    Read([u32; 8]),
    #[cfg(any(workload = "transfer", workload = "mixed"))]
    Transfer(u32, u32, u32),
    #[cfg(workload = "bit-flip")]
    Flip(u32),
    #[cfg(workload = "array-sum8")]
    Sum(u32),
    #[cfg(workload = "ring")]
    Enqueue(u32),
    #[cfg(workload = "ring")]
    Dequeue,
    #[cfg(workload = "list8")]
    Contains(u32),
    #[cfg(workload = "list8")]
    Swap,
}
use Request::*;

fn requests() -> [Request; COUNT] {
    #[cfg(any(workload = "private-inc", workload = "hot-inc"))]
    let stream = [Increment(0); COUNT]; // Worker zero owns cell zero.
    #[cfg(workload = "read8")]
    let stream =
        std::array::from_fn(|i| Read(std::array::from_fn(|j| ((i + 147 * j) % 1024) as u32)));
    #[cfg(workload = "transfer")]
    let stream = std::array::from_fn(|i| {
        let a = i as u32;
        let b = 1023 - a;
        if i % 2 == 0 {
            Transfer(a, b, 1)
        } else {
            Transfer(b, a, 1)
        }
    });
    #[cfg(workload = "mixed")]
    let stream = std::array::from_fn(|i| {
        if i == 4 {
            Transfer(7, 0, 1)
        } else {
            Read([0, 1, 2, 3, 4, 5, 6, 7])
        }
    });
    #[cfg(workload = "bit-flip")]
    let stream = [0, 31, 1, 12, 31, 0, 17, 2, 30, 31].map(Flip);
    #[cfg(workload = "array-sum8")]
    let stream = [0, 16, 48, 24, 512, 240, 64, 8, 256, 1016].map(Sum);
    #[cfg(workload = "ring")]
    let stream = std::array::from_fn(|i| {
        // Alternate pair order and drive both cursors past wraparound.
        if i % 2 == (i / 2) % 2 {
            Enqueue(129 + (i / 2) as u32)
        } else {
            Dequeue
        }
    });
    #[cfg(workload = "list8")]
    let stream = [
        Contains(1),
        Contains(5),
        Swap,
        Contains(2),
        Contains(8),
        Contains(3),
        Contains(7),
        Contains(4),
        Contains(6),
        Contains(0),
    ];
    stream
}

fn initial() -> db::Initial {
    #[cfg(workload = "ring")]
    let image = db::Initial {
        queue: std::array::from_fn(|i| if i < 128 { i as u32 + 1 } else { 0 }),
        head: 0,
        tail: 128,
        padding: [0; 766],
    };
    #[cfg(workload = "list8")]
    let image = db::Initial {
        root: 1,
        nodes: std::array::from_fn(|i| db::ListNode {
            value: if i < 8 { i as u32 + 1 } else { 0 },
            next: if i < 7 { i as u32 + 2 } else { 0 },
        }),
        padding: [0; 959],
    };
    #[cfg(workload = "array-sum8")]
    let image = db::Initial {
        values: std::array::from_fn(|i| i as u32),
    };
    #[cfg(any(workload = "bit-flip", workload = "private-inc", workload = "hot-inc"))]
    let image = db::Initial { values: [0; 1024] };
    #[cfg(any(workload = "read8", workload = "transfer", workload = "mixed"))]
    let image = db::Initial {
        values: [10_000_000; 1024],
    };
    image
}

#[inline(never)]
fn initialize(image: db::Initial) -> State {
    (db::Stm::with_initial(image).unwrap(), db::Context::new())
}

#[inline(never)]
fn execute((store, cx): &mut State, input: &[Request], output: &mut [Record]) {
    macro_rules! run {
        ($call:expr) => {{
            let call = $call.expect("valid probe request");
            #[cfg(handwritten)]
            let report = call.run_handwritten(cx, POLICY);
            #[cfg(not(handwritten))]
            let report = call.run(cx, POLICY);
            report
        }};
    }
    for (&request, slot) in input.iter().zip(output) {
        let report = match request {
            #[cfg(any(workload = "private-inc", workload = "hot-inc"))]
            Increment(i) => run!(db::increment::bind(store, i)),
            #[cfg(any(workload = "read8", workload = "mixed"))]
            Read([a, b, c, d, e, f, g, h]) => run!(db::read8::bind(store, a, b, c, d, e, f, g, h)),
            #[cfg(any(workload = "transfer", workload = "mixed"))]
            Transfer(a, b, n) => run!(db::transfer::bind(store, a, b, n)),
            #[cfg(workload = "bit-flip")]
            Flip(bit) => run!(db::bit_flip::bind(store, 0, bit)),
            #[cfg(workload = "array-sum8")]
            Sum(base) => run!(db::sum8::bind(store, base)),
            #[cfg(workload = "ring")]
            Enqueue(id) => run!(db::enqueue::bind(store, id)),
            #[cfg(workload = "ring")]
            Dequeue => run!(db::dequeue::bind(store)),
            #[cfg(workload = "list8")]
            Contains(key) => run!(db::contains8::bind(store, key)),
            #[cfg(workload = "list8")]
            Swap => run!(db::swap_front::bind(store)),
        };
        *slot = (report.result, report.attempts, report.conflicts);
    }
}

// Replay only the fixed samples. Each list sample contains one swap.
fn expected(image: &mut db::Initial, request: Request) -> u32 {
    match request {
        #[cfg(any(workload = "private-inc", workload = "hot-inc"))]
        Increment(i) => {
            image.values[i as usize] += 1;
            image.values[i as usize]
        }
        #[cfg(any(workload = "read8", workload = "mixed"))]
        Read(indices) => indices.iter().map(|&i| image.values[i as usize]).sum(),
        #[cfg(any(workload = "transfer", workload = "mixed"))]
        Transfer(a, b, n) => {
            image.values[a as usize] -= n;
            image.values[b as usize] += n;
            image.values[a as usize]
        }
        #[cfg(workload = "bit-flip")]
        Flip(bit) => {
            let old = image.values[0];
            image.values[0] ^= 1 << bit;
            (old >> bit) & 1
        }
        #[cfg(workload = "array-sum8")]
        Sum(base) => image.values[base as usize..][..8].iter().sum(),
        #[cfg(workload = "ring")]
        Enqueue(id) => {
            let t = image.tail;
            image.queue[t as usize] = id;
            image.tail = (t + 1) % 256;
            t
        }
        #[cfg(workload = "ring")]
        Dequeue => {
            let h = image.head;
            image.head = (h + 1) % 256;
            image.queue[h as usize]
        }
        #[cfg(workload = "list8")]
        Contains(key) => u32::from((1..=8).contains(&key)),
        #[cfg(workload = "list8")]
        Swap => {
            image.root = 2;
            image.nodes[0].next = 3;
            image.nodes[1].next = 1;
            1
        }
    }
}

#[cfg(watermark)]
pub(super) fn buffers() -> (usize, usize) {
    (size_of::<[Request; COUNT]>(), size_of::<[Record; COUNT]>())
}

pub(super) fn probe() {
    let input = black_box(requests());
    let mut output = [(Err(Failure::Invalid), 0, 0); COUNT];
    let image = black_box(initial());
    marker();
    let mut state = initialize(image);
    marker();
    execute(&mut state, &input, &mut output);
    marker();

    let mut image = initial();
    for (&request, &record) in input.iter().zip(&output) {
        assert_eq!(record, (Ok(expected(&mut image, request)), 1, 0));
    }
    let actual = state.0.into_values();
    #[cfg(not(any(workload = "ring", workload = "list8")))]
    assert!(actual.values == image.values);
    #[cfg(workload = "ring")]
    {
        assert!(actual.queue == image.queue && actual.padding == image.padding);
        assert_eq!((actual.head, actual.tail), (image.head, image.tail));
    }
    #[cfg(workload = "list8")]
    {
        assert_eq!(actual.root, image.root);
        assert!(actual.padding == image.padding);
        for (a, b) in actual.nodes.iter().zip(&image.nodes) {
            assert_eq!((a.value, a.next), (b.value, b.next));
        }
    }
}
