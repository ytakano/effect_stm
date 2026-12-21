//! Native f64 traffic and deterministic cuts of a real multiword update.
#![forbid(unsafe_code)]

use std::{cell::RefCell, marker::PhantomData, sync::mpsc::sync_channel};
use stm::{Attempt, Backend, ConflictReason, Fault, Policy, containers::Failure};
use stm_workloads::calibration;

#[path = "support/backends.rs"]
mod backends;
#[path = "sequential/inspect.rs"]
mod inspect;
use backends::for_backends;
use inspect::Inspect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Begin,
    Read(usize, u32),
    Write(usize, u32),
    Commit,
}
use Event::*;

#[derive(Default)]
struct Script {
    cut: Option<(usize, Fault)>,
    attempts: Vec<Vec<Event>>,
}

thread_local! { static LOG: RefCell<Script> = RefCell::default(); }

fn arm(cut: Option<(usize, Fault)>) {
    LOG.set(Script {
        cut,
        attempts: vec![],
    });
}

fn observed() -> Vec<Vec<Event>> {
    let log = LOG.take();
    assert!(log.cut.is_none(), "requested cut not reached");
    log.attempts
}

fn record(event: Event) -> Result<(), Fault> {
    LOG.with_borrow_mut(|log| {
        if event == Begin {
            log.attempts.push(vec![]);
        }
        let events = log.attempts.last_mut().unwrap();
        events.push(event);
        if let Some((i, fault)) = log.cut
            && events.len() == i + 1
        {
            log.cut = None;
            return Err(fault);
        }
        Ok(())
    })
}

struct Recording<B>(PhantomData<B>);
struct Tx<T>(T);

impl<B: Backend> Backend for Recording<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<B::Tx<'a, N, R, W>>;
    fn init<const N: usize>(cells: [u32; N]) -> Self::Store<N> {
        B::init(cells)
    }
    fn into_values<const N: usize>(db: Self::Store<N>) -> [u32; N] {
        B::into_values(db)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        B::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        db: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        record(Begin)?;
        B::begin(db, cx).map(Tx)
    }
}

impl<T: Attempt> Attempt for Tx<T> {
    fn read(&mut self, i: usize) -> Result<u32, Fault> {
        let word = self.0.read(i)?;
        record(Read(i, word))?;
        Ok(word)
    }
    fn write(&mut self, i: usize, word: u32) -> Result<(), Fault> {
        self.0.write(i, word)?;
        record(Write(i, word))
    }
    fn abort(self) {
        self.0.abort();
    }
    fn commit(self) -> Result<(), Fault> {
        if let Err(f) = record(Commit) {
            self.0.abort();
            Err(f)
        } else {
            self.0.commit()
        }
    }
}

const BEFORE: [u32; 8] = [0, 1 << 31, 1 << 31, 0, 0, 0x3f80_0000, 0, 0x3fe0_0000];
const X: u32 = 0xff80_0017;
const Y: u64 = 0x7ff0_0000_0000_0001;
const STEPS: [Event; 12] = [
    Begin,
    Write(5, X),
    Read(6, 0),
    Read(7, 0x3fe0_0000),
    Write(0, 0),
    Write(1, 0x3fe0_0000),
    Write(6, 1),
    Write(7, 0x7ff0_0000),
    Read(5, X),
    Read(6, 1),
    Read(7, 0x7ff0_0000),
    Commit,
];

