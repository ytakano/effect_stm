//! Compatibility, physical layout, allocator, and typed reference fixtures.
#[path = "transactions.rs"]
mod transactions;
pub use transactions::bank;

#[path = "bits.rs"]
mod bit_transactions;
pub use bit_transactions::bits;

#[path = "ring.rs"]
mod ring_transactions;
pub use ring_transactions::ring;

#[path = "loops.rs"]
mod loop_transactions;
pub use loop_transactions::loops;

#[path = "nodes.rs"]
mod node_transactions;
pub use node_transactions::nodes;

#[path = "pools.rs"]
mod pool_transactions;
pub use pool_transactions::pools;

#[path = "structures.rs"]
mod structure_transactions;
/// Bounded stack, queue, list and search tree operations. Use a separate
/// empty pool for each structure and keep its operation pair fixed.
/// The list searches up to three nodes. The tree permits only a root and
/// two leaves. Continuing a search or insertion past these limits returns
/// `Error::Aborted(3)`.
pub use structure_transactions::structures;

#[path = "layout.rs"]
mod layout_transactions;
pub use layout_transactions::layout;

#[path = "words.rs"]
mod word_transactions;
pub use word_transactions::words;

#[path = "values.rs"]
mod value_transactions;
pub use value_transactions::values;

#[path = "quota.rs"]
mod quota_transactions;
pub use quota_transactions::quota;

#[path = "integers.rs"]
mod integer_transactions;
pub use integer_transactions::integers;

#[path = "readings.rs"]
mod reading_transactions;
pub use reading_transactions::readings;

#[path = "chains.rs"]
mod chain_transactions;
/// A four-record list, a tree with a root and two leaves, and single-slot
/// transactions for generation checks. List erasure examines up to three
/// records. Tree operations compare IDs and move whole readings.
/// Use a separate store for each pool shape.
pub use chain_transactions::chains;

#[path = "samples.rs"]
mod sample_transactions;
/// Mixed-width samples, single-slot generation checks and a two-packet stack.
/// Use a separate store for each arena or pool shape.
pub use sample_transactions::samples;

#[path = "fixedlist.rs"]
mod fixedlist_transactions;
/// Fixed two-node FreeList counterpart of the segmented list.
pub use fixedlist_transactions::fixedlist;

#[path = "seglist.rs"]
mod seglist_transactions;
/// Two one-node segments. The sum operation checks that each record
/// stores two copies of the same value before adding the two records.
pub use seglist_transactions::seglist;

#[path = "dispatch.rs"]
mod dispatch_transactions;
pub use dispatch_transactions::dispatch;
#[path = "dictionary.rs"]
mod dictionary_transactions;
pub use dictionary_transactions::dictionary;

#[path = "named_references.rs"]
mod named_reference_transactions;
pub use named_reference_transactions::named_references;

#[path = "states.rs"]
mod state_transactions;
pub use state_transactions::states;

mod batch_transactions {
    use stm::stm_module as batch_module;
    include!("batch.rs");
}
/// Read 4, 8 or 16 distinct counters, then update none, the first or all.
/// The 16-counter single-update variants also vary the local computation.
pub use batch_transactions::batch;

#[path = "long.rs"]
mod long_transactions;
/// Checked iteration, shared accesses and nested loops.
pub use long_transactions::long;

#[path = "pool_eval.rs"]
mod pool_eval_transactions;
/// Seven private stack heads sharing one segmented allocator.
pub use pool_eval_transactions::pool_eval;

#[path = "vacation.rs"]
mod vacation_transactions;
/// One outstanding bundle per customer. The caller supplies the same
/// three inventory cells on cancellation as on the matching reservation.
pub use vacation_transactions::vacation;
