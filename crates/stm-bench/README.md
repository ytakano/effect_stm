# stm-bench

Use this host-side runner to compare STM backends on the same generated
transactions and inputs. Applications should depend on [effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md).
The benchmark runs ahead-of-time compiled workloads. The reference interpreter
belongs to [conformance tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/README.md).

## Follow a run through the code

1. The [CLI](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/src/main.rs) accepts a configuration and a CPU placement.
   `plan` records the run order and inputs. `verify-plan` checks the saved plan.
2. `run` executes the selected [measurement](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/src/measure.rs) and writes
   [records](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/src/writer.rs). Use a fresh output directory for every run.
3. [Verification](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/src/verify.rs) and [aggregation](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/src/summary.rs) are separate
   steps. Use `verify` to check the recorded run, then `summarize` to rebuild
   tables. Keep the original binary and input metadata with the measurements.

## Choose an experiment

Start with the [smoke configuration](https://github.com/ytakano/effect_stm/blob/main/bench/smoke.toml) and the
[run and replay instructions](https://github.com/ytakano/effect_stm/blob/main/bench/README.md) (Japanese).
A smoke run checks the pipeline. Full experiments have separate CPU, storage,
clock and validation requirements.

The [feature list](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/Cargo.toml) describes the optional builds. The `paper` binary
has a separate [entry point](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/src/paper/main.rs) and [STAMP protocol](https://github.com/ytakano/effect_stm/blob/main/bench/paper/README.md)
(Japanese). See the [CLI tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/tests/cli.rs), [storage tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/tests/storage.rs)
and [aggregation tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/tests/aggregation.rs) before changing record formats.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.

Third-party STAMP code and inputs are subject to the separate
[license terms in `bench/stamp/inputs`](https://github.com/ytakano/effect_stm/tree/main/bench/stamp/inputs).
