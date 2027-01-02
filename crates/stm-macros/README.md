# stm-macros

This build-host procedural macro passes `stm_module!` input to
[stm-compiler](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/README.md) and converts errors into Rust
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

[EffectSTM repository](https://github.com/ytakano/effect_stm) · [MIT license](https://github.com/ytakano/effect_stm/blob/main/LICENSE)
