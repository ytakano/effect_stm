//! Reconstruct the same addresses on replay using backend-provided offsets.
//! The generated fixed Stm is repr(transparent) over the backend store.
use super::*;
use crate::input::backend;
use serde_json::Value;
use std::ptr::from_ref;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Region {
    first_id: usize,
    values: [usize; 16],
    metadata: [Option<usize>; 16],
    lock: Option<usize>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    base: usize,
    line_bytes: usize,
    regions: Vec<Region>,
    buffers: Vec<(usize, usize)>,
    store_bytes: usize,
    scratch_bytes: usize,
    record_bytes: usize,
    locked: bool,
}

fn mutex_offset<const L: usize>() -> usize {
    let lock = std::sync::Mutex::new([0u32; L]);
    let guard = lock.lock().unwrap();
    from_ref(&*guard).addr() - from_ref(&lock).addr()
}

type Offsets = fn(usize) -> Option<(usize, Option<usize>)>;

fn validate(layout: &Layout, c: Condition, job: &Job, mode: Mode, q: usize) -> Result<Vec<Region>> {
    macro_rules! backend {
        ($ty:ty,$diag:ty) => {{
            let scratch = if mode == Mode::Diagnostic {
                size_of::<<$diag as Backend>::Scratch<16, 16>>() + size_of::<[usize; 32]>()
            } else {
                size_of::<<$ty as Backend>::Scratch<16, 16>>()
            };
            (
                size_of::<<$ty as Backend>::Store<N>>(),
                align_of::<<$ty as Backend>::Store<N>>(),
                scratch,
                Some(<$ty>::cell_offsets::<N> as Offsets),
            )
        }};
    }
    let mutex_scratch = if mode == Mode::Diagnostic { 16 } else { 0 };
    let (bytes, alignment, scratch, offsets) = match job.backend.as_str() {
        GlobalLock::ID => backend!(GlobalLock, GlobalLock),
        backend::TL2 => backend!(Tl2, Tl2WithCounters),
        backend::NOREC => backend!(Norec, NorecWithCounters),
        backend::DCTL => backend!(Dctl, DctlWithCounters),
        backend::DCOTL => backend!(Dcotl, DcotlWithCounters),
        backend::TWO_PLSF => backend!(TwoPlsf, TwoPlsfWithCounters),
        backend::MULTIVERSE => backend!(Multiverse, MultiverseWithCounters),
        backend::SS_STM if mode != Mode::Diagnostic => backend!(SsStm, SsStm),
        "mutex-single" => (
            size_of::<Single>(),
            align_of::<Single>(),
            mutex_scratch,
            None,
        ),
        "mutex-sharded" => (
            size_of::<Sharded>(),
            align_of::<Sharded>(),
            mutex_scratch,
            None,
        ),
        _ => bail!("unknown layout backend"),
    };
    let base = layout.base;
    ensure!(
        layout.locked
            && layout.line_bytes == 64
            && layout.store_bytes == bytes
            && layout.scratch_bytes == scratch
            && layout.record_bytes == record_bytes(mode),
        "invalid measured sizes"
    );
    let sharded = job.backend == "mutex-sharded";
    ensure!(
        base != 0 && base.is_multiple_of(alignment),
        "misaligned store"
    );
    let end = base
        .checked_add(bytes - 1)
        .context("store address overflow")?;
    let mut ranges = vec![(base / 64, end / 64)];
    ensure!(
        layout.buffers.len() == c.workers,
        "invalid result buffer count"
    );
    for &(address, len) in &layout.buffers {
        ensure!(
            address != 0 && len > 0 && Some(len) == q.checked_mul(layout.record_bytes),
            "invalid result buffer"
        );
        let last = address
            .checked_add(len - 1)
            .context("buffer address overflow")?;
        ranges.push((address / 64, last / 64));
    }
    ranges.sort_unstable();
    ensure!(
        ranges.windows(2).all(|pair| pair[0].1 < pair[1].0),
        "result buffers share cache lines"
    );
    let mut regions = Vec::new();
    let mut previous = None;
    for i in (0..c.workers).chain([7]) {
        let first_id = i * STRIDE;
        let mut region = Region {
            first_id,
            values: [0; 16],
            metadata: [None; 16],
            lock: None,
        };
        if let Some(offsets) = offsets {
            for j in 0..16 {
                let (value, meta) = offsets(first_id + j).context("missing cell offset")?;
                region.values[j] = base + value;
                region.metadata[j] = meta.map(|offset| base + offset);
            }
        } else {
            let (lock, first) = if sharded {
                let lock = base
                    + i * size_of::<engines::Shard>()
                    + std::mem::offset_of!(engines::Shard, 0);
                (lock, lock + mutex_offset::<STRIDE>())
            } else {
                (base, base + mutex_offset::<N>() + first_id * 4)
            };
            region.lock = Some(lock);
            region.values = std::array::from_fn(|j| first + 4 * j);
        }
        let endpoints = region
            .values
            .iter()
            .copied()
            .chain(region.metadata.iter().copied().flatten())
            .chain(region.lock.filter(|_| sharded));
        let first = endpoints.clone().min().unwrap() / 64;
        let last = endpoints.max().unwrap() / 64;
        ensure!(
            previous.is_none_or(|prev| prev < first),
            "private regions share cache lines"
        );
        previous = Some(last);
        regions.push(region);
    }
    Ok(regions)
}

pub(super) fn capture<E: Engine, S: Sample>(
    trial: &Trial<'_>,
    db: &E,
    buffers: &[Output<S>],
) -> Result<Value> {
    let mut layout = Layout {
        base: from_ref(db).addr(),
        line_bytes: 64,
        regions: vec![],
        buffers: buffers
            .iter()
            .map(|out| (out.slots.as_ptr().addr(), size_of_val(out.slots.as_slice())))
            .collect(),
        store_bytes: size_of::<E>(),
        scratch_bytes: size_of::<E::Scratch>(),
        record_bytes: size_of::<Slot<S>>(),
        locked: true,
    };
    layout.regions = validate(
        &layout,
        trial.c,
        trial.job,
        trial.mode,
        trial.inputs[0].len(),
    )?;
    Ok(serde_json::to_value(layout)?)
}

pub(in crate::controlled) fn check_layout(
    c: Condition,
    job: &Job,
    mode: Mode,
    q: usize,
    layout: &Value,
) -> Result<()> {
    let data: Layout = serde_json::from_value(layout.clone())?;
    ensure!(
        data.regions == validate(&data, c, job, mode, q)?,
        "stored addresses do not match engine layout"
    );
    Ok(())
}
