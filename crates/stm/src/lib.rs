//! Public EffectSTM API and backend-independent retry policy.

#![no_std]
#![forbid(unsafe_code)]

use core::ops::ControlFlow;

pub mod containers;
#[doc(hidden)]
pub mod dispatch;
mod pool;
pub mod segmented;
#[doc(hidden)]
pub use pool::PoolKind;
pub use pool::{Bitmap, FreeList, HierarchicalBitmap, PoolPolicy, WorkerFreeList};
#[cfg(feature = "explicit-layout")]
pub use segmented::SegmentedPool;
pub use segmented::{Indexed, PoolOwner, SegmentedError, SegmentedPolicy, SegmentedReport};

pub use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Rebase, RebaseError};

/// Low-level contracts for backends and generated code. These physical
/// reservation types never grant access to a generated application's store.
pub mod spi {
    pub use crate::pool::{Pool, Reservation, TypedArena, TypedPool};
    pub use stm_spi::*;
}

#[cfg(feature = "macros")]
#[doc(hidden)]
pub use {core as __core, stm_macros::stm_module as __stm_module};

/// Compile a module of bounded transactions and its typed store API.
///
/// Declare one `pub shared` block per module. Shared names refer to the
/// instance passed to `bind`. Each retry starts with fresh locals and the
/// original arguments. Use `read(x)`, `write(a[i], value)` or a named struct
/// field such as `read(rows[i].amount)`. Dynamic indices are checked before
/// touching an element. A failure discards the pending writes.
///
/// ```
/// use stm::{Backend, Policy, containers::Failure, stm_module};
///
/// stm_module! {
///     pub mod counter {
///         pub shared { count: u32 = 41 }
///         pub transaction increment() -> u32 {
///             let next = read(count) + 1;
///             write(count, next);
///             next
///         }
///     }
/// }
///
/// fn example<B: Backend>() -> Result<(), Failure> {
///     let db = counter::Stm::<B>::new()?;
///     let mut cx = counter::Context::<B>::new();
///     let call = counter::increment::bind(&db)?;
///     let report = call.run(&mut cx, Policy::max_attempts(3).unwrap());
///     assert_eq!(report.result?, 42);
///     assert_eq!(db.into_values().count, 42);
///     Ok(())
/// }
/// ```
///
/// Use `Stm::with_initial(Initial { ... })` to supply values once at runtime.
/// Only fully initialized declarations generate `new` and `Initial::default`.
/// Containers start empty. `Queue<T, N>`, `Deque<T, N>`, `List<T, N>`,
/// `Map<K, V, N>` and `Set<K, N>` hold at most N entries each. Adding
/// `#[growable(initial = I)]` selects segmented storage and requires a host
/// factory and a byte budget. Only the host can publish more segments.
/// `into_values` consumes the store and provides ordered container iterators.
///
/// `Context<B>` reserves the maximum read and write bounds of the module.
/// Each transaction exposes `READ_BOUND`, `WRITE_BOUND`, `TEMP_WORDS`,
/// `PROGRAM_HASH` and the per-attempt instruction budget `K`. The result is
/// a [container report](containers::Report). Execution retries conflicts
/// only. Other STM faults are retained in [`containers::Failure::Stm`].
///
/// # Values and control flow
///
/// Inputs and results can be `bool`, signed and unsigned 8-, 16-, 32- and
/// 64-bit integers, `f32`, `f64` or module-local structs such as
/// `pub struct Update { next: u32, enabled: bool }`. The macro generates a
/// public Copy type for these value records. Construct it by naming every
/// field exactly once. Expressions run in source order. Access a field with
/// `x.next`. Booleans support `true`, `false`, `!` and `==`.
///
/// Enums such as `pub enum Reply { Granted { remaining: u32 }, Full }` can
/// be passed and returned by value. Use qualified variant names and a block
/// per arm, as in `match x { Reply::Granted { remaining: n } => { n },
/// Reply::Full => { 0 } }`. Bind every payload field once. The subject runs
/// once and only the selected block executes. All variants must be covered
/// exactly once. Only values with the same public type can join. An early
/// return exits the innermost helper or transaction.
///
/// The DSL supports immutable
/// `let` bindings, `if` without `else`, `return` or a final expression, checked
/// `+`, `-`, `*`, `/`, `%`, shifts, bitwise `&`, `^`, `|`, unary `!` (also on
/// booleans), comparisons, and the built-ins `read`, `write`, `abort(code)`,
/// `check(condition)` and `retry()`. A false check or `retry()` raises
/// [`Fault::WouldBlock`]. Arbitrary Rust calls, macros,
/// external state and unbounded loops are forbidden.
///
/// Unsuffixed integer literals are `u32`. Use suffixes for other widths and
/// signed values, including `-2147483648i32`. Arithmetic and comparisons
/// require matching types. Use `cast::<i64>(x)` for a checked integer conversion.
/// Integer negation requires a signed type. Shifts take a `u32` count and
/// discard displaced bits. Signed right shifts extend the sign bit.
/// Out-of-range conversions, integer overflow, integer division or remainder by
/// zero, signed minimum divided by or reduced modulo -1, and shifts by the
/// operand width or more raise [`Fault::Arithmetic`]. Only executed
/// operations can fail.
///
/// Floating-point literals require a suffix, as in `1f32` or `2e-3f64`.
/// Same-width `+`, `-`, `*` and `/` follow IEEE 754, including division by
/// zero. Each operation rounds to its declared width and replaces a NaN
/// result with `0x7fc0_0000` or `0x7ff8_0000_0000_0000`. Unary minus only
/// flips the sign bit. Copies and storage preserve all bits. Both zeros
/// compare equal. With a NaN operand only `!=` is true. Records and enums
/// containing floats support equality and inequality only. Map and set keys
/// must have a total order, so they cannot contain floats.
///
/// # Explicit layouts
///
/// With the additional `explicit-layout` feature a separate module may use
/// `pub layout` or `pub store` and the handle-based DSL. The remaining notes
/// apply to these low-level declarations. Every handle needs an element type.
/// Construct a store via `Stm::<B>::with_layout`. For a single region of
/// `u32` values use `Layout::fixed([1, 2])` and `db.values()`. For named
/// regions declare e.g. `pub layout Accounts { rows: Fixed<2, Account> }`
/// and pass `Accounts { rows: [first, second] }`. Fixed elements may be
/// integers, floats, booleans, records or enums without references. Use
/// `db.rows().at(i)?`, `db.rows().array()` and `db.rows().slice::<L>(start)?`
/// for an element, the whole region and a nonempty subarray. These logical
/// indices never grant access to individual words of multiword values.
/// The consuming `into_values` returns the typed values without pool metadata.
/// In `read(a[i])`, `write(a[i], x)` or `same_slot`,
/// the index is checked against the array length on each attempt. A write
/// resolves its destination before evaluating the value. Overlapping handles
/// use the same log entry for the same absolute slot.
///
/// A `for i in 0..B` loop with literal bound 1 through 32 normally unrolls.
/// A single `let mut` immediately before the loop may carry a value across
/// iterations. Assign it once at the end of the body. After the loop it
/// becomes immutable.
///
/// In handle-based transactions outside `pub store`, a `u32` carry also
/// supports bounds up to 32,768 and `for i in 0..bounded(n, MAX)`. The
/// latter checks the current `u32` count once on entry. Zero iterations
/// preserve the initial value. Counts above the literal maximum raise
/// [`Fault::OutOfBounds`]. These loops may nest once, each with its own
/// carry. An `if condition { break; }` keeps the current carry and pending
/// writes, then resumes after the innermost loop.
///
/// Retained loops allow local integer operations, straight-line pure
/// `u32` helpers and reads and writes of `Var<u32>` or `Array<L, u32>`.
/// The compiler also tries this form once if unrolling a short transaction
/// loop would exceed the static instruction or register limit. The index,
/// carry and reusable temporaries have fixed storage. Arithmetic, comparisons,
/// address resolution, accesses, dynamic bound checks and break tests each
/// cost one instruction. Use [`Policy::with_instruction_budget`] to cover
/// the generated `K`, which may exceed the default budget of 256.
///
/// An `Arena<L, u32>` region has a root and `L` scalar nodes. Arenas,
/// pools and segmented pools also accept `f32` and `f64` nodes.
/// Use `a.root` and `a[p]` as locations. References
/// from `node(a, i)` (zero-based), `null(a)` and reads of the root or
/// reference fields are local to the attempt and the arena argument.
/// Compare them with `is_null(p)` or `same_ref(p, q)`. Invalid indices
/// and null dereferences give [`Error::OutOfBounds`]. Detaching a node
/// leaves it allocated.
///
/// To store records, declare a module-local type such as
/// `pub struct Node { item: Reading, next: Ref<Node> }` and use
/// `nodes: Arena<L, Node>` in a named layout. Supply
/// `ArenaInit { root: Some(0), nodes: [first, second] }` for two nodes.
/// A record with references has a generated `NodeInit` initializer.
/// Roots and links are checked zero-based indices of type `Option<u32>`.
/// Obtain the handle with `db.nodes()`.
/// Each node stores its fields in declaration order. Use `read(a[p])` for
/// a whole node or select a field such as `a[p].item.id` or `a[p].next`.
/// Both forms work as write destinations. A whole write resolves the
/// destination before evaluating the source and logs each cell in order.
/// A failed attempt publishes none of these writes. The reservation is
/// exclusive with a pool, and ordinary handles must lie outside its range.
///
/// In records, `Ref<Node>`, `bool` and integers up to 32 bits occupy one cell
/// each. Unused upper bits must be zero, even for negative values.
/// An `f32` occupies one cell. A `u64`, `i64` or `f64` occupies two
/// consecutive cells, low word first. Signed integers use two's complement.
/// All selected cells are read before
/// checking upper bits and booleans (0 or 1) and reconstructing values.
/// Reference fields belong to the same region as their containing node.
/// References cannot cross the transaction boundary.
///
/// Declare e.g. `pub layout List { nodes: Pool<4, Node, FreeList> }`.
/// Initialize this pool-only store with `List::empty()`. Obtain a handle
/// with `db.nodes()` or `db.pool_for_worker(worker_id)`.
/// The pool has both `root` and `tail`. Use `alloc(p)` to obtain a fresh,
/// zeroed node, and `free(p, q)` after unlinking it. Allocation in a full
/// pool gives [`Error::WouldBlock`]. An invalid or stale reference gives
/// [`Error::InvalidRef`]. Generations never wrap. All pool changes commit
/// or roll back with the enclosing transaction. A store reserves one pool.
/// Multiple scalar pool arguments in one call must have the same shape and
/// refer to that reservation. The DSL still distinguishes their references.
///
/// Use `Pool<L, Node>` for a module-local node record.
/// The transaction argument omits the layout's management policy. A typed
/// reservation takes one handle argument. Records and fields support the
/// same operations as in a typed arena. Allocation clears every payload
/// cell, including the last one used by list policies while the node is
/// free. A write checks the original destination generation both before
/// and after evaluating and encoding the source. Reuse of the same number on the
/// right-hand side therefore causes [`Error::InvalidRef`].
///
/// All other handles must be disjoint from the reservation. `bind` infers the
/// reservation type from the store and verifies ownership. For a pool
/// transaction, use `Bounds::<M>` for the chosen policy. The features
/// `free-list`, `bitmap`, `hierarchical-bitmap` and `worker-free-list` select
/// generated implementations. With no explicit selection, fixed pools get
/// all four policies and segmented pools get only [`FreeList`]. The extra
/// `indexed` feature selects [`Indexed`] for segmented pools only. Selecting
/// it alone leaves the default fixed pool policies in place. Only selected
/// policies get a specialized `run` and `Bounds`. Marker types remain
/// available regardless of feature selection. Pool transactions also
/// expose unqualified constants when a single policy is selected.
/// Cargo unifies features requested by dependencies. Other users of the
/// same package in your dependency graph can therefore change the selected
/// set. Enable every policy you use explicitly and prefer `Bounds::<M>`
/// even when building with only one policy.
///
/// For a `SegmentedPool` declare `nodes: SegmentedPool<S, L, Node, FreeList>`
/// in a layout and `SegmentedPool<S, L, Node>` in the transaction.
/// Pass `stm_host::segmented(layout)` to `with_layout`. Bind `db.nodes()`
/// or `db.pool_for_worker(worker_id)` before calling `run`. Only
/// `stm_host::run_with_growth` can request automatic additions.
/// The returned [`SegmentedReport`] distinguishes an initial free-count
/// shortage from an explicit retry. Unqualified bounds use FreeList if
/// selected, otherwise the first selected segmented policy.
///
/// For [`WorkerFreeList<S>`](WorkerFreeList), generated code defaults to
/// `S = min(capacity, 4)` per pool shape, counting all segments. To fix the count for the whole module,
/// place e.g. `#[worker_lists(3)]` immediately before `pub mod` inside
/// `stm_module!`. This requires every pool to have at least three nodes.
/// Bind the logical worker number once. Retries search the lists anew
/// starting at `worker_id % S`. A freed node returns to its original list.
///
/// Private `fn` definitions use the same argument and result types. Calls
/// evaluate arguments once from left to right. Retained loops call verified
/// integer helpers directly, charging only the operations in their bodies.
/// Other calls inline the helper body.
/// A helper return resumes the caller. Faults terminate the entire attempt.
/// Cycles are forbidden even in unused definitions. Each inlined entry and
/// return costs one instruction, and each entry reserves the result width.
/// Programs allow 256 static instructions, 64 work slots, 32 cell inputs
/// and a total value input width of 16. A scalar occupies one component.
/// A struct occupies one component per field, up to 16. An enum has at
/// most 16 variants and uses one tag plus its largest payload, up to 16
/// components in total. Constructing or copying an enum costs one
/// instruction, as does each match and each executed arm yield.
///
/// Each transaction's `bind` checks handle ownership and fixes the inputs.
/// `Call::run` retries only conflicts and returns a [`Report`] after cleanup.
/// `K` bounds instructions per attempt. `READ_BOUND` and `WRITE_BOUND` bound
/// distinct shared cells read and written. `PROGRAM_HASH` identifies the
/// normalized program for comparison with host-side builds.
#[cfg(feature = "macros")]
#[macro_export]
macro_rules! stm_module {
    ($($input:tt)*) => {
        // Preserve the runtime's identity even if its dependency is renamed.
        $crate::__stm_module! { $crate $($input)* }
    };
}

