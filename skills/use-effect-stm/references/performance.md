# Diagnose contention and size the application

## Choose between EffectSTM and a Mutex

Start with the caller's goal. Median operation latency, tail latency and
time to finish the whole job can favor different implementations. Treat
these workload characteristics as reasons to test a candidate.

| What the application does | Where to start and why |
|---|---|
| Many workers reserve or transfer across a few records at a time, usually different ones | Try EffectSTM. One transaction can enforce a cross-record invariant while unrelated updates proceed concurrently. A single store-wide Mutex serializes them. |
| One worker, rare overlap, or a very short critical section with little lock waiting | Keep the Mutex as a baseline. There may be little waiting to recover the cost of logging and validation. |
| Most writers update the same counter, queue head or small set of totals | Try a Mutex first. Conflicts can replay the same work. Test partitioning only if the required atomic operation can still span the right data. |
| Long scans or expensive computation depend on frequently changing data | Measure read-set size and wasted work on retries. Consider preparing a candidate outside the transaction and rechecking its assumptions inside. Compare against the locked path. |
| The operation needs arbitrary Rust objects, non-replayable calls or a guard that outlives the operation | Keep those resources under suitable synchronization. Migrate only the bounded state transition if the boundary preserves the contract. |

### What the paper measured

The [EffectSTM paper](https://github.com/ytakano/effect_stm/blob/main/paper/en/main.pdf)
compared SS-STM with one handwritten `std::sync::Mutex` covering the entire
shared state on eight STAMP applications (Ryzen 9 5900HX, 36 runs per task
configuration). The [experiment](https://github.com/ytakano/effect_stm/blob/main/paper/en/evaluation.tex)
allowed up to 1,024 attempts per STM call and 1,023 application resubmissions.
The default direct worker allows three attempts. Sharded locks need their
own comparison.

With one worker, Mutex had lower median task completion time on all eight.
With seven, SS-STM finished sooner on six. At seven workers SS-STM had
lower median transaction latency only on Yada and lower p99.9 on all eight.

| Seven workers | Observation | Implication for the application |
|---|---|---|
| Genome, duplicate removal and indexing | SS-STM had higher median transaction latency (130 vs 90 ns), yet lower median task time (33.58 vs 119.29 ms). | Measure the complete job even when a typical operation is slower. |
| K-means, updates to 15 cluster totals | SS-STM had 69.08% conflict aborts per attempt and 60.9% lower p99 latency, yet took 6.6% longer to finish by median. | Check key concentration and the cost of retries alongside tail latency. |
| Labyrinth, grid copies with search outside transactions | Only 0.03% of SS-STM attempts conflicted, yet Mutex finished sooner by median (1163.38 vs 1209.64 ms). | Low conflict rates alone cannot predict a speedup. |

See the [latency table](https://github.com/ytakano/effect_stm/blob/main/paper/en/tables/latency.tex),
[completion table](https://github.com/ytakano/effect_stm/blob/main/paper/en/tables/completion.tex)
and [discussion](https://github.com/ytakano/effect_stm/blob/main/paper/en/discussion.tex).
For a migration, benchmark the original lock granularity and the proposed
transaction on identical inputs. Check output quality and amount of work,
including retries and rejected operations. Compare at the production worker
count and sweep worker counts if tuning is possible.

## Collect evidence before changing the retry limit

Use the generated report on a plain store. This example selects the backend
explicitly so you can substitute a [different enabled type](features.md).
Keep the context across requests. Running the report executes the transaction,
so use it in place of the worker call for that request.

<!-- test: backends -->
```rust
use effect_stm::prelude::*;
use std::mem::size_of_val;

stm_module! {
    pub mod bins {
        pub shared { counts: [u32; 8] = [0; 8] }
        pub transaction bump(i: u32) -> u32 {
            let next = read(counts[i]) + 1;
            write(counts[i], next);
            next
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = bins::Stm::<SsStm>::new()?;
    let mut cx = bins::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(bins::bump::K);
    println!(
        "store={} context={} bytes",
        size_of_val(&db),
        size_of_val(&cx)
    );
    for expected in 1..=2 {
        let call = bins::bump::bind(&db, 0)?;
        let r = call.run(&mut cx, policy);
        println!(
            "attempts={} conflicts={} reasons={:?}",
            r.attempts, r.conflicts, r.reasons
        );
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        assert_eq!(r.result?, expected);
    }
    assert_eq!(db.into_values().counts[0], 2);
    Ok(())
}
```

Those assertions assume one caller. Under load, keep totals per worker outside
the transaction and aggregate after the run. Record final errors as well as
successes. A rejected bind starts no attempt. A failed begin and the final
conflict on a `RetryLimit` both count. The report's `reasons` array counts
Begin, Read, WriteLock, ClockReservation and Validation in that order.

- Compare a single worker, disjoint keys and hot keys. Hold inputs, worker
  count, attempt cap and backend constant when testing one change. Measure
  committed operations per second, failed requests, conflicts per attempt
  and tail request latency. Keep printing out of the timed section.
- Frequent write conflicts on otherwise disjoint keys can come from one
  shared counter or queue header. Partition only when the invariant permits.
  Move independent work outside the transaction. Keep dependent checks and
  updates together, including reads needed for a consistent result.
- Large read sets increase validation work. For SS-STM, observing g new version
  groups successively can require g(g−1)/2 earlier-version checks. Grouping
  can reduce lock acquisitions while retaining per-cell log entries.
  Compare `module::new()` and `module::new_ungrouped()` on a module with
  co-written words. The explicit `Stm::<SsStm>` above already uses per-cell versions.
- Changing `Policy::max_attempts(A)` also starts with a budget of 256
  instructions. Supply a budget covering the largest `K` served by that
  policy. Paths exceeding a smaller budget fail with `Fault::Budget`. A larger A can
  increase latency under contention. For a client using waiting, growth or
  delegation, inspect its [own reports](errors.md) to retain that behavior.

## Report separate bounds

| Quantity | How to estimate it |
|---|---|
| Shared storage | N = module `CELLS` is the maximum number of physical cells. Count 4N bytes of cell payload at full capacity, plus backend metadata. For segmented stores distinguish `FIXED_CELLS`, published segments and maximum capacity. |
| Worker scratch | R and W are the module maxima of transaction `READ_BOUND` and `WRITE_BOUND`. Fixed logs scale as O(P × (R + W)) for P workers. Add 4 × P × `LOCAL_WORDS` bytes for local arrays and containers when present. |
| Additional memory | Include heap blocks retained by each worker, peak replacement allocations, wait and reply slots and allocator overhead as applicable. Store growth and log growth have separate budgets. |
| Stack | Inspect `TEMP_WORDS` for generated temporary storage. Measure target stack peaks for construction, execution and recovery separately, especially with large fixed arrays. |
| Execution | For one submission, up to A attempts at the per-attempt DSL bound K. A direct default worker uses A = 3 and each transaction's K. Scratch is reused across attempts. |

Use target-specific object sizes to refine estimates. `size_of_val` already
includes inline arrays and padding. Count pointed-to allocations separately.
Avoid adding the same storage twice.

For segmented stores with growing logs, exceeding 8,192 segments gives
`InitError::InvalidShape`. The segment reference tables alone can take up to
256 KiB of stack on a 64-bit target, outside the log budget. Check the
[growing log limits (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/advanced/ss_growing_logs.md).

For a call with bounded resubmissions, let U, X and G be the total caps on
condition rechecks/resubmissions, segment resubmissions and log resubmissions
respectively. Use zero for disabled paths. The upper bound on user attempts
is A × (1 + U + X + G). Delegation transfers the remaining attempts.
Account separately for management work, validation, scheduling and sleeping.
A DSL instruction bound gives no wall-clock deadline.

[Resource guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/resource_limits.md)
