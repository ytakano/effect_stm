//! Preserve the complete physical image for independent checks after all
//! workers stop. Neither generated layout exposes its allocator's raw words.
use super::*;
use std::{cell::Cell, marker::PhantomData};
use stm::{
    Counters, Fault, FreeList, PoolOwner, Report,
    segmented::{Factory, Hosted, LayoutOwner},
    spi::{BeginError, SegmentedStore},
};

pub(super) type Db<B> = PoolStore<B, 14, 2, 1, seglist::Node>;

// A pool-only fixed layout has no into_values method. Capture the stopped
// image on its creating thread. The adapter adds no fields to the live store.
thread_local! {
    static IMAGE: Cell<Option<[u32; 11]>> = const { Cell::new(None) };
}
pub(super) struct Capture<B>(PhantomData<B>);
pub(super) struct Store<B: Backend, const N: usize>(B::Store<N>);
impl<B: Backend, const N: usize> Drop for Store<B, N> {
    fn drop(&mut self) {
        let values = B::into_values(std::mem::replace(&mut self.0, B::init([0; N])));
        IMAGE.set(Some(values.as_slice().try_into().unwrap()));
    }
}
impl<B: Backend> Backend for Capture<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = Store<B, N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;
    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        Store(B::init(initial))
    }
    fn into_values<const N: usize>(mut store: Self::Store<N>) -> [u32; N] {
        B::into_values(std::mem::replace(&mut store.0, B::init([0; N])))
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        B::scratch()
    }
    fn take_counters<const R: usize, const W: usize>(
        cx: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        B::take_counters(cx)
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        B::begin(&store.0, cx)
    }
}

// The host owns the segments. Give generated calls a scoped view which
// preserves the owner's identity, table pin and complete attempt.
struct View<'a, B: SegmentedBackend>(&'a Db<B>);
impl<B: SegmentedBackend> SegmentedStore for View<'_, B> {
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize>
        = <Db<B> as SegmentedStore>::Tx<'a, R, W>
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut B::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        self.0.begin(cx)
    }
}
impl<B: SegmentedBackend> PoolOwner for View<'_, B> {
    type Pool = <Db<B> as PoolOwner>::Pool;
    fn owner_id(&self) -> usize {
        self.0.owner_id()
    }
    fn header_base(&self) -> usize {
        self.0.header_base()
    }
}
impl<B: SegmentedBackend> LayoutOwner<14> for View<'_, B> {
    type Factory = Self;
}
impl<B: SegmentedBackend> Factory<B, 14, 2, 1, seglist::Node, FreeList> for View<'_, B> {
    type Owner = Self;
    type Error = ();
    const INVALID_SHAPE: () = ();
    fn build(self, initial: [u32; 14], published: usize, budget: u64) -> Result<Self, ()> {
        assert_eq!((initial, published, budget), ([0; 14], 0, u64::MAX));
        Ok(self)
    }
}

pub(super) trait List: Sync + Sized {
    type Cx;
    fn context() -> Self::Cx;
    fn counters(cx: &mut Self::Cx) -> Option<Counters>;
    fn new() -> Self;
    fn request(&self, cx: &mut Self::Cx, op: Op, policy: Policy) -> Response;
    fn finish(self, workload: Workload) -> Result<Image>;
}

