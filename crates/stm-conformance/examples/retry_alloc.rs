//! Single-threaded host allocation probe for verification/retry/alloc.gdb.
#![forbid(unsafe_code)]
use std::{
    hint::black_box,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};
use stm::{Policy, WaitError, WaitPolicy, WaitPoll};
use stm_backends::Tl2;
use stm_host::HostWaitPort;

stm::stm_module! {
    pub mod jobs {
        pub shared { n: u32 = 0 }
        pub transaction watch() -> u32 { check(read(n) != 0); read(n) }
        pub transaction publish() -> u32 { write(n, 9); 9 }
    }
}

#[derive(Default)]
struct Count(AtomicUsize);
impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, SeqCst);
    }
}

// The GDB script checks the phase number in the x86_64 SysV argument register.
#[inline(never)]
extern "C" fn marker(phase: u32) {
    black_box(phase);
}

fn main() {
    marker(0);
    // Positive controls for alloc_zeroed, realloc and dealloc.
    let mut bytes = vec![0_u8; black_box(64)];
    bytes.reserve_exact(64);
    drop(black_box(bytes));
    marker(1);
    let first = Arc::new(Count::default());
    let second = Arc::new(Count::default());
    let a = Waker::from(first.clone());
    let b = Waker::from(second.clone());
    marker(2);
    let port = HostWaitPort::with_timeout(Duration::ZERO);
    let db = jobs::Stm::<Tl2>::new().unwrap().with_waiters::<1, _>(&port);
    let mut reader = jobs::Context::<Tl2>::new();
    let mut writer = jobs::Context::<Tl2>::new();
    let watch = || jobs::watch::bind(&db).unwrap();
    let p = Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let w = WaitPolicy::max_resubmissions(2);
    marker(3);
    let timeout = watch().run_wait(&mut reader, p, w);
    assert_eq!(timeout.error, Some(WaitError::TimedOut));
    marker(4);
    let WaitPoll::Pending(pending) = watch().poll(&mut reader, p, w) else {
        panic!()
    };
    marker(5);
    drop(pending);
    marker(6);
    {
        let mut task = pin!(watch().run_async(&mut reader, p, w));
        marker(7);
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(&a))
                .is_pending()
        );
        marker(8);
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(&a))
                .is_pending()
        );
        marker(9);
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(&b))
                .is_pending()
        );
        marker(10);
        assert!(port.ticket(0).unwrap().cancel());
        assert_eq!(second.0.load(SeqCst), 1);
        assert_eq!(first.0.load(SeqCst), 0);
        marker(11);
        let Poll::Ready(cancelled) = task.as_mut().poll(&mut Context::from_waker(&b)) else {
            panic!()
        };
        assert_eq!(cancelled.error, Some(WaitError::Cancelled));
    }
    marker(12);
    {
        let mut task = pin!(watch().run_async(&mut reader, p, w));
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(&a))
                .is_pending()
        );
        marker(13);
    }
    assert!(port.ticket(0).is_none());
    marker(14);
    {
        let mut task = pin!(watch().run_async(&mut reader, p, w));
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(&a))
                .is_pending()
        );
        marker(15);
        assert_eq!(
            jobs::publish::bind(&db).unwrap().run(&mut writer, p).result,
            Ok(9)
        );
        assert_eq!(first.0.load(SeqCst), 1);
        marker(16);
        let Poll::Ready(done) = task.as_mut().poll(&mut Context::from_waker(&a)) else {
            panic!()
        };
        assert_eq!(done.error, None);
        assert_eq!(done.last.unwrap().result, Ok(9));
    }
    marker(17);
    drop((a, b, first, second));
    marker(18);
    assert_eq!(db.into_values().n, 9);
    drop(port);
    marker(19);
}
