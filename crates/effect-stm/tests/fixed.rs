#![forbid(unsafe_code)]
#![cfg(feature = "ss-stm")]

use effect_stm::{ConflictReason, containers::Symbols, prelude::*};

#[cfg(any(feature = "version64", not(feature = "version32")))]
type DefaultBackend = SsStm;
#[cfg(all(feature = "version32", not(feature = "version64")))]
type DefaultBackend = SsStm32;

// Existing DSL declarations can use the new API names.
effect_stm::stm_module! {
    pub mod jobs {
        pub struct Worker { id: u64 }
        pub shared { pending: Queue<Worker, 1>, fallback: Worker }
        pub transaction new(job: Worker) -> u32 {
            pending.push_back(job);
            pending.len()
        }
        pub transaction with_initial() -> Worker {
            or_else({ check(pending.len() > 0); pending.pop_front() }, { read(fallback) })
        }
        pub transaction choose(call: Worker, policy: Worker, None: bool, useFirst: bool) -> Worker {
            if None { return read(fallback); }
            if useFirst { return call; }
            policy
        }
    }
}

#[test]
fn required_initial_value_and_typed_queue() {
    let fallback = jobs::Worker { id: 1 };
    let job = jobs::Worker { id: u64::MAX };
    let db: jobs::Stm<DefaultBackend> = jobs::with_initial(jobs::Initial { fallback }).unwrap();
    let mut worker = db.worker();
    assert_eq!(worker.new(job), Ok(1));
    assert_eq!(worker.new(fallback), Err(Failure::Full));
    assert_eq!(worker.with_initial(), Ok(job));
    assert_eq!(worker.with_initial(), Ok(fallback));
    assert_eq!(worker.choose(job, fallback, false, true), Ok(job));
    assert_eq!(worker.choose(job, fallback, false, false), Ok(fallback));
    assert_eq!(db.into_values().pending().len(), 0);
}

stm_module! {
    pub mod names {
        pub shared { registered: Set<SymbolId, 2> }
        pub transaction register(id: SymbolId) -> bool { registered.insert(id) }
    }
}

#[test]
fn both_constructors_preserve_symbol_ownership() {
    let table = Symbols::new(["a"]).unwrap();
    let foreign = Symbols::new(["a"]).unwrap();
    for db in [
        names::new(&table).unwrap(),
        names::with_initial(names::Initial::default(), &table).unwrap(),
    ] {
        let mut worker = db.worker();
        assert_eq!(
            worker.register(foreign.id("a").unwrap()),
            Err(Failure::Invalid)
        );
        assert_eq!(worker.register(table.id("a").unwrap()), Ok(true));
        assert_eq!(db.into_values().registered().len(), 1);
    }
}

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction increment() -> u32 {
            write(count, read(count) + 1);
            read(count)
        }
    }
}

stm_module! {
    pub mod batch {
        pub shared { pending: Queue<u32, 32> }
        pub transaction count() -> u32 { pending.len() }
        pub transaction fill() -> u32 {
            for i in 0..32 { pending.push_back(i); }
            pending.len()
        }
    }
}

#[test]
fn default_budget_covers_the_verified_long_path() {
    let db: batch::Stm<DefaultBackend> = batch::new().unwrap();
    let policy = Policy::max_attempts(3).unwrap();
    assert!(batch::fill::K > policy.instruction_budget());
    let mut worker = db.worker_with(policy);
    assert_eq!(worker.fill(), Err(Failure::Stm(Fault::Budget)));
    assert_eq!(worker.count(), Ok(0));
    assert_eq!(db.worker().fill(), Ok(32));
    assert!(db.into_values().pending().eq(0..32));
}

#[cfg(not(feature = "version-groups"))]
#[test]
fn cargo_opt_out_keeps_a_separate_version_per_word() {
    stm_module! {
        pub mod totals {
            pub shared { amount: u64 = 0 }
            pub transaction add(n:u64) -> u64 {
                write(amount, read(amount) + n);
                read(amount)
            }
        }
    }
    let db: effect_stm::DefaultStm<totals::Initial> = totals::new().unwrap();
    let _: &totals::Stm<DefaultBackend> = &db;
    for db in [db, totals::new_ungrouped().unwrap()] {
        assert_eq!(db.worker().add(u64::MAX), Ok(u64::MAX));
        assert_eq!(db.worker().add(1), Err(Failure::Stm(Fault::Arithmetic)));
        assert_eq!(db.into_values().amount, u64::MAX);
    }
}

// A fixed number of failed starts per scratch space, then a real transaction.
// Starting the next request with a new context would repeat the failures.
struct Contended<const FAILURES: u32>;
impl<const FAILURES: u32> Backend for Contended<FAILURES> {
    const ID: &'static str = "contended";
    type Store<const N: usize> = <DefaultBackend as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> =
        (u32, <DefaultBackend as Backend>::Scratch<R, W>);
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        <DefaultBackend as Backend>::Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        DefaultBackend::init(initial)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        DefaultBackend::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        (FAILURES, DefaultBackend::scratch())
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        if scratch.0 > 0 {
            scratch.0 -= 1;
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        DefaultBackend::begin(store, &mut scratch.1)
    }
}

#[test]
fn three_attempts_include_the_initial_begin_and_reuse_scratch() {
    let db = counter::Stm::<Contended<2>>::new().unwrap();
    assert_eq!(db.worker().increment(), Ok(1));
    let db = counter::Stm::<Contended<3>>::new().unwrap();
    let mut worker = db.worker();
    let limit = Err(Failure::RetryLimit {
        last: ConflictReason::Begin,
    });
    assert_eq!(worker.increment(), limit);
    assert_eq!(worker.increment(), Ok(1));
    let mut single = db.worker_with(Policy::max_attempts(1).unwrap());
    for _ in 0..3 {
        assert_eq!(single.increment(), limit);
    }
    assert_eq!(single.increment(), Ok(2));
    assert_eq!(db.into_values().count, 2);
}
