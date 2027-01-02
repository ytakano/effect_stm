//! Force the interleavings at reply registration, publication and detach.
use super::*;
use crate::MultiKeyDelegation;
use alloc::{boxed::Box, sync::Arc, task::Wake};
use core::{
    pin::Pin,
    task::{Context, Waker},
};
use std::{
    sync::{
        Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::Duration,
};
use stm::{
    ConflictReason, Error,
    retry::Access,
    spi::{WaitPort, WaitStorage, WaitStorageRef},
};
use stm_backends::GlobalLock;

const TIMEOUT: Duration = Duration::from_secs(10);

struct Script {
    elected: Sender<()>,
    resume: Mutex<Receiver<()>>,
    executed: AtomicU64,
    poisoned: AtomicBool,
}

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Direct,
    Handback,
    Closed,
    Leader,
    Update,
    Condition,
    Panic,
}

impl AsyncStore for Script {
    type Backend = GlobalLock;
    type Failure = Error;
    type Context = u32;
    type Request = Input;
    type Reply = u32;

    fn key_count(&self) -> usize {
        2
    }
    fn context(&self) -> u32 {
        0
    }
    fn conflict_slot(_: &u32) -> Option<usize> {
        None
    }

    fn can_execute(cx: &u32, request: Input) -> bool {
        assert_eq!(*cx, 2);
        !matches!(request, Input::Handback | Input::Closed)
    }

    fn request(domain: &Domain<Self>, cx: &mut u32, request: Input, policy: Policy) -> Reply<Self> {
        let script = domain.store();
        *cx += 1;
        if request == Input::Direct {
            assert_eq!(
                policy,
                Policy::max_attempts(3).unwrap().with_instruction_budget(71)
            );
            return Request {
                report: Report {
                    result: Err(Error::RetryLimit {
                        last: ConflictReason::Begin,
                    }),
                    attempts: 3,
                    conflicts: 3,
                },
                retry: None,
            };
        }
        let first = *cx == 1;
        let limit = if first { 1 } else { 2 };
        assert_eq!(
            policy,
            Policy::max_attempts(limit)
                .unwrap()
                .with_instruction_budget(71)
        );
        let result = if first {
            Err(Error::RetryLimit {
                last: ConflictReason::Begin,
            })
        } else if request == Input::Leader {
            script.elected.send(()).unwrap();
            script.resume.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
            Ok(42)
        } else {
            if matches!(request, Input::Handback | Input::Closed) {
                assert_eq!(*cx, 2, "only the issuer can resume this call");
                if request == Input::Closed {
                    return stm::dispatch::rejected(Error::WouldBlock);
                }
            } else {
                assert_eq!(*cx, 3, "the leader must use its own scratch");
            }
            script.executed.fetch_add(1, SeqCst);
            match request {
                Input::Condition => Err(Error::WouldBlock),
                Input::Update | Input::Handback => Ok(99),
                Input::Panic => panic!("test unwind during delegation"),
                Input::Leader | Input::Direct | Input::Closed => unreachable!(),
            }
        };
        Request {
            report: Report {
                result,
                attempts: limit,
                conflicts: 1,
            },
            retry: (!first && request == Input::Condition).then_some(Access::All),
        }
    }

    fn wake_all(&self) {
        self.poisoned.store(true, SeqCst)
    }
}

struct Port {
    storage: WaitStorage<1>,
    target: Mutex<Option<Waker>>,
    early: Option<Sender<()>>,
    wake_sent: Sender<()>,
    wait_for_wake: Mutex<Receiver<()>>,
}

impl WaitPort<2> for Port {
    fn storage(&self) -> WaitStorageRef<'_> {
        self.storage.as_ref()
    }

    fn register(&self, slot: usize) {
        assert_eq!(slot, 1);
        if let Some(resume) = &self.early {
            // Force the leader to publish and wake before installing a target.
            resume.send(()).unwrap();
            self.wait_for_wake
                .lock()
                .unwrap()
                .recv_timeout(TIMEOUT)
                .unwrap();
        }
    }

    fn unregister(&self, slot: usize) {
        assert_eq!(slot, 1);
        self.target.lock().unwrap().take();
    }

    fn wake(&self, slot: usize) {
        if slot == 1 {
            let target = self.target.lock().unwrap().clone();
            if let Some(waker) = target {
                waker.wake()
            }
            self.wake_sent.send(()).unwrap();
        }
    }
}

