---
name: use-effect-stm
description: Design, implement, migrate, debug and tune Rust applications that use EffectSTM (effect-stm). Use for stm_module! transactions, migrating lock-protected state to EffectSTM, selecting features, diagnosing transaction failures or estimating resource bounds. For library internals, follow the repository's developer guide.
---

# Use EffectSTM in a Rust application

Start with the application. Identify which values must change together, what a reader
may observe and which failures the caller can handle. Decide whether an unmet
condition should return immediately, wait, or try an alternative. Preserve the
caller's choices about blocking, allocation and target support.

When asked whether to migrate from a Mutex, [compare the workload](references/performance.md#choose-between-effectstm-and-a-mutex)
before changing code. Identify the target metric and how often concurrent
requests actually touch the same records.

## Find the public API

Check the consuming crate's manifest, lockfile, target and enabled features. Use
its existing dependency (including any rename). For a new stable Rust 2024
application beside an EffectSTM checkout, add this under `[dependencies]`,
adjusting the path relative to the **consumer manifest**.

```toml
effect-stm = { path = "../effect_stm/crates/effect-stm" }
```

For a Git dependency, use the project's chosen revision of
[EffectSTM](https://github.com/ytakano/effect_stm). Verify APIs against the
resolved source. This project uses unpublished workspace crates. Do not guess
a registry version or add internal crates to the application.

## Start with a fixed store

The default SS-STM configuration needs 32- and 64-bit atomics and no heap.
This complete example uses one checked transaction and the generated worker API.

<!-- test: default -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction add(delta: u32) -> u32 {
            let next = read(count) + delta;
            write(count, next);
            next
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.add(1)?, 1);
    assert_eq!(worker.add(u32::MAX), Err(Failure::Stm(Fault::Arithmetic)));
    assert_eq!(worker.add(2)?, 3);
    assert_eq!(db.into_values().count, 3);
    Ok(())
}
```

- Share one store. Reuse one worker per concurrent caller. Creating another
  store gives independent state. `into_values()` consumes the store after use.
- Put all reads that inform an update and all related writes in one transaction.
  The macro accepts a checked DSL. Keep arbitrary Rust, I/O and callbacks outside.
  Sample inputs such as time or randomness once before the request. Send external
  notifications only after success. STM cannot roll back an external action.
- The default direct worker tries up to three times including a failed first
  begin. Only conflicts trigger automatic retries with the same inputs.
  DSL `retry()` signals an unmet condition. Do not loop over every error.
- Prefer generated methods. For request totals and conflict reasons use the generated
  `bind` and `run` report. Handwritten SPI bodies bypass DSL checks.

## Choose the relevant guide

| Task | Read |
|---|---|
| Write or repair declarations, loops and local state | [DSL](references/dsl.md) |
| Transfer values, use containers or nodes, search a graph, wait or select | [Patterns](references/patterns.md) |
| Replace Mutex, RwLock or multiple locks while preserving behavior | [Migration](references/migration.md) |
| Choose a backend, no_std, version width, layout or scheduler port | [Features](references/features.md) |
| Handle failures, grow storage or logs, delegate and cancel calls | [Errors and recovery](references/errors.md) |
| Measure conflicts, choose transaction boundaries or size a worker | [Performance](references/performance.md) |

## Check the result

Compile and test the consuming package with its actual features and target.
Use `cargo +stable test --locked -p PACKAGE` for a locked host project and
`cargo +stable check --locked --target TARGET -p PACKAGE` for a target build.
Follow the project's lockfile policy when adding dependencies.

Check the success result, precise failure, every affected value after failure,
and immediate reuse of the same worker. For concurrent callers, test the
invariant across committed operations and account for failed requests.
Report the configurations exercised and any untested behavior.
