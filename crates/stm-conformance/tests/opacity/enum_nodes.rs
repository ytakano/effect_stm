//! Every successful read prefix, including one that later aborts, must fit a
//! serial history. Both tags and both halves of the payload change together.
use super::*;

stm_fixtures::stm_module! {
    pub mod states {
        pub enum State { Ready { id: u32 }, Done { count: u64 } }

        pub transaction switch(a: Arena<1, State>) -> u32 {
            let r = node(a, 0);
            write(a[r], State::Done { count: 8589934595u64 });
            1
        }

        pub transaction inspect(a: Arena<1, State>, cancel: bool) -> u32 {
            let r = node(a, 0);
            let result = match read(a[r]) {
                State::Ready { id } => {
                    if !(id == 7) { abort(9); }
                    0
                },
                State::Done { count } => {
                    if !(count == 8589934595u64) { abort(9); }
                    1
                },
            };
            if cancel { abort(7); }
            result
        }
    }
}

const OLD: [u32; 4] = [0, 0, 7, 0];
const NEW: [u32; 4] = [0, 1, 3, 2];

// Pause the first request after a chosen response. The other worker runs
// through its terminal response, even if begin itself reports contention.
fn schedule<B: Backend>(first: usize, stop: usize, cancel: bool) {
    let db = states::Image::<Observed<B>, 4>::from_arena::<1, states::State>(0, OLD).unwrap();
    let p = Policy::max_attempts(1).unwrap();
    let mut trace = Vec::new();
    let (writer, reader) = thread::scope(|s| {
        let (writer, send) = Gate::new();
        let (reader, recv) = Gate::new();
        let write = s.spawn(|| {
            send.run(|| {
                states::switch::bind(&db, db.nodes())
                    .unwrap()
                    .run(&mut states::Context::<_, 3, 3>::new(), p)
            })
        });
        let read = s.spawn(|| {
            recv.run(|| {
                states::inspect::bind(&db, db.nodes(), cancel)
                    .unwrap()
                    .run(&mut states::Context::<_, 3, 3>::new(), p)
            })
        });
        let gates = [writer, reader];
        let mut count = 0;
        while count < stop {
            let event = gates[first].next();
            trace.push((first, event));
            assert!(!event.terminal(), "{trace:?}");
            if matches!(event, Event::Wrote(Ok(())) | Event::ReadOut(Ok(_))) {
                count += 1;
            }
        }
        for id in [1 - first, first] {
            trace.extend(gates[id].batch(usize::MAX).into_iter().map(|ev| (id, ev)));
        }
        (write.join().unwrap(), read.join().unwrap())
    });
    let final_store = db.image();
    assert_eq!(
        history::failure(OLD, &trace, Some(final_store)),
        None,
        "{trace:?}"
    );
    assert_eq!(final_store, if writer.result.is_ok() { NEW } else { OLD });
    for report in [&writer, &reader] {
        assert_eq!(report.attempts, 1);
        assert_eq!(
            report.conflicts,
            u32::from(matches!(report.result, Err(Error::RetryLimit { .. })))
        );
    }
    assert!(matches!(
        writer.result,
        Ok(1) | Err(Error::RetryLimit { .. })
    ));
    let values = trace
        .iter()
        .filter_map(|&(_, e)| match e {
            Event::ReadOut(Ok(w)) => Some(w),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !matches!(reader.result, Err(Error::RetryLimit { .. })) {
        let tag = match values.as_slice() {
            [0, 7, 0] => 0,
            [1, 3, 2] => 1,
            _ => panic!("inconsistent observation: {trace:?}"),
        };
        assert_eq!(
            reader.result,
            if cancel {
                Err(Error::Aborted(7))
            } else {
                Ok(tag)
            }
        );
    }
    if stop == 0 {
        assert_eq!(writer.result, Ok(1));
        // A fresh DCTL or DCOTL worker still has the writer's tick. It
        // cannot observe that commit until its next attempt.
        if first == 1 && (B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-")) {
            assert_eq!(
                reader.result,
                Err(Error::RetryLimit {
                    last: ConflictReason::Read
                })
            );
            return;
        }
        assert_eq!(
            reader.result,
            if cancel {
                Err(Error::Aborted(7))
            } else {
                Ok(first as u32)
            }
        );
    }
}

fn check<B: Backend>() {
    for first in 0..2 {
        for stop in 0..=3 {
            for cancel in [false, true] {
                schedule::<B>(first, stop, cancel);
            }
        }
    }
}

#[test]
fn coherent_variants_in_committed_and_aborted_attempts() {
    use stm_backends::model::*;
    check::<Global<Recorder>>();
    check::<Tl2<Recorder>>();
    check::<Norec<Recorder>>();
    check::<Dctl<Recorder>>();
    check::<Dcotl<Recorder>>();
    check::<TwoPlsf<Recorder>>();
    check::<Multiverse<Recorder>>();
    #[cfg(feature = "version32")]
    {
        check::<stm_backends::v32::model::Tl2<Recorder>>();
        check::<stm_backends::v32::model::Norec<Recorder>>();
        check::<stm_backends::v32::model::Dctl<Recorder>>();
        check::<stm_backends::v32::model::Dcotl<Recorder>>();
        check::<stm_backends::v32::model::TwoPlsf<Recorder>>();
        check::<stm_backends::v32::model::Multiverse<Recorder>>();
    }
}