impl WakerPort<2> for Port {
    fn register_waker(&self, slot: usize, waker: &Waker) {
        assert_eq!(slot, 1);
        *self.target.lock().unwrap() = Some(waker.clone());
    }
}

#[derive(Default)]
struct Signal(AtomicBool);
impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.store(true, SeqCst);
    }
}

fn poll<F: Future>(future: Pin<&mut F>, signal: &Arc<Signal>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(&Waker::from(signal.clone())))
}

#[derive(Clone, Copy, PartialEq)]
enum Timing {
    Early,
    Replace,
    DropBefore,
    DropAfter,
    PoisonAfter,
}

fn handoff(input: Input, timing: Timing) {
    let (elected, open) = channel();
    let (resume, gate) = channel();
    let (wake_sent, wait_for_wake) = channel();
    let store = Script {
        elected,
        resume: Mutex::new(gate),
        executed: AtomicU64::new(0),
        poisoned: AtomicBool::new(false),
    };
    let port = Port {
        storage: WaitStorage::new(),
        target: Mutex::new(None),
        early: (timing == Timing::Early).then(|| resume.clone()),
        wake_sent,
        wait_for_wake: Mutex::new(wait_for_wake),
    };
    let engine = Engine::new(store, MultiKeyDelegation, port, 2, 3, 71).unwrap();
    let mut leader = engine.register().unwrap();
    let mut member = engine.register().unwrap();
    let mut scratch = 0;
    thread::scope(|scope| {
        let job = scope.spawn(|| {
            #[cfg(feature = "wait-timing")]
            AsyncTimings::begin();
            let mut cx = 0;
            let packet = Prepared::new(Input::Leader, 1, &[0]);
            let future = engine.issue(&mut leader, &mut cx, packet, true);
            let Poll::Ready(Ok((own, Role::Leader(turns), false))) =
                poll(core::pin::pin!(future), &Arc::default())
            else {
                panic!("the leader must complete in one poll")
            };
            assert_eq!(own.report.result, Ok(42));
            assert_eq!((own.report.attempts, own.report.conflicts), (3, 2));
            assert!(turns.batches().next().unwrap().ids().eq([0, 1]));
            #[cfg(feature = "wait-timing")]
            {
                let t = AsyncTimings::finish().unwrap();
                assert_eq!((t.leaders, t.replies, t.reply_wait_ns), (1, 0, 0));
            }
        });
        open.recv_timeout(TIMEOUT).unwrap();
        // The member can only reach the leader via its secondary key.
        let packet = Prepared::new(input, 2, &[0, 1]);
        let mut future = Box::pin(engine.issue(&mut member, &mut scratch, packet, true));
        let old = Arc::new(Signal::default());
        let latest = Arc::new(Signal::default());
        let result = if timing == Timing::Early {
            let result = poll(future.as_mut(), &old);
            job.join().unwrap();
            assert!(!old.0.load(SeqCst));
            result
        } else {
            assert!(poll(future.as_mut(), &old).is_pending());
            assert!(poll(future.as_mut(), &latest).is_pending());
            if timing == Timing::DropBefore {
                drop(future);
                assert!(engine.replies.port().target.lock().unwrap().is_none());
                assert_eq!(engine.register(), Ok(None));
                resume.send(()).unwrap();
                job.join().unwrap();
                assert!(!latest.0.load(SeqCst));
                return;
            }
            resume.send(()).unwrap();
            assert_eq!(job.join().is_err(), input == Input::Panic);
            assert!(!old.0.load(SeqCst));
            assert!(latest.0.load(SeqCst));
            if timing == Timing::DropAfter {
                assert_eq!(engine.register(), Ok(None));
                drop(future);
                return;
            }
            if timing == Timing::PoisonAfter {
                engine.failed.store(true, SeqCst);
            }
            poll(future.as_mut(), &latest)
        };
        if input == Input::Panic || timing == Timing::PoisonAfter {
            assert!(matches!(result, Poll::Ready(Err(AsyncError::Poisoned))));
        } else {
            let Poll::Ready(Ok((reply, Role::Member(prefix), not_started))) = result else {
                panic!("missing reply")
            };
            assert!(prefix.ids().eq([0, 1]));
            assert_eq!(
                not_started,
                matches!(input, Input::Handback | Input::Closed)
            );
            if input == Input::Closed {
                assert_eq!((reply.report.attempts, reply.report.conflicts), (1, 1));
                assert_eq!(reply.report.result, Err(Error::WouldBlock));
                assert_eq!(reply.retry, None);
                return;
            }
            assert_eq!((reply.report.attempts, reply.report.conflicts), (3, 2));
            if input == Input::Condition {
                assert_eq!(reply.report.result, Err(Error::WouldBlock));
                assert_eq!(reply.retry, Some(Access::All));
            } else {
                assert_eq!(reply.report.result, Ok(99));
                assert_eq!(reply.retry, None);
            }
        }
    });
    let returned = matches!(input, Input::Handback | Input::Closed);
    let resumed = returned && matches!(timing, Timing::Early | Timing::Replace);
    assert_eq!(scratch, 1 + u32::from(resumed));
    let executed = !returned || (resumed && input != Input::Closed);
    assert_eq!(engine.store().executed.load(SeqCst), u64::from(executed));
    assert!(engine.replies.port().target.lock().unwrap().is_none());
    assert_eq!(engine.replies.block(0).allocated.load(SeqCst), 0);
    if engine.failed() {
        assert_eq!(engine.store().poisoned.load(SeqCst), input == Input::Panic);
        assert_eq!(engine.register(), Err(WorkerError::Poisoned));
    } else {
        assert_eq!(engine.lanes[0].0.load(SeqCst), 0);
        assert!(!engine.slots[1].finished.load(SeqCst));
        assert!(engine.slots[1].message.try_with(|m| m.is_none()).unwrap());
        if matches!(timing, Timing::DropBefore | Timing::DropAfter) {
            assert_eq!(member, None);
            assert_eq!(engine.register(), Ok(Some(1)));
        } else {
            assert_eq!(member, Some(1));
        }
        assert_eq!(engine.register(), Ok(None));
    }
}

