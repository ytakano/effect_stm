use crate::effect::small::{Auto, Control, create, tx};
use crate::mesh::{Dart, Mesh, Outcome};
use crate::store::{Fast, Store};
use crate::upstream::Upstream;
use effect_stm::{
    Attempt, Backend, Fault, Policy,
    backends::{Norec, SsStm, Tl2},
    containers::Failure,
};
use honeycomb_core::{cmap::CMap2, stm::atomically_with_err};
use honeycomb_kernels::grid_generation::GridBuilder;
use honeycomb_kernels::remeshing::{EdgeSwapError, swap_edge};
use std::{
    cell::RefCell,
    sync::{Mutex, mpsc},
    thread,
};

fn with_stack(test: impl FnOnce() + Send + 'static) {
    thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

fn replay(mesh: &Mesh, s: &impl Store, dist: &str) {
    let mut oracle = mesh.clone();
    let mut worker = s.worker();
    for q in mesh.requests(6, dist, 41) {
        let expected = q.apply(&mut oracle.darts);
        assert_eq!(worker(q, 0).result, expected, "{q:?}");
        assert_eq!(s.snapshot(), oracle.darts);
        assert!(oracle.verify(mesh));
    }
}

#[test]
fn all_methods_replay_identical_triangles_and_anchors() {
    with_stack(|| {
        let mesh = Mesh::generate(6, "jitter", 17);
        for distribution in ["hot", "uniform", "disjoint"] {
            replay(&mesh, &Mutex::new(mesh.darts.clone()), distribution);
            replay(&mesh, &Fast::new(&mesh.darts), distribution);
            replay(&mesh, &Upstream::new(&mesh, false), distribution);
            replay(&mesh, &create::<Auto>(&mesh.darts), distribution);
            replay(&mesh, &create::<Control>(&mesh.darts), distribution);
            replay(&mesh, &create::<SsStm>(&mesh.darts), distribution);
            replay(&mesh, &create::<Tl2>(&mesh.darts), distribution);
            replay(&mesh, &create::<Norec>(&mesh.darts), distribution);
        }
    });
}

#[test]
fn null_boundary_nontriangle_and_degenerate_are_rejected() {
    let mut m = Mesh::generate(1, "regular", 1);
    let u = Upstream::new(&m, false);
    assert_eq!(
        atomically_with_err(|t| swap_edge(t, &u.map, 0)),
        Err(EdgeSwapError::NullEdge)
    );
    assert_eq!(
        atomically_with_err(|t| swap_edge(t, &u.map, 1)),
        Err(EdgeSwapError::IncompleteEdge)
    );
    assert_eq!(u.snapshot(), m.darts);
    let quads: CMap2<f64> = GridBuilder::<2, f64>::unit_grid(2);
    assert_eq!(
        atomically_with_err(|t| swap_edge(t, &quads, 2)),
        Err(EdgeSwapError::BadTopology)
    );
    assert!(m.candidate(1, false).is_none());
    m.nodes[2] = m.nodes[3];
    let q = m.candidate(3, false).unwrap();
    assert_eq!(q.apply(&mut m.darts), Outcome::Geometry);
    assert!(!m.verify(&m));
}

fn rollback(s: &impl Store, mesh: &Mesh, inject: bool) {
    let mut worker = s.worker();
    let blocked = mesh.candidate(3, false).unwrap();
    assert_eq!(worker(blocked, 0).result, Outcome::Surface);
    assert_eq!(s.snapshot(), mesh.darts);
    let good = mesh.candidate(9, false).unwrap();
    if inject {
        for stop in 1..=4 {
            assert_eq!(worker(good, stop).result, Outcome::Injected);
            assert_eq!(s.snapshot(), mesh.darts);
        }
    }
    assert_eq!(worker(good, 0).result, Outcome::Changed);
    assert_eq!(worker(good, 0).result, Outcome::Stale);
    let mut expected = mesh.darts.clone();
    assert_eq!(good.apply(&mut expected), Outcome::Changed);
    assert_eq!(s.snapshot(), expected);
}

#[test]
fn attribute_and_link_failures_rollback_then_reuse_scratch() {
    with_stack(|| {
        let mut m = Mesh::generate(2, "regular", 0);
        for d in &mut m.darts[1..=3] {
            d.surface = 2;
        }
        rollback(&Upstream::new(&m, false), &m, false);
        rollback(&Fast::new(&m.darts), &m, true);
        rollback(&create::<Auto>(&m.darts), &m, true);
        rollback(&create::<SsStm>(&m.darts), &m, true);
        rollback(&create::<Tl2>(&m.darts), &m, true);
        rollback(&create::<Norec>(&m.darts), &m, true);
    });
}

#[test]
fn insufficient_budget_and_log_capacity_never_publish() {
    with_stack(|| {
        let m = Mesh::generate(1, "regular", 0);
        let s = create::<Auto>(&m.darts);
        let q = m.candidate(3, false).unwrap();
        let [l, r, ln, rn, lp, rp] = q.ids;
        let [a, b, c, d] = q.vertices;
        let request = tx::flip::bind(&s.db, l, r, ln, rn, lp, rp, a, b, c, d, false, 0).unwrap();
        let policy = Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(tx::flip::K);
        let mut cx = tx::Context::<Auto>::new();
        assert_eq!(
            request
                .run_metered(&mut cx, policy.with_instruction_budget(90))
                .result,
            Err(Failure::Stm(Fault::Budget))
        );
        assert_eq!(
            request
                .run(&mut tx::Context::<Auto, 12, 10>::new(), policy)
                .result,
            Err(Failure::Stm(Fault::WriteFull))
        );
        assert_eq!(s.snapshot(), m.darts);
        assert_eq!(request.run(&mut cx, policy).result, Ok(0));
        assert_eq!(s.details()["groups"], 8193);
        assert_eq!(s.details()["group_words"], 16386);
    });
}

// Pause only the first attempt of one writer, after the specified buffered
// write. A read-only observer and an actual second writer run while stopped.
struct Pause {
    remaining: usize,
    arrived: mpsc::Sender<()>,
    resume: mpsc::Receiver<()>,
}
thread_local! { static PAUSE:RefCell<Option<Pause>>=const{RefCell::new(None)}; }
struct Observed;
struct Live<T>(T);
impl<T: Attempt> Attempt for Live<T> {
    fn read(&mut self, i: usize) -> Result<u32, Fault> {
        self.0.read(i)
    }
    fn write(&mut self, i: usize, x: u32) -> Result<(), Fault> {
        self.0.write(i, x)?;
        PAUSE.with_borrow_mut(|cell| {
            if let Some(p) = cell {
                p.remaining -= 1;
                if p.remaining == 0 {
                    p.arrived.send(()).unwrap();
                    p.resume.recv().unwrap();
                    *cell = None;
                }
            }
        });
        Ok(())
    }
    fn commit(self) -> Result<(), Fault> {
        self.0.commit()
    }
    fn abort(self) {
        self.0.abort()
    }
}
impl Backend for Observed {
    const ID: &'static str = "paused-auto";
    type Store<const N: usize> = <Auto as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = <Auto as Backend>::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Live<<Auto as Backend>::Tx<'a, N, R, W>>;
    fn init<const N: usize>(rows: [u32; N]) -> Self::Store<N> {
        Auto::init(rows)
    }
    fn into_values<const N: usize>(s: Self::Store<N>) -> [u32; N] {
        Auto::into_values(s)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Auto::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        s: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        Auto::begin(s, cx).map(Live)
    }
}

#[test]
fn conflict_and_observer_at_all_four_write_boundaries() {
    with_stack(|| {
        for remaining in [2, 6, 14, 24] {
            let m = Mesh::generate(3, "regular", 0);
            let q = m.candidate(3, false).unwrap();
            let other = m.candidate(51, false).unwrap();
            let store = create::<Observed>(&m.darts);
            let s = &store;
            let (arrived, observe) = mpsc::channel();
            let (continue_now, resume) = mpsc::channel();
            let mut expected = m.darts.clone();
            thread::scope(|scope| {
                let handle = scope.spawn(move || {
                    PAUSE.set(Some(Pause {
                        remaining,
                        arrived,
                        resume,
                    }));
                    let mut worker = s.worker();
                    let answer = worker(q, 0);
                    assert_eq!(answer.result, Outcome::Stale);
                    assert_eq!((answer.attempts, answer.conflicts), (2, 1));
                    assert_eq!(worker(other, 0).result, Outcome::Changed);
                });
                observe.recv().unwrap();
                let before = s.snapshot();
                let winner = s.worker()(q, 0);
                let after = s.snapshot();
                continue_now.send(()).unwrap();
                handle.join().unwrap();
                assert_eq!(before, expected);
                assert_eq!(winner.result, q.apply(&mut expected));
                assert_eq!(after, expected);
            });
            other.apply(&mut expected);
            assert_eq!(s.snapshot(), expected);
        }
    });
}

#[test]
fn concurrent_three_request_histories_are_serializable() {
    with_stack(|| {
        let m = Mesh::generate(4, "regular", 0);
        for ids in [[3, 3, 3], [3, 2, 3], [3, 9, 15], [3, 45, 93]] {
            let q = ids.map(|e| m.candidate(e, false).unwrap());
            let s = create::<Auto>(&m.darts);
            let sequence = std::sync::atomic::AtomicUsize::new(0);
            let result = thread::scope(|scope| {
                let tick = &sequence;
                let shared = &s;
                let handles = q.map(|c| {
                    scope.spawn(move || {
                        use std::sync::atomic::Ordering::SeqCst;
                        let start = tick.fetch_add(1, SeqCst);
                        let outcome = shared.worker()(c, 0).result;
                        (start, outcome, tick.fetch_add(1, SeqCst))
                    })
                });
                handles.map(|h| h.join().unwrap())
            });
            let final_rows: Vec<Dart> = s.snapshot();
            assert!(
                [
                    [0, 1, 2],
                    [0, 2, 1],
                    [1, 0, 2],
                    [1, 2, 0],
                    [2, 0, 1],
                    [2, 1, 0]
                ]
                .iter()
                .any(|order| {
                    let mut rows = m.darts.clone();
                    order.iter().enumerate().all(|(k, &i)| {
                        order[..k].iter().all(|&j| result[j].0 < result[i].2)
                            && q[i].apply(&mut rows) == result[i].1
                    }) && rows == final_rows
                })
            );
        }
    });
}
