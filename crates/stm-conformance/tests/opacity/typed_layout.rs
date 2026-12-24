//! Stop between any two words of a fixed record or its companion flag.
//! The history checker also examines prefixes of failed and live attempts.
use super::*;

stm::stm_module! {
    pub mod messages {
        pub enum State { Waiting { id: u32 }, Done { value: u64 } }
        pub layout Inbox { items: Fixed<1, State>, ready: Fixed<1, bool> }

        pub transaction publish(x: Var<State>, ready: Var<bool>, cancel: bool) -> u32 {
            write(x, State::Done { value: 8589934595u64 });
            write(ready, true);
            if cancel { abort(8); }
            1
        }

        pub transaction inspect(a: Array<1, State>, ready: Var<bool>, cancel: bool) -> u32 {
            let state = read(a[0]);
            let flag = read(ready);
            let tag = match state {
                State::Waiting { id } => {
                    if !(id == 7) { abort(9); }
                    if flag { abort(9); }
                    0
                },
                State::Done { value } => {
                    if !(value == 8589934595u64) { abort(9); }
                    if !flag { abort(9); }
                    1
                },
            };
            if cancel { abort(7); }
            tag
        }
    }
}

const OLD: [u32; 4] = [0, 7, 0, 0];
const NEW: [u32; 4] = [1, 3, 2, 1];

fn schedule<B: Backend>(first: usize, stop: usize, abort: [bool; 2]) {
    use messages::*;
    let db = Stm::<Observed<B>>::with_layout(Inbox {
        items: [State::Waiting { id: 7 }],
        ready: [false],
    })
    .unwrap();
    let p = Policy::max_attempts(1).unwrap();
    let mut trace = Vec::new();
    let (writer, reader) = thread::scope(|s| {
        let (write_gate, send) = Gate::new();
        let (read_gate, recv) = Gate::new();
        let write = s.spawn(|| {
            send.run(|| {
                publish::bind(
                    &db,
                    db.items().at(0).unwrap(),
                    db.ready().at(0).unwrap(),
                    abort[0],
                )
                .unwrap()
                .run(&mut Context::<_, 4, 4>::new(), p)
            })
        });
        let read = s.spawn(|| {
            recv.run(|| {
                inspect::bind(&db, db.items().array(), db.ready().at(0).unwrap(), abort[1])
                    .unwrap()
                    .run(&mut Context::<_, 4, 4>::new(), p)
            })
        });
        let gates = [write_gate, read_gate];
        let mut words = 0;
        while words < stop {
            let e = gates[first].next();
            trace.push((first, e));
            assert!(!e.terminal(), "{trace:?}");
            if matches!(e, Event::Wrote(Ok(())) | Event::ReadOut(Ok(_))) {
                words += 1;
            }
        }
        for id in [1 - first, first] {
            trace.extend(gates[id].batch(usize::MAX).into_iter().map(|e| (id, e)));
        }
        (write.join().unwrap(), read.join().unwrap())
    });
    let values = db.into_values();
    let image = match values.items[0] {
        State::Waiting { id } => [0, id, 0, u32::from(values.ready[0])],
        State::Done { value } => [
            1,
            value as u32,
            (value >> 32) as u32,
            u32::from(values.ready[0]),
        ],
    };
    assert_eq!(
        history::failure(OLD, &trace, Some(image)),
        None,
        "{trace:?}"
    );
    assert_eq!(image, if writer.result.is_ok() { NEW } else { OLD });
    for report in [&writer, &reader] {
        assert_eq!(report.attempts, 1);
        assert_eq!(
            report.conflicts,
            u32::from(matches!(report.result, Err(Error::RetryLimit { .. })))
        );
    }
    if writer.conflicts == 0 {
        assert_eq!(
            writer.result,
            if abort[0] {
                Err(Error::Aborted(8))
            } else {
                Ok(1)
            }
        );
    }
    if reader.conflicts == 0 {
        let observed = trace
            .iter()
            .filter_map(|&(id, e)| match (id, e) {
                (1, Event::ReadOut(Ok(x))) => Some(x),
                _ => None,
            })
            .collect::<Vec<_>>();
        let tag = if observed == NEW {
            assert_eq!(writer.result, Ok(1));
            1
        } else {
            assert_eq!(observed, OLD);
            0
        };
        assert_eq!(
            reader.result,
            if abort[1] {
                Err(Error::Aborted(7))
            } else {
                Ok(tag)
            }
        );
    }
}

fn check<B: Backend>() {
    for first in 0..2 {
        for stop in 0..=4 {
            for abort in [[false, false], [true, false], [false, true], [true, true]] {
                schedule::<B>(first, stop, abort);
            }
        }
    }
}

#[test]
fn fixed_enum_and_flag_are_coherent_even_if_either_attempt_aborts() {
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
