//! Bounded owner and STM histories for removing and republishing one segment.
#![forbid(unsafe_code)]

#[path = "trim_history/check.rs"]
mod check;
#[cfg(feature = "model")]
#[path = "trim_history/explore.rs"]
mod explore;
#[path = "opacity/history.rs"]
mod history;
#[path = "trim_history/instrument.rs"]
mod instrument;
#[path = "trim_history/oracle.rs"]
mod oracle;
#[path = "opacity/replay.rs"]
mod replay;
#[path = "trim_history/run.rs"]
mod run;
#[path = "trim_history/schedule.rs"]
mod schedule;

use history::Event;
use instrument::{Observed, Recorder};
use oracle::{Image, Scheme, State, Status};
use stm::{
    ConflictReason, Error, Fault, Policy, PoolOwner, SegmentedError, SegmentedReport,
    segmented::SegmentedPolicy,
};
use stm_backends::model::{Dcotl, Dctl, Global, Multiverse, Norec, Step, Tl2, TwoPlsf};
use stm_host::{GrowthError, SizedManager, Spare, TrimOutcome, spi::PoolStore};
use stm_spi::{Attempt, SegmentedBackend, SegmentedStore};

// A capacity above 32 gives the hierarchical bitmap a real parent even
// with only two published nodes. Every policy writes surviving metadata.
stm_fixtures::stm_module! {
    #[worker_lists(2)]
    pub mod stack {
        pub struct Node { value: u32, next: Ref<Node> }

        pub transaction push(p: SegmentedPool<33, 1, Node>, x: u32) -> u32 {
            let a = alloc(p);
            write(p[a].value,x);
            write(p[a].next, read(p.root));
            write(p.root,a);
            read(p[a].value)
        }

        pub transaction pop(p: SegmentedPool<33, 1, Node>, cancel: bool) -> u32 {
            let a = read(p.root);
            let old = read(p[a].value);
            write(p.root,read(p[a].next));
            free(p,a);
            if cancel { abort(7); }
            old
        }

        pub transaction two(p: SegmentedPool<33, 1, Node>) -> u32 {
            let a = alloc(p);
            let b = alloc(p);
            abort(8);
        }

        pub transaction peek(p: SegmentedPool<33, 1, Node>) -> u32 {
            let a = read(p.root);
            read(p[a].value)
        }

        pub transaction bump(p: SegmentedPool<33, 1, Node>) -> u32 {
            let a = read(p.root);
            let x = read(p[a].value) + 1;
            write(p[a].value,x);
            x
        }
    }
}

const N: usize = 15;
const MAX: usize = N + 2 * 5;
type Db<B, M> = PoolStore<B, N, 33, 1, stack::Node, M>;
type Context<B> = stack::Context<B, 32, 32>;
type Manager<B> = SizedManager<B, 32, 32>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Push(u32),
    Pop(bool),
    Two,
    Bump,
    Peek,
    Inspect(bool),
    Trim,
    TrimWriteFault,
    TrimCommitFault,
    Reserve,
    Publish(bool),
    Cancel,
}
use Action::*;

impl Action {
    fn trim(self) -> bool {
        matches!(self, Trim | TrimWriteFault | TrimCommitFault)
    }

