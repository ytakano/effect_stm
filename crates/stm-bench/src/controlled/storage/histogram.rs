//! Change only the on-disk histogram representation. Keep the original
//! integer maps for verification, percentiles and report payload sizes.
use super::*;

pub(super) type Deltas = Vec<(u64, u64)>;

impl<H> Row<H> {
    pub(super) fn map_bins<T>(self, convert: impl Fn(H) -> Result<T>) -> Result<Row<T>> {
        let mut workers = Vec::with_capacity(self.workers.len());
        for w in self.workers {
            workers.push(Worker {
                success: w.success,
                rejected: w.rejected,
                retry_limit: w.retry_limit,
                attempts: w.attempts,
                conflicts: w.conflicts,
                max_streak: w.max_streak,
                histogram: w
                    .histogram
                    .into_iter()
                    .map(|(reason, bins)| Ok((reason, convert(bins)?)))
                    .collect::<Result<_>>()?,
                diagnostic: w.diagnostic,
            });
        }
        Ok(Row {
            elapsed_ns: self.elapsed_ns,
            workers,
            cells: self.cells,
            minor: self.minor,
            major: self.major,
            layout: self.layout,
            clock: self.clock,
        })
    }
}

pub(super) fn encode(bins: BTreeMap<u64, u64>) -> Result<Deltas> {
    let mut previous = 0;
    Ok(bins
        .into_iter()
        .map(|(ns, count)| {
            let delta = ns - previous;
            previous = ns;
            (delta, count)
        })
        .collect())
}

pub(super) fn decode(deltas: Deltas, q: usize) -> Result<BTreeMap<u64, u64>> {
    ensure!(
        !deltas.is_empty() && deltas.len() <= q,
        "invalid histogram length"
    );
    let mut bins = BTreeMap::new();
    let mut ns = 0u64;
    for (delta, count) in deltas {
        ensure!(delta > 0 || bins.is_empty(), "repeated latency bin");
        ensure!(count > 0, "zero latency frequency");
        ns = ns.checked_add(delta).context("latency delta overflow")?;
        bins.insert(ns, count);
    }
    Ok(bins)
}
