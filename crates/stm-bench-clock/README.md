# stm-bench-clock

This library calibrates and checks the CPU timestamp counter (TSC) for
[stm-bench](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench/README.md). Live TSC measurements require Linux on
x86-64. The library also checks saved calibrations and traces offline.

## Measuring elapsed time

Pin the measuring thread before calling [`Calibration::measure`](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench-clock/src/lib.rs).
The caller checks the kernel clocksource, boot identity and watchdog reports.
`CLOCK_MONOTONIC_RAW` can itself use the TSC, so a successful calibration
alone does not establish an independent time reference.

Use `check_cores` to check for duplicate CPU identities, inconsistent settings
and clock rates outside the configured tolerance. During a run, the
[monitor](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench-clock/src/monitor.rs) records samples for `check_traces`. Keep these
samples with the results so that migration, counter rollback and timing
errors can be investigated after the run.

See the [clock comparison procedure](https://github.com/ytakano/effect_stm/blob/main/bench/evaluation/clock.md)
(Japanese), [platform reader](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench-clock/src/platform.rs) and [validation tests](https://github.com/ytakano/effect_stm/blob/main/crates/stm-bench-clock/src/tests.rs).

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
