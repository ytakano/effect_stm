extern crate std;

use super::*;
use crate::Error;
use core::{
    pin::pin,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    task::Context,
};
use std::{
    sync::{Arc, Mutex},
    task::Wake,
};
use stm_spi::WaitInterrupt;

#[derive(Default)]
struct Port {
    storage: stm_spi::WaitStorage<1, 32>,
    target: Mutex<Option<Waker>>,
    delayed: Mutex<Option<Waker>>,
    hold: AtomicBool,
    cancel: AtomicBool,
}

impl WaitPort<1> for Port {
    fn storage(&self) -> stm_spi::WaitStorageRef<'_> {
        self.storage.as_ref()
    }

    fn register(&self, _: usize) {
        self.cancel.store(false, SeqCst);
    }

    fn unregister(&self, _: usize) {
        let old = self.target.lock().unwrap().take();
        drop(old);
    }

    fn wake(&self, _: usize) {
        let target = self.target.lock().unwrap().clone();
        if self.hold.load(SeqCst) {
            *self.delayed.lock().unwrap() = target;
        } else if let Some(waker) = target {
            waker.wake();
        }
    }

    fn interruption(&self, _: usize) -> Option<WaitInterrupt> {
        self.cancel.load(SeqCst).then_some(WaitInterrupt::Cancelled)
    }
}

impl WakerPort<1> for Port {
    fn register_waker(&self, _: usize, waker: &Waker) {
        let target = waker.clone();
        let old = self.target.lock().unwrap().replace(target);
        drop(old);
    }
}

#[derive(Default)]
struct Counter(AtomicUsize);

impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, SeqCst);
    }
}

fn request(ready: bool) -> Request<Report<u32>> {
    Request {
        report: Report {
            result: if ready { Ok(7) } else { Err(Error::WouldBlock) },
            attempts: 1,
            conflicts: 0,
        },
        retry: (!ready).then_some(Access::All),
    }
}

#[test]
fn lazy_send_future_replaces_the_target_and_unregisters_before_ready() {
    fn assert_send(_: &impl Send) {}
    let registry = WaitRegistry::new(Port::default());
    let calls = AtomicUsize::new(0);
    let future = run_async(&registry, WaitPolicy::max_resubmissions(2), || {
        request(calls.fetch_add(1, SeqCst) == 2)
    });
    assert_send(&future);
    assert!(registry.is_idle());
    assert_eq!(calls.load(SeqCst), 0);
    let mut future = pin!(future);
    let old = Arc::new(Counter::default());
    let new = Arc::new(Counter::default());
    let old_waker = old.clone().into();
    let new_waker = new.clone().into();
    let mut cx = Context::from_waker(&new_waker);
    assert!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(&old_waker))
            .is_pending()
    );
    assert!(future.as_mut().poll(&mut cx).is_pending());
    assert_eq!(calls.load(SeqCst), 2);
    assert_eq!(new.0.load(SeqCst), 0);
    registry.notify();
    assert_eq!(old.0.load(SeqCst), 0);
    assert_eq!(new.0.load(SeqCst), 1);
    let Poll::Ready(report) = future.as_mut().poll(&mut cx) else {
        panic!()
    };
    assert_eq!(report.last, Some(request(true).report));
    assert_eq!(report.stats.resubmissions, 2);
    assert_eq!(report.stats.wakes, 2);
    assert_eq!(report.stats.spurious, 1);
    assert!(registry.is_idle());
    assert!(registry.port().target.lock().unwrap().is_none());
}

#[test]
fn delayed_notifications_during_rechecks_schedule_one_more_poll_each() {
    let registry = WaitRegistry::new(Port::default());
    registry.port().hold.store(true, SeqCst);
    let counter = Arc::new(Counter::default());
    let waker = counter.clone().into();
    let mut cx = Context::from_waker(&waker);
    let calls = AtomicUsize::new(0);
    let mut future = pin!(run_async(
        &registry,
        WaitPolicy::max_resubmissions(3),
        || {
            let prior = calls.fetch_add(1, SeqCst);
            if prior > 0 {
                registry.notify();
            }
            request(false)
        }
    ));
    for n in 1..=2 {
        assert!(future.as_mut().poll(&mut cx).is_pending());
        assert_eq!(calls.load(SeqCst), n + 1);
        assert_eq!(counter.0.load(SeqCst), n);
    }
    let Poll::Ready(report) = future.as_mut().poll(&mut cx) else {
        panic!()
    };
    assert_eq!(report.error, Some(WaitError::ResubmissionLimit));
    assert_eq!(report.stats.attempts, 4);
    assert_eq!(report.stats.suspensions, 2);
    assert_eq!(report.stats.spurious, 0);
    assert_eq!(counter.0.load(SeqCst), 2);
    assert!(registry.is_idle());
}

#[test]
fn delayed_wake_after_drop_and_cancellation_cannot_submit_again() {
    let registry = WaitRegistry::new(Port::default());
    let wait = WaitPolicy::max_resubmissions(2);
    let counter = Arc::new(Counter::default());
    let waker = counter.clone().into();
    let mut cx = Context::from_waker(&waker);
    {
        let mut old = pin!(run_async(&registry, wait, || request(false)));
        assert!(old.as_mut().poll(&mut cx).is_pending());
        registry.port().hold.store(true, SeqCst);
        registry.notify();
    }
    assert!(registry.is_idle());
    let mut next = pin!(run_async(&registry, wait, || request(false)));
    assert!(next.as_mut().poll(&mut cx).is_pending());
    let delayed = registry.port().delayed.lock().unwrap().take().unwrap();
    delayed.wake();
    assert!(next.as_mut().poll(&mut cx).is_pending());
    registry.port().cancel.store(true, SeqCst);
    registry.notify();
    let Poll::Ready(report) = next.as_mut().poll(&mut cx) else {
        panic!()
    };
    assert_eq!(report.error, Some(WaitError::Cancelled));
    assert_eq!(report.stats.attempts, 2);
    assert_eq!(report.stats.spurious, 1);
    assert!(registry.is_idle());
}
