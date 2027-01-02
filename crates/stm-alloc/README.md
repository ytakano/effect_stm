# effect-stm-alloc

The `stm_alloc` library adds and reclaims storage segments and tracks their generations.
It requires an allocator and 64-bit atomics. Applications enable `alloc` on
[effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md) and use `effect_stm::alloc`. All eight
backends support segmented storage, including the default SS-STM.

To enable `alloc` with the crates.io release, use this entry in `[dependencies]`.

```toml
effect-stm = { version = "0.1.0", features = ["alloc"] }
```

For a [local checkout](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md#use-a-local-checkout),
keep the `path` entry in place of `version`.

See the [growable queue example (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-host/guide.md) and the
[Awkernel example](https://github.com/ytakano/effect_stm/blob/main/ports/awkernel/examples/growth.rs). Use `Host` to
construct a store with an allocator. Ordinary attempts neither allocate nor
free segments. After a capacity shortfall, `run_with_growth` prepares segments
outside the transaction within the configured budget. If a management request
fails, [keep the returned token and retry publication or cancel the reservation (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-host/guide.md#%E6%89%8B%E5%8B%95%E3%81%AE%E4%BA%88%E7%B4%84%E3%81%A8%E5%86%8D%E6%8A%95%E5%85%A5).

[TryMutex](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm-sync/README.md) serializes management requests. On
contention the management attempt ends immediately. Ordinary attempts check
the segment table's generation and user count without taking the management
lock. If a management operation unwinds, the enclosing scope poisons the lock
before releasing it. Stop accepting new work and discard the store in this case.

The management lock's representation has changed. Recalculate existing byte
budgets with `maximum_bytes()` or, for explicit layouts, `requirements`. See
the [shared budget and management log examples (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-host/guide.md#5%E6%96%B9%E5%BC%8F%E3%81%AE%E3%83%90%E3%82%A4%E3%83%88%E6%95%B0%E3%81%AE%E4%BE%8B).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
