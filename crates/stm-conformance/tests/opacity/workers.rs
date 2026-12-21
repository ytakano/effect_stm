//! Two requests with fixed logical workers and distinct preferred lists.
//! In each initial stack, worker 3 has consumed node 4 and must wrap.
use super::*;
use crate::fixture::{Fixture, from_snapshot};
use crate::pool_oracle::{Request, Scheme, Stack};
use stm::WorkerFreeList;
use stm_workloads::pools;

#[derive(Debug, Clone, Copy)]
pub(super) enum Split {
    Wrap,
    Last,
    Full,
}

pub(super) const CASES: &[Split] = &[Split::Wrap, Split::Last, Split::Full];

impl Split {
    fn model(self) -> Stack<4> {
        let mut model = Stack::new(Scheme::Workers(4));
        let live = match self {
            Self::Wrap => 1,
            Self::Last => 3,
            Self::Full => 4,
        };
        for i in 0..live {
            model.apply_for(3, Request::Put(10 + i)).unwrap();
        }
        model
    }
    fn requests(self) -> [(usize, Request); 2] {
        let other = match self {
            Self::Last => (2, Request::Put(57)),
            Self::Full | Self::Wrap => (1, Request::Take),
        };
        [(usize::MAX, Request::Put(43)), other]
    }
}

impl Scenario<18> for Split {
    fn name(self) -> &'static str {
        match self {
            Self::Wrap => "worker-wrap-free",
            Self::Last => "worker-race-last",
            Self::Full => "worker-reopen",
        }
    }
    fn initial(self) -> [u32; 18] {
        self.model().cells(0)
    }
    fn max_ops(self) -> usize {
        21
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 18]) {
        let db = from_snapshot(self.initial(), || {
            pools::Stm::<Fixture<B>, 18>::with_typed_pool::<4, pools::Node, WorkerFreeList<4>>(0)
                .unwrap()
        });
        let reports = drive(&|id| {
            let (worker, request) = self.requests()[id];
            let p = db.pool_for_worker(worker).unwrap();
            let mut cx = pools::Context::<_, 18, 18>::new();
            let policy = Policy::max_attempts(1).unwrap();
            match request {
                Request::Put(x) => pools::put4::bind(&db, p, x).unwrap().run(&mut cx, policy),
                Request::Take => pools::take4::bind(&db, p).unwrap().run(&mut cx, policy),
                _ => unreachable!(),
            }
        });
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<18>) -> bool {
        serial(self.initial(), run, |order| {
            let mut model = self.model();
            for id in order {
                let (worker, request) = self.requests()[id];
                let expected = if run.reports[id].conflicts == 0 {
                    model.apply_for(worker, request)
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
