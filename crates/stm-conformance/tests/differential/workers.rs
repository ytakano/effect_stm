//! Worker-specific cases that require a nontrivial split and an ordered
//! trace. The public pool does not expose its heads or free links.
use super::*;
use stm::WorkerFreeList;

type Lists = WorkerFreeList<4>;

fn route(trace: &Trace<18>, reads: &[usize], writes: &[usize]) {
    let mut seen = Vec::new();
    let mut changed = Vec::new();
    for event in &trace.attempts[0].events {
        match event {
            Event::Read(i, _) if *i >= 14 => seen.push(i - 14),
            Event::Write(i, _, _) if *i >= 14 => changed.push(i - 14),
            _ => (),
        }
    }
    assert_eq!(seen, reads);
    assert_eq!(changed, writes);
}

#[test]
fn g02_g04_visit_only_the_needed_lists_and_return_to_the_owner() {
    let mut model = Stack::<4>::new(Lists::SCHEME);
    for (x, expected) in [
        (11, &[3][..]),
        (22, &[3, 0]),
        (33, &[3, 0, 1]),
        (44, &[3, 0, 1, 2]),
    ] {
        let cells = model.cells::<18>(0);
        let trace = pool_case!(
            pools::put4,
            Lists,
            4,
            1,
            18,
            18,
            cells,
            0,
            usize::MAX,
            [x],
            Ok(1)
        );
        route(&trace, expected, &expected[expected.len() - 1..]);
        assert_eq!(model.apply_for(usize::MAX, Request::Put(x)), Ok(1));
        assert_eq!(trace.cells, model.cells(0));
        model.check(&trace.cells, 0);
    }
    let full = model.cells::<18>(0);
    let trace = pool_case!(
        pools::put4,
        Lists,
        4,
        1,
        4,
        0,
        full,
        0,
        6,
        [55],
        Err(Fault::WouldBlock)
    );
    route(&trace, &[2, 3, 0, 1], &[]);
    let trace = pool_case!(
        pools::put4,
        Lists,
        4,
        1,
        3,
        0,
        full,
        0,
        6,
        [55],
        Err(Fault::ReadFull)
    );
    route(&trace, &[2, 3, 0, 1], &[]);
    // Worker 1 releases node 3. Worker 3 must visit all four lists.
    let taken = pool_case!(pools::take4, Lists, 4, 1, 18, 18, full, 0, 1, [], Ok(44));
    route(&taken, &[2], &[2]);
    model.apply_for(1, Request::Take).unwrap();
    assert_eq!(taken.cells, model.cells(0));
    let short = pool_case!(
        pools::put4,
        Lists,
        4,
        1,
        3,
        5,
        taken.cells,
        0,
        3,
        [55],
        Err(Fault::ReadFull)
    );
    route(&short, &[3, 0, 1, 2], &[]);
    let trace = pool_case!(
        pools::put4,
        Lists,
        4,
        1,
        18,
        18,
        taken.cells,
        0,
        3,
        [55],
        Ok(1)
    );
    route(&trace, &[3, 0, 1, 2], &[2]);
    model.apply_for(3, Request::Put(55)).unwrap();
    assert_eq!(trace.cells, model.cells(0));
}

#[test]
fn g02_g04_misplaced_head_link_and_exhausted_candidate() {
    // Slot 17 is list 3. It contains node 4, whose state and first link
    // occupy slots 11 and 13. No failure can fall through to list 0.
    for (slot, value, error) in [
        (17, 1, Fault::InvalidRef),
        (17, 5, Fault::InvalidRef),
        (13, 3, Fault::InvalidRef),
        (13, 4, Fault::InvalidRef),
        (11, 0x3fff_fffe, Fault::GenerationExhausted),
    ] {
        let mut cells = Stack::<4>::new(Lists::SCHEME).cells::<18>(0);
        cells[slot] = value;
        let trace = pool_case!(
            pools::put4,
            Lists,
            4,
            1,
            18,
            18,
            cells,
            0,
            3,
            [61],
            Err(error)
        );
        assert!(!trace.attempts[0].reads.contains_key(&14));
    }
    let mut model = Stack::<4>::new(Lists::SCHEME);
    model.apply_for(3, Request::Put(1)).unwrap();
    let mut broken = model.cells::<18>(0);
    broken[17] = 2;
    let trace = pool_case!(
        pools::take4,
        Lists,
        4,
        1,
        18,
        18,
        broken,
        0,
        0,
        [],
        Err(Fault::InvalidRef)
    );
    assert_eq!(trace.attempts[0].writes.get(&0), Some(&0));
    assert_eq!(trace.attempts[0].writes.get(&11), Some(&2));
}

