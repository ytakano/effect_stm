//! Force a second block on each side, then compare both generated paths
//! against a fixed-capacity backend and the independent logical interpreter.
use super::*;
use stm_host::logs::Blocks;
use stm_spi::{GrowingBackend, LogSide, VersionGroups};

fixture! { SOURCE,
    pub mod blocks {
        pub shared { cells: [u32; 258] = [0; 258] }
        pub transaction change(n: u32, delta: u32, cancel: bool) -> u32 {
            for i in 0..bounded(n, 258) {
                let old = read(cells[i]);
                write(cells[i], old + delta + i);
            }
            if cancel { abort(7); }
            read(cells[257])
        }
        pub transaction inspect(i: u32) -> u32 { read(cells[i]) }
    }
}

struct Siblings;
impl VersionGroups for Siblings {
    // The first, last and first non-inline entry share a physical version.
    const FIXED: &'static [(usize, usize)] = &[(1, 0), (257, 0)];
}

fn sequence<B: Backend, const R: usize, const W: usize>(
    module: &Module,
    metered: bool,
    cx: &mut blocks::Context<B, R, W>,
    db: blocks::Stm<B>,
) -> [u32; 258] {
    // The comparison macro owns its context, which can itself be a borrow.
    let mut case = Case {
        module,
        model: Model::new(&module.store)
            .with_initial(vec![vec![Value::U32(0); 258]])
            .unwrap(),
        db,
        cx,
        metered,
    };
    compare!(
        case,
        blocks::change,
        Err(Failure::Stm(Fault::Aborted(7))),
        U32(258),
        U32(3),
        Bool(true)
    );
    compare!(case, blocks::change, Ok(259), U32(258), U32(2), Bool(false));
    compare!(
        case,
        blocks::change,
        Err(Failure::Stm(Fault::Arithmetic)),
        U32(258),
        U32(u32::MAX - 514),
        Bool(false)
    );
    compare!(case, blocks::change, Ok(259), U32(2), U32(1), Bool(false));
    for i in 0..258 {
        compare!(
            case,
            blocks::inspect,
            Ok(if i < 2 { 3 + 2 * i } else { 2 + i }),
            U32(i)
        );
    }
    case.db.into_values().cells
}

fn expanded<M: VersionGroups>(module: &Module, metered: bool) -> [u32; 258] {
    type B<M> = Growing<Blocks, M>;
    let db = blocks::Stm::<B<M>>::new().unwrap();
    let mut cx = blocks::Context::<B<M>, 1, 1>::new();
    let call = blocks::change::bind(&db, 258, 2, false).unwrap();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(blocks::change::K);
    for (side, fault) in [
        (LogSide::Read, Fault::ReadFull),
        (LogSide::Write, Fault::WriteFull),
    ]
    .repeat(2)
    {
        let report = if metered {
            call.run_metered(&mut cx, policy)
        } else {
            call.run(&mut cx, policy)
        };
        assert_eq!(report.result, Err(Failure::Stm(fault)));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        let growth = B::<M>::grow_log(cx.scratch(), side, 258, 1, usize::MAX).unwrap();
        assert_eq!(growth.blocks, 1);
    }
    assert_eq!(B::<M>::log_capacity(cx.scratch()), (258, 258));
    let bytes = B::<M>::log_bytes(cx.scratch());
    let values = sequence(module, metered, &mut cx, db);
    let peak = B::<M>::log_usage(cx.scratch());
    assert_eq!((peak.reads, peak.writes), (258, 258));
    let n = if M::FIXED.is_empty() { 258 } else { 256 };
    assert_eq!((peak.groups, peak.locks), (n, n));
    assert_eq!(B::<M>::log_bytes(cx.scratch()), bytes);
    B::<M>::release_logs(cx.scratch());
    assert_eq!(B::<M>::log_bytes(cx.scratch()), 0);
    values
}

#[test]
fn two_blocks_match_fixed_and_reference_on_both_budget_paths() {
    let module = compile(SOURCE.parse().unwrap()).unwrap();
    for metered in [false, true] {
        let fixed = sequence(
            &module,
            metered,
            &mut blocks::Context::<SsStm, 258, 258>::new(),
            blocks::Stm::<SsStm>::new().unwrap(),
        );
        assert_eq!(expanded::<IndividualVersions>(&module, metered), fixed);
        assert_eq!(expanded::<Siblings>(&module, metered), fixed);
    }
}