/// A rejected input or the terminal failure of a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidMaxAttempts,
    ForeignStore,
    OutOfBounds,
    RetryLimit {
        last: ConflictReason,
    },
    Aborted(u32),
    WouldBlock,
    ReadFull,
    WriteFull,
    Arithmetic,
    Budget,
    VersionExhausted,
    /// No fresh writer ID remains for this scratch. Rebase cannot restore IDs.
    WriterIdExhausted,
    InvalidRef,
    GenerationExhausted,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::InvalidMaxAttempts => "the attempt limit must be positive",
            Self::ForeignStore => "the transaction or handle belongs to another store",
            Self::OutOfBounds => "the index is outside the store",
            Self::RetryLimit { last } => return write!(f, "retry limit reached at {last:?}"),
            Self::Aborted(code) => return write!(f, "transaction aborted with code {code}"),
            Self::WouldBlock => "the transaction would block",
            Self::ReadFull => "the read log is full",
            Self::WriteFull => "the write log is full",
            Self::Arithmetic => "transaction arithmetic failed",
            Self::Budget => "the instruction budget is exhausted",
            Self::VersionExhausted => "no fresh version remains",
            Self::WriterIdExhausted => "no fresh writer ID remains",
            Self::InvalidRef => "invalid pool reference",
            Self::GenerationExhausted => "no fresh generation remains",
        })
    }
}

