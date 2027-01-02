# effect-stm

EffectSTM is a software transactional memory library for Rust. It lets threads
read and update several shared values as one atomic operation. Declare
shared state and transactions together with `stm_module!`. The macro checks
the operations at build time and generates a typed store and worker methods.
The default SS-STM store uses fixed capacity and runs on `no_std` targets
without an allocator.

## Quick start

Use stable Rust with edition 2024. For a new binary, run these commands
outside any Cargo workspace. For an existing binary, open its directory.

```sh
cargo +stable new --bin quickstart
cd quickstart
```

### Add effect-stm from crates.io

For the crates.io release, run this command in your project directory.

```sh
cargo +stable add effect-stm@0.1.0
```

Alternatively, add the same dependency to `Cargo.toml` under `[dependencies]`.

```toml
[dependencies]
effect-stm = "0.1.0"
```

### Use a local checkout

To try EffectSTM before publication or test local changes, use this command
instead of the crates.io dependency. It assumes the
[repository](https://github.com/ytakano/effect_stm) is checked out as
`effect_stm` alongside `quickstart`.

```sh
cargo +stable add --path ../effect_stm/crates/effect-stm
```

### Run a transaction

Save this counter as `src/main.rs` in your binary crate and run `cargo +stable run`.
The example exits silently when the assertion succeeds.

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction increment() -> u32 {
            let n = read(count) + 1;
            write(count, n);
            n
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.increment()?, 1);
    Ok(())
}
```

Share `db` across threads. Create a worker once per thread and reuse it for
successive calls. In this fixed-capacity configuration, each transaction method
returns `Result<T, Failure>`, where `T` is the declared return type.

## Coding agent skill

Use [use-effect-stm](https://github.com/ytakano/effect_stm/blob/main/skills/use-effect-stm/SKILL.md)
to help a coding agent [compare a Mutex with SS-STM for your workload](https://github.com/ytakano/effect_stm/blob/main/skills/use-effect-stm/references/performance.md#choose-between-effectstm-and-a-mutex),
migrate a critical section or diagnose a failed operation. The skill includes tested examples for fixed
stores, growth, delegation and custom wait ports. See the
[installation instructions and example prompt](https://github.com/ytakano/effect_stm/blob/main/README.md#coding-agent-skill).

## Handling failures

The default worker makes up to three attempts, counting the first attempt
even if it fails to start. Only conflicts trigger another attempt with the
same inputs. Each attempt gets a fresh instruction budget derived from the
transaction. If the last attempt conflicts, `RetryLimit` records the reason.
Arithmetic errors and explicit aborts discard pending writes immediately.

Use `db.worker_with(policy)` to set limits on a plain fixed-capacity store. For attempt
counts and conflict details, use the generated `bind(...).run(...)` API.
See [transaction reports (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/transactions.md).

## Selecting features

The [default features](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/Cargo.toml) are `ss-pair-ro`, `version64` and
`version-groups`. They enable SS-STM with optimized log lookup and allow
cells written together to share version metadata. Shared values require
32-bit atomics. The default configuration also requires 64-bit atomics.

| Goal | Cargo feature and setup |
|---|---|
| Grow containers or worker logs | Enable `alloc`, provide an allocator and use `#[growable]` or `builder().log_growth::<R, W>(limits)`. |
| Wait for a condition on a host | Enable `std`, build with `builder().waiters(n).build()` and use `worker.wait()` or `worker.wait_async()`. |
| Delegate requests on a host | Enable `std` and use `builder().delegation(n).build()`. |
| Delegate on a `no_std` target | Enable `delegation` and supply the platform's waiting or reply mechanism. |
| Pass region handles explicitly | Enable `explicit-layout` and select the pool policy you need. |

`std` includes `delegation`, which includes `alloc`. All three require
64-bit atomics. For automatic container growth or delegation, create workers
with `db.worker()?`. The extended client API distinguishes setup errors
(`client::SetupError`) from transaction errors (`client::ExecutionError`).

## Choosing a backend

The prelude exports the enabled standard types. Use `effect_stm::backends`
for additional variants. You can enable several backends or use
`all-backends` for all eight.

| Feature | Standard type |
|---|---|
| `ss-stm` (enabled by default) | `SsStm` |
| `global` | `GlobalLock` |
| `tl2` | `Tl2` |
| `norec` | `Norec` |
| `dctl` | `Dctl` |
| `dcotl` | `Dcotl` |
| `2plsf` | `TwoPlsf` |
| `multiverse` | `Multiverse` |

To select TL2 alone, disable default features and enable `tl2` and `version64`.
Replace the dependency with the line below
and use `counter::Stm::<Tl2>::new()?` in place of `counter::new()?`.

```toml
effect-stm = { version = "0.1.0", default-features = false, features = ["tl2", "version64"] }
```

For a local checkout, keep the `path` entry in place of `version`.

On targets with only 32-bit atomics, disable default features and select
`ss-pair-ro` and `version32` for fixed-capacity SS-STM. The generated
`counter::new()` then uses `SsStm32`.

## API boundaries

Keep I/O and arbitrary Rust callbacks outside the replayable transaction.
Both generated worker methods and `bind(...).run(...)` execute checked DSL
code. Backend and wait-port authors can use `effect_stm::spi`. Handwritten
Rust that calls `Backend` and `Attempt` directly bypasses the DSL's effect
checks and compiler-derived instruction bound.

See the [user guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/README.md),
[feature selection (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/features.md) and
[detailed SS-STM configuration guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/guide.md).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
