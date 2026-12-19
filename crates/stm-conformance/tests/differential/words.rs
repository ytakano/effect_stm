//! Compare the ordered management accesses against a separately specified
//! route, including the short paths that leave a parent's bit unchanged.
use super::*;
use stm::{Bitmap, HierarchicalBitmap};
use stm_workloads::words;

fn route<const N: usize>(trace: &Trace<N>, first: usize, read: &[usize], write: &[usize]) {
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for event in &trace.attempts[0].events {
        match event {
            Event::Read(i, _) if *i >= first => reads.push(i - first),
            Event::Write(i, _, _) if *i >= first => writes.push(i - first),
            _ => (),
        }
    }
    assert_eq!(reads, read);
    assert_eq!(writes, write);
}

// Isolate each fixture in a separate frame. The larger pools contain over
// three thousand physical cells and exercise retains independent snapshots.
macro_rules! first_bit {
    ($tx:ident, $l:literal, $n:literal, $manager:ty, $short:literal, $reads:expr) => {{
        fn run() {
            let first = 2 + 3 * $l;
            let mut model = Stack::<$l>::new(<$manager>::SCHEME);
            let cells = model.cells::<$n>(0);
            let empty = pool_case!(
                words::$tx,
                $manager,
                $l,
                1,
                64,
                16,
                cells,
                0,
                0,
                [0],
                Err(Fault::WouldBlock)
            );
            route(&empty, first, &[], &[]);
            assert!(empty.attempts[0].writes.is_empty());

            let inserted = pool_case!(words::$tx, $manager, $l, 1, 64, 16, cells, 0, 0, [1], Ok(1));
            route(&inserted, first, $reads, &[0]);
            assert_eq!(model.apply(Request::Put(0)), Ok(1));
            assert_eq!(inserted.cells, model.cells(0));
            model.check(&inserted.cells, 0);
            assert_eq!(inserted.attempts[0].reads.len(), $short + 1);

            let full = pool_case!(
                words::$tx,
                $manager,
                $l,
                1,
                64,
                1,
                cells,
                0,
                0,
                [1],
                Err(Fault::WriteFull)
            );
            route(&full, first, $reads, &[0]);
            assert_eq!(full.attempts[0].writes.len(), 1);
            assert_eq!(full.attempts[0].writes[&first], inserted.cells[first]);

            // One read slot short. The old root is observed only after the
            // private management write and the new node's initialization.
            let short = pool_case!(
                words::$tx,
                $manager,
                $l,
                1,
                $short,
                16,
                cells,
                0,
                0,
                [1],
                Err(Fault::ReadFull)
            );
            route(&short, first, $reads, &[0]);
            assert_eq!(short.attempts[0].reads.len(), $short);
            assert_eq!(short.attempts[0].writes.len(), 4);
        }
        run();
    }};
}

macro_rules! last_bit {
    ($tx:ident, $l:literal, $n:literal, [$leaf:literal $(,$parent:literal)*], $short:literal, $reads:expr) => {
        #[test]
        fn $tx() {
            first_bit!($tx,$l,$n,FreeList,3,&[0]);
            first_bit!($tx,$l,$n,stm::WorkerFreeList<4>,3,&[0]);
            first_bit!($tx,$l,$n,Bitmap,2,&[0]);
            first_bit!($tx,$l,$n,HierarchicalBitmap,$short,$reads);
            let first = 2 + 3 * $l;
            for_managers!($l, |M| {
                let mut model = Stack::<$l>::new(M::SCHEME);
                for _ in 1..$l {
                    model.apply(Request::Put(0)).unwrap();
                }
                let path: &[usize] = &[$leaf, $($parent),*];
                for insert in [1, 1, 0, u32::MAX] {
                    let cells = model.cells::<$n>(0);
                    let op = if insert == 0 { Request::Take } else { Request::Put(0) };
                    let result = model.apply(op).map_err(|e| {
                        assert_eq!(e, stm::Error::WouldBlock);
                        Fault::WouldBlock
                    });
                    let trace = pool_case!(words::$tx, M, $l, 1, 64, 16, cells, 0, 0, [insert], result);
                    assert_eq!(trace.cells, model.cells(0));
                    model.check(&trace.cells, 0);
                    let all: Vec<_> = (0..=$leaf).collect();
                    let top_down: Vec<_> = path.iter().rev().copied().collect();
                    match M::SCHEME {
                        Scheme::Bitmap => {
                            let reads = if insert == 0 { &path[..1] } else { &all };
                            route(&trace, first, reads, if result.is_err() { &[] } else { &path[..1] });
                        }
                        Scheme::Hierarchy if result.is_err() => route(&trace, first, &top_down[..1], &[]),
                        Scheme::Hierarchy if insert == 0 => route(&trace, first, path, path),
                        Scheme::Hierarchy => route(&trace, first, &top_down, path),
                        Scheme::List | Scheme::Workers(_) => (),
                    }
                }
            });
        }
    };
}

