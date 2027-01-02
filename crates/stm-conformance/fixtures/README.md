# stm-fixtures

This procedural macro lets [conformance tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/README.md) inspect the
32-bit words behind a generated transaction. It recompiles the same DSL,
adds helpers inside the generated module and emits that copy under
`#[cfg(test)]`. The application macro exposes no such access.

[The entry point](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/fixtures/src/lib.rs) chooses helpers according to the declaration.

| Helper | What tests can inspect |
|---|---|
| [Containers](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/fixtures/src/containers.rs) | The layout, total word count and final contents of a `pub store` module |
| [Fixed storage](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/fixtures/src/fixed.rs) | Padding and deliberately invalid word encodings |
| [Segmented storage](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/fixtures/src/segmented.rs) | Transactions bound to test-controlled pool owners through the SPI |

See the [container opacity test](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/opacity/containers.rs) for how
to reuse a workload declaration and the [segmented matrix](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/segmented_matrix.rs)
for comparison with an independent stack model. Keep probes local to the
test copy and preserve the generated binding checks and attempt loop.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