// Reuse the workload's DSL verbatim. Only this module's macro path
// selects three lists instead of the default four for change31.
mod three {
    mod stm {
        macro_rules! with_three_lists {
            ($($body:tt)*) => {
                ::stm::stm_module! { #[worker_lists(3)] $($body)* }
            };
        }
        pub(super) use with_three_lists as stm_module;
    }
    include!("../../../stm-workloads/src/words.rs");
}

#[test]
fn g02_g04_three_lists_use_full_width_worker_and_wrap() {
    use three::words;
    type M = WorkerFreeList<3>;
    const FIRST: usize = 2 + 31 * 3;

    fn change(model: &mut Stack<31>, worker: usize, insert: u32, reads: &[usize]) {
        let initial = model.cells::<98>(0);
        let request = if insert == 0 {
            Request::Take
        } else {
            Request::Put(0)
        };
        let expected = model.apply_for(worker, request).map_err(|err| {
            assert_eq!(err, stm::Error::WouldBlock);
            Fault::WouldBlock
        });
        let trace = pool_case!(
            words::change31,
            M,
            31,
            1,
            32,
            16,
            initial,
            0,
            worker,
            [insert],
            expected,
            stm_ir::PoolPolicy::WorkerFreeList(3)
        );
        let cells = model.cells::<98>(0);
        assert_eq!(trace.cells, cells);
        model.check(&trace.cells, 0);

        // Check the read prefix and the single update on success.
        let mut events = trace.attempts[0]
            .events
            .iter()
            .filter(|e| matches!(e, Event::Read(i, _) | Event::Write(i, _, _) if *i >= FIRST));
        for &i in reads {
            let slot = FIRST + i;
            assert_eq!(events.next(), Some(&Event::Read(slot, Ok(initial[slot]))));
        }
        if expected.is_ok() {
            let slot = FIRST + reads.last().unwrap();
            assert_eq!(
                events.next(),
                Some(&Event::Write(slot, cells[slot], Ok(())))
            );
        }
        assert_eq!(events.next(), None);
    }

    // Worker 2^32 prefers list 1 despite the zero low word. Max prefers 0.
    let mut model = Stack::<31>::new(M::SCHEME);
    let high = 1usize.checked_shl(32).unwrap_or(1);
    change(&mut model, high, 1, &[1]);
    change(&mut model, usize::MAX, 1, &[0]);
    // Prepare a snapshot with list 2 drained (nodes 3,6,...,30).
    for _ in 0..10 {
        model.apply_for(2, Request::Put(0)).unwrap();
    }
    // Wrap to node 4. Release nodes 4 and 30 from different workers.
    change(&mut model, 2, 1, &[2, 0]);
    change(&mut model, 1, 0, &[0]);
    change(&mut model, 0, 0, &[2]);
    assert_eq!(&model.cells::<98>(0)[FIRST..], &[4, 5, 30]);
    // Leave just node 31. Both successful and failing searches need all
    // three probes, including the final wrap to list 0.
    for _ in 0..19 {
        model.apply_for(1, Request::Put(0)).unwrap();
    }
    assert_eq!(&model.cells::<98>(0)[FIRST..], &[31, 0, 0]);
    change(&mut model, high, 1, &[1, 2, 0]);
    assert_eq!(&model.cells::<98>(0)[FIRST..], &[0, 0, 0]);
    change(&mut model, high, 1, &[1, 2, 0]);
}