impl core::error::Error for Error {}

/// Outcome of a bound request. Only a successful commit yields a value.
#[must_use = "check the report's result to determine whether the transaction committed"]
#[derive(Debug, Eq, PartialEq)]
pub struct Report<T> {
    pub result: Result<T, Error>,
    /// All calls to `begin`, including failed starts.
    pub attempts: u32,
    /// All conflicts, including the one that exhausted the attempt limit.
    pub conflicts: u32,
}

impl<T> Report<T> {
    /// Transform a committed value without changing failure or attempt accounting.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Report<U> {
        Report {
            result: self.result.map(f),
            attempts: self.attempts,
            conflicts: self.conflicts,
        }
    }
}

/// Independent limits on calls to `begin` and instructions per attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Policy {
    max_attempts: u32,
    instruction_budget: u32,
}

impl Policy {
    pub(crate) const DEFAULT_BUDGET: u32 = 256;

    /// The limit includes the initial attempt and must be positive.
    /// Each attempt starts with a budget of 256 TIR instructions.
    pub const fn max_attempts(limit: u32) -> Result<Self, Error> {
        if limit == 0 {
            return Err(Error::InvalidMaxAttempts);
        }
        Ok(Self {
            max_attempts: limit,
            instruction_budget: Self::DEFAULT_BUDGET,
        })
    }

