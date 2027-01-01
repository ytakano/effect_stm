//! Derive incidences from the sequential interpreter, independently of the
//! compiler's index normalization and the generated backend descriptors.

use super::{OneUpdate, PAUSE, heads};
use std::{sync::mpsc::sync_channel, thread, time::Duration};
use stm::{Backend, Fault, Policy, containers::Failure};
use stm_backends::{GroupedSsStm, GroupedTl2, model::FixedFixture};
use stm_ir::containers::{Method, Operation, Store};
use stm_reference::containers::{Failure as ModelFailure, Model, Observer, Value, Value::U32};
use stm_spi::VersionGroups;

macro_rules! fixture {
    ($($source:tt)*) => {
        stm::stm_module! { $($source)* }
        const SOURCE: &str = stringify!($($source)*);
    };
}

fixture! {
    pub mod bins {
        pub shared { counts: [u32; 2] = [0; 2], total: [u32; 12] = [0; 12] }

        fn bonus(i: u32) -> u32 {
            if i == 5 { return 1; }
            0
        }

        pub transaction add(row: u32, delta: u32) -> u32 {
            let n = read(counts[row]) + 1;
            write(counts[row], n);
            for i in 0..bounded(6, 6) {
                let pos = row * 6 + i;
                let extra = bonus(i);
                write(total[pos], read(total[pos]) + delta + extra);
            }
            n
        }

        pub transaction sample(row: u32, pair: u32) -> u32 {
            let pos = row * 6 + pair * 2;
            read(total[pos]) + read(total[pos+1]) + read(counts[row])
        }
    }
}

const N: usize = bins::FIXED_CELLS;

#[derive(Default)]
struct Seen {
    accessed: [bool; N],
    written: [bool; N],
}

impl Observer for Seen {
    fn operation(
        &mut self,
        _: &Store,
        op: Operation,
        args: &[&Value],
        result: &Result<Value, ModelFailure>,
    ) -> Result<(), ModelFailure> {
        assert!(result.is_ok());
        let U32(i) = *args[0] else {
            panic!("expected array index")
        };
        let slot = [0, 2][op.field] + i as usize;
        self.accessed[slot] = true;
        self.written[slot] |= op.method == Method::Write;
        Ok(())
    }
}

fn verify_map<M: VersionGroups>(expected: [usize; N]) {
    assert_eq!(heads::<M, N>(), expected);
    let tl2 = GroupedTl2::<M>::init([0; N]);
    assert_eq!(
        std::array::from_fn(|i| tl2.version_head(i).unwrap()),
        expected
    );
}

#[test]
fn observed_access_and_write_classes_match_both_backends() {
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![U32(0); 2], vec![U32(0); 12]])
        .unwrap();
    let mut paths = vec![];
    for row in 0..2 {
        let add = &module.transactions[0];
        let mut seen = Seen::default();
        assert_eq!(
            model.run_observed(&add.args, &add.code, &[U32(row), U32(3)], &mut seen),
            Ok(U32(1))
        );
        paths.push(seen);
        // Include legal pairs beyond the end of a logical row. Only the
        // complete array is bounds checked by the DSL.
        for pair in 0..6 - 3 * row {
            let sample = &module.transactions[1];
            let mut seen = Seen::default();
            model
                .run_observed(
                    &sample.args,
                    &sample.code,
                    &[U32(row), U32(pair)],
                    &mut seen,
                )
                .unwrap();
            paths.push(seen);
        }
    }
    let classes = |cells: fn(&Seen) -> &[bool; N]| {
        std::array::from_fn(|slot| {
            (0..=slot)
                .find(|&other| paths.iter().all(|p| cells(p)[slot] == cells(p)[other]))
                .unwrap()
        })
    };
    let written = classes(|p| &p.written);
    let accessed = classes(|p| &p.accessed);
    assert_eq!(written, [0, 1, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1]);
    assert_eq!(accessed, [0, 1, 2, 2, 4, 4, 6, 6, 8, 8, 10, 10, 12, 12]);
    verify_map::<bins::__VersionGroups>(written);
    #[cfg(feature = "vg-comparison")]
    {
        verify_map::<bins::__RlarVersionGroups>(accessed);
        verify_map::<bins::__LegacyVersionGroups>(std::array::from_fn(|i| i));
    }
}

