use super::*;
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Occupancy {
    pub(super) distribution: [BTreeMap<u32, usize>; 4],
    end: [BTreeMap<usize, u32>; 4],
    local: usize,
    other: usize,
    other_aborts: usize,
}
impl Occupancy {
    fn record(&mut self, o: &Outcome, worker: usize, period: usize) -> Result<()> {
        let attempts = &o.diagnostic;
        ensure!(attempts.len() == o.attempts as usize, "missing diagnostics");
        for a in attempts {
            self.local += usize::from(a.local_shortage == Some(true));
            if a.other_list == Some(true) {
                self.other += 1;
                self.other_aborts += usize::from(!a.committed);
            }
            if let Some(n) = a.free_after {
                *self.distribution[period].entry(n).or_default() += 1;
                self.end[period].insert(worker, n);
            }
        }
        Ok(())
    }
    pub(super) fn report(&self, initial: usize) -> Value {
        let band = if initial == 128 { 64..=192 } else { 0..=12 };
        let fractions = self.distribution.each_ref().map(|dist| {
            let all = dist.values().sum::<usize>();
            let inside = dist.range(band.clone()).map(|(_, n)| n).sum::<usize>();
            ratio(inside as f64, all as f64)
        });
        let sustained = fractions
            .iter()
            .all(Option::is_some)
            .then(|| fractions.iter().all(|f| f.is_some_and(|x| x >= 0.80)));
        json!({"free_by_period":self.distribution,"last_free_by_worker":self.end,"in_band":fractions,"sustained":sustained,
            "local_shortage":self.local,"other_list":self.other,"aborted_after_other_list":self.other_aborts})
    }
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Counts {
    success: u32,
    attempts: u32,
    conflicts: u32,
    exhausted: u32,
    blocked: u32,
    limit: u32,
    times: BTreeMap<Terminal, Times>,
}

impl Counts {
    fn add(&mut self, o: &Outcome) {
        self.attempts += o.attempts;
        self.conflicts += o.conflicts;
        match o.terminal {
            Terminal::Success => self.success += 1,
            Terminal::Exhausted => self.exhausted += 1,
            Terminal::WouldBlock => self.blocked += 1,
            Terminal::RetryLimit => self.limit += 1,
        }
    }
    fn totals(&self) -> [u32; 6] {
        [
            self.success,
            self.exhausted,
            self.blocked,
            self.limit,
            self.attempts,
            self.conflicts,
        ]
    }
    fn check(&self, g: &Group, n: u32, elapsed: u64, samples: u32) -> Result<()> {
        let cap = g.condition.attempts;
        ensure!(
            self.totals()[..4]
                .iter()
                .map(|&v| u64::from(v))
                .sum::<u64>()
                == u64::from(n)
                && (n + self.limit * (cap - 1)..=n * cap).contains(&self.attempts)
                && self.conflicts == self.attempts - (n - self.limit),
            "request totals"
        );
        for (end, count) in [
            (Terminal::Success, self.success),
            (Terminal::Exhausted, self.exhausted),
            (Terminal::WouldBlock, self.blocked),
            (Terminal::RetryLimit, self.limit),
        ] {
            if let Some(q) = self.times.get(&end) {
                ensure!(
                    (1..=count).contains(&q.count),
                    "invalid terminal sample count"
                );
                q.check(q.count, elapsed)?;
            }
        }
        // With all requests sampled the individual upper bounds must be tight.
        ensure!(
            self.times.values().map(|q| q.count).sum::<u32>() == samples,
            "missing or unexpected terminal latency"
        );
        Ok(())
    }
    fn report(&self, seconds: Option<f64>) -> Value {
        let distributions: BTreeMap<_, _> =
            self.times.iter().map(|(k, v)| (k, v.report())).collect();
        let n = self.success + self.exhausted + self.blocked + self.limit;
        json!({"requests":n,"success":self.success,"attempts":self.attempts,"conflicts":self.conflicts,
            "pool_exhausted":self.exhausted,"would_block":self.blocked,"retry_limit":self.limit,
            "success_per_second":seconds.map(|s|self.success as f64/s),
            "success_rate":ratio(self.success as f64,n as f64),
            "conflict_fraction":ratio(self.conflicts as f64,self.attempts as f64),
            "retry_limit_fraction":ratio(self.limit as f64,n as f64),"p50_p95_p99_ns":distributions})
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::pool) struct Steady {
    all: Counts,
    push: Counts,
    pop: Counts,
    latency: Times,
    worker_elapsed_ns: Vec<u64>,
    occupancy: Option<Occupancy>,
    diagnostics: Option<[Probes; 2]>,
}

impl Probes {
    fn check_steady(&self, policy: Policy, push: bool) -> Result<()> {
        let (heads, index, bitmap, updates) = diagnostic::access_limits(policy);
        let n = self.attempts;
        let ok = self.committed;
        let access = |a: diagnostic::Access, reads: u32, writes: u32| {
            a.reads <= n * reads
                && a.writes <= n * writes
                && a.writes >= ok * u32::from(writes != 0)
        };
        ensure!(
            access(self.free, 1, 1)
                && access(self.stack_head, 1, 1)
                && access(self.head, heads, u32::from(heads != 0))
                && access(self.index, index, index)
                && access(self.bitmap, bitmap, updates)
                && self.free.reads >= ok
                && self.stack_head.reads >= ok
                && self.read_slots >= u64::from(ok)
                && self.write_slots >= u64::from(ok),
            "allocator access totals"
        );
        ensure!(
            if push {
                (u64::from(ok)..=u64::from(n)).contains(&self.search_nodes)
                    && self.search_lists <= u64::from(self.head.reads)
                    && self.search_words
                        <= u64::from(self.index.reads) + u64::from(self.bitmap.reads)
            } else {
                self.search_nodes == 0 && self.search_lists == 0 && self.search_words == 0
            },
            "search totals"
        );
        Ok(())
    }
}

impl Steady {
    pub(super) fn collect(g: &Group, inputs: &Inputs, row: &Row) -> Result<Self> {
        let mut counts: [Counts; 3] = Default::default();
        let mut distributions: [BTreeMap<Terminal, Vec<u64>>; 3] = Default::default();
        let mut times = vec![];
        let mut occupancy = (g.mode == Mode::Diagnostic).then(Occupancy::default);
        let mut diagnostics = (g.mode == Mode::Diagnostic).then(<[Probes; 2]>::default);
        for (w, (worker, ops)) in row.workers.iter().zip(inputs).enumerate() {
            for (i, (o, op)) in worker.outcomes.iter().zip(ops).enumerate() {
                let j = usize::from(*op == Op::Pop);
                for k in [0, 1 + j] {
                    counts[k].add(o);
                    if let Some(ns) = o.ns {
                        distributions[k].entry(o.terminal).or_default().push(ns);
                    }
                }
                times.extend(o.ns);
                if let (Some(occupancy), Some(probes)) = (&mut occupancy, &mut diagnostics) {
                    occupancy.record(o, w, 4 * i / ops.len())?;
                    for a in &o.diagnostic {
                        probes[j].record(a)?;
                    }
                }
            }
        }
        for (c, t) in counts.iter_mut().zip(distributions) {
            c.times = t.into_iter().map(|(k, v)| (k, Times::new(v))).collect();
        }
        let [all, push, pop] = counts;
        Ok(Self {
            all,
            push,
            pop,
            latency: Times::new(times),
            worker_elapsed_ns: row.workers.iter().map(|w| w.elapsed_ns).collect(),
            occupancy,
            diagnostics,
        })
    }
    pub(super) fn check(&self, g: &Group, policy: Policy, elapsed: u64) -> Result<()> {
        let n = g.condition.requests.iter().sum::<usize>() as u32;
        let samples = if g.mode == Mode::Latency {
            [n / 2; 2]
        } else {
            [0; 2]
        };
        self.check_samples(g, policy, elapsed, samples)
    }

