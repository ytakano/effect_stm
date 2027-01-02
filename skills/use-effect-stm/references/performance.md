# Diagnose contention and size the application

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
