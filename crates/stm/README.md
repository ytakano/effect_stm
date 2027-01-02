# effect-stm-core

The `stm` library in this package runs generated transactions against any backend that implements
[effect-stm-spi](https://github.com/ytakano/effect_stm/blob/main/crates/stm-spi/README.md). It is a heap-free `no_std` runtime.
Applications use [effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md), which also provides
the backend types.

## Following a request

1. Generated code binds the inputs to a store. The worker provides reusable
   scratch space for its attempts.
2. The [runtime](https://github.com/ytakano/effect_stm/blob/main/crates/stm/src/lib.rs) counts every call to `begin`, including a failed
   start. Only a conflict can trigger another attempt within the request.
   Each attempt starts with the original inputs, fresh locals and a fresh
   instruction budget.
3. A successful commit releases the result to the caller. If an attempt
   fails, the backend discards pending writes and releases its resources.

The DSL's `retry()` signals an unmet condition. [Waiting and resubmission](https://github.com/ytakano/effect_stm/blob/main/crates/stm/src/retry.rs)
can start a new request with its own attempt limit.

The optional `macros` feature exposes `stm_module!` through a build-host
dependency on [effect-stm-macros](https://github.com/ytakano/effect_stm/blob/main/crates/stm-macros/README.md). Handwritten Rust that
calls `Backend::begin` directly bypasses the DSL's effect checks and the
instruction bound derived from the transaction intermediate representation.

See the [transaction rules (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/spec/transactions.md),
[common conformance tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/common.rs) and
[condition-wait tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/retry.rs).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
