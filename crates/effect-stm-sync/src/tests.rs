use super::{TryLockError::*, TryMutex};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::thread;

#[test]
fn contention_skips_the_operation_and_drop_publishes_updates() {
    static STATE: TryMutex<u32> = TryMutex::new(0);
    let mut guard = STATE.try_lock().unwrap();
    *guard = 11;
    assert_eq!(STATE.try_lock().unwrap_err(), WouldBlock);
    thread::scope(|s| {
        s.spawn(|| assert_eq!(STATE.try_with(|_| panic!("busy")), Err(WouldBlock)));
    });
    assert_eq!(*guard, 11);
    drop(guard);
    thread::spawn(|| {
        assert_eq!(
            STATE.try_with(|value| {
                assert_eq!(*value, 11);
                *value += 1;
                Err::<(), _>("ordinary error")
            }),
            Ok(Err("ordinary error"))
        );
    })
    .join()
    .unwrap();
    assert_eq!(*STATE.try_lock().unwrap(), 12);
}

#[test]
fn exclusive_access_checks_forgotten_guards() {
    let mut lock = TryMutex::new(1);
    *lock.get_mut().unwrap() += 1;
    assert_eq!(lock.into_inner(), Ok(2));

    let mut lock = TryMutex::new(1);
    core::mem::forget(lock.try_lock().unwrap());
    assert_eq!(lock.get_mut(), Err(WouldBlock));
    assert_eq!(lock.into_inner(), Err(WouldBlock));
}

#[test]
fn unwinding_out_of_try_with_releases_and_permanently_poisons() {
    let mut lock = TryMutex::new(1);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        lock.try_with(|value| {
            *value = 2;
            panic!("interrupted");
        })
    }));
    assert!(panic.is_err());
    assert!(lock.is_poisoned());
    assert_eq!(lock.try_lock().unwrap_err(), Poisoned);
    assert_eq!(lock.try_with(|_| panic!("poisoned")), Err(Poisoned));
    #[cfg(feature = "test-hooks")]
    assert_eq!(lock.inspect(|v| *v), Ok(2));
    assert_eq!(lock.get_mut(), Err(Poisoned));
    assert_eq!(lock.into_inner(), Err(Poisoned));
}

#[test]
fn scoped_poison_is_recorded_even_if_the_guard_survives_the_panic() {
    let lock = TryMutex::new(1);
    let mut guard = lock.try_lock().unwrap();
    let panic = catch_unwind(AssertUnwindSafe(|| {
        guard.with(|_| panic!("interrupted"));
    }));
    assert!(panic.is_err());
    assert!(lock.is_poisoned());
    #[cfg(feature = "test-hooks")]
    assert_eq!(lock.inspect(|_| panic!("busy")), Err(WouldBlock));
    drop(guard);
    assert_eq!(lock.try_lock().unwrap_err(), Poisoned);
}

#[cfg(feature = "std")]
#[test]
fn unwinding_with_a_direct_guard_poisons_before_unlocking() {
    let lock = TryMutex::new(1);
    thread::scope(|s| {
        let owner = s.spawn(|| {
            let mut guard = lock.try_lock().unwrap();
            *guard = 2;
            panic!("interrupted");
        });
        assert!(owner.join().is_err());
    });
    assert_eq!(lock.try_lock().unwrap_err(), Poisoned);
}

#[cfg(feature = "std")]
#[test]
fn successful_cleanup_during_an_existing_panic_does_not_poison() {
    struct Cleanup<'a>(&'a TryMutex<u32>);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            *self.0.try_lock().unwrap() += 1;
        }
    }
    let lock = TryMutex::new(0);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _cleanup = Cleanup(&lock);
        panic!("start cleanup");
    }));
    assert!(panic.is_err());
    assert_eq!(lock.into_inner(), Ok(1));
}
