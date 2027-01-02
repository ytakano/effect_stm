# effect-stm-spi

The `stm_spi` library defines the service provider
interface between [effect-stm-core](https://github.com/ytakano/effect_stm/blob/main/crates/stm/README.md) and [transaction backends](https://github.com/ytakano/effect_stm/blob/main/crates/stm-backends/README.md).
It uses `no_std`, has no dependencies, and requires 32-bit atomics but no heap.

## Implementing a backend

Start with [`Backend` and `Attempt`](https://github.com/ytakano/effect_stm/blob/main/crates/stm-spi/src/lib.rs). A backend owns the layout
of the shared store and each worker's scratch space. `begin` borrows the store
and takes an exclusive borrow of the scratch space for one attempt.

- Reads must see pending writes first. Preserve earlier shared observations
  for validation, even when the attempt overwrites the same slot.
- Keep observations consistent even in attempts that abort. Complete all
  fallible checks before publishing the first shared value.
- Clean up a failed start before returning. Release resources exactly once
  on commit, abort or drop of an unfinished attempt.

The [log implementation](https://github.com/ytakano/effect_stm/blob/main/crates/stm-spi/src/log.rs) and [branch and log interfaces](https://github.com/ytakano/effect_stm/blob/main/crates/stm-spi/src/attempt_log.rs)
cover repeated accesses and restoration of pending writes across alternatives.
See the [SPI specification (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/spec/spi.md) and the
[external backend tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/backend.rs).

Applications use [effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md). Calling these traits
directly from handwritten Rust bypasses the DSL's effect checks and
compiler-derived instruction budget.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
