//! I20 schedules. Replay the first attempt up to its successful read of
//! the free count or head. Then run the contender before letting it finish.
use super::{drive_bounded, history, instrument};
use crate::observe::{Observed, Recorder};
use history::Event::{self, *};
use stm::{Error, Fault, Policy, PoolOwner, SegmentedError, SegmentedReport};
use stm_backends::model::{Dcotl, Dctl, Global, Multiverse, Norec, Tl2, TwoPlsf};
use stm_spi::SegmentedBackend;

#[path = "../../pool_eval/driver.rs"]
mod driver;
#[path = "../../pool_eval/model.rs"]
mod oracle;
use driver::*;
use oracle::{Image, Op, Op::*, State};

fn verify(
    state: &State,
    ops: [Op; 2],
    owner: usize,
    trace: &[(usize, Event)],
    reports: &[SegmentedReport<u32>; 2],
    after: Image,
) {
    let before = state.image();
    let transitions = [0, 1].map(|id| {
        [false, true].map(|second| {
            let mut s = state.clone();
            if second {
                s.apply(ops[1 - id], 1 - id, owner).ok()?;
            }
            let from = s.image();
            s.apply(ops[id], id, owner).ok()?;
            Some((from, s.image()))
        })
    });
    let legal = |id: usize, old: &Image, new: &Image| {
        transitions[id]
            .iter()
            .flatten()
            .any(|(a, b)| a == old && b == new)
    };
    assert_eq!(
        history::failure_with(before, trace, Some(after), legal),
        None,
        "{trace:?}"
    );
    let consistent = |first| {
        let mut s = state.clone();
        for id in [first, 1 - first] {
            let mut conflict = None;
            let mut committed = false;
            for &(_, event) in trace.iter().filter(|(i, _)| *i == id) {
                match event {
                    Began(Err(f)) | ReadOut(Err(f)) | Wrote(Err(f)) | Committed(Err(f)) => {
                        let Fault::Conflict(last) = f else {
                            return false;
                        };
                        conflict = Some(last);
                    }
                    Committed(Ok(())) => committed = true,
                    Read(slot) | Write(slot, _) if slot >= state.fixed() + state.width() => {
                        return false;
                    }
                    _ => {}
                }
            }
            let expected = match conflict {
                Some(last) => Err(SegmentedError::Stm(Error::RetryLimit { last })),
                None => s.apply(ops[id], id, owner),
            };
            let r = &reports[id];
            if r.attempts != 1
                || r.conflicts != u32::from(conflict.is_some())
                || committed != expected.is_ok()
                || r.result != expected
            {
                return false;
            }
        }
        s.image() == after && history::ordered_with(before, trace, after, first, legal)
    };
    assert!((0..2).any(consistent), "{ops:?} {reports:?} {trace:?}");
}

fn run<B: SegmentedBackend, M: Driver, const N: usize>() {
    let once = Policy::max_attempts(1).unwrap();
    for (fill, ops, fail) in [
        (62, [Push(0, 80), Push(1, 81)], false),
        (1, [Pop(0), Pop(0)], false),
        (1, [Peek, Pop(0)], false),
        (0, [Push(0, 80), Pop(0)], false),
        (1, [Push(0, 80), Peek], true),
    ] {
        let mut prefix = String::new();
        for overlap in [false, true] {
            let (db, mut state) = fixture::<Observed<B>, M, N>(1);
            let mut cx = Context::new();
            for op in std::iter::once(Init).chain((1..=fill).map(|i| Push(0, i))) {
                assert_eq!(
                    M::call(&db, &mut cx, 0, op, once).result,
                    state.apply(op, 0, db.owner_id())
                );
            }
            assert_eq!(snapshot(&db, &state), state.image());
            let (schedule, reports) = drive_bounded(1, &prefix, None, &|id| {
                instrument::request(fail && id == 0, || {
                    M::call(&db, &mut Context::new(), id, ops[id], once)
                })
            });
            assert_eq!(schedule.switches, usize::from(overlap));
            let after = snapshot(&db, &state);
            verify(&state, ops, db.owner_id(), &schedule.trace, &reports, after);
            if !overlap {
                if fail {
                    assert_eq!(reports[0].conflicts, 1);
                }
                let slot = if matches!(ops[0], Push(..)) { 3 } else { N + 2 };
                let mut waiting = false;
                let stop = schedule
                    .trace
                    .iter()
                    .position(|&(id, event)| {
                        assert_eq!(id, 0);
                        waiting |= event == Read(slot);
                        waiting && matches!(event, ReadOut(Ok(_)))
                    })
                    .unwrap();
                prefix = format!("{}1", "0".repeat(stop + 1));
            }
            eprintln!(
                "I20 {} {:?} fill={fill} {ops:?} fail={fail} switches={} choices={}",
                B::ID,
                M::POLICY,
                schedule.switches,
                schedule.choices
            );
        }
    }
}

#[test]
fn pool_eval_prefixes() {
    macro_rules! matrix {
        ($m:ty,$n:literal) => {
            run::<Global<Recorder>, $m, $n>();
            run::<stm_backends::model::SsStm<Recorder>, $m, $n>();
            run::<Tl2<Recorder>, $m, $n>();
            run::<Norec<Recorder>, $m, $n>();
            run::<Dctl<Recorder>, $m, $n>();
            run::<Dcotl<Recorder>, $m, $n>();
            run::<TwoPlsf<Recorder>, $m, $n>();
            run::<Multiverse<Recorder>, $m, $n>();
        };
    }
    matrix!(stm::FreeList, 14);
    matrix!(stm::Indexed, 14);
    matrix!(stm::WorkerFreeList<7>, 20);
    matrix!(stm::Bitmap, 14);
    matrix!(stm::HierarchicalBitmap, 14);
}
