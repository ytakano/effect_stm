# effect-stm-macros

The `stm_macros` procedural macro crate runs on the build host. It passes `stm_module!` input to
[effect-stm-compiler](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/README.md) and converts errors into Rust
diagnostics. Applications invoke the macro through
[effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md). The public wrapper supplies the
hygienic `$crate` token that the [compiler entry point](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/src/generate.rs)
uses to resolve runtime paths.

## How features select the compiler entry point

[The macro](https://github.com/ytakano/effect_stm/blob/main/crates/stm-macros/src/lib.rs) reads its own [Cargo features](https://github.com/ytakano/effect_stm/blob/main/crates/stm-macros/Cargo.toml) at build time.

| Configuration | Entry point |
|---|---|
| `explicit-layout` disabled | `expand_shared` requires a `pub shared` declaration. |
| `explicit-layout` enabled without a pool policy | `expand` uses the compiler defaults. |
| `explicit-layout` enabled with pool policies | `expand_for` receives the selected policies. The compiler resolves the worker list count for `worker-free-list`. |

Check changes through the [public shared API](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/tests/fixed.rs)
and [generated handle bindings](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/generated.rs).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
