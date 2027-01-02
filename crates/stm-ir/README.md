# effect-stm-ir

The `stm_ir` library defines and verifies EffectSTM's transaction intermediate representation
on the build host. The [compiler](https://github.com/ytakano/effect_stm/blob/main/crates/stm-compiler/README.md) and the
[reference interpreter](https://github.com/ytakano/effect_stm/blob/main/crates/stm-reference/README.md) share these definitions.

## Where to check an instruction

- For transactions with explicit handles, follow `Program` through verification
  to `VerifiedProgram` in [src/lib.rs](https://github.com/ytakano/effect_stm/blob/main/crates/stm-ir/src/lib.rs). Indices start at zero.
  Cell and scalar arguments keep their original declaration order even when
  interleaved. [Verifier tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-ir/tests/verify.rs) construct malformed programs
  directly and check the precise rejection reason.
- For `pub shared` and `pub store`, start with the operation types and bounds in
  [src/containers.rs](https://github.com/ytakano/effect_stm/blob/main/crates/stm-ir/src/containers.rs). [Shared verifier tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-ir/tests/shared_verify.rs)
  exercise this representation independently of the DSL parser.

A bounded loop can reuse its body and temporary storage across iterations.
Its maximum execution cost must still account for every iteration. Check
[repeat tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-ir/tests/repeat.rs) and the [DSL specification (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/spec/dsl/README.md)
when changing how static size and execution cost are computed.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
