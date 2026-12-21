use super::*;
use std::cell::RefCell;
use stm::{Attempt, ConflictReason};

// The index includes begin and commit. The first attempt alone is faulted.
#[derive(Default)]
struct Schedule {
    position: usize,
    inject: Option<usize>,
    reads: std::collections::BTreeSet<usize>,
    writes: std::collections::BTreeSet<usize>,
    events: Vec<(usize, Option<u32>)>,
}
thread_local! {static SCHEDULE:RefCell<Schedule>=RefCell::default();}
fn point(reason: ConflictReason) -> Result<(), Fault> {
    SCHEDULE.with_borrow_mut(|s| {
        let n = s.position;
        s.position += 1;
        if s.inject == Some(n) {
            Err(Fault::Conflict(reason))
        } else {
            Ok(())
        }
    })
}
struct Instrumented;
struct Log<T>(T);
impl Backend for Instrumented {
    const ID: &'static str = "container-injection";
    type Store<const N: usize> = <GlobalLock as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = <GlobalLock as Backend>::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Log<<GlobalLock as Backend>::Tx<'a, N, R, W>>;
    fn init<const N: usize>(values: [u32; N]) -> Self::Store<N> {
        GlobalLock::init(values)
    }
    fn into_values<const N: usize>(db: Self::Store<N>) -> [u32; N] {
        GlobalLock::into_values(db)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        GlobalLock::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        db: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        point(ConflictReason::Begin)?;
        GlobalLock::begin(db, cx).map(Log)
    }
}
impl<T: Attempt> Attempt for Log<T> {
    fn read(&mut self, i: usize) -> Result<u32, Fault> {
        point(ConflictReason::Read)?;
        SCHEDULE.with_borrow_mut(|s| {
            s.reads.insert(i);
            s.events.push((i, None));
        });
        self.0.read(i)
    }
    fn write(&mut self, i: usize, v: u32) -> Result<(), Fault> {
        point(ConflictReason::WriteLock)?;
        SCHEDULE.with_borrow_mut(|s| {
            s.writes.insert(i);
            s.events.push((i, Some(v)));
        });
        self.0.write(i, v)
    }
    fn abort(self) {
        self.0.abort();
    }
    fn commit(self) -> Result<(), Fault> {
        if let Err(f) = point(ConflictReason::Validation) {
            self.0.abort();
            return Err(f);
        }
        self.0.commit()
    }
}

#[derive(Clone, Copy, Debug)]
enum Case {
    Split,
    Merge,
    Grow,
    Release,
    Transfer,
}
type Db = d::Stm<Instrumented>;
type Cx = Context<Instrumented, 192, 192>;
impl Case {
    fn prepare(self, mut cx: &mut Cx) -> Db {
        SCHEDULE.set(Schedule::default());
        let db = Db::new();
        match self {
            Self::Split | Self::Merge => {
                for k in 0..if matches!(self, Self::Split) { 10 } else { 11 } {
                    assert_eq!(call!(db, cx, put, k, k), Ok(true));
                }
            }
            Self::Grow => {
                assert_eq!(call!(db, cx, roll, 5), Ok(2));
            }
            Self::Release => {
                assert_eq!(call!(db, cx, back, 5), Ok(1));
            }
            Self::Transfer => {
                assert_eq!(call!(db, cx, append, 5), Ok(1));
            }
        }
        SCHEDULE.set(Schedule::default());
        db
    }
    fn run(self, db: &Db, cx: &mut Cx, p: Policy) -> Result<u32, Failure> {
        macro_rules! run {
            ($op:ident $(,$arg:expr)*)=>{{
                let report=d::$op::bind(db,$($arg),*).unwrap().run(cx,p);
                SCHEDULE.with_borrow(|s|{
                    assert!(s.reads.len()<=d::$op::READ_BOUND as usize);
                    assert!(s.writes.len()<=d::$op::WRITE_BOUND as usize);
                });
                report.result
            }}
        }
        match self {
            Self::Split => run!(put, 10, 10).map(u32::from),
            Self::Merge => run!(erase, 0),
            Self::Grow => run!(roll, 6),
            Self::Release => run!(pop),
            Self::Transfer => run!(move_node, 0),
        }
    }
}

#[test]
fn abort_at_every_operation_and_reuse() {
    let mut cx = Cx::new();
    for case in [
        Case::Split,
        Case::Merge,
        Case::Grow,
        Case::Release,
        Case::Transfer,
    ] {
        let before = case.prepare(&mut cx).into_values();
        let db = case.prepare(&mut cx);
        let expected = case.run(&db, &mut cx, policy()).unwrap();
        let after = db.into_values();
        let reference = SCHEDULE.take();
        assert_ne!(before, after);
        for pos in 0..reference.position {
            for attempts in [1, 2] {
                let db = case.prepare(&mut cx);
                SCHEDULE.with_borrow_mut(|s| s.inject = Some(pos));
                let result = case.run(
                    &db,
                    &mut cx,
                    Policy::max_attempts(attempts)
                        .unwrap()
                        .with_instruction_budget(u32::MAX),
                );
                if attempts == 1 {
                    assert!(matches!(result, Err(Failure::RetryLimit { .. })));
                    assert_eq!(db.into_values(), before);
                } else {
                    assert_eq!(result, Ok(expected));
                    assert_eq!(db.into_values(), after);
                }
            }
        }
        // Compare the full ordered SPI prefix at every budget, including
        // non-access ticks and the successful exit.
        let mut completed = false;
        for budget in 0..=4096 {
            let db = case.prepare(&mut cx);
            let result = case.run(&db, &mut cx, policy().with_instruction_budget(budget));
            let trace = SCHEDULE.take().events;
            assert!(reference.events.starts_with(&trace));
            if result == Err(Failure::Stm(Fault::Budget)) {
                assert_eq!(db.into_values(), before);
            } else {
                assert_eq!(result, Ok(expected));
                assert_eq!(trace, reference.events);
                assert_eq!(db.into_values(), after);
                completed = true;
                break;
            }
        }
        assert!(completed);
    }
}

#[test]
fn log_limits_are_not_logical_capacity_errors() {
    let db = d::Stm::<Tl2>::new();
    let mut cx = Context::<Tl2, 128, 128>::new();
    assert_eq!(call!(db, cx, enqueue, 7), Ok(1));
    let call = d::register::bind(&db, 1, false).unwrap();
    for _ in 0..2 {
        assert_eq!(
            call.run(&mut Context::<Tl2, 2, 128>::new(), policy())
                .result,
            Err(Failure::Stm(Fault::ReadFull))
        );
        assert_eq!(
            call.run(&mut Context::<Tl2, 128, 2>::new(), policy())
                .result,
            Err(Failure::Stm(Fault::WriteFull))
        );
        assert_eq!(call!(db, cx, first), Ok(7));
        assert_eq!(call!(db, cx, completed), Ok(0));
    }
    assert_eq!(call.run(&mut cx, policy()).result, Ok(7));
}
