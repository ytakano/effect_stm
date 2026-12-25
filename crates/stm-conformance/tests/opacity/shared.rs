//! Observe every successful word boundary, including those in attempts
//! that are subsequently cancelled or lose a validation race.
use super::{Event, Gate, Observed, Policy, history, thread};
use stm::{
    Backend, Fault,
    containers::{Failure, Report},
};

#[path = "../support/backends.rs"]
pub(crate) mod backends;

pub(crate) fn overlap<const N: usize>(
    initial: [u32; N],
    next: [u32; N],
    first: usize,
    stop: usize,
    abort: [bool; 2],
    run: impl Fn(usize) -> Report<u32> + Sync,
) -> (bool, bool, usize) {
    let mut trace = Vec::new();
    let mut finished = false;
    let [writer, reader] = thread::scope(|s| {
        let (write_gate, send) = Gate::new();
        let (read_gate, recv) = Gate::new();
        let write = s.spawn(|| send.run(|| run(0)));
        let read = s.spawn(|| recv.run(|| run(1)));
        let gates = [write_gate, read_gate];
        let mut words = 0;
        while words < stop {
            let e = gates[first].next();
            trace.push((first, e));
            if e.terminal() {
                finished = true;
                break;
            }
            if matches!(e, Event::Wrote(Ok(())) | Event::ReadOut(Ok(_))) {
                words += 1;
            }
        }
        for id in [1 - first, first] {
            if id != first || !finished {
                trace.extend(gates[id].batch(usize::MAX).into_iter().map(|e| (id, e)));
            }
        }
        [write.join().unwrap(), read.join().unwrap()]
    });
    let committed = writer.result.is_ok();
    let expected = if committed { next } else { initial };
    assert_eq!(
        history::failure(initial, &trace, Some(expected)),
        None,
        "{trace:?}"
    );
    for (id, report) in [&writer, &reader].into_iter().enumerate() {
        assert_eq!(report.attempts, 1);
        assert_eq!(
            report.conflicts,
            u32::from(matches!(report.result, Err(Failure::RetryLimit { .. })))
        );
        if report.conflicts == 0 {
            if abort[id] {
                assert_eq!(
                    report.result,
                    Err(Failure::Stm(Fault::Aborted(8 - id as u32)))
                );
            } else if id == 0 {
                assert_eq!(report.result, Ok(1));
            } else {
                let observed = trace
                    .windows(2)
                    .find_map(|pair| match pair {
                        [(1, Event::Read(0)), (1, Event::ReadOut(Ok(word)))] => Some(*word),
                        _ => None,
                    })
                    .unwrap();
                assert!(observed == initial[0] || committed && observed == next[0]);
                assert_eq!(report.result, Ok(u32::from(observed == next[0])));
            }
        }
    }
    (committed, finished, trace.len())
}

pub(crate) fn schedules(mut run: impl FnMut(usize, usize, [bool; 2]) -> bool) {
    for abort in [[false, false], [false, true], [true, false], [true, true]] {
        for first in 0..2 {
            for stop in 0.. {
                if run(first, stop, abort) {
                    break;
                }
            }
        }
    }
}

stm::stm_module! {
    pub mod inbox {
        pub struct Row { stamp:u64, ready:bool }
        pub shared {
            row:Row=Row{stamp:0,ready:false},
            pending:Queue<u32,1>,
        }
        pub transaction publish(cancel:bool)->u32 {
            write(row,Row{stamp:8589934595u64,ready:false});
            pending.push_back(99);
            write(row.ready,true);
            if cancel {abort(8);}
            1
        }
        pub transaction inspect(cancel:bool)->u32 {
            let stamp=read(row.stamp);
            let n=pending.len();
            let r=read(row);
            if r.stamp!=stamp {abort(9);}
            if r.ready {
                if stamp!=8589934595u64 {abort(9);}
                if n!=1 {abort(9);}
                if pending.peek_front()!=99 {abort(9);}
                if cancel {abort(7);}
                return 1;
            }
            if stamp!=0u64 {abort(9);}
            if n!=0 {abort(9);}
            if cancel {abort(7);}
            0
        }
    }
}

fn fixed<B: Backend>() {
    use inbox::*;
    let p = Policy::max_attempts(1).unwrap();
    schedules(|first, stop, abort| {
        let db = Stm::<Observed<B>>::new().unwrap();
        let (commit, finished, _) =
            overlap([0; 6], [3, 2, 1, 1, 0, 99], first, stop, abort, |worker| {
                let mut cx = Context::<Observed<B>>::new();
                if worker == 0 {
                    publish::bind(&db, abort[0]).unwrap().run(&mut cx, p)
                } else {
                    inspect::bind(&db, abort[1])
                        .unwrap()
                        .run_metered(&mut cx, p)
                }
            });
        let values = db.into_values();
        assert_eq!(
            values.row,
            Row {
                stamp: if commit { 8589934595 } else { 0 },
                ready: commit
            }
        );
        assert!(values.pending().eq(commit.then_some(99)));
        finished
    });
}

#[test]
fn projections_records_and_ring_share_one_commit() {
    backends::for_backends!(fixed B=>fixed::<B>());
}

stm::stm_module! {
    pub mod pair {
        pub shared { left: Queue<u32, 1>, right: Queue<u32, 1>, marker: u32 = 0 }
        pub transaction publish(cancel: bool) -> u32 {
            left.push_back(11);
            right.push_back(22);
            if cancel { abort(8); }
            1
        }
        pub transaction inspect(cancel: bool) -> u32 {
            let n = or_else({
                write(marker, 10);
                let v = or_else({
                    write(marker, 20);
                    left.len();
                    retry();
                }, {
                    if read(marker) != 10 { abort(9); }
                    check(left.len() != 0);
                    write(marker, 30);
                    read(marker)
                });
                if v != 30 { abort(9); }
                retry();
            }, {
                if read(marker) != 0 { abort(9); }
                right.len()
            });
            if cancel { abort(7); }
            n
        }
    }
}

#[test]
fn or_else_nested_rollback_keeps_left_observations() {
    use pair::*;
    let p = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let mut runs = 0;
    let mut prefixes = 0;
    backends::for_backends!(fixed B => {
        schedules(|first, stop, abort| {
            let db = Stm::<Observed<B>>::new().unwrap();
            let (commit, finished, len) =
                overlap([0; 7], [1, 0, 11, 1, 0, 22, 0], first, stop, abort, |id| {
                    let mut cx = Context::<Observed<B>>::new();
                    if id == 0 {
                        publish::bind(&db, abort[0]).unwrap().run(&mut cx, p)
                    } else {
                        inspect::bind(&db, abort[1]).unwrap().run(&mut cx, p)
                    }
                });
            let values = db.into_values();
            assert_eq!(values.marker, 0);
            assert!(values.left().eq(commit.then_some(11)));
            assert!(values.right().eq(commit.then_some(22)));
            runs += 1;
            prefixes += len;
            finished
        });
    });
    println!("or_else nested schedules={runs} prefixes={prefixes}");
}

#[cfg(feature = "version-groups")]
#[test]
fn grouped_record_and_queue_preserve_every_history_prefix() {
    fixed::<super::version_groups::Grouped>();
}