    pub(in crate::pool) fn check_timed(
        &self,
        g: &Group,
        policy: Policy,
        observed: &crate::controlled::timing::Observation,
        samples: [u32; 2],
    ) -> Result<()> {
        self.check_samples(g, policy, observed.elapsed_ns, samples)?;
        let mut times = Vec::new();
        let mut successful = Vec::new();
        let mut totals = [0u128; 3];
        ensure!(
            observed.workers.len() == self.worker_elapsed_ns.len(),
            "pool worker count"
        );
        let expected = self.latency.count as usize / observed.workers.len();
        for (w, &elapsed) in observed.workers.iter().zip(&self.worker_elapsed_ns) {
            let mut remaining = expected;
            let mut total_ns = 0u128;
            for (&ns, &count) in &w.histogram {
                let count = usize::try_from(count)?;
                ensure!(count > 0 && count <= remaining, "pool histogram size");
                remaining -= count;
                total_ns += u128::from(ns) * count as u128;
                times.extend(std::iter::repeat_n(ns, count));
            }
            ensure!(
                remaining == 0 && total_ns <= u128::from(elapsed),
                "pool worker latency"
            );
            for (&ns, &count) in &w.success_histogram {
                ensure!(
                    count > 0 && w.histogram.get(&ns).is_some_and(|&n| count <= n),
                    "pool success histogram"
                );
                successful.extend(std::iter::repeat_n(ns, count as usize));
            }
            totals[0] += u128::from(w.success);
            totals[1] += u128::from(w.attempts.context("pool attempts")?);
            totals[2] += u128::from(w.conflicts.context("pool conflicts")?);
        }
        let expected_success = self.all.times.get(&Terminal::Success);
        ensure!(
            expected_success.map_or(successful.is_empty(), |s| *s == Times::new(successful)),
            "pool successful latency mismatch"
        );
        ensure!(
            totals == [self.all.success, self.all.attempts, self.all.conflicts].map(u128::from)
                && Times::new(times) == self.latency,
            "inconsistent pool totals"
        );
        Ok(())
    }

