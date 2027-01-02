# effect-stm-sync

This heap-free `no_std` crate provides mutual exclusion for EffectSTM
management operations.
It has no default features. Sharing a `TryMutex<T>` across threads requires
`T: Send + Sync`.

- `try_lock()` makes one acquisition attempt. If a guard is outstanding, even
  on the calling thread, it returns `TryLockError::WouldBlock`. Dropping the
  guard on the acquiring thread releases the lock.
- `try_with(f)` calls `f(&mut T)` exactly once if it acquires the lock. If you
  already hold the guard, use `guard.with(f)`. Both methods poison the mutex
  before unlocking if a panic unwinds out of `f`. Returning `Err` normally
  leaves the mutex unpoisoned.
- With the `std` feature, dropping the guard during a panic that started after
  acquisition also poisons the mutex. Without `std`, direct access through a
  guard cannot detect a panic. Use `try_with` or `with` for updates. Poisoning
  does not roll back interrupted changes.
- Once the poisoned mutex is unlocked, `try_lock`, `try_with`, `get_mut` and
  `into_inner` deny access with `TryLockError::Poisoned`. Even on failure,
  `into_inner` drops the value. The `test-hooks` feature exposes `inspect` so
  tests can examine the value without clearing the poison flag.

The mutex uses `try_borrow_mut` from `atomic_refcell 0.1.14`. Acquisition takes
one pointer-width compare-and-swap (`Acquire` on success), and release takes
one `Release` store. The poison flag uses `SeqCst`. Synchronization takes O(1)
time and O(1) space beyond the protected value, excluding the caller's work
and retries.

[EffectSTM repository](https://github.com/ytakano/effect_stm) · Licensed under [MIT](https://github.com/ytakano/effect_stm/blob/main/LICENSE-MIT) or [Apache 2.0](https://github.com/ytakano/effect_stm/blob/main/LICENSE-APACHE), at your option.
