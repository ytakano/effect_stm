---
name: weak-memory-method-selection
description: Use when verifying the safety of concurrent code under weak memory models. Choose a method to investigate atomic memory orderings and fences, and assess how far counterexamples or bounded search results apply to the implementation.
---

# Choosing a method for weak memory verification

## Define the verification question

- State the safety property and describe a concrete observation that would violate it. Use execution histories when intermediate observations matter.
- Identify the initial state, assumptions about callers, and bounds on workers, shared memory locations, operations, and retries.
- Identify the reference memory model and its version. Specify whether the question concerns language semantics, kernel synchronization rules, or CPU instructions. To apply a result for a particular instruction sequence to source code, explain how it relates to the sequences the compiler may generate.

## Choose a method that fits the question

| Verification goal | Candidate method | What to check |
|---|---|---|
| Examine the ordering of data publication and reads or the effect of fences | Small litmus tests with a tool such as herd7 | Whether the specified model permits the observation of interest |
| Explore bounded executions with branches and compare-and-swap (CAS) operations | Model checking with GenMC or Dartagnan | Input language, memory model, and loop unrolling bounds |
| Find counterexamples in concurrent Rust code | Exploration with Loom | Semantics of the substitute synchronization primitives and behaviors the search may miss |
| Determine whether a specific history is allowed | Constraint solving with an SMT solver such as Z3 | Which write each read observes, the modification order at each location, and the rules governing synchronization |
| Establish a property for arbitrary inputs or iteration counts | An inductive invariant, optionally checked with a proof assistant | Whether the invariant holds initially, survives every transition, and implies the property |

Check which model and operations each candidate tool supports in the version and configuration you plan to use.
For a handwritten transition system or set of constraints, explain how it encodes each rule of the reference model.
If the user asks only for method selection, recommend a method, explain the choice, and state its scope and limitations.

## Map the implementation to the model

- Map each model event to its source location, shared memory location, access width, operation, and memory ordering. Distinguish CAS success and failure orderings and account for spurious failure of weak CAS.
- Explain how omitted paths, fixed values, added synchronization, and search bounds affect observable behavior. Check whether replacing non-atomic accesses or merging accesses of different widths could hide the race under investigation.
- **To establish safety**, show that every possible implementation violation within scope would also appear as a violation in the model. A sequentially consistent search alone cannot cover the additional executions that weaker orderings allow.
- **To establish a violation**, provide one concrete history. Map its operations back to the implementation, check the initial state and bounds, and verify that the reference model permits the combination of reads-from and ordering relations.

## Evaluate the results

- Start with a small configuration and check that the search reaches the relevant branches and satisfies the preconditions of the assertions. When useful, test the checker's ability to detect violations with a known invalid history or an example with weaker synchronization.
- When expanding the search, vary one parameter at a time, such as the worker count or iteration bound. Track how the state count, runtime, and memory use grow.
- Check the output for search completion, effective bounds, and any cutoffs. Cover unexplored paths with a separate argument or mark them as unverified. Failure to find a counterexample alone does not establish safety.
- Record the assumptions behind the conclusion and the model, tool versions, settings, and commands needed to reproduce the results. If different interpretations of the specification change the conclusion, report the results for each interpretation separately.

## Apply the method to EffectSTM

See [Section 6.3 of the implementation plan](../../../plan/rust_stm_implementation_plan.md#63-opacityと弱メモリの検証) and [Checking and replaying concurrent executions](../../../crates/stm-conformance/README.md).

- For the initial implementation, use `SeqCst` for shared values and metadata. Base the verdict on a bounded, sequentially consistent search that exercises the implementation's read and commit paths.
- To check opacity, verify that every finite prefix of the history, including aborted and in-progress attempts, admits a legal sequential history that respects real-time order. Distinguish speculative internal reads from values returned to the program.
- Use Loom as a supplementary check. Pin its version and check how it handles `SeqCst` and which load-buffering executions it can explore.
- Preserve the `SeqCst` baseline and treat weaker orderings as a separate experiment. For each change, document the required ordering relations, provide a small model, and include a table mapping the model to the implementation.
