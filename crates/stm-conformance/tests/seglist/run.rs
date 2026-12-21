//! Invoke a newly bound generated call. Never carry a reference across attempts.
use super::model::*;
use stm::{Backend, ConflictReason, Fault, Policy, PoolOwner, SegmentedReport};
use stm_backends::{Dcotl, DcotlWithCounters, Dctl, DctlWithCounters};
use stm_spi::{Attempt, SegmentedBackend, SegmentedStore};

pub fn call<B: SegmentedBackend>(
    db: &Db<B>,
    cx: &mut Context<B>,
    op: Op,
    policy: Policy,
) -> SegmentedReport<Value> {
    macro_rules! run {
        ($name:ident,$result:ident $(,$arg:expr)*)=>{{
            let r=seglist::$name::bind(db,db.pool() $(,$arg)*).unwrap().run(cx,policy);
            SegmentedReport{result:r.result.map(Value::$result),attempts:r.attempts,conflicts:r.conflicts}
        }};
    }
    match op {
        Op::Push(x) => run!(push, Word, x),
        Op::Pop => run!(pop, Pair),
        Op::Replace(x, y, cancel) => run!(replace_pair, Word, x, y, cancel),
        Op::Sum(cancel) => run!(sum, Word, cancel),
    }
}

pub fn deferred_clock<B: Backend>() -> bool {
    matches!(
        B::ID,
        Dctl::ID | Dcotl::ID | DctlWithCounters::ID | DcotlWithCounters::ID
    )
}

fn read_image(tx: &mut impl Attempt) -> Result<(Image, usize), Fault> {
    let mut state = [0; 22];
    let k = tx.read(4)?;
    assert!((1..=2).contains(&k));
    let n = 14 + 4 * k as usize;
    for (slot, value) in state[..n].iter_mut().enumerate() {
        *value = tx.read(slot)?;
    }
    Ok((state, n))
}

// Outside scheduled attempts, a different DCTL/DCOTL worker can conflict
// with the last writer at the current tick. That conflict advances the
// clock, so one fresh read of the entire quiescent store must suffice.
pub fn snapshot<B: SegmentedBackend>(db: &Db<B>) -> Image {
    let mut scratch = B::scratch::<22, 0>();
    let mut read = || {
        let mut tx = db.begin(&mut scratch).map_err(|e| match e {
            stm_spi::BeginError::Fault(f) => f,
            stm_spi::BeginError::Poisoned => panic!("poisoned store"),
        })?;
        match read_image(&mut tx) {
            Ok(image) => tx.commit().map(|_| image),
            Err(f) => {
                tx.abort();
                Err(f)
            }
        }
    };
    let (state, n) = match read() {
        Err(Fault::Conflict(ConflictReason::Read)) if deferred_clock::<B>() => read().unwrap(),
        result => result.unwrap(),
    };
    let mut probe = db.begin(&mut scratch).unwrap();
    assert_eq!(probe.read(n), Err(stm::Fault::OutOfBounds));
    probe.abort();
    state
}
