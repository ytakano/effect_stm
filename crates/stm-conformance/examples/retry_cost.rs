//! Controlled host dispatch and a separate, instrumented latency pass.
//! See retry_ordinary.rs for the identical pre-wait update loop.
//! On Linux, `retry_cost N --pin WRITER,READER` pins the threaded pass.
#![forbid(unsafe_code)]
#[path = "retry_cost/clock.rs"]
mod clock;
#[path = "retry_ordinary.rs"]
mod ordinary;
use clock::Timed;
use ordinary::{backends, policy, ticks};
use std::{
    hint::black_box,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use stm::{
    AttemptLog, Backend, WaitPolicy, WaitPoll, WaitRegistry, WaitStats,
    spi::{ParkPort, WaitInterrupt, WaitPort},
};
use stm_host::HostWaitPort;
use ticks::{Context, Stm, publish, watch};

const Q: usize = 4;
const WAIT: WaitPolicy = WaitPolicy::max_resubmissions(3);

fn distribution(backend: &str, case: &str, mut times: Vec<u128>) {
    times.sort_unstable();
    let at = |p: usize| times[(p * times.len()).div_ceil(100) - 1];
    println!(
        "latency backend={backend} case={case} samples={} p50_ns={} p95_ns={} p99_ns={} max_ns={}",
        times.len(),
        at(50),
        at(95),
        at(99),
        at(100)
    );
}

fn registration(n: u32) {
    let registry = WaitRegistry::new(HostWaitPort::<Q>::new());
    let mut register = Vec::with_capacity(n as usize);
    let mut release = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let a = Instant::now();
        let handle = black_box(registry.register().unwrap());
        let b = Instant::now();
        drop(handle);
        let c = Instant::now();
        register.push(b.checked_duration_since(a).unwrap().as_nanos());
        release.push(c.checked_duration_since(b).unwrap().as_nanos());
    }
    distribution("host", "register", register);
    distribution("host", "unregister", release);
}

fn zero<B: Backend>(n: u32)
where
    for<'t> B::Tx<'t, { ticks::CELLS }, { ticks::READ_BOUND }, { ticks::WRITE_BOUND }>: AttemptLog,
{
    let disabled = Stm::<B>::new().unwrap();
    let db = Stm::<B>::new()
        .unwrap()
        .with_waiters::<Q, _>(HostWaitPort::new());
    let mut cx = Context::<B>::new();
    let p = policy();
    ordinary::updates::<B>("zero", n, |epoch| {
        publish::bind(&db, epoch).unwrap().run(&mut cx, p)
    });
    assert_eq!(db.into_values().epoch, 2 * n);
    let db = Stm::<B>::new()
        .unwrap()
        .with_waiters::<Q, _>(HostWaitPort::new());
    let future = watch::bind(&db, 1).unwrap().run_async(&mut cx, p, WAIT);
    println!(
        "size backend={} slots={Q} ordinary={} enabled={} registry={} port={} context={} future={}",
        B::ID,
        size_of_val(&disabled),
        size_of_val(&db),
        size_of::<WaitRegistry<HostWaitPort<Q>, Q>>(),
        size_of::<HostWaitPort<Q>>(),
        size_of::<Context<B>>(),
        size_of_val(&future)
    );
}

#[derive(Default, Debug, PartialEq)]
struct Totals {
    successes: u64,
    attempts: u64,
    conflicts: u64,
    retries: u64,
    resubmissions: u64,
    suspensions: u64,
    wakes: u64,
    spurious: u64,
    still_false: u64,
}
impl Totals {
    fn write(&mut self, attempts: u32, conflicts: u32) {
        self.successes += 1;
        self.attempts += u64::from(attempts);
        self.conflicts += u64::from(conflicts);
    }
    fn read(&mut self, s: WaitStats) {
        assert!(!s.saturated);
        self.successes += 1;
        self.attempts += s.attempts;
        self.conflicts += s.conflicts;
        self.retries += s.retries;
        self.resubmissions += u64::from(s.resubmissions);
        self.suspensions += s.suspensions;
        self.wakes += s.wakes;
        self.spurious += s.spurious;
        // The first request and mandatory recheck both saw the old epoch.
        self.still_false += s.retries.checked_sub(2).unwrap();
    }

