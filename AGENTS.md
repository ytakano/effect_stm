# EffectSTM development guidelines

These instructions apply throughout the repository. Core design and implementation
are complete. There is no active implementation roadmap. Work from the current
request or issue. Archived plans preserve past decisions, measurements and
unexecuted proposals. Their checklists and prompts do not assign work.

## Before making changes

1. Use the [developer task index](docs/developer/README.md) to locate the affected
   components, callers and checks. The detailed guides are in Japanese.
2. Read the relevant [current specifications](docs/spec/README.md) and
   [invariants](docs/developer/invariants.md). Identify the behavior to preserve,
   failure cases and acceptance criteria. For an explicitly assigned milestone,
   use its merge criteria to assess completion.
3. Choose the smallest checks covering the change and its consumers using the
   [testing guide](docs/developer/testing.md).

## Language and crate boundaries

- Write each crate's `README.md` in English for readers outside the repository.
  Use absolute GitHub links there and label Japanese guides. Keep detailed
  Japanese implementation and replay instructions in the crate's `guide.md`.
- Use stable Rust, edition 2024, and rustfmt. Write all Rust comments in English,
  including rustdoc and comments in generated Rust. Keep the root lockfile in
  sync with dependency changes.
- Keep `effect-stm-core`, `effect-stm-spi`, `effect-stm-backends` and `stm-workloads`
  heap-free, `no_std` and `#![forbid(unsafe_code)]`. Preserve that prohibition
  in `effect-stm`, `effect-stm-sync` and `effect-stm-alloc`.
- Expose application APIs through `effect-stm`. Default SS-STM uses fixed
  capacity without a heap. Keep allocation, delegation and host waiting behind
  their [feature gates](docs/user/features.md). In `effect-stm-sync`, never
  spin or mask interrupts. Mutate management state via `try_with` or a guard's
  `with` so unwinding records poison.
- Keep `effect-stm-core` independent of concrete backends. Implement each
  independently selectable algorithm in `effect-stm-backends` behind `effect-stm-spi`.
- Run `effect-stm-macros` → `effect-stm-compiler` → `effect-stm-ir` on the
  build host.
  In `stm-workloads`, explicitly enable `macros` on the `stm` dependency.
- Limit `stm-reference` to a development dependency of `stm-conformance`.
  Keep the interpreter and compiler out of benchmark and port runtime graphs.
  Build the bare-metal and Awkernel ports outside the workspace.

## Transaction contracts

Only checked DSL operations belong in a replayable body. Keep I/O and arbitrary
Rust callbacks outside. Count the first begin, including a failed start. Within
a request, retry only conflicts with the same input and within the attempt bound.
Distinguish these attempts from [waiting and resubmission](docs/spec/waiting/README.md).

Use `AtomicU32` value cells and `SeqCst` for values and metadata. Check arithmetic,
capacity, indices, version bounds and other fallible conditions before the first
shared value write. Preserve consistent observations even in aborted attempts.
On failure discard pending writes and release acquired resources. Test the exact
reason, resulting shared values and immediate scratch reuse.

## Implementation and review

The lead defines scope, contracts, acceptance criteria and checks, then delegates
implementation and tests. The implementer reports changes and results. Prefer
`gpt-6.3-astra` for sub-agents with the following reasoning levels.

| Level | Work |
|---|---|
| low | Simple mechanical scripts with limited impact and verifiable output |
| medium | Ordinary Rust changes, unit tests, DSL parsing, code generation, benchmarks and analysis |
| high | Concurrency, memory ordering, commit and retry logic, independent reviews |
| xhigh | Elusive races and complex design problems |

Use at least medium for analysis scripts that affect research conclusions.

For significant changes to concurrency, commit, retry, logs or code generation,
have two high-reasoning reviewers independent of the implementer review the
same diff and specifications in parallel, one per perspective. Reviewers do
not edit files. The lead checks findings against code and tests, resolves
disagreements, assigns fixes to the implementer and requests another review
when warranted. The lead may cover both perspectives for local, low-risk
changes. If sub-agents are unavailable, the lead implements and reviews both.

- **Correctness and safety.** Check contracts, boundary values, overflow,
  panic, cleanup, test gaps, memory order, lock acquisition and release,
  opacity of aborted attempts and absence of partial writes.
- **Performance and complexity.** Compare time and space before and after.
  State relevant cell count N, log capacities R and W, workers and attempt
  bound. Separate one attempt from one request, and shared storage from
  per-worker scratch and stack. Check worst-case scans, revalidation, CAS,
  lock duration, fixed-array copies and allocations. Separate estimates from
  measurements.

Report findings by severity with location, trigger, impact and proposed fix.
Record coverage and remaining gaps even when a review finds no issue.

## Verification and maintenance

- Run checks from the root. Use `cargo +stable` and `--locked` for builds,
  tests and dependency checks. Scope formatting and Clippy to affected crates
  and retain `-- -D warnings`. Confirm selected tests actually ran.
- Reuse passing results from the implementer or CI for unchanged configurations.
  Expand checks only to resolve failures or uncertain impact. Reserve workspace
  checks and all-feature runs for explicit requests, applicable merge criteria
  or changes affecting that scope. Check affected bare-metal configurations on
  both targets listed in the testing guide.
- Run long exhaustive searches only when explicitly requested. With
  `stm-conformance/model` (including all features), normally append
  `-- --skip exhaustive_` and add `--skip explore::` when running
  [trim_history](crates/stm-conformance/trim_history.md) too.
- Follow the [documentation policy](docs/developer/documentation.md). Update
  the canonical guide, specifications, API docs and examples affected by the
  change together. Link new pages from an index. Preserve historical evidence
  and record the scope and limits of new results. Archive completed plans
  after incorporating their current contracts into the specifications.
- Before handoff, review the final diff, run only missing checks and report
  the selected checks, results and unverified scope.
