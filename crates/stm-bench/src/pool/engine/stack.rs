//! Untimed single-thread probe for the x86-64 debugger watermark script.
//! Each pair of markers brackets a call on this thread. The caller's frame,
//! the backing store and the other workers' stacks are outside the probe.
use super::*;
use crate::input::backend;
use crate::pool::{POLICIES, schedule::BACKENDS};
use std::hint::black_box;

#[inline(never)]
fn marker() {
    black_box(());
}

#[inline(never)]
fn touch() {
    black_box(&mut [0u8; 1024 * 1024]);
}

#[inline(never)]
fn user<B: SegmentedBackend>(db: &impl Driver<B>) -> Result<()> {
    let mut cx = Cx::<B>::new();
    for op in [Op::Push(1000), Op::Pop] {
        let r = execute(db, &mut cx, 0, Call::Request(0, op), 8, None);
        ensure!(r.result == Ok(1000), "stack probe failed {r:?}");
    }
    Ok(())
}

#[inline(never)]
fn probe<B: SegmentedBackend, M: SegmentedPolicy + Send + Sync, const N: usize>(
    group: &Group,
    policy: Policy,
) -> Result<()>
where
    Db<B, M, N>: Driver<B>,
{
    let c = &group.condition;
    let job = Job {
        group,
        policy,
        inputs: &Vec::new(),
        cpus: &[],
    };
    let op = Op::Push(1000);
    marker();
    let db = setup::<B, M, N>(c)?;
    if c.kind == Kind::Trim {
        management::prepare_trim(&db, op, 8)?;
    }
    marker();
    if c.kind == Kind::Steady {
        user::<B>(&db)?;
    } else {
        ensure!(
            management::measure(job, &db, op)?.success,
            "failed management probe"
        );
    }
    marker();
    black_box(db);
    Ok(())
}

pub(in crate::pool) fn run() -> Result<()> {
    use stm_backends::*;
    ensure!(!cfg!(feature = "diagnostic"), "use the normal pool build");
    touch();
    for backend in BACKENDS {
        for policy in POLICIES {
            for kind in [Kind::Steady, Kind::Grow, Kind::Trim] {
                let group = Group {
                    condition: Condition {
                        kind,
                        initial_free: match kind {
                            Kind::Steady => 4,
                            Kind::Grow => 0,
                            Kind::Trim => 64,
                        },
                        requests: if kind == Kind::Steady {
                            vec![2]
                        } else {
                            vec![]
                        },
                        readers: 0,
                        samples: 1,
                        attempts: 8,
                    },
                    mode: Mode::Latency,
                    seed: 101,
                    backend: backend.into(),
                    writer_id_bits: crate::writer::bits(backend, 64),
                    policies: POLICIES,
                    input_hash: String::new(),
                };
                macro_rules! call {
                    ($b:ty) => {{
                        macro_rules! run {
                            ($m:ty,$n:literal) => {
                                probe::<$b, $m, $n>(&group, policy)
                            };
                        }
                        select!(policy, run)
                    }};
                }
                match backend {
                    backend::SS_STM => call!(SsStm),
                    GlobalLock::ID => call!(GlobalLock),
                    backend::TL2 => call!(Tl2),
                    backend::NOREC => call!(Norec),
                    backend::DCTL => call!(Dctl),
                    backend::DCOTL => call!(Dcotl),
                    backend::TWO_PLSF => call!(TwoPlsf),
                    backend::MULTIVERSE => call!(Multiverse),
                    _ => bail!("unknown backend"),
                }?;
            }
        }
    }
    Ok(())
}