    fn check(&self, updates: u64, readers: u64, still_false: u64) {
        assert_eq!(self.successes, updates + readers);
        assert_eq!(self.still_false, still_false);
        assert_eq!(self.retries, 2 * readers + still_false);
        assert_eq!(self.resubmissions, self.retries);
        assert_eq!(
            self.attempts,
            self.successes + self.retries + self.conflicts
        );
        assert_eq!(self.suspensions, self.wakes);
        assert_eq!(self.wakes, readers + still_false + self.spurious);
    }
}

impl std::fmt::Display for Totals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            successes,
            attempts,
            conflicts,
            retries,
            resubmissions,
            suspensions,
            wakes,
            spurious,
            still_false,
        } = self;
        write!(
            f,
            "successes={successes} attempts={attempts} conflicts={conflicts} retries={retries} resubmissions={resubmissions} suspensions={suspensions} wakes={wakes} spurious={spurious} still_false={still_false} resubmissions_per_success={:.4}",
            *resubmissions as f64 / *successes as f64
        )
    }
}

// Every round advances the same store twice. Half the mixed observers
// require the second advance. Always resume in registration order.
fn events<B: Backend, const TIMED: bool>(
    n: u32,
    case: &str,
    observers: usize,
    mixed: bool,
) -> Totals
where
    for<'t> B::Tx<'t, { ticks::CELLS }, { ticks::READ_BOUND }, { ticks::WRITE_BOUND }>: AttemptLog,
{
    let db = Stm::<B>::new()
        .unwrap()
        .with_waiters::<Q, _>(HostWaitPort::new());
    let mut writer = Context::<B>::new();
    let mut readers: [_; Q] = std::array::from_fn(|_| Context::<B>::new());
    let p = policy();
    let samples = n as usize * (observers + if mixed { observers / 2 } else { 0 });
    let mut times = Vec::with_capacity(if TIMED { samples } else { 0 });
    let mut totals = Totals::default();
    let start = Instant::now();
    for round in 0..n {
        let first = 2 * round + 1;
        let target = |i: usize| first + u32::from(mixed && i >= observers / 2);
        let mut waiting = [const { None }; Q];
        for (i, reader) in readers.iter_mut().take(observers).enumerate() {
            let watch = watch::bind(&db, target(i)).unwrap();
            let WaitPoll::Pending(task) = watch.poll(reader, p, WAIT) else {
                panic!("expected pending")
            };
            waiting[i] = Some(task);
        }
        for epoch in [first, first + 1] {
            let r = black_box(
                publish::bind(&db, black_box(epoch))
                    .unwrap()
                    .run(&mut writer, p),
            );
            let commit = TIMED.then(clock::committed);
            assert_eq!(r.result, Ok(epoch));
            totals.write(r.attempts, r.conflicts);
            for (i, slot) in waiting.iter_mut().take(observers).enumerate() {
                let Some(task) = slot.take() else { continue };
                if TIMED {
                    clock::arm_clock();
                }
                let next = task.resume();
                if let Some(commit) = commit {
                    times.push(
                        clock::started()
                            .checked_duration_since(commit)
                            .unwrap()
                            .as_nanos(),
                    );
                }
                match next {
                    WaitPoll::Pending(task) => {
                        assert!(epoch < target(i));
                        *slot = Some(task);
                    }
                    WaitPoll::Ready(done) => {
                        assert_eq!(epoch, target(i));
                        assert_eq!(done.error, None);
                        assert_eq!(done.last.unwrap().result, Ok(epoch));
                        totals.read(done.stats);
                    }
                }
            }
        }
        assert!(waiting.iter().all(Option::is_none));
    }
    let elapsed = start.elapsed();
    assert_eq!(db.into_values().epoch, 2 * n);
    let reads = u64::from(n) * observers as u64;
    totals.check(2 * u64::from(n), reads, samples as u64 - reads);
    assert_eq!(totals.spurious, 0);
    if TIMED {
        assert_eq!(times.len(), samples);
        distribution(B::ID, case, times);
    } else {
        println!(
            "rate backend={} case={case} updates={} elapsed_ns={} updates_s={:.0} {totals}",
            B::ID,
            2 * n,
            elapsed.as_nanos(),
            f64::from(2 * n) / elapsed.as_secs_f64()
        );
    }
    totals
}

