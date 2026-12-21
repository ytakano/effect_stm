//! Identical logical operations under one lock, ordered container locks,
//! or one generated transaction. The measured key set never grows.
use super::lanes;
use super::{Action, Job, Request, Work};
use std::collections::{BTreeMap, BTreeSet, LinkedList, VecDeque};
use std::sync::Mutex;
use stm::{Backend, Policy, containers::Report};

pub(super) trait Engine: Sized + Sync {
    fn empty() -> anyhow::Result<Self>;
    type Scratch: Default;
    fn apply(&self, cx: &mut Self::Scratch, job: Job, op: Request) -> Report<u32>;
}

impl<B: Backend> Engine for lanes::Stm<B> {
    #[cfg(feature = "explicit-layout")]
    type Scratch = lanes::Context<B, 256, 256>;
    #[cfg(not(feature = "explicit-layout"))]
    type Scratch = lanes::Context<B>;

    fn empty() -> anyhow::Result<Self> {
        #[cfg(feature = "explicit-layout")]
        {
            Ok(Self::new())
        }
        #[cfg(not(feature = "explicit-layout"))]
        {
            Self::new().map_err(|e| anyhow::anyhow!("invalid container store: {e:?}"))
        }
    }

    fn apply(&self, cx: &mut Self::Scratch, job: Job, op: Request) -> Report<u32> {
        let Request { lane, key, action } = op;
        let policy = Policy::max_attempts(job.attempts)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        macro_rules! call {
            ($a:ident, $b:ident $(, $arg:expr)*) => {
                if lane == 0 {
                    lanes::$a::bind(self, $($arg),*).unwrap().run(cx, policy)
                } else {
                    lanes::$b::bind(self, $($arg),*).unwrap().run(cx, policy)
                }
            };
        }
        macro_rules! tree {
            ($la:ident $lb:ident $ia:ident $ib:ident $ra:ident $rb:ident $wa:ident $wb:ident $ga:ident $gb:ident) => {
                match action {
                    Len => call!($la, $lb),
                    Init => call!($ia, $ib, key),
                    Read => call!($ra, $rb, key),
                    Update => call!($wa, $wb, key),
                    Range => call!($ga, $gb, key, job.items()),
                }
            };
        }
        use Action::*;
        use Work::*;
        match job.work {
            Queue => match action {
                Len => call!(qlen_a, qlen_b),
                Init => call!(qi_a, qi_b, key),
                Read => call!(qr_a, qr_b),
                Update => call!(qw_a, qw_b),
                _ => unreachable!(),
            },
            RingDeque => match action {
                Len => call!(rlen_a, rlen_b),
                Init => call!(ri_a, ri_b, key),
                Read => call!(rr_a, rr_b),
                Update => call!(rw_a, rw_b),
                _ => unreachable!(),
            },
            #[cfg(feature = "explicit-layout")]
            VecDeque => match action {
                Len => call!(dlen_a, dlen_b),
                Init => call!(di_a, di_b, key),
                Read => call!(dr_a, dr_b),
                Update => call!(dw_a, dw_b),
                _ => unreachable!(),
            },
            List => match action {
                Len => call!(llen_a, llen_b),
                Init => call!(li_a, li_b, key),
                Read => call!(lr_a, lr_b, key),
                Update => call!(lw_a, lw_b),
                _ => unreachable!(),
            },
            Composite => match action {
                Read => call!(cr_a, cr_b),
                Update => call!(cw_a, cw_b),
                _ => unreachable!(),
            },
            Map(4, _) => tree!(mlen4_a mlen4_b mi4_a mi4_b mr4_a mr4_b mw4_a mw4_b mg4_a mg4_b),
            #[cfg(feature = "explicit-layout")]
            Map(8, _) => tree!(mlen8_a mlen8_b mi8_a mi8_b mr8_a mr8_b mw8_a mw8_b mg8_a mg8_b),
            #[cfg(feature = "explicit-layout")]
            Map(16, _) => {
                tree!(mlen16_a mlen16_b mi16_a mi16_b mr16_a mr16_b mw16_a mw16_b mg16_a mg16_b)
            }
            Set(4, _) => tree!(slen4_a slen4_b si4_a si4_b sr4_a sr4_b sw4_a sw4_b sg4_a sg4_b),
            #[cfg(feature = "explicit-layout")]
            Set(8, _) => tree!(slen8_a slen8_b si8_a si8_b sr8_a sr8_b sw8_a sw8_b sg8_a sg8_b),
            #[cfg(feature = "explicit-layout")]
            Set(16, _) => {
                tree!(slen16_a slen16_b si16_a si16_b sr16_a sr16_b sw16_a sw16_b sg16_a sg16_b)
            }
            _ => unreachable!(),
        }
    }
}