    fn check_samples(
        &self,
        g: &Group,
        policy: Policy,
        elapsed: u64,
        samples: [u32; 2],
    ) -> Result<()> {
        let c = &g.condition;
        let n = c.requests.iter().sum::<usize>() as u32;
        let workers = c.requests.len();
        let diagnostic = g.mode == Mode::Diagnostic;
        ensure!(
            self.worker_elapsed_ns.len() == workers
                && !self.worker_elapsed_ns.contains(&0)
                && self.worker_elapsed_ns.iter().max() == Some(&elapsed)
                && self.occupancy.is_some() == diagnostic
                && self.diagnostics.is_some() == diagnostic,
            "steady mode or duration"
        );
        let sampled = samples.iter().sum();
        self.latency.check(sampled, elapsed)?;
        self.all.check(g, n, elapsed, sampled)?;
        self.push.check(g, n / 2, elapsed, samples[0])?;
        self.pop.check(g, n / 2, elapsed, samples[1])?;
        for end in [
            Terminal::Success,
            Terminal::Exhausted,
            Terminal::WouldBlock,
            Terminal::RetryLimit,
        ] {
            let count = |c: &Counts| c.times.get(&end).map_or(0, |q| q.count);
            ensure!(
                count(&self.all) == count(&self.push) + count(&self.pop),
                "pool sample totals"
            );
        }
        ensure!(
            self.push.blocked == 0
                && self.pop.exhausted == 0
                && (workers != 1 || self.all.conflicts == 0)
                && self
                    .all
                    .totals()
                    .into_iter()
                    .zip(self.push.totals())
                    .zip(self.pop.totals())
                    .all(|((a, b), c)| a == b + c),
            "inconsistent operation totals"
        );
        // Only compare quantiles for identical populations. With two
        // nonempty strata their ranks cannot be merged from quantiles.
        for (terminal, times) in &self.all.times {
            ensure!(
                (times.count != sampled || *times == self.latency)
                    && [&self.push, &self.pop].iter().all(|c| c
                        .times
                        .get(terminal)
                        .is_none_or(|part| part.count != times.count || part == times)),
                "inconsistent pooled latency"
            );
        }
        if let (Some(o), Some(probes)) = (&self.occupancy, &self.diagnostics) {
            for (p, counts) in probes.iter().zip([&self.push, &self.pop]) {
                p.check(
                    g,
                    counts.attempts,
                    counts.conflicts,
                    counts.success,
                    (34, 15),
                )?;
            }
            probes[0].check_steady(policy, true)?;
            probes[1].check_steady(policy, false)?;
            let mut observed = 0;
            for (hist, last) in o.distribution.iter().zip(&o.end) {
                let total = hist.values().map(|&count| count as u128).sum::<u128>();
                ensure!(
                    hist.iter().all(|(&f, &count)| f <= 255 && count > 0)
                        && total <= u128::from(n / 4)
                        && total >= last.len() as u128
                        && last.is_empty() == hist.is_empty()
                        && last
                            .iter()
                            .all(|(&w, f)| w < workers && hist.contains_key(f)),
                    "invalid occupancy"
                );
                observed += total;
            }
            ensure!(
                observed == u128::from(self.all.success)
                    && o.other_aborts <= o.other
                    && o.other <= o.local
                    && o.local <= self.push.attempts as usize
                    && o.local as u64 + o.other as u64 <= probes[0].search_lists
                    && o.other_aborts <= self.push.conflicts as usize
                    && o.other - o.other_aborts <= self.push.success as usize
                    && (policy == Policy::WorkerFreeList || o.local == 0)
                    && (workers != 1 || policy != Policy::WorkerFreeList || o.other > 0),
                "invalid fallback totals"
            );
        }
        Ok(())
    }
    pub(super) fn report(&self, g: &Group, seconds: Option<f64>) -> Report<'_> {
        (
            g.condition.requests.iter().sum::<usize>() as u32,
            self.all.success,
            &self.latency,
            None,
            json!({"all":self.all.report(seconds),"push":self.push.report(seconds),"pop":self.pop.report(seconds),
                "worker_elapsed_ns":self.worker_elapsed_ns,
                "occupancy":self.occupancy.as_ref().map(|o|o.report(g.condition.initial_free)),
                "diagnostics":self.diagnostics.as_ref().map(|[push,pop]|json!({"push":push,"pop":pop}))}),
        )
    }
}
