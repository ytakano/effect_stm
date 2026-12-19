---
name: rust-coverage-meaningful-tests
description: Measure or analyze Rust test coverage, prioritize gaps, or improve tests for regressions and invariants. Use for coverage and test quality work, including tests of concurrent or unsafe behavior.
---

# Rust coverage and meaningful tests

Match the work to the request. For measurement alone, report the requested metrics
and gaps without editing tests. For a targeted regression, reproduce the behavior
directly. A coverage baseline is useful when selecting gaps or measuring improvement.

## Measure comparable runs

Use the project's coverage command when available. Otherwise, for example, run
`cargo llvm-cov -p <package> --summary-only` for totals or
`cargo llvm-cov -p <package> --html` to locate missed paths. The instrumented run
already executes tests. Reuse an existing report when it covers the intended revision
and configuration.

Compare the same metric, packages, features, targets, test selection and exclusions
before and after changes. Record differences that affect interpretation. Separate
host coverage from target-specific checks, especially for `no_std`. If measurement
is unavailable, state the gap and continue any requested test work. Do not infer
percentages from passing tests.

## Choose a failure the test should catch

Prioritize the impact and likelihood of a missed bug. For each test, identify a
plausible defect and an observation that would distinguish it from correct behavior.
A covered line alone gives no evidence that the result was checked.

- Prefer observable behavior. Check the specific error when the API distinguishes
  causes, plus any state, cleanup or retry guarantees. For an EffectSTM transfer
  that overflows at the destination, check the arithmetic failure, both original
  balances and successful reuse of the attempt storage.
- For a regression, minimize the reproducer and confirm it fails before the fix when
  practical. For sequences, compare against an independent model and keep failing
  inputs or seeds reproducible.
- For concurrency, use controlled interleavings or recorded histories. Check what
  aborted attempts could observe as well as final state. Report exploration bounds.
  Stress runs alone cannot establish correctness.
- For unsafe abstractions, exercise the safe interface at relevant boundaries and
  consider Miri for supported paths. Choose extra tools such as mutation testing
  when they address a specific uncertainty.

Keep API visibility and coverage exclusions independent of percentage targets.
Explain any necessary exclusion. Run affected tests and applicable project checks.
Report the behavior verified, comparable measurements when taken, and material gaps.