    /// A zero budget prevents even the first instruction from executing.
    #[must_use]
    pub const fn with_instruction_budget(mut self, budget: u32) -> Self {
        self.instruction_budget = budget;
        self
    }

    /// Generated code can omit charging if this covers its longest TIR path.
    pub const fn instruction_budget(self) -> u32 {
        self.instruction_budget
    }

    /// Starts accounting for a bound request before the first `begin`.
    pub const fn start(self) -> AttemptState {
        AttemptState {
            policy: self,
            conflicts: 0,
            remaining: self.instruction_budget,
        }
    }
}

/// Worker-local accounting for the private loop in a generated module.
#[derive(Debug)]
pub struct AttemptState {
    policy: Policy,
    conflicts: u32,
    remaining: u32,
}

impl AttemptState {
    /// Previous attempts that ended in conflict in the current request.
    #[inline]
    pub const fn prior_conflicts(&self) -> u32 {
        self.conflicts
    }

    /// Charge before each TIR instruction, including branches, exits and
    /// fallible operations. On failure abort without executing the instruction.
    #[inline]
    pub fn charge(&mut self) -> Result<(), Fault> {
        self.remaining = self.remaining.checked_sub(1).ok_or(Fault::Budget)?;
        Ok(())
    }

    /// Record one failed start, aborted body or commit outcome after cleanup.
    /// Pass `Ok` only after commit. On `Continue`, reuse the bound input with
    /// fresh locals, logs and the returned state's full instruction budget.
    #[inline]
    pub fn finish<T>(self, outcome: Result<T, Fault>) -> ControlFlow<Report<T>, Self> {
        self.finish_with(outcome, |_, _| {})
    }