last_bit!(change31, 31, 101, [0], 2, &[0]);
last_bit!(change32, 32, 104, [0], 2, &[0]);
last_bit!(change33, 33, 107, [1, 2], 3, &[2, 0]);
last_bit!(change1023, 1023, 3106, [31, 32], 3, &[32, 0]);
last_bit!(change1024, 1024, 3109, [31, 32], 3, &[32, 0]);
last_bit!(change1025, 1025, 3115, [32, 34, 35], 4, &[35, 33, 0]);

#[test]
fn stop_propagation_at_the_first_unchanged_summary() {
    const FIRST: usize = 2 + 3 * 1025;
    let mut model = Stack::<1025>::new(Scheme::Hierarchy);
    for i in 0..32 {
        if i == 0 || i == 31 {
            let cells = model.cells::<3113>(0);
            let trace = pool_case!(
                words::change1025,
                HierarchicalBitmap,
                1025,
                1,
                64,
                16,
                cells,
                0,
                0,
                [1],
                Ok(1)
            );
            let changed: &[usize] = if i == 0 { &[0] } else { &[0, 33] };
            route(&trace, FIRST, &[35, 33, 0], changed);
            let pop = pool_case!(
                words::change1025,
                HierarchicalBitmap,
                1025,
                1,
                64,
                16,
                trace.cells,
                0,
                1,
                [0],
                Ok(0)
            );
            route(&pop, FIRST, changed, changed);
        }
        model.apply(Request::Put(0)).unwrap();
    }
}

#[test]
fn invalid_leaf_or_parent_is_never_followed() {
    // A path to the final word goes through the second summary word.
    const FIRST: usize = 2 + 3 * 1025;
    let mut model = Stack::<1025>::new(Scheme::Hierarchy);
    for _ in 0..1024 {
        model.apply(Request::Put(0)).unwrap();
    }
    for (offset, bad) in [(35, 4), (34, 0), (34, 3), (32, 0), (32, 2)] {
        let mut initial = model.cells::<3113>(0);
        initial[FIRST + offset] = bad;
        let attempt = pool_case!(
            words::change1025,
            HierarchicalBitmap,
            1025,
            1,
            64,
            16,
            initial,
            0,
            1,
            [1],
            Err(Fault::InvalidRef)
        );
        assert!(attempt.attempts[0].writes.is_empty());
    }
    let mut model = Stack::<33>::new(Scheme::Bitmap);
    for _ in 0..32 {
        model.apply(Request::Put(0)).unwrap();
    }
    let mut cells = model.cells::<103>(0);
    cells[102] = 3;
    pool_case!(
        words::change33,
        Bitmap,
        33,
        1,
        64,
        16,
        cells,
        0,
        1,
        [1],
        Err(Fault::InvalidRef)
    );
}

#[test]
fn log_exhaustion_before_and_during_propagation() {
    let mut model = Stack::<1025>::new(Scheme::Hierarchy);
    for _ in 0..1024 {
        model.apply(Request::Put(0)).unwrap();
    }
    let cells = model.cells::<3113>(0);
    let partial = pool_case!(
        words::change1025,
        HierarchicalBitmap,
        1025,
        1,
        64,
        2,
        cells,
        0,
        0,
        [1],
        Err(Fault::WriteFull)
    );
    assert_eq!(partial.attempts[0].writes.len(), 2);
    model.apply(Request::Put(0)).unwrap();
    let full = model.cells::<3113>(0);
    let partial = pool_case!(
        words::change1025,
        HierarchicalBitmap,
        1025,
        1,
        64,
        4,
        full,
        0,
        1,
        [0],
        Err(Fault::WriteFull)
    );
    assert_eq!(partial.attempts[0].writes.len(), 4);
    let mut flat = Stack::<1025>::new(Scheme::Bitmap);
    for _ in 0..1024 {
        flat.apply(Request::Put(0)).unwrap();
    }
    let cells = flat.cells::<3110>(0);
    let partial = pool_case!(
        words::change1025,
        Bitmap,
        1025,
        1,
        32,
        16,
        cells,
        0,
        1,
        [1],
        Err(Fault::ReadFull)
    );
    assert_eq!(partial.attempts[0].reads.len(), 32);
}

#[test]
fn flat_scan_stops_at_the_second_word() {
    const FIRST: usize = 2 + 3 * 1025;
    let mut model = Stack::<1025>::new(Scheme::Bitmap);
    for _ in 0..32 {
        model.apply(Request::Put(0)).unwrap();
    }
    let initial = model.cells::<3110>(0);
    let trace = pool_case!(
        words::change1025,
        Bitmap,
        1025,
        1,
        64,
        16,
        initial,
        0,
        0,
        [1],
        Ok(1)
    );
    route(&trace, FIRST, &[0, 1], &[1]);
    model.apply(Request::Put(0)).unwrap();
    assert_eq!(trace.cells, model.cells(0));
    model.check(&trace.cells, 0);
}