#[test]
fn prepared_packet_can_opt_out_without_losing_issuer_history() {
    let store = Script {
        elected: channel().0,
        resume: Mutex::new(channel().1),
        executed: AtomicU64::new(0),
        poisoned: AtomicBool::new(false),
    };
    let port = Port {
        storage: WaitStorage::new(),
        target: Mutex::new(None),
        early: None,
        wake_sent: channel().0,
        wait_for_wake: Mutex::new(channel().1),
    };
    let runtime = crate::AsyncRuntime::builder(store)
        .max_delegates(2)
        .max_attempts(3)
        .instruction_budget(71)
        .reply_port(port)
        .build()
        .unwrap();
    let mut worker = runtime.worker().unwrap();
    assert!(core::ptr::eq(worker.domain().store(), runtime.store()));
    let packet = Prepared::new(Input::Direct, 1, &[0]);
    for i in 0..33 {
        assert_eq!(worker.delegation_enabled(), i == 32);
        let future = worker.issue_prepared(packet, false);
        let Poll::Ready(Ok(request)) = poll(core::pin::pin!(future), &Arc::default()) else {
            panic!("a direct packet must complete in one poll")
        };
        let (report, role) = request.report;
        assert_eq!(
            (report.attempts, report.conflicts, role),
            (3, 3, Role::Solo)
        );
    }
    assert_eq!(*worker.context_mut(), 33);
}

#[test]
fn only_live_members_resume_after_a_handback_and_recheck_admission() {
    for timing in [
        Timing::Early,
        Timing::Replace,
        Timing::DropBefore,
        Timing::DropAfter,
        Timing::PoisonAfter,
    ] {
        handoff(Input::Handback, timing);
    }
    handoff(Input::Closed, Timing::Replace);
}

#[test]
fn reply_before_waker_is_consumed_in_the_first_poll() {
    handoff(Input::Update, Timing::Early);
}

#[cfg(feature = "wait-timing")]
#[test]
fn timing_counts_only_consumed_replies_on_this_thread() {
    AsyncTimings::begin();
    handoff(Input::Update, Timing::Early);
    handoff(Input::Handback, Timing::Replace);
    handoff(Input::Update, Timing::DropAfter);
    let t = AsyncTimings::finish().unwrap();
    assert_eq!((t.replies, t.leaders, t.leader_ns), (2, 0, 0));
    assert!(AsyncTimings::finish().is_none());
}

#[test]
fn replacing_a_waker_preserves_the_final_condition_dependency() {
    handoff(Input::Condition, Timing::Replace);
}

#[test]
fn detaching_on_either_side_of_publication_reclaims_the_id_once() {
    handoff(Input::Update, Timing::DropBefore);
    handoff(Input::Update, Timing::DropAfter);
}

