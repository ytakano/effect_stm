# Write a checked transaction

Use `stm_module!` from `effect_stm::prelude`. In a `pub mod`, declare value
types, one `pub shared` block, private `fn` helpers and `pub transaction`
entry points. The macro checks every body, including unused helpers. Pass
external data as typed arguments. Leave I/O, locks, clocks, random numbers,
ordinary Rust calls, macros and async work outside the replayable code.

## Replace obsolete mutable bindings

This intentionally fails at compile time with
`replace let mut with local { name: Type = value } at the start of the transaction or helper`.

<!-- test: reject -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod meter {
        pub shared { samples: [u16; 3] = [10, 20, 30] }
        pub transaction sum(n: u32) -> u32 {
            let mut total = 0;
            for i in 0..bounded(n, 3) {
                total = total + cast::<u32>(read(samples[i]));
            }
            total
        }
    }
}

fn main() {}
```

Declare mutable state in a typed `local` block first. Initialize values from
constants or inputs, then assign results of shared reads in the body.
Use `let` for immutable snapshots. No binding may shadow a shared name.

<!-- test: default -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod meter {
        pub shared { samples: [u16; 3] = [10, 20, 30] }
        pub transaction sum(n: u32) -> u32 {
            local { total: u32 = 0 }
            for i in 0..bounded(n, 3) {
                total = total + cast::<u32>(read(samples[i]));
            }
            total
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = meter::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.sum(0)?, 0);
    assert_eq!(worker.sum(4), Err(Failure::Stm(Fault::OutOfBounds)));
    assert_eq!(worker.sum(3)?, 60);
    Ok(())
}
```

## Choose values and operations

- Use `bool`, signed or unsigned 8/16/32/64-bit integers, `f32`, `f64`,
  module-defined structs and enums, and fixed arrays for shared data.
  If any ordinary value lacks an initializer, supply **all** ordinary values
  and arrays via `module::with_initial(module::Initial { ... })`. Containers
  start empty. See [patterns](patterns.md) for queues, maps and node references.
- Use same-type operands. Unsuffixed integers in expressions are `u32`.
  Write `1u8` for a byte and use checked `cast::<u64>(x)` for integer
  conversions. Integer overflow, division by zero, failed conversion and
  shifts by the width or more give `Fault::Arithmetic`. Shift counts are
  `u32`. Float literals need suffixes even in initializers. Float arithmetic
  follows IEEE 754, including division by zero. Float casts are unsupported.
- Read and write shared places with `read(rows[i].amount)` and
  `write(rows[i].amount, next)`. Later reads see pending writes, even through
  a whole-row read. Use zero-based `u32` indices. Provable out-of-range
  accesses fail compilation, dynamic ones give `Fault::OutOfBounds`.
- Use `if`, exhaustive enum `match`, nonrecursive helpers, a final expression
  or early `return`. A helper returns to its caller. Use `abort(code)` for
  rejection and `check(condition)` or `retry()` for unmet conditions.
  A successful return can commit earlier writes.

## Bound work and scratch space

- `for i in 0..8` unrolls a fixed count of 1–32. For runtime counts use
  `0..bounded(n, 32768)` with a literal maximum of 1–32,768. Each entry
  evaluates the count once. Zero skips the body. Exceeding the maximum
  aborts the attempt. Nest at most two loops. Use `break` only to exit a
  dynamic loop without crossing a fixed loop, helper or choice branch.
- After unrolling, allow at most 256 static instructions and 64 register
  components. The generated per-transaction `K` bounds execution across
  iterations. `READ_BOUND` and `WRITE_BOUND` count shared cells, so a
  single 64-bit value can cost two entries.
- Attempt-local Queue, Stack, Vec, BitSet and array storage resets on replay.
  Limit these to 32 objects and 65,536 words total. Drain every Queue and
  Stack before success, including early returns, or get `Failure::Limit`.
  Vec may retain entries. Keep these objects out of transactions using
  `or_else`, including through helpers. Inspect `LOCAL_WORDS` and
  `TEMP_WORDS` when sizing worker storage.

[DSL specification (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/spec/dsl/README.md)
