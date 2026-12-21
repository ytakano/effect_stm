//! Untimed companion to the container comparison. The access recorder is
//! only instantiated in the second pass, outside the stack probe.
#![forbid(unsafe_code)]
use std::{cell::RefCell, collections::BTreeSet, hint::black_box};
use stm::{Attempt, Backend, Fault, Policy};
use stm_backends::{GlobalLock, Norec, Tl2};
#[cfg(feature = "explicit-layout")]
use stm_workloads::bench_containers::explicit as c;
#[cfg(not(feature = "explicit-layout"))]
use stm_workloads::bench_containers::lanes as c;

#[cfg(feature = "explicit-layout")]
type Scratch<B> = c::Context<B, 256, 256>;
#[cfg(not(feature = "explicit-layout"))]
type Scratch<B> = c::Context<B>;

fn empty<B: Backend>() -> c::Stm<B> {
    #[cfg(feature = "explicit-layout")]
    {
        c::Stm::new()
    }
    #[cfg(not(feature = "explicit-layout"))]
    {
        c::Stm::new().unwrap()
    }
}
fn policy() -> Policy {
    Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

#[inline(never)]
fn marker() {
    black_box(());
}
#[inline(never)]
fn warm() {
    black_box(&mut [0u8; 1024 * 1024]);
}
#[inline(never)]
fn initialize<B: Backend>() -> (c::Stm<B>, Scratch<B>) {
    (empty(), Scratch::new())
}
#[inline(never)]
fn composite<B: Backend>(db: &c::Stm<B>, cx: &mut Scratch<B>) -> u32 {
    c::cw_a::bind(db).unwrap().run(cx, policy()).result.unwrap()
}
fn probe<B: Backend>() {
    println!(
        "store,{},{},{}",
        B::ID,
        size_of::<c::Stm<B>>(),
        size_of::<Scratch<B>>()
    );
    marker();
    let (db, mut cx) = initialize::<B>();
    marker();
    for k in 0..24 {
        c::qi_a::bind(&db, k)
            .unwrap()
            .run(&mut cx, policy())
            .result
            .unwrap();
        #[cfg(not(feature = "explicit-layout"))]
        use c::mi4_a as insert;
        #[cfg(feature = "explicit-layout")]
        use c::mi8_a as insert;
        insert::bind(&db, k)
            .unwrap()
            .run(&mut cx, policy())
            .result
            .unwrap();
    }
    marker();
    assert_eq!(black_box(composite(&db, &mut cx)), 0);
    marker();
}

#[derive(Default)]
struct Counts {
    reads: BTreeSet<usize>,
    writes: BTreeSet<usize>,
    operations: usize,
}
thread_local! {static TRACE:RefCell<Counts>=RefCell::default();}
struct Record;
struct Log<T>(T);
impl Backend for Record {
    const ID: &'static str = "resource-probe";
    type Store<const N: usize> = <GlobalLock as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = <GlobalLock as Backend>::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Log<<GlobalLock as Backend>::Tx<'a, N, R, W>>;
    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        GlobalLock::init(initial)
    }
    fn into_values<const N: usize>(db: Self::Store<N>) -> [u32; N] {
        GlobalLock::into_values(db)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        GlobalLock::scratch()
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        db: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        TRACE.set(Counts::default());
        GlobalLock::begin(db, cx).map(Log)
    }
}
impl<T: Attempt> Attempt for Log<T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        TRACE.with_borrow_mut(|c| {
            c.operations += 1;
            if !c.writes.contains(&slot) {
                c.reads.insert(slot);
            }
        });
        self.0.read(slot)
    }
    fn write(&mut self, slot: usize, v: u32) -> Result<(), Fault> {
        TRACE.with_borrow_mut(|c| {
            c.operations += 1;
            c.writes.insert(slot);
        });
        self.0.write(slot, v)
    }
    fn commit(self) -> Result<(), Fault> {
        self.0.commit()
    }
    fn abort(self) {
        self.0.abort()
    }
}
fn main() {
    warm();
    println!("type,backend,store_bytes,context_bytes");
    probe::<GlobalLock>();
    probe::<Tl2>();
    probe::<Norec>();
    println!(
        "type,transaction,max_reads,max_writes,max_accesses,read_bound,write_bound,K,temp_words"
    );
    let mut peaks = std::collections::BTreeMap::<&str, [usize; 7]>::new();
    let (mut db, mut cx) = initialize::<Record>();
    macro_rules! run{
        ($op:ident $(,$v:expr)*)=>{{
            let report=c::$op::bind(&db,$($v),*).unwrap().run_metered(&mut cx,policy().with_instruction_budget(c::$op::K));
            report.result.unwrap();
            let t=TRACE.take();
            assert!(t.reads.len()<=c::$op::READ_BOUND as usize && t.writes.len()<=c::$op::WRITE_BOUND as usize);
            let row=peaks.entry(stringify!($op)).or_default();
            for (a,b) in row.iter_mut().zip([t.reads.len(),t.writes.len(),t.operations,c::$op::READ_BOUND as usize,c::$op::WRITE_BOUND as usize,c::$op::K as usize,c::$op::TEMP_WORDS as usize]){*a=(*a).max(b);}
        }};
    }
    for i in 0..24 {
        run!(qi_a, i);
        #[cfg(feature = "explicit-layout")]
        run!(mi8_a, i);
        #[cfg(not(feature = "explicit-layout"))]
        run!(mi4_a, i);
        run!(ri_a, i);
        #[cfg(feature = "explicit-layout")]
        run!(di_a, i);
        run!(li_a, i);
    }
    for i in 0..24 {
        run!(cw_a);
        run!(cr_a);
        run!(qw_a);
        run!(qr_a);
        run!(rw_a);
        run!(rr_a);
        run!(lw_a);
        run!(lr_a, i);
        #[cfg(feature = "explicit-layout")]
        run!(dw_a);
        #[cfg(feature = "explicit-layout")]
        run!(dr_a);
    }
    macro_rules! trees {
        ($init:ident,$read:ident,$write:ident,$scan:ident) => {{
            db = empty::<Record>();
            for i in 0..24 {
                run!($init, i);
            }
            for i in 0..24 {
                run!($read, i);
                run!($scan, i, 24);
                run!($write, i);
            }
        }};
    }
    trees!(mi4_a, mr4_a, mw4_a, mg4_a);
    #[cfg(feature = "explicit-layout")]
    trees!(mi8_a, mr8_a, mw8_a, mg8_a);
    #[cfg(feature = "explicit-layout")]
    trees!(mi16_a, mr16_a, mw16_a, mg16_a);
    trees!(si4_a, sr4_a, sw4_a, sg4_a);
    #[cfg(feature = "explicit-layout")]
    trees!(si8_a, sr8_a, sw8_a, sg8_a);
    #[cfg(feature = "explicit-layout")]
    trees!(si16_a, sr16_a, sw16_a, sg16_a);
    for (name, [r, w, x, rb, wb, k, t]) in peaks {
        println!("access,{name},{r},{w},{x},{rb},{wb},{k},{t}");
    }
}