#[test]
fn leader_unwind_wakes_members_and_condition_waiters_without_replay() {
    handoff(Input::Panic, Timing::Replace);
}

#[cfg(feature = "std")]
#[test]
fn reply_capacity_attachment_and_bitmap_tail_are_checked_before_reuse() {
    let port = stm_host::HostWait::with_reader_budget(65, 0).unwrap();
    let build = |capacity| {
        let store = Script {
            elected: channel().0,
            resume: Mutex::new(channel().1),
            executed: AtomicU64::new(0),
            poisoned: AtomicBool::new(false),
        };
        Engine::new(store, MultiKeyDelegation, &port, capacity, 3, 71)
    };
    assert!(matches!(
        build(66),
        Err(AsyncConfigError::Port(WaitInitError::CapacityMismatch))
    ));
    let engine = build(65).unwrap();
    assert!(matches!(
        build(65),
        Err(AsyncConfigError::Port(WaitInitError::AlreadyAttached))
    ));
    let bytes = engine.allocated_bytes();
    for id in 0..65 {
        assert_eq!(engine.register(), Ok(Some(id)));
    }
    assert_eq!(engine.register(), Ok(None));
    engine.release(64);
    assert_eq!(engine.register(), Ok(Some(64)));
    assert_eq!(engine.register(), Ok(None));
    assert_eq!(engine.allocated_bytes(), bytes);

    // Closing the lane between the probe and append must reclaim the input.
    let stale = engine.layout.start(0);
    assert!(matches!(
        engine.append(&engine.lanes[0].0, stale, 64, Input::Update),
        Admission::Solo
    ));
    assert!(engine.slots[64].message.try_with(|m| m.is_none()).unwrap());
    drop(engine);
    assert!(build(1).is_ok());
}

// Interleave a receiver drop at each boundary of one accepted handoff.
// Replay a delayed wake after ID reuse. The second receiver must see no reply
// until its own leader publishes, including when the first receiver detached.
#[cfg(feature = "std")]
#[test]
fn bounded_detach_and_reuse_histories() {
    for cut in 0..=4 {
        let port = stm_host::HostWait::with_reader_budget(2, 0).unwrap();
        let store = Script {
            elected: channel().0,
            resume: Mutex::new(channel().1),
            executed: AtomicU64::new(0),
            poisoned: AtomicBool::new(false),
        };
        let engine = Engine::new(store, MultiKeyDelegation, &port, 2, 3, 71).unwrap();
        assert_eq!(engine.register(), Ok(Some(0)));
        let slot = &engine.slots[1];
        let prefix = engine.layout.start(0).append(1);
        let register = || {
            assert_eq!(engine.register(), Ok(Some(1)));
            engine.replies.block(0).allocated.fetch_or(2, SeqCst);
            port.register(1);
            super::Receiver {
                engine: &engine,
                peer: 1,
                prefix,
                consumed: false,
            }
        };
        let reply = |value| {
            Message::Reply(Delivery::Completed(Request {
                report: Report {
                    result: Ok(value),
                    attempts: 2,
                    conflicts: 1,
                },
                retry: None,
            }))
        };
        let mut old = Some(register());
        slot.put(Message::Pending(Input::Update));
        let mut notify = false;
        let mut next = None;
        let signal = Arc::new(Signal::default());
        for step in 0..=4 {
            if step == cut {
                drop(old.take());
            }
            if step >= 3 && old.is_none() && next.is_none() {
                next = Some(register());
                port.register_waker(1, &signal.clone().into());
                slot.put(Message::Pending(Input::Condition));
            }
            assert_eq!(engine.register(), Ok(None));
            match step {
                0 => assert!(slot.take_request() == Input::Update),
                1 => slot.put(reply(41)),
                2 => notify = !engine.finish_side(1),
                3 if notify => port.wake(1),
                _ => (),
            }
        }
        assert_eq!(signal.0.load(SeqCst), cut == 3);
        assert!(!slot.finished.load(SeqCst));
        assert!(slot.take_request() == Input::Condition);
        slot.put(reply(42));
        assert!(!engine.finish_side(1));
        let Delivery::Completed(reply) = slot.take_reply() else {
            panic!("missing reply")
        };
        assert_eq!(reply.report.result, Ok(42));
        next.as_mut().unwrap().consumed = true;
        drop(next);
        engine.release(1);
        assert_eq!(engine.register(), Ok(Some(1)));
        assert_eq!(engine.register(), Ok(None));
    }
}
