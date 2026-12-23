//! Repeat the alias, log and non-conflict checks using direct shared indices.
use super::{
    backends,
    probe::{Event::*, Probe, TRACE},
};
use stm::{
    Backend, Fault, Policy,
    containers::{Failure, Report},
};

stm::stm_module! {
    pub mod ops {
        pub shared { slots: [u32; 2] = [10, 20] }
        pub transaction constant() -> u32 { 42 }
        pub transaction observe(x: u32, y: u32) -> u32 {
            let first = read(slots[x]);
            let second = read(slots[y]);
            if first == second { return first; }
            abort(1);
        }
        pub transaction overwrite(x: u32, y: u32) -> u32 {
            write(slots[x], 31);
            let first = read(slots[y]);
            write(slots[y], 32);
            if first == 31 { return read(slots[x]); }
            abort(2);
        }
        pub transaction update(x: u32, y: u32) -> u32 {
            let old = read(slots[x]);
            write(slots[x], old + 1);
            read(slots[y])
        }
        pub transaction pair(x: u32, y: u32) -> u32 {
            write(slots[x], 41);
            write(slots[y], 42);
            read(slots[x])
        }
        pub transaction stop(x: u32, mode: u32) -> u32 {
            write(slots[x], 99);
            if mode == 0 { abort(7); }
            if mode == 1 { retry(); }
            if mode == 3 { return mode - 4; }
            read(slots[x])
        }
    }
}

use ops::*;

fn once(report: Report<u32>, expected: Result<u32, Fault>) {
    assert_eq!(report.result, expected.map_err(Failure::Stm));
    assert_eq!(
        (report.attempts, report.conflicts, report.reasons),
        (1, 0, [0; 5])
    );
    assert_eq!(report.shortage, None);
}

fn limits<B: Backend>() {
    let db = Stm::<B>::new().unwrap();
    let p = Policy::max_attempts(3).unwrap();
    let mut zero = Context::<B, 0, 0>::new();
    let mut reads = Context::<B, 1, 0>::new();
    let mut writes = Context::<B, 0, 1>::new();
    let mut both = Context::<B, 1, 1>::new();
    let read = observe::bind(&db, 0, 0).unwrap();
    let together = update::bind(&db, 0, 0).unwrap();
    let pair = pair::bind(&db, 0, 1).unwrap();
    let no_log = constant::bind(&db).unwrap();
    once(read.run(&mut zero, p), Err(Fault::ReadFull));
    once(no_log.run(&mut zero, p), Ok(42));
    once(pair.run(&mut zero, p), Err(Fault::WriteFull));
    once(no_log.run(&mut zero, p), Ok(42));

    // A pending write does not release an earlier shared read entry.
    once(together.run(&mut reads, p), Err(Fault::WriteFull));
    once(read.run(&mut reads, p), Ok(10));
    once(
        update::bind(&db, 0, 1).unwrap().run(&mut both, p),
        Err(Fault::ReadFull),
    );
    once(together.run(&mut both, p), Ok(11));
    once(pair.run(&mut both, p), Err(Fault::WriteFull));
    once(update::bind(&db, 1, 1).unwrap().run(&mut both, p), Ok(21));
    once(read.run(&mut both, p), Ok(11));
    assert_eq!(db.into_values().slots, [11, 21]);

    // Aliased pending reads never consume a shared read entry.
    let db = Stm::<B>::new().unwrap();
    once(
        overwrite::bind(&db, 0, 0).unwrap().run(&mut writes, p),
        Ok(32),
    );
    once(pair::bind(&db, 1, 1).unwrap().run(&mut writes, p), Ok(42));
    assert_eq!(db.into_values().slots, [32, 42]);
}

#[test]
fn c02_c03_shared_aliases_full_logs_and_immediate_reuse() {
    backends::for_backends!(fixed B => limits::<B>());
}

fn stops<B: Backend>() {
    let mut cx = Context::<B>::new();
    let p = Policy::max_attempts(3).unwrap();
    for (mode, budget, fault) in [
        (0, stop::K, Fault::Aborted(7)),
        (1, stop::K, Fault::WouldBlock),
        (3, stop::K, Fault::Arithmetic),
        (2, 0, Fault::Budget),
        // Check the index, evaluate the literal, enter write, and stage 99.
        (2, 4, Fault::Budget),
    ] {
        let db = Stm::<B>::new().unwrap();
        let call = stop::bind(&db, 0, mode).unwrap();
        once(
            call.run(&mut cx, p.with_instruction_budget(budget)),
            Err(fault),
        );
        once(update::bind(&db, 0, 0).unwrap().run(&mut cx, p), Ok(11));
        assert_eq!(db.into_values().slots, [11, 20]);
    }
}

#[test]
fn c08_shared_nonconflicts_release_the_attempt_before_reuse() {
    backends::for_backends!(fixed B => stops::<B>());
    TRACE.set(Some(Vec::new()));
    stops::<Probe>();
    let events = TRACE.take().unwrap();
    let mut rest = events.as_slice();
    for staged in [true, true, true, false, true] {
        let failure = if staged {
            &[Begin, Write(0, 99), Abort][..]
        } else {
            &[Begin, Abort][..]
        };
        rest = rest.strip_prefix(failure).unwrap();
        rest = rest
            .strip_prefix(&[Begin, Read(0, 10), Write(0, 11), Read(0, 11), Commit])
            .unwrap();
    }
    assert!(rest.is_empty());
}
