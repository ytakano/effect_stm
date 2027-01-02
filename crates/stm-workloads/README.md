# stm-workloads

[Conformance tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/README.md) and
[benchmarks](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/README.md) use these shared transaction definitions
to run the same operations on different backends. The caller chooses the
backend, supplies inputs and controls scheduling and measurement.

Start with the [bank transactions](https://github.com/ytakano/effect_stm/blob/main/crates/stm-workloads/src/shared/bank.rs) or the
[bit operations and bounded loops](https://github.com/ytakano/effect_stm/blob/main/crates/stm-workloads/src/shared.rs). The [module list](https://github.com/ytakano/effect_stm/blob/main/crates/stm-workloads/src/lib.rs)
also includes graph, telemetry and container workloads. The `explicit-layout`
feature enables workloads that take region handles.

This heap-free `no_std` crate depends on [effect-stm-core](https://github.com/ytakano/effect_stm/blob/main/crates/stm/README.md) with
the `macros` feature enabled explicitly. On the build host, `stm_module!` checks
the transaction's effects and derives its instruction bound. The target
runs generated Rust without the compiler or reference interpreter. Keep
timing, I/O and arbitrary callbacks outside the replayable body.

See the [segmented API tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-workloads/tests/segmented_api.rs) and
[DSL specification (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/spec/dsl/README.md).
For application code, start with [effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
