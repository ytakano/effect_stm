//! Borrow the existing benchmark store for generated calls. Ownership remains
//! with the driver so the complete physical image is available after joining.
use super::*;
use stm::{
    PoolOwner,
    segmented::{Factory, Hosted, LayoutOwner},
    spi::BeginError,
};

struct Borrowed<'a, D>(&'a D);

impl<D: PoolOwner> SegmentedStore for Borrowed<'_, D> {
    type Backend = D::Backend;
    type Tx<'a, const R: usize, const W: usize>
        = D::Tx<'a, R, W>
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut <D::Backend as Backend>::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        self.0.begin(scratch)
    }
}

impl<D: PoolOwner> PoolOwner for Borrowed<'_, D> {
    type Pool = D::Pool;
    fn header_base(&self) -> usize {
        self.0.header_base()
    }
    fn owner_id(&self) -> usize {
        self.0.owner_id()
    }
}

impl<B: SegmentedBackend, M: SegmentedPolicy, const N: usize> LayoutOwner<N>
    for Borrowed<'_, Db<B, M, N>>
{
    type Factory = Self;
}

impl<B: SegmentedBackend, M: SegmentedPolicy, const N: usize> Factory<B, N, 4, 64, dsl::Node, M>
    for Borrowed<'_, Db<B, M, N>>
{
    type Owner = Self;
    type Error = ();
    const INVALID_SHAPE: () = ();
    fn build(self, initial: [u32; N], published: usize, budget: u64) -> Result<Self, ()> {
        // The layout has no user-owned prefix. This is only a view.
        if initial == [0; N] && published == 0 && budget == u64::MAX {
            Ok(self)
        } else {
            Err(())
        }
    }
}

pub(super) enum Call {
    Init,
    Peek,
    Request(usize, Op),
}

pub(super) trait Driver<B: SegmentedBackend> {
    fn request(
        &self,
        cx: &mut Cx<B>,
        worker: usize,
        op: Call,
        policy: stm::Policy,
        latency: Option<&mut u64>,
    ) -> Report;
}

// Keep one inspectable dispatch point per backend and policy for G05.
#[inline(never)]
pub(super) fn execute<B: SegmentedBackend>(
    db: &impl Driver<B>,
    cx: &mut Cx<B>,
    worker: usize,
    op: Call,
    attempts: u32,
    latency: Option<&mut u64>,
) -> Report {
    db.request(
        cx,
        worker,
        op,
        stm::Policy::max_attempts(attempts)
            .unwrap()
            .with_instruction_budget(USER_K),
        latency,
    )
}

macro_rules! timed {
    ($latency:expr,$call:expr) => {{
        let start = $latency.map(|output| (output, Instant::now()));
        let report = $call;
        if let Some((output, start)) = start {
            *output = ns(start, Instant::now());
        }
        report
    }};
}

macro_rules! driver {
    ($policy:ty,$n:literal,$layout:ident) => {
        impl<B: SegmentedBackend> Driver<B> for Db<B, $policy, $n> {
            #[inline(always)]
            fn request(
                &self,
                cx: &mut Cx<B>,
                worker: usize,
                op: Call,
                policy: stm::Policy,
                latency: Option<&mut u64>,
            ) -> Report {
                let store = dsl::Stm::<B>::with_layout(Hosted(dsl::$layout::new(), Borrowed(self)))
                    .unwrap();
                let p = store.pool_for_worker(worker);
                match op {
                    Call::Init => dsl::init::bind(&store, p).unwrap().run(cx, policy),
                    Call::Peek => dsl::peek::bind(&store, p).unwrap().run(cx, policy),
                    Call::Request(0, Op::Push(id)) => {
                        timed!(
                            latency,
                            dsl::push0::bind(&store, p, id).unwrap().run(cx, policy)
                        )
                    }
                    Call::Request(0, Op::Pop) => {
                        timed!(latency, dsl::pop0::bind(&store, p).unwrap().run(cx, policy))
                    }
                    Call::Request(1, Op::Push(id)) => {
                        timed!(
                            latency,
                            dsl::push1::bind(&store, p, id).unwrap().run(cx, policy)
                        )
                    }
                    Call::Request(1, Op::Pop) => {
                        timed!(latency, dsl::pop1::bind(&store, p).unwrap().run(cx, policy))
                    }
                    Call::Request(2, Op::Push(id)) => {
                        timed!(
                            latency,
                            dsl::push2::bind(&store, p, id).unwrap().run(cx, policy)
                        )
                    }
                    Call::Request(2, Op::Pop) => {
                        timed!(latency, dsl::pop2::bind(&store, p).unwrap().run(cx, policy))
                    }
                    Call::Request(3, Op::Push(id)) => {
                        timed!(
                            latency,
                            dsl::push3::bind(&store, p, id).unwrap().run(cx, policy)
                        )
                    }
                    Call::Request(3, Op::Pop) => {
                        timed!(latency, dsl::pop3::bind(&store, p).unwrap().run(cx, policy))
                    }
                    Call::Request(4, Op::Push(id)) => {
                        timed!(
                            latency,
                            dsl::push4::bind(&store, p, id).unwrap().run(cx, policy)
                        )
                    }
                    Call::Request(4, Op::Pop) => {
                        timed!(latency, dsl::pop4::bind(&store, p).unwrap().run(cx, policy))
                    }
                    Call::Request(5, Op::Push(id)) => {
                        timed!(
                            latency,
                            dsl::push5::bind(&store, p, id).unwrap().run(cx, policy)
                        )
                    }
                    Call::Request(5, Op::Pop) => {
                        timed!(latency, dsl::pop5::bind(&store, p).unwrap().run(cx, policy))
                    }
                    Call::Request(6, Op::Push(id)) => {
                        timed!(
                            latency,
                            dsl::push6::bind(&store, p, id).unwrap().run(cx, policy)
                        )
                    }
                    Call::Request(6, Op::Pop) => {
                        timed!(latency, dsl::pop6::bind(&store, p).unwrap().run(cx, policy))
                    }
                    _ => unreachable!("validated worker number"),
                }
            }
        }
    };
}
driver!(stm::FreeList, 14, List);
driver!(stm::Indexed, 14, ListIndexed);
driver!(stm::Bitmap, 14, ListBitmap);
driver!(stm::WorkerFreeList<7>, 20, ListWorkers);
driver!(stm::HierarchicalBitmap, 14, ListHierarchy);
