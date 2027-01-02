# effect-stm-compiler

The [procedural macro](https://github.com/ytakano/effect_stm/blob/main/crates/stm-macros/README.md) calls `stm_compiler` on the
build host. It parses transaction declarations, checks types and resource
bounds with [effect-stm-ir](https://github.com/ytakano/effect_stm/blob/main/crates/stm-ir/README.md), and emits Rust for the target.
A transaction can replay after a conflict, so its body may contain only
checked DSL operations. The compiler rejects arbitrary Rust calls and
unbounded loops before code generation.

## Follow a declaration

| Declaration | Implementation | Tests |
|---|---|---|
| `pub shared` or `pub store` | [Container compiler](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/src/containers.rs) and [Rust emitter](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/src/containers/emit.rs) | [Accepted and rejected declarations](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/tests/shared.rs), [logical model comparison](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/shared_model.rs) |
| Transactions with explicit region handles | [Transaction parser](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/src/lib.rs), [layout checks](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/src/layout.rs) and [Rust generator](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/src/generate.rs) | [Layout tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/tests/layout.rs), [differential execution](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/differential.rs) |

For `pub shared`, the default context takes the largest read bound and
the largest write bound across transactions. These can come from different
transactions. For explicit pool layouts, check bounds for the selected
policies only. An unused policy may require a much longer scan.

See the [generation and segmented pool guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/guide.md) for
policy selection, layout limits and failure cases. The
[DSL extension guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/developer/extending_dsl.md)
covers changes that span the verifier, generator and interpreter.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
