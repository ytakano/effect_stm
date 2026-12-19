---
name: rust-hardening
description: Harden Rust code or review failure handling, panic paths, overflow, unsafe invariants, concurrency, or lint policy. Use when these risks matter to the task. Routine Rust edits alone do not trigger a crate-wide review.
---

# Rust hardening

Start from the affected API contract, supported targets, and project rules. For a review,
report concrete failure paths and their consequences. For a fix, preserve compatibility
and keep the change focused on the affected behavior.

## Follow a failure through the operation

- Identify which values can invalidate bounds, sizes, conversions, division, shifts or
  arithmetic. Use checked operations, `get`, or `TryFrom` when inputs can violate the
  preconditions. Direct operations are appropriate when types or local checks establish
  the bounds and project policy permits them. Make non-obvious invariants visible.
- Preserve error distinctions callers rely on. Prefer `?` for a failed operation.
  Check whether `.ok()`, discarded results, defaults, saturation or wrapping would
  turn a real failure into apparent success. Use those semantics only where the
  contract supports them. Keep ordinary absence and expected contention distinct.
- Trace early exits through cleanup, retries and publication. Validate before any
  irreversible change. Avoid introducing a panic or a new error exit after that point.
  For EffectSTM, prepare valid destinations and values before the first shared write.
  Retry only on conflict, within the attempt limit. Arithmetic faults must leave balances intact.
- For shared state, justify ordering and lock lifetimes against what other threads can
  observe, including on abort. For unsafe code, check that every input allowed by the safe API
  is handled soundly. Document how each unsafe operation meets
  its preconditions, including aliasing, initialization and lifetime requirements.
  Preserve any `forbid(unsafe_code)` boundary.

## Lints and verification

Follow the project's lint levels. Fix actionable diagnostics in scope. Keep necessary
exceptions narrow and justified. Prefer `#[expect(..., reason = "...")]` when the
supported toolchain and configurations reliably emit the lint. Tests may use panics
to signal assertion failures. For generated code, fix the generator when appropriate.

Use [the optional Cargo template](templates/Cargo-lints.toml) only for lint configuration
work. Do not change workspace policy, release profiles, dependencies or public APIs
just to satisfy this skill.

For code changes, check formatting, run relevant tests and Clippy for the affected
packages, and follow applicable project acceptance checks. Match feature sets to
supported targets, including separate host and `no_std` builds where relevant.
Use Miri for relevant supported unsafe paths or model tests for concurrency when
they can answer the question. Distinguish confirmed results, pre-existing failures
and remaining gaps.
