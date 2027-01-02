# effect-stm-host

The `stm_host` library provides standard-library waiting for fixed and segmented stores
and re-exports [effect-stm-alloc](https://github.com/ytakano/effect_stm/blob/main/crates/stm-alloc/README.md). Applications enable
`std` on [effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md) to use `effect_stm::host`.
For segmented storage alone, `alloc` suffices. Both configurations require
an allocator and 64-bit atomics.

## Waiting

`HostWait::new()` reserves 256 waiter slots. Use `HostWait::with_capacity`
to set the capacity at runtime or `HostWaitPort<Q>` to specify it in the type.
Segmented stores wake all waiters, so you can set the reader budget to zero
with `HostWait::with_reader_budget`. The [waiting guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/retry.md)
covers registration, timeouts, cancellation and shutdown.

## Growing a store

Mark a container in `pub shared` with `#[growable]` and set a byte budget on
`Stm::<B>::hosted(effect_stm::alloc::Host)`. Ordinary `run` calls leave the
segment count unchanged. Use `run_with_growth` for automatic growth or
`db.management()` to add segments and reclaim empty trailing segments manually.
See the [storage guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-host/guide.md) for a queue example, budget
calculations and recovery after failed management requests.

The [integration tests](https://github.com/ytakano/effect_stm/tree/main/crates/stm-host/tests) exercise segmented stores and attempt logs.
The conformance suite also checks [condition waiting](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/retry.rs)
and [selective wakeups](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/tests/selective.rs).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
