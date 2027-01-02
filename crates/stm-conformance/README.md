# stm-conformance

This crate tests generated transactions and backend implementations against
the same contracts. Start with the observable behavior that changed.

| What to check | Test |
|---|---|
| Attempt counts, failure reasons and scratch reuse | [Common backend cases](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/common.rs) and [generated calls](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/generated.rs) |
| Request results and every committed cell | [Sequential array model](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/sequential.rs) |
| Operation order, injected conflicts and instruction budgets | [Differential execution](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/differential.rs) against [stm-reference](https://github.com/ytakano/effect_stm/blob/main/crates/stm-reference/README.md) |
| Logical values of shared fields and containers | [Shared model](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/shared_model.rs) |
| Intermediate reads, including reads by attempts that abort | [Opacity histories](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/opacity.rs) |
| Segment growth and reclamation | [Segmented stack model](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/segmented_matrix.rs) and [trim histories (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/trim_history.md) |

The [fixture macro](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/fixtures/README.md) gives tests access to physical
storage. [src/lib.rs](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/src/lib.rs) also includes user guide examples as
doctests.

## Replay a failure

Use the [test and replay guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/guide.md) to match the backend,
version width and workload to the failing case. A successful history search
covers only the schedules and bounds explored.

For routine runs with the `model` feature, skip `exhaustive_` tests.
Also skip `explore::` when the run includes trim histories. The
[testing guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/developer/testing.md) gives the
corresponding test filters.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
