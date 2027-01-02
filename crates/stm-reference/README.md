# stm-reference

This host interpreter executes verified transactions sequentially so
[stm-conformance](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/README.md) can compare them with generated
Rust. Keep it as a development dependency of that crate. Its registers and
execution history can use host memory.

## Choose a model

- **Instruction traces.** In [src/lib.rs](https://github.com/ytakano/effect_stm/blob/main/crates/stm-reference/src/lib.rs), the test's `Store`
  controls tentative writes, conflict injection, commit and abort. The
  `instruction` hook runs before each executed instruction, including one
  that fails. Use [differential tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/differential.rs)
  to compare operation order and the point of failure.
- **Shared state.** [containers::Model](https://github.com/ytakano/effect_stm/blob/main/crates/stm-reference/src/containers.rs) updates a copy of
  the logical values and commits it only on success. The
  [shared model tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/shared_model.rs) use the same
  declaration and inputs for both generated instruction budget paths.
- **Segmented pools.** [Pool address calculations](https://github.com/ytakano/effect_stm/blob/main/crates/stm-reference/src/pool.rs) are independent
  of the generator and host layout helpers. Reserved space depends on maximum
  capacity. An attempt may access only published nodes. Use
  `run_segmented_for_worker` when the worker index affects free list selection.

The [interpreter guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-reference/guide.md) covers initialization, worker
selection and the limits of the segmented model.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
