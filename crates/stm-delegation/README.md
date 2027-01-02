# effect-stm-delegation

The `stm_delegation` library implements synchronous and asynchronous request delegation for
EffectSTM. A worker first tries its own transaction. After a conflict it can hand the
same input and the remaining attempts to another worker on the same store.
Each request commits or fails independently. A stalled leader can delay
replies indefinitely.

Applications enable `delegation` on [effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md)
or use `std` to include host waiting. Both require an allocator and 64-bit
atomics. Direct execution needs no delegation storage.

- `Runtime` borrows the store and polls for replies. For synchronous delegation
  without `std`, supply a `yield_hook` when both the worker capacity and the
  attempt limit exceed one.
- `AsyncRuntime` owns the store. Provide a dedicated reply `WakerPort` with at
  least one slot per registered worker at maximum capacity. Keep it separate
  from the port for condition waiting.

**A delegated transaction can commit after its future is dropped.** If the
outcome is unknown, do not automatically resubmit the request.

Start with the [bank transfer example](https://github.com/ytakano/effect_stm/blob/main/crates/stm-delegation/examples/bank.rs) and the
[runtime guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-delegation/guide.md). For async integration, see the
[Tokio and Awkernel guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/async_delegation.md).
The conformance suite covers [synchronous delegation](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/delegation.rs),
[async delegation](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/async_delegation.rs) and
[async growth](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/async_growth.rs).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