struct Sequence {
    queue: VecDeque<u32>,
    list: LinkedList<u32>,
}

impl Default for Sequence {
    fn default() -> Self {
        Self {
            queue: VecDeque::with_capacity(32),
            list: LinkedList::new(),
        }
    }
}

impl Sequence {
    fn apply(&mut self, job: Job, op: Request) -> u32 {
        use Action::*;
        let k = op.key;
        if job.work == Work::List {
            return match op.action {
                Init => {
                    self.list.push_back(k);
                    k
                }
                Len => self.list.len() as u32,
                Read => *self.list.iter().nth(k as usize).unwrap(),
                Update => {
                    let v = self.list.pop_front().unwrap();
                    self.list.push_back(v);
                    v
                }
                Range => unreachable!(),
            };
        }
        let q = &mut self.queue;
        let fifo = job.work == Work::Queue;
        match op.action {
            Init => {
                assert!(q.len() < 32);
                q.push_back(k);
                k
            }
            Len => q.len() as u32,
            Read if fifo => q[0],
            Read => *q.back().unwrap(),
            Update if fifo => {
                let v = q.pop_front().unwrap();
                q.push_back(v);
                v
            }
            Update => {
                let v = q.pop_back().unwrap();
                q.push_front(v);
                v
            }
            Range => unreachable!(),
        }
    }

    fn composite(&mut self, tree: &mut Index, op: Request) -> u32 {
        let k = self.queue[0];
        if op.action == Action::Read {
            return tree.map[&k];
        }
        self.queue.pop_front();
        let old = tree.map[&k];
        tree.map.insert(k, old + 1);
        self.queue.push_back(k);
        k
    }
}

#[derive(Default)]
struct Index {
    map: BTreeMap<u32, u32>,
    set: BTreeSet<u32>,
}

impl Index {
    fn apply(&mut self, job: Job, op: Request) -> u32 {
        use Action::*;
        let k = op.key;
        if matches!(job.work, Work::Map(..)) {
            match op.action {
                Init => {
                    self.map.insert(k, 0);
                    k
                }
                Len => self.map.len() as u32,
                Read => self.map[&k],
                Update => {
                    let old = self.map[&k];
                    self.map.insert(k, old + 1);
                    old
                }
                Range => self.map.range(k..job.items()).count() as u32,
            }
        } else {
            match op.action {
                Init => {
                    self.set.insert(k);
                    k
                }
                Len => self.set.len() as u32,
                Read => {
                    assert!(self.set.contains(&k));
                    k
                }
                Update => {
                    assert!(self.set.remove(&k));
                    self.set.insert(k);
                    k
                }
                Range => self.set.range(k..job.items()).count() as u32,
            }
        }
    }
}

fn success(value: u32) -> Report<u32> {
    Report {
        result: Ok(value),
        attempts: 1,
        conflicts: 0,
        reasons: [0; 5],
        shortage: None,
    }
}

#[derive(Default)]
pub(super) struct Single(Mutex<[(Sequence, Index); 2]>);

impl Engine for Single {
    type Scratch = ();
    fn empty() -> anyhow::Result<Self> {
        Ok(Self::default())
    }
    fn apply(&self, _: &mut (), job: Job, op: Request) -> Report<u32> {
        let mut lanes = self.0.lock().unwrap();
        let (seq, index) = &mut lanes[op.lane];
        success(match job.work {
            Work::Composite => seq.composite(index, op),
            Work::Map(..) | Work::Set(..) => index.apply(job, op),
            _ => seq.apply(job, op),
        })
    }
}

#[derive(Default)]
pub(super) struct Split([(Mutex<Sequence>, Mutex<Index>); 2]);

impl Engine for Split {
    type Scratch = ();
    fn empty() -> anyhow::Result<Self> {
        Ok(Self::default())
    }
    fn apply(&self, _: &mut (), job: Job, op: Request) -> Report<u32> {
        let (seq, index) = &self.0[op.lane];
        success(match job.work {
            Work::Composite => {
                // All two-container calls acquire the sequence first.
                let mut sequence = seq.lock().unwrap();
                let mut tree = index.lock().unwrap();
                sequence.composite(&mut tree, op)
            }
            Work::Map(..) | Work::Set(..) => index.lock().unwrap().apply(job, op),
            _ => seq.lock().unwrap().apply(job, op),
        })
    }
}
