//! QEMU board image. Architecture-specific startup and exception entry live in start.S.
#![no_std]
#[cfg(feature = "boundaries")]
mod boundaries;
#[cfg(all(
    feature = "emulated-atomic64",
    not(all(target_arch = "arm", target_os = "none", not(target_has_atomic = "64")))
))]
compile_error!("emulated-atomic64 requires the privileged single-core M55 board");
#[cfg(feature = "probes")]
mod probes;
#[cfg(all(feature = "probes", not(target_arch = "arm")))]
mod smp;
#[cfg(feature = "probes")]
mod tasks;

use effect_stm::{Backend, Fault, Policy, backends::*, containers::Failure};
#[cfg(any(feature = "dctl", feature = "dcotl"))]
use stm_baremetal::bank;

#[cfg(any(
    all(feature = "version32", feature = "version64"),
    not(any(feature = "version32", feature = "version64"))
))]
compile_error!("select exactly one version width for the board image");

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

effect_stm::stm_module! {
    pub mod pool {
        pub struct Node { value: u32, next: Ref<Node> }
        pub shared { nodes: Pool<Node, 1>, root: Ref<nodes> }

        pub transaction put(v: u32, cancel: bool) -> u32 {
            let p = alloc(nodes);
            write(nodes[p].value, v);
            write(root, p);
            if cancel { abort(2); }
            v
        }

        pub transaction take() -> u32 {
            let p = read(root);
            let v = read(nodes[p].value);
            write(root, null(nodes));
            free(nodes, p);
            v
        }
    }
}

#[inline(never)]
fn verify<B: Backend>() -> bool {
    let Ok(t) = stm_baremetal::trial::<B>() else {
        return false;
    };
    if t.cancelled.result != Err(Failure::Stm(Fault::Aborted(1)))
        || t.repeated.result != Ok(900)
        || t.balances != [900, 600]
        || (t.cancelled.attempts, t.repeated.attempts) != (1, 1)
    {
        return false;
    }
    let db = pool::Stm::<B>::new().unwrap();
    let mut cx = pool::Context::<B>::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(pool::put::K.max(pool::take::K));
    let capped = pool::put::bind(&db, 1, false)
        .unwrap()
        .run_metered(&mut cx, policy.with_instruction_budget(1));
    if capped.result != Err(Failure::Stm(Fault::Budget)) || capped.attempts != 1 {
        return false;
    }
    let cancelled = pool::put::bind(&db, 1, true).unwrap().run(&mut cx, policy);
    if cancelled.result != Err(Failure::Stm(Fault::Aborted(2))) {
        return false;
    }
    for v in [42, 77] {
        if pool::put::bind(&db, v, false)
            .unwrap()
            .run(&mut cx, policy)
            .result
            != Ok(v)
            || pool::take::bind(&db).unwrap().run(&mut cx, policy).result != Ok(v)
        {
            return false;
        }
    }
    true
}

// A different DCTL/DCOTL worker must first advance the shared clock.
#[cfg(any(feature = "dctl", feature = "dcotl"))]
fn limit<B: Backend>() -> bool {
    let db = bank::Stm::<B>::new().unwrap();
    let mut a = bank::Context::<B>::new();
    let mut b = bank::Context::<B>::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(bank::transfer::K);
    let tx = bank::transfer::bind(&db, 100, false).unwrap();
    let x = tx.run(&mut a, policy);
    let y = tx.run(&mut b, policy);
    let z = tx.run(&mut b, policy);
    x.result == Ok(900)
        && matches!(
            y.result,
            Err(Failure::RetryLimit {
                last: effect_stm::ConflictReason::Read
            })
        )
        && y.attempts == 1
        && y.conflicts == 1
        && z.result == Ok(800)
        && db.into_values().balances == [800, 700]
}

macro_rules! select {
    ($feature:literal, $name:ident, $wide:ident, $narrow:ident) => {
        #[cfg(all(feature=$feature,feature="version64"))]
        type $name = $wide;
        #[cfg(all(feature=$feature,feature="version32"))]
        type $name = $narrow;
    };
}

select!("ss-stm", Ss, SsStm, SsStm32);
select!("tl2", Tl, Tl2, Tl232);
select!("norec", Nr, Norec, Norec32);
select!("dctl", Dc, Dctl, Dctl32);
select!("dcotl", Do, Dcotl, Dcotl32);
select!("2plsf", Pl, TwoPlsf, TwoPlsf32);
select!("multiverse", Mv, Multiverse, Multiverse32);

select!("probes", PlFast, TwoPlsfNoWait, TwoPlsfNoWait32);

#[cfg(feature = "probes")]
fn guarded() -> bool {
    use effect_stm::Controlled;
    use probes::Mask;
    verify::<PlFast>()
        && verify::<Controlled<Ss, Mask>>()
        && verify::<Controlled<GlobalLock, Mask>>()
        && verify::<Controlled<Tl, Mask>>()
        && verify::<Controlled<Nr, Mask>>()
        && verify::<Controlled<Dc, Mask>>()
        && verify::<Controlled<Do, Mask>>()
        && verify::<Controlled<PlFast, Mask>>()
        && verify::<Controlled<Mv, Mask>>()
        && !probes::masked()
}

/// # Safety
/// Startup invokes this exactly once on the privileged primary CPU, after
/// initializing RAM, stacks and, for probes, the interrupt vectors.
#[unsafe(no_mangle)]
unsafe extern "C" fn run_trials() -> u32 {
    let mut flags = 0;
    macro_rules! check {
        ($feature:literal, $bit:literal, $test:expr) => {
            #[cfg(feature=$feature)]
            if $test {
                flags |= 1 << $bit;
            }
        };
    }
    check!("ss-stm", 0, verify::<Ss>());
    check!("global", 1, verify::<GlobalLock>());
    check!("tl2", 2, verify::<Tl>());
    check!("norec", 3, verify::<Nr>());
    check!("dctl", 4, verify::<Dc>() && limit::<Dc>());
    check!("dcotl", 5, verify::<Do>() && limit::<Do>());
    check!("2plsf", 6, verify::<Pl>());
    check!("multiverse", 7, verify::<Mv>());
    #[cfg(feature = "probes")]
    {
        flags |= u32::from(guarded()) << 13;
        #[cfg(feature = "boundaries")]
        {
            flags |= u32::from(boundaries::run()) << 12;
        }
        flags |= probes::run() << 8;
    }
    flags
}