    /// Like [`Self::finish`], with a backend delay only on an eligible retry.
    #[inline]
    pub fn finish_with_backoff<B: Backend, T>(
        self,
        outcome: Result<T, Fault>,
    ) -> ControlFlow<Report<T>, Self> {
        self.finish_with(outcome, B::retry_backoff)
    }

    /// Record each eligible attempt after cleanup, then delay only on retry.
    #[inline]
    pub fn finish_with_backoff_in<B: Backend, T, const R: usize, const W: usize>(
        self,
        outcome: Result<T, Fault>,
        scratch: &mut B::Scratch<R, W>,
    ) -> ControlFlow<Report<T>, Self> {
        B::record_attempt(
            scratch,
            outcome.as_ref().map(|_| ()).map_err(|&fault| fault),
        );
        self.finish_with(outcome, |reason, conflicts| {
            B::retry_backoff_with_scratch(scratch, reason, conflicts);
        })
    }

    #[inline]
    fn finish_with<T>(
        mut self,
        outcome: Result<T, Fault>,
        on_retry: impl FnOnce(ConflictReason, u32),
    ) -> ControlFlow<Report<T>, Self> {
        // All prior attempts conflicted. Continue requires conflicts < limit,
        // so counting this attempt is safe even for a limit of u32::MAX.
        let attempts = self.conflicts + 1;
        let result = match outcome {
            Ok(value) => Ok(value),
            Err(fault) => Err(match fault {
                Fault::Conflict(last) => {
                    self.conflicts = attempts;
                    if attempts < self.policy.max_attempts {
                        self.remaining = self.policy.instruction_budget;
                        on_retry(last, attempts);
                        return ControlFlow::Continue(self);
                    }
                    Error::RetryLimit { last }
                }
                Fault::Aborted(code) => Error::Aborted(code),
                Fault::WouldBlock => Error::WouldBlock,
                Fault::ReadFull => Error::ReadFull,
                Fault::WriteFull => Error::WriteFull,
                Fault::Arithmetic => Error::Arithmetic,
                Fault::Budget => Error::Budget,
                Fault::VersionExhausted => Error::VersionExhausted,
                Fault::WriterIdExhausted => Error::WriterIdExhausted,
                Fault::InvalidRef => Error::InvalidRef,
                Fault::GenerationExhausted => Error::GenerationExhausted,
                Fault::OutOfBounds => Error::OutOfBounds,
            }),
        };
        ControlFlow::Break(Report {
            result,
            attempts,
            conflicts: self.conflicts,
        })
    }
}

#[cfg(test)]
mod tests;
