use super::*;
use crate::pool_oracle::{Request, Scheme, Stack, Strategy, for_managers};
use stm_workloads::pools;

#[derive(Clone, Copy, Debug)]
pub(super) enum Race {
    Last,
    Empty,
    Full,
    Replace,
    Discard,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct One(&'static str, Scheme, Race);

macro_rules! races {
    ($($scheme:expr => $prefix:literal),+ $(,)?) => {
        &[$(
            One(concat!($prefix, "last-free"), $scheme, Race::Last),
            One(concat!($prefix, "put-take-empty"), $scheme, Race::Empty),
            One(concat!($prefix, "put-take-full"), $scheme, Race::Full),
            One(concat!($prefix, "replace-read"), $scheme, Race::Replace),
            One(concat!($prefix, "discard-replacement"), $scheme, Race::Discard),
        )+]
    };
}

pub(super) const CASES: &[One] = races!(
    Scheme::List => "",
    Scheme::Bitmap => "bitmap-",
    Scheme::Hierarchy => "hierarchy-",
    Scheme::Workers(1) => "worker-",
);

impl Race {
    fn model(self, scheme: Scheme) -> Stack<1> {
        let mut model = Stack::new(scheme);
        if !matches!(self, Self::Last | Self::Empty) {
            assert_eq!(model.apply(Request::Put(37)), Ok(1));
        }
        model
    }

    fn requests(self) -> [Request; 2] {
        use Request::*;
        match self {
            Self::Last => [Put(41), Put(42)],
            Self::Empty | Self::Full => [Put(41), Take],
            Self::Replace => [Cycle(0), Peek],
            Self::Discard => [Cycle(6), Peek],
        }
    }
}

impl Scenario<6> for One {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 6] {
        self.2.model(self.1).cells(0)
    }
    fn max_ops(self) -> usize {
        match self.2 {
            Race::Last | Race::Empty | Race::Full => 12,
            Race::Replace => 19,
            Race::Discard => 17,
        }
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 6]) {
        for_managers!(1, |M| {
            if M::SCHEME == self.1 {
                let db = pools::Stm::<B, 6>::with_typed_pool::<1, pools::Node, M>(0).unwrap();
                let policy = Policy::max_attempts(1).unwrap();
                if !matches!(self.2, Race::Last | Race::Empty) {
                    let first = pools::put::bind(&db, db.pool_for_worker(0).unwrap(), 37)
                        .unwrap()
                        .run(&mut pools::Context::<_, 6, 6>::new(), policy);
                    assert_eq!(first.result, Ok(1));
                }
                let reports = drive(&|id| {
                    let mut cx = pools::Context::<_, 6, 6>::new();
                    let pool = db.pool_for_worker(id).unwrap();
                    match self.2.requests()[id] {
                        Request::Put(x) => {
                            pools::put::bind(&db, pool, x).unwrap().run(&mut cx, policy)
                        }
                        Request::Cycle(mode) => pools::cycle::bind(&db, pool, mode)
                            .unwrap()
                            .run(&mut cx, policy),
                        Request::Peek => pools::peek::bind(&db, pool).unwrap().run(&mut cx, policy),
                        Request::Take => pools::take::bind(&db, pool).unwrap().run(&mut cx, policy),
                    }
                });
                return (reports, db.into_values());
            }
        });
        unreachable!("unknown pool policy")
    }
    fn valid(self, run: &Run<6>) -> bool {
        serial(self.initial(), run, |order| {
            let mut model = self.2.model(self.1);
            for id in order {
                let expected = if run.reports[id].conflicts == 0 {
                    model.apply(self.2.requests()[id])
                } else {
                    Ok(0)
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
            }
            run.values == model.cells(0)
        })
    }
}

// With 31 live nodes, allocation clears bit 31 and release sets bit 30
// in the same word. In the hierarchy, emptying that leaf changes its parent.
#[derive(Clone, Copy, Debug)]
pub(super) struct Word(&'static str, Scheme);
pub(super) const WORDS: &[Word] = &[
    Word("bitmap-same-word", Scheme::Bitmap),
    Word("hierarchy-same-word", Scheme::Hierarchy),
];

impl Word {
    fn model(self) -> Stack<33> {
        let mut model = Stack::new(self.1);
        for _ in 0..31 {
            model.apply(Request::Put(0)).unwrap();
        }
        model
    }
}

impl Scenario<104> for Word {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 104] {
        self.model().cells(0)
    }
    fn max_ops(self) -> usize {
        17
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 104]) {
        use crate::fixture::{Fixture, from_snapshot};
        use stm_workloads::words;
        macro_rules! run {
            ($manager:ty) => {{
                let db = from_snapshot(self.initial(), || {
                    words::Stm::<Fixture<B>, 104>::with_typed_pool::<33, words::Node, $manager>(0)
                        .unwrap()
                });
                let reports = drive(&|id| {
                    let mut cx = words::Context::<_, 16, 16>::new();
                    let p = db.pool_for_worker(id).unwrap();
                    words::change33::bind(&db, p, u32::from(id == 0))
                        .unwrap()
                        .run(&mut cx, Policy::max_attempts(1).unwrap())
                });
                (reports, db.into_values())
            }};
        }
        match self.1 {
            Scheme::Bitmap => run!(stm::Bitmap),
            Scheme::Hierarchy => run!(stm::HierarchicalBitmap),
            _ => unreachable!(),
        }
    }
    fn valid(self, run: &Run<104>) -> bool {
        serial(self.initial(), run, |order| {
            let mut model = self.model();
            for id in order {
                let expected = if run.reports[id].conflicts == 0 {
                    model.apply([Request::Put(0), Request::Take][id])
                } else {
                    Ok(0)
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
            }
            run.values == model.cells(0)
        })
    }
}
