//! Allocation-free, single-attempt locking for EffectSTM management operations.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(any(feature = "std", test))]
extern crate std;

use atomic_refcell::{AtomicRefCell, AtomicRefMut};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// Failure to obtain exclusive access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TryLockError {
    /// A guard is still outstanding.
    WouldBlock,
    /// An operation unwound and may have left the value inconsistent.
    Poisoned,
}

/// A non-blocking mutex. Sharing it across threads requires `T: Send + Sync`.
///
/// Use [`Self::try_with`] for unwind poisoning even without the `std` feature.
pub struct TryMutex<T> {
    value: AtomicRefCell<T>,
    poisoned: AtomicBool,
}

impl<T> TryMutex<T> {
    /// Creates an unlocked mutex.
    pub const fn new(value: T) -> Self {
        Self {
            value: AtomicRefCell::new(value),
            poisoned: AtomicBool::new(false),
        }
    }

    /// Returns a snapshot of the poison flag. A false result may become stale.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned.load(SeqCst)
    }

    /// Makes one acquisition attempt, including for a recursive call.
    pub fn try_lock(&self) -> Result<TryMutexGuard<'_, T>, TryLockError> {
        let value = self
            .value
            .try_borrow_mut()
            .map_err(|_| TryLockError::WouldBlock)?;
        // Check under the borrow so a previous owner cannot poison between
        // this check and the acquisition.
        if self.is_poisoned() {
            return Err(TryLockError::Poisoned);
        }
        Ok(TryMutexGuard {
            value,
            poisoned: &self.poisoned,
            #[cfg(feature = "std")]
            already_panicking: std::thread::panicking(),
            thread_bound: PhantomData,
        })
    }

    /// Calls `f` once on success. Unwinding out of `f` poisons before unlocking.
    pub fn try_with<R>(&self, f: impl FnOnce(&mut T) -> R) -> Result<R, TryLockError> {
        Ok(self.try_lock()?.with(f))
    }

    /// Accesses the value exclusively unless poisoned or a guard was forgotten.
    pub fn get_mut(&mut self) -> Result<&mut T, TryLockError> {
        // AtomicRefCell::get_mut and into_inner assert that no borrow leaked.
        drop(self.try_lock()?);
        Ok(self.value.get_mut())
    }

    /// Consumes the mutex. On failure the protected value is dropped.
    pub fn into_inner(self) -> Result<T, TryLockError> {
        drop(self.try_lock()?);
        Ok(self.value.into_inner())
    }

    /// Inspects even a poisoned value under exclusive access in tests.
    #[doc(hidden)]
    #[cfg(feature = "test-hooks")]
    pub fn inspect<R>(&self, f: impl FnOnce(&T) -> R) -> Result<R, TryLockError> {
        let value = self
            .value
            .try_borrow_mut()
            .map_err(|_| TryLockError::WouldBlock)?;
        Ok(f(&value))
    }
}

/// Releases the mutex on drop. With `std`, dropping during a new panic also
/// poisons the mutex. Without `std`, use [`Self::with`] for unwind detection.
///
/// ```compile_fail
/// use effect_stm_sync::TryMutexGuard;
/// fn require_send<T: Send>() {}
/// require_send::<TryMutexGuard<'static, u32>>();
/// ```
#[must_use = "dropping the guard immediately releases the mutex"]
#[derive(Debug)]
pub struct TryMutexGuard<'a, T> {
    value: AtomicRefMut<'a, T>,
    poisoned: &'a AtomicBool,
    #[cfg(feature = "std")]
    already_panicking: bool,
    // Panic detection must run on the acquiring thread.
    thread_bound: PhantomData<*mut ()>,
}

impl<T> TryMutexGuard<'_, T> {
    /// Poisons on unwind, even if the caller catches the panic before dropping
    /// this guard. Returning an error normally does not poison.
    pub fn with<R>(&mut self, f: impl FnOnce(&mut T) -> R) -> R {
        struct PoisonOnUnwind<'a>(&'a AtomicBool);

        impl Drop for PoisonOnUnwind<'_> {
            fn drop(&mut self) {
                self.0.store(true, SeqCst);
            }
        }

        let on_unwind = PoisonOnUnwind(self.poisoned);
        let result = f(&mut self.value);
        core::mem::forget(on_unwind);
        result
    }
}

#[cfg(feature = "std")]
impl<T> Drop for TryMutexGuard<'_, T> {
    fn drop(&mut self) {
        // The exclusive borrow is released after this destructor returns.
        if !self.already_panicking && std::thread::panicking() {
            self.poisoned.store(true, SeqCst);
        }
    }
}

impl<T> Deref for TryMutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for TryMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

#[cfg(test)]
mod tests;