// The publisher may run just before or after the OS parks the reader.
struct Ready {
    host: HostWaitPort<1>,
    signal: mpsc::SyncSender<()>,
    sent: AtomicBool,
}
impl WaitPort<1> for Ready {
    fn storage(&self) -> stm::spi::WaitStorageRef<'_> {
        self.host.storage()
    }
    fn register(&self, slot: usize) {
        self.sent.store(false, SeqCst);
        self.host.register(slot);
    }
    fn unregister(&self, slot: usize) {
        self.host.unregister(slot);
    }
    fn wake(&self, slot: usize) {
        self.host.wake(slot);
    }
    fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
        self.host.interruption(slot)
    }
}
impl ParkPort<1> for Ready {
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt> {
        if !self.sent.swap(true, SeqCst) {
            clock::arm_clock();
            self.signal.try_send(()).unwrap();
        }
        self.host.park_if_armed(slot, armed)
    }
}

fn requested_cpus() -> Option<(u32, u32)> {
    let mut args = std::env::args().skip(2);
    let flag = args.next()?;
    if !cfg!(target_os = "linux") {
        panic!("--pin requires Linux");
    }
    assert_eq!(flag, "--pin");
    let cpus = args.next().expect("expected WRITER,READER CPU numbers");
    let (writer, reader) = cpus.split_once(',').expect("expected WRITER,READER");
    assert!(args.next().is_none(), "unexpected extra argument");
    Some((writer.parse().unwrap(), reader.parse().unwrap()))
}

fn pin_thread(role: &str, cpu: u32) {
    let path = std::fs::read_link("/proc/thread-self").unwrap();
    let tid = path.file_name().unwrap().to_str().unwrap();
    let cpu = cpu.to_string();
    let result = std::process::Command::new("taskset")
        .args(["-pc", &cpu, tid])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "taskset failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .unwrap()
        .trim();
    assert_eq!(allowed, cpu);
    println!("pin role={role} tid={tid} allowed={allowed}");
}

fn threaded(n: u32, cpus: Option<(u32, u32)>) {
    type B = Timed<stm_backends::Tl2>;
    let limit = Duration::from_secs(10);
    let (signal, parked) = mpsc::sync_channel(1);
    let port = Ready {
        host: HostWaitPort::with_timeout(limit),
        signal,
        sent: AtomicBool::new(false),
    };
    let db = Stm::<B>::new().unwrap().with_waiters::<1, _>(port);
    let mut writer = Context::<B>::new();
    let mut reader = Context::<B>::new();
    let p = policy();
    let mut totals = Totals::default();
    let mut commits = Vec::with_capacity(n as usize);
    let mut begins = Vec::with_capacity(n as usize);
    let mut stats = Vec::with_capacity(n as usize);
    if let Some((cpu, _)) = cpus {
        pin_thread("writer", cpu);
    }
    thread::scope(|scope| {
        scope.spawn(|| {
            if let Some((_, cpu)) = cpus {
                pin_thread("reader", cpu);
            }
            for epoch in 1..=n {
                let done = watch::bind(&db, epoch)
                    .unwrap()
                    .run_wait(&mut reader, p, WAIT);
                assert_eq!(done.error, None);
                assert_eq!(done.last.unwrap().result, Ok(epoch));
                begins.push(clock::started());
                stats.push(done.stats);
            }
        });
        for epoch in 1..=n {
            parked.recv_timeout(limit).unwrap();
            let r = publish::bind(&db, epoch).unwrap().run(&mut writer, p);
            commits.push(clock::committed());
            assert_eq!(r.result, Ok(epoch));
            totals.write(r.attempts, r.conflicts);
        }
    });
    assert_eq!(begins.len(), commits.len());
    for s in stats {
        totals.read(s);
    }
    totals.check(u64::from(n), u64::from(n), 0);
    let ns = begins
        .into_iter()
        .zip(commits)
        .map(|(b, c)| b.checked_duration_since(c).unwrap().as_nanos())
        .collect();
    distribution(B::ID, "threaded", ns);
    println!(
        "counts backend={} case=threaded updates={n} {totals}",
        B::ID
    );
}

fn main() {
    let n = ordinary::rounds();
    let cpus = requested_cpus();
    ordinary::main();
    registration(n);
    backends::for_backends!(B => {
        zero::<B>(n);
        for (case, k, mixed) in [("one",1,false),("same",Q,false),("mixed",Q,true)] {
            let plain = events::<B,false>(n,case,k,mixed);
            let timed = events::<Timed<B>,true>(n,case,k,mixed);
            assert_eq!(plain,timed);
        }
    });
    threaded(n, cpus);
}