    fn management(self) -> bool {
        self.trim() || matches!(self, Publish(_) | Reserve | Cancel)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setup {
    Full,
    Vacant,
    Reserved,
    Readd,
}
use Setup::*;

#[derive(Clone, Copy, Debug)]
struct Case(&'static str, Setup, [Action; 2]);

const CASES: &[Case] = &[
    Case("free", Full, [Trim, Pop(false)]),
    Case("abort-free", Full, [Trim, Pop(true)]),
    Case("alloc", Vacant, [Trim, Push(80)]),
    Case("read", Vacant, [Trim, Inspect(false)]),
    Case("abort-read", Vacant, [Trim, Inspect(true)]),
    Case("update", Vacant, [Trim, Bump]),
    Case("both", Vacant, [Trim, Trim]),
    Case("reserve", Vacant, [Trim, Reserve]),
    Case("cancel", Reserved, [Trim, Cancel]),
    Case("publish", Readd, [Trim, Publish(false)]),
    Case("withdraw", Readd, [Trim, Publish(true)]),
    Case("republish-read", Readd, [Publish(false), Inspect(false)]),
    Case("withdraw-read", Readd, [Publish(true), Inspect(false)]),
    Case("republish-alloc", Readd, [Publish(false), Push(80)]),
    Case("trim-write-fault", Vacant, [TrimWriteFault, Inspect(false)]),
    Case(
        "trim-commit-fault",
        Vacant,
        [TrimCommitFault, Inspect(false)],
    ),
];

trait Driver: SegmentedPolicy + Sized + Send + Sync + 'static {
    const SCHEME: Scheme;
    fn call<B: SegmentedBackend>(
        db: &Db<B, Self>,
        cx: &mut Context<B>,
        action: Action,
    ) -> SegmentedReport<u32> {
        Self::call_with(db, cx, action, policy())
    }
    fn call_with<B: SegmentedBackend>(
        db: &Db<B, Self>,
        cx: &mut Context<B>,
        action: Action,
        policy: Policy,
    ) -> SegmentedReport<u32>;
}

fn deferred_clock<B: SegmentedBackend>() -> bool {
    B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-")
}

fn policy() -> Policy {
    Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(4096)
}

macro_rules! driver {
    ($m:ty, $scheme:ident) => {
        impl Driver for $m {
            const SCHEME: Scheme = Scheme::$scheme;

            fn call_with<B: SegmentedBackend>(
                db: &Db<B, Self>,
                cx: &mut Context<B>,
                action: Action,
                policy: Policy,
            ) -> SegmentedReport<u32> {
                let p = stack::fixture::pool(db);
                match action {
                    Push(x) => stack::fixture::push(db, p, x).unwrap().run(cx, policy),
                    Pop(abort) => stack::fixture::pop(db, p, abort).unwrap().run(cx, policy),
                    Two => stack::fixture::two(db, p).unwrap().run(cx, policy),
                    Peek => stack::fixture::peek(db, p).unwrap().run(cx, policy),
                    Bump => stack::fixture::bump(db, p).unwrap().run(cx, policy),
                    _ => unreachable!(),
                }
            }
        }
    };
}
driver!(stm::FreeList, List);
driver!(stm::WorkerFreeList<2>, Worker);
driver!(stm::Indexed, Index);
driver!(stm::Bitmap, Bits);
driver!(stm::HierarchicalBitmap, Tree);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    User(Result<u32, SegmentedError>),
    Managed(Result<(), GrowthError>),
    Trimmed(Result<TrimOutcome, GrowthError>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Report {
    answer: Answer,
    attempts: u32,
    conflicts: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Invoke,
    Acquired([u8; MAX - N]),
    Spi(Event),
    Retiring,
    Dropped(u8),
    Released,
    Returned(Report),
    // The coordinator samples the real owner with both workers paused.
    Probe(Option<Status>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    choices: String,
    trace: Vec<(usize, Mark)>,
    switches: usize,
    final_image: Image,
    final_status: Status,
}

fn matrix<B: SegmentedBackend>() {
    run::smoke::<B, stm::FreeList>();
    run::smoke::<B, stm::WorkerFreeList<2>>();
    run::smoke::<B, stm::Indexed>();
    run::smoke::<B, stm::Bitmap>();
    run::smoke::<B, stm::HierarchicalBitmap>();
}

#[test]
fn trim_and_publication_on_every_layout() {
    matrix::<Global<Recorder>>();
    matrix::<Tl2<Recorder>>();
    matrix::<Norec<Recorder>>();
    matrix::<Dctl<Recorder>>();
    matrix::<Dcotl<Recorder>>();
    matrix::<TwoPlsf<Recorder>>();
    matrix::<Multiverse<Recorder>>();
    #[cfg(feature = "version32")]
    {
        use stm_backends::v32::model;
        matrix::<model::Tl2<Recorder>>();
        matrix::<model::Norec<Recorder>>();
        matrix::<model::Dctl<Recorder>>();
        matrix::<model::Dcotl<Recorder>>();
        matrix::<model::TwoPlsf<Recorder>>();
        matrix::<model::Multiverse<Recorder>>();
    }
}
