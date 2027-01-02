# effect-stm-backends

The heap-free `no_std` library `stm_backends` implements eight concurrency control algorithms
behind [effect-stm-spi](https://github.com/ytakano/effect_stm/blob/main/crates/stm-spi/README.md). Applications select a backend through
[effect-stm](https://github.com/ytakano/effect_stm/blob/main/crates/effect-stm/README.md) and pass its type from
`effect_stm::backends` to the generated `Stm`. Keep the same backend for the
store's lifetime and reuse a separate `Context` per worker.

| Application feature | Feature in this crate | Standard type |
|---|---|---|
| `ss-stm` | `ss-stm` | `SsStm` |
| `global` | `global-try` | `GlobalLock` |
| `tl2` | `tl2-bounded` | `Tl2` |
| `norec` | `norec-bounded` | `Norec` |
| `dctl` | `dctl-bounded` | `Dctl` |
| `dcotl` | `dcotl-bounded` | `Dcotl` |
| `2plsf` | `2plsf-bounded` | `TwoPlsf` |
| `multiverse` | `multiverse-bounded` | `Multiverse` |

The application default selects SS-STM. This crate defaults to `version64`
and leaves algorithm selection to the caller. Use `all-backends` for all
eight algorithms. For 32-bit versions, enable `version32` and choose the
corresponding type, such as `SsStm32`. Global Lock uses no versions.

The [implementation guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/crates/stm-backends/guide.md) covers resource bounds,
diagnostic counters and examples. See the [backend specifications (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/spec/backends/README.md)
for read and commit protocols. For testing, start with the
[per-backend build instructions (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/developer/testing.md)
and the [conformance suite](https://github.com/ytakano/effect_stm/blob/main/crates/stm-conformance/README.md).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