fn check_round_trip<B: Backend>() {
    let db = bins::Stm::<B>::new().unwrap();
    let mut cx = bins::Context::<B>::new();
    let policy = Policy::max_attempts(2).unwrap();
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![U32(0); 2], vec![U32(0); 12]])
        .unwrap();
    let add = &module.transactions[0];
    // The first call overflows on the last iteration, with six stores pending.
    for (row, delta) in [(1, u32::MAX), (2, 4), (1, 3), (0, 5), (1, 4)] {
        let expected = model.run(&add.args, &add.code, &[U32(row), U32(delta)]);
        let report = bins::add::bind(&db, row, delta)
            .unwrap()
            .run(&mut cx, policy);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        match expected {
            Ok(U32(n)) => assert_eq!(report.result, Ok(n)),
            Err(ModelFailure::Stm(fault)) => assert_eq!(report.result, Err(Failure::Stm(fault))),
            other => panic!("unexpected reference output: {other:?}"),
        }
        let sample = &module.transactions[1];
        for r in 0..2 {
            for p in 0..3 {
                let expected = model.run(&sample.args, &sample.code, &[U32(r), U32(p)]);
                let value = bins::sample::bind(&db, r, p).unwrap().run(&mut cx, policy);
                assert_eq!(Ok(U32(value.result.unwrap())), expected);
            }
        }
    }
    let short = policy.with_instruction_budget(bins::add::K - 1);
    let call = bins::add::bind(&db, 0, 1).unwrap();
    assert_eq!(
        call.run_metered(&mut cx, short).result,
        Err(Failure::Stm(Fault::Budget))
    );
    assert_eq!(call.run(&mut cx, policy).result, Ok(2));
    let values = db.into_values();
    assert_eq!(values.counts, [2, 2]);
    assert_eq!(values.total, [6, 6, 6, 6, 6, 8, 7, 7, 7, 7, 7, 9]);
}

fn check_race<B: Backend>() {
    let db = bins::Stm::<B>::new().unwrap();
    let policy = Policy::max_attempts(2).unwrap();
    thread::scope(|scope| {
        let db = &db;
        let (ready, paused) = sync_channel(1);
        let (resume, wait) = sync_channel(1);
        let reader = scope.spawn(move || {
            let mut cx = bins::Context::<B>::new();
            PAUSE.set(Some((ready, wait)));
            let report = bins::sample::bind(db, 1, 2).unwrap().run(&mut cx, policy);
            assert_eq!(
                (report.result, report.attempts, report.conflicts),
                (Ok(8), 2, 1)
            );
        });
        paused.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut cx = bins::Context::<B>::new();
        let report = bins::add::bind(db, 1, 3).unwrap().run(&mut cx, policy);
        resume.send(()).unwrap();
        assert_eq!(report.result, Ok(1));
        reader.join().unwrap();
    });
}

#[test]
fn complete_rows_survive_failures_and_retry_partial_reads() {
    fn check<M: VersionGroups>() {
        check_round_trip::<GroupedSsStm<M>>();
        check_round_trip::<GroupedTl2<M>>();
        check_race::<<GroupedSsStm<M> as FixedFixture>::Instrumented<OneUpdate>>();
        check_race::<<GroupedTl2<M> as FixedFixture>::Instrumented<OneUpdate>>();
    }
    check::<bins::__VersionGroups>();
    #[cfg(feature = "vg-comparison")]
    check::<bins::__RlarVersionGroups>();
}
