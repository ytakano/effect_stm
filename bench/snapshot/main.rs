//! Standalone comparison harness. The driver supplies the two dependency trees.
#![forbid(unsafe_code)]

use std::{
    sync::{
        Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use stm::{Error, Policy, PoolOwner, SegmentedError, segmented::header};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_host::{GrowthError, Manager, PoolStore, Spare, TrimOutcome};
use stm_spi::{Attempt, SegmentedBackend, SegmentedStore};

// The historical comparison tree predates named reference fields.
#[cfg(not(feature = "named-fields"))]
stm::stm_module! {
    pub mod workload {
        pub transaction push(p: SegmentedPool<2,1,1>, x: u32) -> u32 {
            let fresh = alloc(p);
            write(p[fresh].value, x);
            write(p[fresh].link[0], read(p.root));
            write(p.root, fresh);
            x
        }

        pub transaction peek(p: SegmentedPool<2,1,1>) -> u32 {
            let first = read(p.root);
            if is_null(first) { retry(); }
            read(p[first].value)
        }
    }
}

#[cfg(not(feature = "named-fields"))]
type Db<B> = PoolStore<B, { header::WORDS }, 2, 1, 1>;

#[cfg(feature = "named-fields")]
stm::stm_module! {
    pub mod workload {
        pub struct Node { value: u32, next: Ref<Node> }
        pub transaction push(p: SegmentedPool<2,1,Node>, x: u32) -> u32 {
            let fresh = alloc(p);
            write(p[fresh].value, x);
            write(p[fresh].next, read(p.root));
            write(p.root, fresh);
            x
        }

        pub transaction peek(p: SegmentedPool<2,1,Node>) -> u32 {
            let first = read(p.root);
            if is_null(first) { retry(); }
            read(p[first].value)
        }
    }
}

#[cfg(feature = "named-fields")]
type Db<B> = PoolStore<B, { header::WORDS }, 2, 1, workload::Node>;
type Context<B> = workload::Context<B, 16, 12>;
const ATTEMPTS: u32 = 8;
const MANAGER_ATTEMPTS: u32 = 128;
const READERS: usize = 2;
const TRAFFIC_CAP: usize = 1_000_000;
const RECLAIM_CAP: usize = 1024;
const HOLD_US: u64 = 1000;

fn new_db<B: SegmentedBackend>() -> Db<B> {
    let db = Db::<B>::try_new([0; header::WORDS], 1, Db::<B>::budget_for(2).unwrap()).unwrap();
    let first = workload::push::bind(&db, db.pool(), 42)
        .unwrap()
        .run(&mut Context::new(), Policy::max_attempts(1).unwrap());
    assert_eq!(first.result, Ok(42));
    db
}

fn verify<B: SegmentedBackend>(db: Db<B>, high: usize) {
    let info = db.storage_info().unwrap();
    assert_eq!(
        (info.published, info.high_water, info.retiring_bytes),
        (1, high, 0)
    );
    let (fixed, cells) = db.into_values().unwrap();
    // Two number bits, generation one, occupied, and no successor.
    assert_eq!(fixed[header::ROOT], 5);
    assert_eq!(cells.collect::<Vec<_>>(), [3, 42, 0]);
    for i in [
        header::HEAD,
        header::FREE,
        header::TAIL,
        header::RESERVED,
        header::RESERVED_BYTES,
        header::RESERVED_BYTES + 1,
    ] {
        assert_eq!(fixed[i], 0);
    }
    assert_eq!(fixed[header::PUBLISHED], 1);
    let used =
        u64::from(fixed[header::USED_BYTES]) | u64::from(fixed[header::USED_BYTES + 1]) << 32;
    assert_eq!(
        used,
        Db::<B>::budget_for(1).unwrap() + 4 * (high - 1) as u64
    );
}

#[derive(Default)]
struct Counts {
    ok: u64,
    failed: u64,
    conflicts: u64,
    attempts: u64,
}

impl Counts {
    fn peek<B: SegmentedBackend>(&mut self, db: &Db<B>, cx: &mut Context<B>) {
        let report = workload::peek::bind(db, db.pool())
            .unwrap()
            .run(cx, Policy::max_attempts(ATTEMPTS).unwrap());
        match report.result {
            Ok(42) => self.ok += 1,
            Err(SegmentedError::Stm(Error::RetryLimit { .. })) => {
                assert_eq!(report.attempts, ATTEMPTS);
                self.failed += 1;
            }
            result => panic!("unexpected peek: {result:?}"),
        }
        self.attempts += u64::from(report.attempts);
        self.conflicts += u64::from(report.conflicts);
    }

    fn merge(&mut self, other: Self) {
        assert_eq!(other.attempts, other.ok + other.conflicts);
        self.ok += other.ok;
        self.failed += other.failed;
        self.conflicts += other.conflicts;
        self.attempts += other.attempts;
    }
}

#[derive(Default)]
struct Sample {
    elapsed: u128,
    attempts: u32,
    conflicts: u32,
    retry_limit: bool,
    pending: u64,
    extra: Option<u128>,
    polls: usize,
    traffic_capped: bool,
    reads: Counts,
}

impl Sample {
    fn emit<B: SegmentedBackend>(&self, phase: &str, workers: usize) {
        let status = if self.retry_limit {
            "retry_limit"
        } else if self.pending != 0 && self.extra.is_none() {
            "reclaim_limit"
        } else {
            "ok"
        };
        let reads = &self.reads;
        if phase != "normal" {
            assert_eq!(self.attempts, self.conflicts + u32::from(!self.retry_limit));
            if self.retry_limit {
                assert_eq!(self.attempts, MANAGER_ATTEMPTS);
            }
        }
        println!(
            "{},{phase},{workers},{status},{},{},{},{},{},{},{},{},{},{},{},{ATTEMPTS},{MANAGER_ATTEMPTS},{RECLAIM_CAP},{TRAFFIC_CAP},{HOLD_US}",
            B::ID,
            self.elapsed,
            self.attempts,
            self.conflicts,
            self.pending,
            self.extra.map(|n| n.to_string()).unwrap_or_default(),
            self.polls,
            u8::from(self.traffic_capped),
            reads.ok,
            reads.failed,
            reads.attempts,
            reads.conflicts
        );
    }
}

fn normal<B: SegmentedBackend>(workers: usize, requests: usize) {
    let db = new_db::<B>();
    let ready = Barrier::new(workers + 1);
    let go = AtomicBool::new(false);
    let sample = thread::scope(|s| {
        let jobs: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    let mut cx = Context::<B>::new();
                    let mut reads = Counts::default();
                    ready.wait();
                    while !go.load(SeqCst) {
                        thread::yield_now();
                    }
                    for _ in 0..requests / workers {
                        reads.peek(&db, &mut cx);
                    }
                    (Instant::now(), reads)
                })
            })
            .collect();
        ready.wait();
        let start = Instant::now();
        go.store(true, SeqCst);
        let mut sample = Sample::default();
        for job in jobs {
            let (end, reads) = job.join().unwrap();
            sample.elapsed = sample.elapsed.max((end - start).as_nanos());
            sample.reads.merge(reads);
        }
        sample
    });
    assert_eq!(sample.reads.ok + sample.reads.failed, requests as u64);
    verify(db, 1);
    sample.emit::<B>("normal", workers);
}

