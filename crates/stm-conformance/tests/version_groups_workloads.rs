//! Check generated descriptors and actual commits of the standard workloads.
#![cfg(feature = "version-groups")]
#![forbid(unsafe_code)]

use stm::{Backend, Fault, Policy, containers::Failure};
use stm_backends::{
    GroupedSsStm, GroupedSsStmWithCounters, GroupedTl2, GroupedTl2WithCounters, SsStmWithCounters,
    Tl2WithCounters,
};
use stm_spi::VersionGroups;
use stm_workloads::{bank, bits, calibration, loops, nodes, ring, telemetry};

struct Identity;
impl VersionGroups for Identity {}

fn check_heads<M: VersionGroups, const N: usize>(expected: [usize; N]) {
    let db = GroupedSsStm::<M>::init([0; N]);
    let tl2 = GroupedTl2::<M>::init([0; N]);
    let mut inspected = [0; N];
    assert!(stm_spi::version_heads::<M>(&mut inspected));
    for (slot, head) in expected.into_iter().enumerate() {
        assert_eq!(inspected[slot] as usize, head);
        assert_eq!(tl2.version_head(slot), Some(head), "slot {slot}");
        assert_eq!(db.version_head(slot), Some(head), "slot {slot}");
    }
}

fn policy() -> Policy {
    Policy::max_attempts(3).unwrap()
}

#[test]
fn telemetry_rolls_back_the_battery_on_temperature_overflow() {
    use telemetry::*;
    assert!(telemetry::__VersionGroups::FIXED.is_empty());
    let families = telemetry::__VersionGroups::FAMILIES;
    assert_eq!(families.len(), 1);
    assert_eq!(families[0].rows, 2);
    assert_eq!(families[0].columns, [(0, 2), (1, 2)]);
    check_heads::<telemetry::__VersionGroups, CELLS>([0, 0, 2, 2]);

    fn run<B: Backend>(locks: u64) {
        let db = Stm::<B>::new().unwrap();
        let mut cx = Context::<B>::new();
        let adjust = |delta| adjust::bind(&db, 1, delta).unwrap();
        let failed = adjust(1).run(&mut cx, policy());
        assert_eq!(failed.result, Err(Failure::Stm(Fault::Arithmetic)));
        assert_eq!((failed.attempts, failed.conflicts), (1, 0));
        assert_eq!(
            battery::bind(&db, 1).unwrap().run(&mut cx, policy()).result,
            Ok(1)
        );
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));

        let next = Sensor {
            battery: 0,
            temperature: 32766,
        };
        assert_eq!(adjust(-1).run_metered(&mut cx, policy()).result, Ok(next));
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(locks));
        assert_eq!(
            db.into_values().sensors,
            [Initial::default().sensors[0], next]
        );
    }
    run::<SsStmWithCounters>(2);
    run::<GroupedSsStmWithCounters<Identity>>(2);
    run::<GroupedSsStmWithCounters<telemetry::__VersionGroups>>(1);
    // TL2 also reserves one timestamp per nonempty write set.
    run::<Tl2WithCounters>(3);
    run::<GroupedTl2WithCounters<Identity>>(3);
    run::<GroupedTl2WithCounters<telemetry::__VersionGroups>>(2);
}

#[test]
fn calibration_preserves_the_exact_bits_of_both_records_and_previous() {
    use calibration::*;
    assert_eq!(calibration::__VersionGroups::FIXED, [(0, 0), (1, 0)]);
    let families = calibration::__VersionGroups::FAMILIES;
    assert_eq!(families.len(), 1);
    assert_eq!(families[0].rows, 2);
    assert_eq!(families[0].columns, [(2, 3), (3, 3), (4, 3)]);
    check_heads::<calibration::__VersionGroups, CELLS>([0, 0, 2, 2, 2, 5, 5, 5]);

    fn run<B: Backend>(locks: u64) {
        let db = Stm::<B>::new().unwrap();
        let mut cx = Context::<B>::new();
        let bits = |r: Reading| (r.signal.to_bits(), r.total.to_bits());
        let (signal, total) = (0xffc0_0017, 0x7ff8_0000_abcd_1234);
        let call = record::bind(&db, 1, f32::from_bits(signal), f64::from_bits(total)).unwrap();
        let short = policy().with_instruction_budget(record::K - 1);
        let failed = call.run_metered(&mut cx, short);
        assert_eq!(failed.result.map(bits), Err(Failure::Stm(Fault::Budget)));
        assert_eq!((failed.attempts, failed.conflicts), (1, 0));
        let original = signal_at::bind(&db, 1).unwrap().run(&mut cx, policy());
        assert_eq!(original.result.map(f32::to_bits), Ok(1.0f32.to_bits()));
        let last = last_total::bind(&db).unwrap();
        assert_eq!(
            last.run(&mut cx, policy()).result.map(f64::to_bits),
            Ok(1 << 63)
        );
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));

        assert_eq!(
            call.run(&mut cx, policy()).result.map(bits),
            Ok((signal, total))
        );
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(locks));
        let v = db.into_values();
        assert_eq!(v.previous.to_bits(), 0.5f64.to_bits());
        assert_eq!(v.samples.map(bits), [(1 << 31, 0), (signal, total)]);
    }
    run::<SsStmWithCounters>(5);
    run::<GroupedSsStmWithCounters<Identity>>(5);
    run::<GroupedSsStmWithCounters<calibration::__VersionGroups>>(2);
    // TL2 also reserves one timestamp per nonempty write set.
    run::<Tl2WithCounters>(6);
    run::<GroupedTl2WithCounters<Identity>>(6);
    run::<GroupedTl2WithCounters<calibration::__VersionGroups>>(3);
}

#[test]
fn independently_writable_slots_keep_the_identity_mapping() {
    fn identity<M: VersionGroups, const N: usize>() {
        assert!(M::FIXED.is_empty());
        assert!(M::FAMILIES.is_empty());
        check_heads::<M, N>(core::array::from_fn(|i| i));
    }
    identity::<bank::__VersionGroups, { bank::CELLS }>();
    identity::<bits::__VersionGroups, { bits::CELLS }>();
    identity::<loops::__VersionGroups, { loops::CELLS }>();
    identity::<ring::__VersionGroups, { ring::CELLS }>();
    identity::<nodes::__VersionGroups, { nodes::CELLS }>();

    type B = GroupedSsStmWithCounters<bank::__VersionGroups>;
    let mut values = [0; bank::CELLS];
    values[0] = 1000;
    values[1] = 500;
    let db = bank::Stm::<B>::with_initial(bank::Initial { values }).unwrap();
    let mut cx = bank::Context::<B>::new();
    let transfer = bank::transfer::bind(&db, 0, 1, 100).unwrap();
    assert_eq!(transfer.run(&mut cx, policy()).result, Ok(900));
    assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(2));
    values[..2].copy_from_slice(&[900, 600]);
    assert_eq!(db.into_values().values, values);
}