fn normalize<T>(r: Report<T>) -> SegmentedReport<T> {
    SegmentedReport {
        result: r.result.map_err(SegmentedError::Stm),
        attempts: r.attempts,
        conflicts: r.conflicts,
    }
}
macro_rules! run {
    ($m:ident, $db:expr, $cx:ident, $op:ident, $policy:ident, $convert:ident) => {{
        let db = $db;
        let p = db.nodes();
        let record = |x| $m::Record { left: x, right: x };
        match $op {
            Op::Push(x) => $convert($m::push::bind(db, p, record(x)).unwrap().run($cx, $policy)),
            Op::Pop => {
                let r = $convert($m::pop::bind(db, p).unwrap().run($cx, $policy));
                SegmentedReport {
                    attempts: r.attempts,
                    conflicts: r.conflicts,
                    result: r.result.map(|v| {
                        assert_eq!(v.left, v.right);
                        v.left
                    }),
                }
            }
            Op::Sum => $convert($m::sum::bind(db, p, false).unwrap().run($cx, $policy)),
            Op::Replace(x) => $convert(
                $m::replace_pair::bind(db, p, record(x), record(TOTAL - x), false)
                    .unwrap()
                    .run($cx, $policy),
            ),
        }
    }};
}
pub(super) type Fixed<B> = fixedlist::ListStore<Capture<B>>;
impl<B: Backend> List for Fixed<B> {
    type Cx = fixedlist::Context<Capture<B>, R, W>;
    fn context() -> Self::Cx {
        Self::Cx::new()
    }
    fn counters(cx: &mut Self::Cx) -> Option<Counters> {
        cx.take_counters()
    }
    fn new() -> Self {
        fixedlist::Stm::<Capture<B>>::with_layout(fixedlist::List::empty()).unwrap()
    }
    fn request(&self, cx: &mut Self::Cx, op: Op, policy: Policy) -> Response {
        run!(fixedlist, self, cx, op, policy, normalize)
    }
    fn finish(self, _: Workload) -> Result<Image> {
        IMAGE.set(None);
        drop(self);
        let raw = IMAGE.take().context("missing fixed image")?;
        Ok(Image {
            root: raw[0],
            tail: raw[1],
            head: raw[10],
            header: None,
            free: None,
            cells: raw[2..10].to_vec(),
        })
    }
}
pub(super) fn segmented<B: SegmentedBackend>(k: usize) -> Db<B> {
    Db::<B>::try_new([0; 14], k, Db::<B>::budget_for(2).unwrap()).unwrap()
}
impl<B: SegmentedBackend> List for Db<B> {
    type Cx = seglist::Context<B, R, W>;
    fn context() -> Self::Cx {
        Self::Cx::new()
    }
    fn counters(cx: &mut Self::Cx) -> Option<Counters> {
        cx.take_counters()
    }
    fn new() -> Self {
        segmented(2)
    }
    fn request(&self, cx: &mut Self::Cx, op: Op, policy: Policy) -> Response {
        use std::convert::identity;
        let store =
            seglist::Stm::<B>::with_layout(Hosted(seglist::List::new(), View(self))).unwrap();
        run!(seglist, &store, cx, op, policy, identity)
    }
    fn finish(self, workload: Workload) -> Result<Image> {
        use stm::segmented::header::*;
        let k = if workload.management() { 1 } else { 2 };
        let high = if workload == Workload::Cancel { 1 } else { 2 };
        let info = self.storage_info().map_err(|e| anyhow!("{e:?}"))?;
        ensure!(
            (info.published, info.high_water, info.retiring_bytes) == (k, high, 0),
            "segment ownership"
        );
        let (raw, cells) = self.into_values().map_err(|e| anyhow!("{e:?}"))?;
        let cells: Vec<_> = cells.collect();
        ensure!(cells.len() == 4 * k, "segment size");
        Ok(Image {
            root: raw[ROOT],
            tail: raw[TAIL],
            head: raw[HEAD],
            header: Some(raw),
            free: Some(raw[FREE]),
            cells,
        })
    }
}

impl Image {
    pub(super) fn validate<B: SegmentedBackend>(&self, job: &Job) -> Result<()> {
        use stm::segmented::header::*;
        let workload = job.workload;
        let k = if workload.management() { 1 } else { 2 };
        let high = if workload == Workload::Cancel { 1 } else { 2 };
        ensure!(self.cells.len() == k * 4, "node count");
        if job.store == "fixed" {
            ensure!(self.header.is_none() && self.free.is_none(), "fixed header");
            return Ok(());
        }
        let raw = self.header.context("missing segment header")?;
        ensure!(
            self.root == raw[ROOT]
                && self.tail == raw[TAIL]
                && self.head == raw[HEAD]
                && self.free == Some(raw[FREE]),
            "header disagrees with nodes"
        );
        let mut expected = [0u32; 14];
        for i in [ROOT, HEAD, FREE] {
            expected[i] = raw[i];
        }
        expected[PUBLISHED] = k as u32;
        expected[EPOCH] = u32::from(workload.management());
        expected[TABLE_GENERATION] = 2 * u32::from(workload == Workload::Grow);
        for (index, value) in [
            (
                USED_BYTES,
                Db::<B>::budget_for_state(high, k, false).unwrap(),
            ),
            (BUDGET, Db::<B>::budget_for(2).unwrap()),
        ] {
            expected[index] = value as u32;
            expected[index + 1] = (value >> 32) as u32;
        }
        ensure!(
            raw == expected,
            "segment header or budget mismatch: {raw:?}"
        );

        Ok(())
    }
}
