use super::*;
use crate::pool_oracle::{Request, Stack};
use stm::FreeList;
use stm_workloads::pools;

#[derive(Clone, Copy, Debug)]
pub(super) enum Race {
    Last,
    Empty,
    Full,
    Replace,
    Discard,
}

pub(super) const CASES: &[Race] = &[
    Race::Last,
    Race::Empty,
    Race::Full,
    Race::Replace,
    Race::Discard,
];

impl Race {
    fn model(self) -> Stack<1> {
        let mut model = Stack::empty();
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

impl Scenario<6> for Race {
    fn name(self) -> &'static str {
        match self {
            Self::Last => "last-free",
            Self::Empty => "put-take-empty",
            Self::Full => "put-take-full",
            Self::Replace => "replace-read",
            Self::Discard => "discard-replacement",
        }
    }
    fn initial(self) -> [u32; 6] {
        self.model().cells(0)
    }
    fn max_ops(self) -> usize {
        match self {
            Self::Last | Self::Empty | Self::Full => 12,
            Self::Replace => 19,
            Self::Discard => 17,
        }
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 6]) {
        let db = pools::Stm::<B, 6>::with_pool::<1, 1, FreeList>(0).unwrap();
        let policy = Policy::max_attempts(1).unwrap();
        if !matches!(self, Self::Last | Self::Empty) {
            let first = pools::put::bind(&db, db.pool_for_worker(0).unwrap(), 37)
                .unwrap()
                .run(&mut pools::Context::<_, 6, 6>::new(), policy);
            assert_eq!(first.result, Ok(1));
        }
        let reports = drive(&|id| {
            let mut cx = pools::Context::<_, 6, 6>::new();
            let pool = db.pool_for_worker(id).unwrap();
            match self.requests()[id] {
                Request::Put(x) => pools::put::bind(&db, pool, x).unwrap().run(&mut cx, policy),
                Request::Cycle(mode) => pools::cycle::bind(&db, pool, mode)
                    .unwrap()
                    .run(&mut cx, policy),
                Request::Peek => pools::peek::bind(&db, pool).unwrap().run(&mut cx, policy),
                Request::Take => pools::take::bind(&db, pool).unwrap().run(&mut cx, policy),
            }
        });
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<6>) -> bool {
        serial(self.initial(), run, |order| {
            let mut model = self.model();
            for id in order {
                let expected = if run.reports[id].conflicts == 0 {
                    model.apply(self.requests()[id])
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