fn policy(attempts: u32) -> Policy {
    Policy::max_attempts(attempts)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn cut<B: Backend>(i: usize, fault: Fault, limit: u32, metered: bool) {
    use calibration::*;
    let db = Stm::<Recording<Inspect<B>>>::new().unwrap();
    let mut cx = Context::<_, 2, 5>::new();
    let call = record::bind(&db, 1, f32::from_bits(X), f64::from_bits(Y)).unwrap();
    arm(Some((i, fault)));
    let p = policy(limit).with_instruction_budget(record::K);
    let r = if metered {
        call.run_metered(&mut cx, p)
    } else {
        call.run(&mut cx, p)
    };
    let attempts = observed();
    assert_eq!(attempts[0], STEPS[..=i]);
    let bits = |x: Reading| (x.signal.to_bits(), x.total.to_bits());
    let retry = matches!(fault, Fault::Conflict(_)) && limit > 1;
    assert_eq!(r.attempts as usize, attempts.len());
    assert_eq!(r.conflicts, u32::from(matches!(fault, Fault::Conflict(_))));
    if retry {
        assert_eq!(r.attempts, 2);
        assert_eq!(attempts[1], STEPS);
        assert_eq!(r.result.map(bits), Ok((X, Y)));
    } else {
        assert_eq!(r.attempts, 1);
        let expected = match fault {
            Fault::Conflict(last) => Failure::RetryLimit { last },
            _ => Failure::Stm(fault),
        };
        assert_eq!(r.result, Err(expected));
        assert_eq!(Inspect::<B>::snapshot(), BEFORE, "{} {i}", B::ID);
        assert_eq!(call.run(&mut cx, policy(4)).result.map(bits), Ok((X, Y)));
    }
    assert_eq!(
        last_total::bind(&db)
            .unwrap()
            .run(&mut cx, policy(4))
            .result
            .map(f64::to_bits),
        Ok(0x3fe0_0000_0000_0000)
    );
    // A fresh reader could encounter a legitimate DCTL handoff here.
    // Consume the store to inspect all eight words without starting a worker.
    let image = db.into_values();
    assert_eq!(image.previous.to_bits(), 0x3fe0_0000_0000_0000);
    assert_eq!(image.samples.map(bits), [(1 << 31, 0), (X, Y)]);
    observed();
}

fn shortage<B: Backend, const R: usize, const W: usize>(budget: u32, expected: Fault) {
    use calibration::*;
    let db = Stm::<Inspect<B>>::new().unwrap();
    let mut cx = Context::<_, R, W>::new();
    let p = policy(3).with_instruction_budget(budget);
    let r = record::bind(&db, 1, f32::from_bits(X), f64::from_bits(Y))
        .unwrap()
        .run(&mut cx, p);
    assert_eq!(
        (r.attempts, r.conflicts, r.result),
        (1, 0, Err(Failure::Stm(expected)))
    );
    assert_eq!(Inspect::<B>::snapshot(), BEFORE);
    let r = signal_at::bind(&db, 0).unwrap().run(&mut cx, policy(4));
    assert_eq!(r.result.map(f32::to_bits), Ok(1 << 31));
}

#[test]
fn every_failed_prefix_releases_resources_and_retries_only_conflicts() {
    for_backends!(B => {
        for (i, event) in STEPS.into_iter().enumerate() {
            let reason = match event {
                Begin => ConflictReason::Begin,
                Read(..) => ConflictReason::Read,
                Write(..) => ConflictReason::WriteLock,
                Commit => ConflictReason::Validation,
            };
            for metered in [false,true] {
                for limit in [1,2] {
                    cut::<B>(i,Fault::Conflict(reason),limit,metered);
                }
            }
        }
        cut::<B>(STEPS.len()-1,Fault::VersionExhausted,3,false);
        shortage::<B,1,5>(u32::MAX,Fault::ReadFull);
        shortage::<B,2,2>(u32::MAX,Fault::WriteFull);
        shortage::<B,2,4>(u32::MAX,Fault::WriteFull);
        for k in 0..calibration::record::K { shortage::<B,2,5>(k,Fault::Budget); }
    });
}

stm::stm_module! {
    pub mod stream {
        pub shared { source: f64 = 0f64, mirror: f64 = 0f64 }
        pub transaction publish(next: f64) -> f64 {
            write(source,next);
            read(source)
        }
        pub transaction sample(discard: bool) -> f64 {
            let value = read(source);
            write(mirror,value);
            if discard { abort(7); }
            value
        }
    }
}

const A: u64 = 0x3ff0_0000_0000_0001;
const BITS_B: u64 = 0x4000_0000_0000_0002;

fn prefix(bits: u64) -> [Event; 6] {
    let (lo, hi) = (bits as u32, (bits >> 32) as u32);
    [
        Begin,
        Read(0, lo),
        Read(1, hi),
        Write(2, lo),
        Write(3, hi),
        Commit,
    ]
}

fn alternating<B: Backend>() {
    use stream::*;
    let db = Stm::<Recording<B>>::with_initial(Initial {
        source: f64::from_bits(A),
        mirror: -0.0,
    })
    .unwrap();
    // At each round both workers race once. The writer finishes the requested
    // change if it lost, then waits while the reader discards a complete copy.
    let expected_mirror = std::thread::scope(|s| {
        let (start, wait) = sync_channel(0);
        let (finished, join_reader) = sync_channel(0);
        let (published, join_writer) = sync_channel(0);
        let store = &db;
        s.spawn(move || {
            let mut cx = Context::<_, 2, 2>::new();
            for next in [BITS_B, A].into_iter().cycle().take(128) {
                let call = publish::bind(store, f64::from_bits(next)).unwrap();
                start.send(()).unwrap();
                let r = call.run(&mut cx, policy(3));
                join_reader.recv().unwrap();
                match r.result {
                    Ok(value) => assert_eq!(value.to_bits(), next),
                    Err(Failure::RetryLimit { .. }) => {
                        assert_eq!(
                            call.run(&mut cx, policy(4)).result.map(f64::to_bits),
                            Ok(next)
                        );
                    }
                    Err(e) => panic!("{e:?}"),
                }
                observed();
                published.send(next).unwrap();
            }
        });
        let mut cx = Context::<_, 2, 2>::new();
        let mut mirror = 1 << 63;
        while wait.recv().is_ok() {
            let r = sample::bind(&db, false).unwrap().run(&mut cx, policy(3));
            finished.send(()).unwrap();
            let attempts = observed();
            assert_eq!(attempts.len(), r.attempts as usize);
            for events in &attempts {
                assert!(
                    prefix(A).starts_with(events) || prefix(BITS_B).starts_with(events),
                    "{} {events:?}",
                    B::ID
                );
            }
            match r.result {
                Ok(value) => {
                    mirror = value.to_bits();
                    assert!(matches!(mirror, A | BITS_B));
                    assert_eq!(attempts.last().unwrap(), &prefix(mirror));
                }
                Err(Failure::RetryLimit { .. }) => assert_eq!(r.conflicts, 3),
                Err(e) => panic!("{e:?}"),
            }
            let now = join_writer.recv().unwrap();
            let stopped = sample::bind(&db, true)
                .unwrap()
                .run_metered(&mut cx, policy(4));
            assert_eq!(stopped.result, Err(Failure::Stm(Fault::Aborted(7))));
            let aborted = observed();
            for events in &aborted {
                assert!(prefix(now)[..5].starts_with(events), "{} {events:?}", B::ID);
            }
            assert_eq!(aborted.last().unwrap(), &prefix(now)[..5]);
        }
        mirror
    });
    let image = db.into_values();
    assert_eq!(image.source.to_bits(), A);
    assert_eq!(image.mirror.to_bits(), expected_mirror);
}

#[test]
fn alternating_updates_never_expose_a_torn_pair_even_on_aborted_attempts() {
    for_backends!(B => alternating::<B>());
}