// Workers have finished one request each before the timed management call.
// No output or per-request timestamps on their hot path.
fn with_traffic<B: SegmentedBackend, T>(
    db: &Db<B>,
    operation: impl FnOnce(&mut Sample) -> T,
) -> (Sample, T) {
    let active = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    thread::scope(|s| {
        let jobs: Vec<_> = (0..READERS)
            .map(|_| {
                s.spawn(|| {
                    let mut cx = Context::<B>::new();
                    let mut reads = Counts::default();
                    reads.peek(db, &mut cx);
                    active.fetch_add(1, SeqCst);
                    for _ in 1..TRAFFIC_CAP {
                        if stop.load(SeqCst) {
                            return (reads, false);
                        }
                        reads.peek(db, &mut cx);
                    }
                    (reads, true)
                })
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(3);
        while active.load(SeqCst) != READERS {
            assert!(Instant::now() < deadline, "background startup timed out");
            thread::yield_now();
        }
        let mut sample = Sample::default();
        let result = operation(&mut sample);
        stop.store(true, SeqCst);
        for job in jobs {
            let (reads, capped) = job.join().unwrap();
            sample.reads.merge(reads);
            sample.traffic_capped |= capped;
        }
        (sample, result)
    })
}

fn trim<B: SegmentedBackend>(
    db: &Db<B>,
    trimmer: &mut stm_host::TrimManager<B, 24, 12>,
    sample: &mut Sample,
    release: impl FnOnce(),
) {
    let start = Instant::now();
    let report = db.try_trim(trimmer, Spare::None);
    let response = Instant::now();
    sample.elapsed = (response - start).as_nanos();
    sample.attempts = report.attempts;
    sample.conflicts = report.conflicts;
    let bytes = (3 * size_of::<B::Cell>()) as u64;
    match report.result {
        Ok(TrimOutcome::Removed { id: 1, bytes: n }) if n == bytes => sample.extra = Some(0),
        Err(GrowthError::Stm(Error::RetryLimit { .. })) => sample.retry_limit = true,
        #[cfg(feature = "snapshot")]
        Ok(TrimOutcome::Retired { id: 1, bytes: n }) if n == bytes => sample.pending = n,
        other => panic!("unexpected trim: {other:?}"),
    }
    release();
    #[cfg(feature = "snapshot")]
    if sample.pending != 0 {
        for poll in 1..=RECLAIM_CAP {
            sample.polls = poll;
            match db.try_reclaim() {
                Ok(Some(TrimOutcome::Removed { id: 1, bytes: n })) if n == bytes => {
                    sample.extra = Some(response.elapsed().as_nanos());
                    break;
                }
                Err(GrowthError::InProgress) => thread::yield_now(),
                other => panic!("unexpected reclaim: {other:?}"),
            }
        }
    }
}

fn manage<B: SegmentedBackend>(held: bool) {
    let db = new_db::<B>();
    let policy = Policy::max_attempts(MANAGER_ATTEMPTS)
        .unwrap()
        .with_instruction_budget(512);
    let mut manager = Manager::new(policy).unwrap();
    let mut trimmer = Db::<B>::trim_manager(policy, 2).unwrap();
    let shortage = workload::push::bind(&db, db.pool(), 43)
        .unwrap()
        .run(&mut Context::new(), policy)
        .result
        .unwrap_err();
    assert!(matches!(
        shortage,
        SegmentedError::PoolExhausted { required: 1, .. }
    ));
    let ready = db
        .reserve(shortage, &mut manager)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut manager)
        .unwrap();
    if held {
        ready.publish(&mut manager).result.unwrap();
    } else {
        let (sample, result) = with_traffic(&db, |sample| {
            let start = Instant::now();
            let report = ready.publish(&mut manager);
            sample.elapsed = start.elapsed().as_nanos();
            sample.attempts = report.attempts;
            sample.conflicts = report.conflicts;
            sample.retry_limit = report.result.is_err();
            report.result
        });
        if let Err(failure) = result {
            assert!(matches!(
                failure.error,
                GrowthError::Stm(Error::RetryLimit { .. })
            ));
            assert_eq!(db.storage_info().unwrap().published, 1);
            // Complete a new request after join. Keep the timed failure.
            failure.prepared.publish(&mut manager).result.unwrap();
        }
        sample.emit::<B>("publish", READERS);
    }
    assert_eq!(db.storage_info().unwrap().published, 2);
    let sample = if held {
        let mut scratch = B::scratch::<2, 0>();
        let mut reader = db.begin(&mut scratch).unwrap();
        assert_eq!(reader.read(header::ROOT), Ok(5));
        let mut sample = Sample::default();
        trim(&db, &mut trimmer, &mut sample, || {
            #[cfg(feature = "snapshot")]
            if B::ID != "global-try" {
                assert_eq!(
                    db.storage_info().unwrap().retiring_bytes,
                    (3 * size_of::<B::Cell>()) as u64
                );
                assert_eq!(db.try_reclaim(), Err(GrowthError::InProgress));
            }
            thread::sleep(Duration::from_micros(HOLD_US));
            reader.abort();
        });
        assert_eq!(
            sample.retry_limit,
            !cfg!(feature = "snapshot") || B::ID == "global-try"
        );
        assert_eq!(sample.pending != 0, !sample.retry_limit);
        sample
    } else {
        with_traffic(&db, |sample| trim(&db, &mut trimmer, sample, || {})).0
    };
    // Cleanup is a separate, untimed request and cannot convert a failure to success.
    if sample.retry_limit {
        assert_eq!(db.storage_info().unwrap().published, 2);
        assert!(matches!(
            db.try_trim(&mut trimmer, Spare::None).result,
            Ok(TrimOutcome::Removed { id: 1, .. })
        ));
    }
    #[cfg(feature = "snapshot")]
    if sample.pending != 0 && sample.extra.is_none() {
        assert!(matches!(
            db.try_reclaim(),
            Ok(Some(TrimOutcome::Removed { id: 1, .. }))
        ));
    }
    verify(db, 2);
    sample.emit::<B>(
        if held { "held_trim" } else { "trim" },
        if held { 1 } else { READERS },
    );
}

fn run<B: SegmentedBackend>(requests: usize, samples: usize) {
    for workers in [1, 2, 4, 8] {
        normal::<B>(workers, requests);
    }
    for _ in 0..samples {
        manage::<B>(false);
    }
    manage::<B>(true);
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|s| s.parse::<usize>().unwrap());
    let requests = args.next().unwrap();
    let samples = args.next().unwrap();
    assert!(requests > 0 && requests.is_multiple_of(8) && samples > 0);
    run::<GlobalLock>(requests, samples);
    run::<Tl2>(requests, samples);
    run::<Norec>(requests, samples);
}
