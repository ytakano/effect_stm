//! Check every node after quiescence. The two-slot FreeList stack always
//! allocates slot 1 first, then slot 2, and releases in reverse order.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Image {
    pub header: Option<[u32; 14]>,
    pub root: u32,
    pub tail: u32,
    pub head: u32,
    pub free: Option<u32>,
    pub cells: Vec<u32>,
}
impl Image {
    pub fn pair(&self, first: Option<u32>, second: u32) -> Result<()> {
        let mut expected = vec![3, second, second, 0];
        if let Some(x) = first {
            expected.extend([3, x, x, 5]);
        }
        ensure!(
            self.cells == expected
                && self.root == if first.is_some() { 6 } else { 5 }
                && self.tail == 0
                && self.head == 0
                && self.free.unwrap_or(0) == 0,
            "invalid list or free metadata"
        );
        Ok(())
    }

    fn churn(&self, pushed: &BTreeSet<u32>, popped: &BTreeSet<u32>) -> Result<()> {
        ensure!(
            self.cells.len() == 8 && popped.is_subset(pushed),
            "invalid pop"
        );
        let mut live: BTreeSet<_> = pushed.difference(popped).copied().collect();
        let count = live.len();
        ensure!(
            count <= 2 && self.tail == 0 && self.free.is_none_or(|f| f as usize == 2 - count),
            "free count"
        );
        let mut root = 0;
        let mut generations = 0;
        for (i, node) in self.cells.as_chunks::<4>().0.iter().enumerate() {
            let [state, x, y, link] = *node;
            let generation = state / 2;
            generations += generation as usize;
            ensure!(
                x == y && generation <= u32::MAX >> 2 && (generation == 0) == (x == 0),
                "node payload or generation"
            );
            if i < count {
                ensure!(
                    state & 1 == 1 && live.remove(&x) && link == root,
                    "live node"
                );
                root = generation * 4 + i as u32 + 1;
            } else {
                ensure!(
                    state & 1 == 0
                        && link == if i == 0 { 2 } else { 0 }
                        && (x == 0 || popped.contains(&x)),
                    "free node"
                );
            }
        }
        let head = match count {
            0 => 1,
            1 => 2,
            _ => 0,
        };
        ensure!(
            self.root == root
                && self.head == head
                && generations == pushed.len()
                && self.cells[1] != self.cells[5],
            "root, free chain or generation sum"
        );
        Ok(())
    }
}

pub(super) fn normal(
    job: &Job,
    inputs: &[Vec<Op>],
    workers: &[Worker],
    image: &Image,
) -> Result<Value> {
    let mut terminals = BTreeMap::new();
    let mut operations = BTreeMap::<_, BTreeMap<_, (u64, Vec<u64>)>>::new();
    let mut latency = Vec::new();
    let mut attempts = 0u64;
    let mut conflicts = 0u64;
    let mut successes = 0;
    let mut last = Vec::new();
    let mut pushed = BTreeSet::from([TOTAL]);
    let mut popped = BTreeSet::new();
    let serial = job.sync == "handoff" || workers.len() == 1;
    let mut stack = vec![TOTAL];
    for (i, _) in inputs[0].iter().enumerate() {
        for (w, worker) in workers.iter().enumerate() {
            let r = &worker.slots[i];
            let result = r.result.context("missing response")?;
            ensure!(
                r.ns.is_some() == (job.mode == Mode::Latency),
                "unexpected latency data"
            );
            let op = inputs[w][i];
            let retry = matches!(result, Err(Failure::Retry(_)));
            ensure!(
                (1..=job.attempts).contains(&r.attempts)
                    && r.conflicts == r.attempts - u32::from(!retry)
                    && (!retry || r.attempts == job.attempts)
                    && (!serial || r.conflicts == 0),
                "attempt accounting"
            );
            attempts += u64::from(r.attempts);
            conflicts += u64::from(r.conflicts);
            let terminal = match result {
                Ok(x) => {
                    match op {
                        Op::Sum => ensure!(x == TOTAL, "invalid sum"),
                        Op::Replace(id) => {
                            ensure!(x == id, "replace result");
                            last.resize(workers.len(), None);
                            last[w] = Some(x);
                        }
                        Op::Push(id) => {
                            ensure!(x == id && pushed.insert(x), "duplicate push");
                            if serial {
                                ensure!(stack.len() < 2, "stack overflow");
                                stack.push(x);
                            }
                        }
                        Op::Pop => {
                            ensure!(popped.insert(x), "duplicate pop");
                            if serial {
                                ensure!(stack.pop() == Some(x), "wrong LIFO result");
                            }
                        }
                    }
                    successes += 1;
                    if job.mode == Mode::Latency {
                        latency.push(r.ns.unwrap());
                    }
                    "success"
                }
                Err(_) if retry => "retry_limit",
                Err(Failure::Blocked) if matches!(op, Op::Pop) && (!serial || stack.is_empty()) => {
                    "would_block"
                }
                Err(Failure::Blocked)
                    if job.store == "fixed"
                        && matches!(op, Op::Push(_))
                        && (!serial || stack.len() == 2) =>
                {
                    "would_block"
                }
                Err(Failure::Exhausted { required: 1, .. })
                    if job.store == "segmented"
                        && matches!(op, Op::Push(_))
                        && (!serial || stack.len() == 2) =>
                {
                    "would_block"
                }
                _ => bail!("unexpected segment response"),
            };
            *terminals.entry(terminal).or_insert(0usize) += 1;
            let operation = match op {
                Op::Pop => "pop",
                Op::Push(_) => "push",
                Op::Sum => "sum",
                Op::Replace(_) => "replace_pair",
            };
            let (count, times) = operations
                .entry(operation)
                .or_default()
                .entry(terminal)
                .or_default();
            *count += 1;
            if let Some(t) = r.ns {
                times.push(t);
            }
        }
    }
    match job.workload {
        Workload::Churn => {
            image.churn(&pushed, &popped)?;
            if serial {
                for (i, x) in stack.iter().enumerate() {
                    ensure!(image.cells[4 * i + 1] == *x, "stack order");
                }
            }
        }
        Workload::Sum => image.pair(Some(0), TOTAL)?,
        Workload::ReplacePair => {
            let x = image.cells[5];
            ensure!(
                x < TOTAL
                    && if last.is_empty() {
                        x == 0
                    } else if serial {
                        last.last() == Some(&Some(x))
                    } else {
                        last.contains(&Some(x))
                    },
                "unknown final writer"
            );
            image.pair(Some(x), TOTAL - x)?;
        }
        _ => bail!("unexpected management operation"),
    }
    let mut stats = json!({});
    for (op, outcomes) in operations {
        for (terminal, (count, mut times)) in outcomes {
            times.sort_unstable();
            let q = |p| crate::stats::scaled_quantile(&times, p, 100).map(|v| v as f64 / 100.0);
            stats[op][terminal] = json!({"count":count,"p50_ns":q(50),"p95_ns":q(95),"p99_ns":q(99),"max_ns":times.last()});
        }
    }
    let diagnostics: Vec<_> = workers.iter().map(|w| &w.diagnostics).collect();
    Ok(
        json!({"successes":successes,"requests":job.requests*workers.len(),"latency_ns":latency,"terminals":terminals,
        "extra":{"operations":stats,"attempts":attempts,"conflicts":conflicts,"diagnostics":diagnostics}}),
    )
}
