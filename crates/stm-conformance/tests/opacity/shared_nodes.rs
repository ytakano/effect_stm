//! Two independent sources share a target. Use a fresh backend image so
//! the first attempted mutation starts with no earlier writer or clock.
use super::{Event, Gate, Observed, Recorder, history, thread};
use stm::{
    Backend, Fault, Policy,
    containers::{Failure, Report},
};
use stm_backends::model::*;

#[path = "../support/fixture.rs"]
mod fixture;
#[path = "../or_else_wait/image.rs"]
mod image;

stm::stm_module! {
    pub mod graph {
        pub struct Node { value: u32, next: Ref<Node> }
        pub shared {
            nodes: Pool<Node, 3>,
            target: Ref<nodes>,
            left: Ref<nodes>,
            right: Ref<nodes>,
        }

        pub transaction change(first: bool, add: bool, cancel: bool) -> u32 {
            local { edge: Ref<nodes> = null(nodes) }
            let dest = read(target);
            if is_null(dest) { return 0; }
            let value = read(nodes[dest].value);
            if add { edge = dest; }
            if first {
                write(nodes[read(left)].next, edge);
            }
            if !first {
                write(nodes[read(right)].next, edge);
            }
            if cancel { abort(7); }
            value
        }

        pub transaction release(replace: bool, cancel: bool) -> u32 {
            let old = read(target);
            let value = read(nodes[old].value);
            write(target, null(nodes));
            free(nodes, old);
            if replace {
                let new = alloc(nodes);
                if same_ref(old, new) { abort(9); }
                write(nodes[new].value, 77);
                write(target, new);
            }
            if cancel { abort(7); }
            value
        }

        pub transaction acquire() -> u32 {
            let fresh = alloc(nodes);
            write(nodes[fresh].value, 77);
            write(target, fresh);
            read(nodes[fresh].value)
        }

        pub transaction inspect() -> u32 {
            let dest = read(target);
            let a = read(nodes[read(left)].next);
            let c = read(nodes[read(right)].next);
            if !is_null(a) { if !same_ref(a, dest) { abort(9); } }
            if !is_null(c) { if !same_ref(c, dest) { abort(9); } }
            if is_null(dest) { return 0; }
            read(nodes[dest].value)
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Add,
    Remove,
    Free,
    Reuse,
    Acquire,
}
use Op::*;

impl Op {
    fn run<B: Backend>(
        self,
        db: &graph::Stm<B>,
        cx: &mut graph::Context<B>,
        first: bool,
        cancel: bool,
    ) -> Report<u32> {
        let once = Policy::max_attempts(1).unwrap();
        match self {
            Add | Remove => graph::change::bind(db, first, matches!(self, Add), cancel)
                .unwrap()
                .run(cx, once),
            Free | Reuse => graph::release::bind(db, matches!(self, Reuse), cancel)
                .unwrap()
                .run_metered(cx, once),
            Acquire => graph::acquire::bind(db).unwrap().run(cx, once),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Graph {
    // Slot one is either free, the original target or its replacement.
    value: Option<u32>,
    linked: [bool; 2],
}

impl Graph {
    fn words(self) -> [u32; 16] {
        let [a, c] = self.linked;
        let (head, state, root) = match self.value {
            None => (1, 2, 0),
            Some(42) => (0, 3, 5),
            Some(77) => (0, 5, 9),
            _ => unreachable!(),
        };
        let count = u32::from(root != 0) + u32::from(a) + u32::from(c);
        // Free clears outgoing references but leaves the previous scalar.
        [
            head,
            state,
            count,
            self.value.unwrap_or(42),
            0,
            3,
            1,
            1,
            if a { root } else { 0 },
            3,
            1,
            3,
            if c { root } else { 0 },
            root,
            6,
            7,
        ]
    }

    fn apply(&mut self, id: usize, op: Op, cancel: bool) -> Result<u32, Failure> {
        let Some(value) = self.value else {
            if matches!(op, Acquire) {
                self.value = Some(77);
                return Ok(77);
            }
            return Ok(0);
        };
        let mut next = *self;
        match op {
            Add | Remove => next.linked[id] = matches!(op, Add),
            Free | Reuse if self.linked.contains(&true) => return Err(Failure::StillReferenced),
            Free => next.value = None,
            Reuse => next.value = Some(77),
            Acquire => return Err(Failure::Full),
        }
        if cancel {
            return Err(Failure::Stm(Fault::Aborted(7)));
        }
        *self = next;
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug)]
enum Pause {
    Root,
    Count,
    Buffered,
    Head,
    Publishing,
    Rejected,
    Complete,
}
use Pause::*;

fn race<B: Backend>(ops: [Op; 2], pause: Pause) {
    let initial = Graph {
        value: Some(42),
        linked: [matches!(ops[0], Remove); 2],
    };
    type Test<B> = Observed<image::Mirror<fixture::Fixture<B>>>;
    let db = fixture::from_snapshot(initial.words(), || graph::Stm::<Test<B>>::new().unwrap());
    let mut left = graph::Context::new();
    let mut right = graph::Context::new();
    let cancel = matches!(pause, Rejected);
    let mut trace = Vec::new();
    let reports = thread::scope(|scope| {
        let (a, tx) = Gate::new();
        let (b, rx) = Gate::new();
        let first = scope.spawn(|| tx.run(|| ops[0].run(&db, &mut left, true, cancel)));
        let second = scope.spawn(|| rx.run(|| ops[1].run(&db, &mut right, false, false)));
        let mut reading_count = false;
        let mut returning_slot = false;
        let mut committing = false;
        loop {
            let event = a.next();
            trace.push((0, event));
            reading_count |= event == Event::Read(2);
            returning_slot |= event == Event::Write(0, 1);
            committing |= event == Event::Commit;
            if match pause {
                Root => matches!(event, Event::ReadOut(Ok(5))),
                Count => reading_count && matches!(event, Event::ReadOut(Ok(_))),
                Buffered => event == Event::Wrote(Ok(())),
                Head => returning_slot && event == Event::Wrote(Ok(())),
                Publishing => committing && matches!(event, Event::Atomic(Step::Store(_))),
                Rejected => event == Event::Abort,
                Complete => event.terminal(),
            } {
                break;
            }
            assert!(
                !event.terminal(),
                "{} {ops:?} missed {pause:?}: {trace:?}",
                B::ID
            );
        }
        // A lock holder may prevent the contender from progressing past begin.
        trace.extend(b.batch(usize::MAX).into_iter().map(|e| (1, e)));
        if !matches!(pause, Complete) {
            trace.extend(a.batch(usize::MAX).into_iter().map(|e| (0, e)));
        }
        [first.join().unwrap(), second.join().unwrap()]
    });
    for (id, report) in reports.iter().enumerate() {
        let conflict = matches!(report.result, Err(Failure::RetryLimit { .. }));
        assert_eq!(
            (report.attempts, report.conflicts),
            (1, u32::from(conflict))
        );
        assert_eq!(
            report.result.is_ok(),
            trace.contains(&(id, Event::Committed(Ok(()))))
        );
    }
    if cancel {
        assert_eq!(reports[0].result, Err(Failure::Stm(Fault::Aborted(7))));
    }
    if matches!(pause, Complete) {
        assert_eq!(reports[0].result, Ok(42));
    }
    // DCTL and DCOTL may require a clock advance on a writer change.
    let probes = [&mut left, &mut right].map(|cx| {
        graph::inspect::bind(&db)
            .unwrap()
            .run(cx, Policy::max_attempts(2).unwrap())
            .result
    });
    db.into_values();
    let cells = image::take().try_into().unwrap();
    assert_eq!(
        history::failure(initial.words(), &trace, Some(cells)),
        None,
        "{} {ops:?} {pause:?} {reports:?} {trace:?}",
        B::ID
    );
    assert!(
        (0..2).any(|first| {
            let mut graph = initial;
            for i in [first, 1 - first] {
                if !matches!(reports[i].result, Err(Failure::RetryLimit { .. }))
                    && graph.apply(i, ops[i], cancel && i == 0) != reports[i].result
                {
                    return false;
                }
            }
            graph.words() == cells
                && probes == [Ok(graph.value.unwrap_or(0)); 2]
                && history::ordered(initial.words(), &trace, cells, first)
        }),
        "{} {ops:?} {pause:?} {reports:?} {cells:?} {probes:?} {trace:?}",
        B::ID
    );
}

fn schedules<B: Backend>() {
    for ops in [
        [Add, Free],
        [Free, Add],
        [Add, Reuse],
        [Reuse, Add],
        [Add, Add],
        [Remove, Remove],
        [Free, Acquire],
        [Reuse, Acquire],
    ] {
        for pause in [Root, Count, Buffered, Publishing, Rejected, Complete] {
            race::<B>(ops, pause);
        }
        if matches!(ops[0], Free | Reuse) {
            race::<B>(ops, Head);
        }
    }
}

#[test]
fn shared_edges_counts_and_generations_have_one_serial_order() {
    schedules::<Global<Recorder>>();
    schedules::<Tl2<Recorder>>();
    schedules::<Dctl<Recorder>>();
    schedules::<Dcotl<Recorder>>();
    schedules::<TwoPlsf<Recorder>>();
    schedules::<Norec<Recorder>>();
    schedules::<Multiverse<Recorder>>();
    schedules::<SsStm<Recorder>>();
    #[cfg(feature = "version32")]
    {
        schedules::<stm_backends::v32::model::Tl2<Recorder>>();
        schedules::<stm_backends::v32::model::Dctl<Recorder>>();
        schedules::<stm_backends::v32::model::Dcotl<Recorder>>();
        schedules::<stm_backends::v32::model::TwoPlsf<Recorder>>();
        schedules::<stm_backends::v32::model::Norec<Recorder>>();
        schedules::<stm_backends::v32::model::Multiverse<Recorder>>();
        schedules::<stm_backends::v32::model::SsStm<Recorder>>();
    }
}
