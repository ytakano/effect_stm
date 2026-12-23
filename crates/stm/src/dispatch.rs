//! Backend-independent bridge between generated fixed-store calls and host
//! schedulers. The store borrow travels with the request. No host runtime or
//! allocation is required to use the generated code on a bare-metal target.

use crate::{Backend, Error, Policy, Report};

/// Each physical word access in eligible generated calls costs at least one
/// instruction, including expanded typed accesses and retained loop steps.
/// A large loop elsewhere in the module must not inflate every worker's stack
/// beyond what a default-budget attempt could actually reach.
pub const fn capacity(bound: usize) -> usize {
    let budget = Policy::DEFAULT_BUDGET as usize;
    if bound < budget { bound } else { budget }
}

/// A module's dispatch table, implemented on a borrowed generated store.
pub trait Store<B: Backend>: Sync {
    type Context: Send;
    type Request: Copy + Send;
    type Reply: Copy + Send;

    fn key_count(&self) -> usize;
    fn context(&self) -> Self::Context;
    fn conflict_slot(cx: &Self::Context) -> Option<usize>;
    /// Run an immutable packet with the scheduler's default instruction budget.
    /// Reject a packet from another store before starting any attempt.
    fn run(
        &self,
        cx: &mut Self::Context,
        request: Self::Request,
        policy: Policy,
    ) -> Report<Self::Reply>;
}

/// Conversion between a typed call and the module's common mailbox types.
pub trait BoundCall<B: Backend, S: Store<B>> {
    type Output;

    /// Reject calls bound to a different store before entering the scheduler.
    fn prepare(self, store: &S) -> Result<Prepared<S::Request>, Error>;
    /// Decode only the reply corresponding to this call, after commit.
    fn decode(output: S::Reply) -> Self::Output;
}

/// The immutable input and its scheduling hints. Unused keys are out of range.
/// These lane indices cannot construct handles or authorize a cell access.
#[derive(Clone, Copy)]
pub struct Prepared<R> {
    pub request: R,
    pub write_bound: u32,
    pub keys: [usize; 3],
}

impl<R> Prepared<R> {
    /// The compiler supplies direct write destinations in reverse instruction
    /// order. Keep the last three distinct slots in order of last occurrence.
    /// This includes all three inventory cells after a private customer update.
    pub fn new(request: R, write_bound: u32, slots: &[usize]) -> Self {
        let mut keys = [usize::MAX; 3];
        let mut count = 0;
        if write_bound != 0 {
            for &slot in slots {
                if !keys.contains(&slot) {
                    keys[count] = slot;
                    count += 1;
                    if count == keys.len() {
                        break;
                    }
                }
            }
            keys[..count].reverse();
        }
        Self {
            request,
            write_bound,
            keys,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_preserve_last_occurrence_order_across_aliases() {
        let keys = |bound, slots: &[usize]| Prepared::new((), bound, slots).keys;
        assert_eq!(keys(4, &[7, 6, 5, 4]), [5, 6, 7]);
        assert_eq!(keys(4, &[7, 6, 7, 4]), [4, 6, 7]);
        assert_eq!(keys(2, &[0, 0]), [0, usize::MAX, usize::MAX]);
        assert_eq!(keys(1, &[]), [usize::MAX; 3]);
        assert_eq!(keys(0, &[1]), [usize::MAX; 3]);
    }
}
