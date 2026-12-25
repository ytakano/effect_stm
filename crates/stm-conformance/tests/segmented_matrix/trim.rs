//! The oracle retains the generation of every number ever published.
//! Allocation, unlinking, retirement and restoration all use the real store.
use super::*;
use stm_host::{Resumed, Spare, TrimManager, TrimOutcome};

impl State {
    fn removal(&self, spare: Spare) -> Result<TrimOutcome, GrowthError> {
        if self.reserved {
            return Err(GrowthError::InProgress);
        }
        let Some(id) = self.k.checked_sub(1) else {
            return Ok(TrimOutcome::Empty);
        };
        let occupied = |segment| self.live.iter().any(|&i| i / 2 == segment);
        if occupied(id) {
            return Ok(TrimOutcome::InUse);
        }
        if matches!(spare, Spare::KeepOne) && (0..id).all(occupied) {
            return Ok(TrimOutcome::KeptSpare);
        }
        Ok(TrimOutcome::Removed {
            id,
            bytes: self.segment,
        })
    }

    fn detach(&mut self, id: usize, saved: &mut [u32; 6]) {
        assert_eq!(self.k, id + 1);
        self.table_generation = self.next_table_generation;
        self.next_table_generation += 1;
        self.k = id;
        self.free.retain(|&i| i < 2 * id);
        for i in [2 * id, 2 * id + 1] {
            let n = &mut self.nodes[i];
            saved[i] = n.generation;
            // Only generations persist. Publish starts with a fresh payload.
            n.data = [0; 2];
            n.links = [0; 2];
        }
    }
}

struct Run<B: SegmentedBackend, M: Driver> {
    db: Db<B, M>,
    state: State,
    saved: [u32; 6],
    addresses: [Option<usize>; 3],
    cx: Context<B>,
    growth: SizedManager<B, 32, 32>,
    trimmer: TrimManager<B, 32, 16>,
}

fn push(value: u32) -> Op {
    Op::Push(Pair {
        first: value,
        second: !value,
    })
}

impl<B: SegmentedBackend, M: Driver> Run<B, M> {
    fn new(k: usize) -> Self {
        let (db, state) = fixture::<B, M>(k);
        let bounds = Db::<B, M>::trim_bounds(3).unwrap();
        let expected = match M::SCHEME {
            Scheme::List => (26, 7, 266),
            Scheme::Workers => (29, 7, 290),
            Scheme::Index => (26, 11, 258),
            Scheme::Bits | Scheme::Hierarchy => (21, 6, 426),
        };
        assert_eq!((bounds.reads, bounds.writes, bounds.instructions), expected);
        let p = policy().with_instruction_budget(bounds.instructions);
        let run = Self {
            addresses: std::array::from_fn(|id| db.segment_address(id)),
            db,
            state,
            saved: [0; 6],
            cx: Context::new(),
            growth: SizedManager::new(policy()).unwrap(),
            trimmer: Db::<B, M>::trim_manager(p, 3).unwrap(),
        };
        run.verify();
        run
    }

    fn verify(&self) {
        check(&self.db, &self.state);
        for id in 0..3 {
            assert_eq!(self.addresses[id].is_some(), id < self.state.k);
            assert_eq!(self.db.segment_address(id), self.addresses[id]);
            for i in [2 * id, 2 * id + 1] {
                assert_eq!(
                    self.db.saved_generation(id, i % 2),
                    (id < self.state.high_water).then_some(self.saved[i])
                );
            }
        }
    }

    fn trim(&mut self, spare: Spare) -> Result<TrimOutcome, GrowthError> {
        let expected = self.state.removal(spare);
        let report = self.db.try_trim(&mut self.trimmer, spare);
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (expected, 1, 0),
            "{} {:?} k={} live={:?}",
            B::ID,
            M::SCHEME,
            self.state.k,
            self.state.live
        );
        if let Ok(TrimOutcome::Removed { id, .. }) = expected {
            self.state.detach(id, &mut self.saved);
            self.addresses[id] = None;
        }
        self.verify();
        expected
    }

    fn op(&mut self, op: Op, worker: usize) -> Result<u32, SegmentedError> {
        request(&self.db, &mut self.cx, &mut self.state, op, worker)
    }

    fn extra(&mut self, op: Auxiliary, expected: Result<u32, SegmentedError>) {
        let r = M::auxiliary(&self.db, &mut self.cx, op);
        assert_eq!((r.result, r.attempts, r.conflicts), (expected, 1, 0));
        self.verify();
    }

    fn erase(&mut self, id: usize) {
        let live = &mut self.state.live;
        let pos = live.iter().position(|&i| i == id).unwrap();
        if pos + 1 != live.len() {
            // Reorder the fixture in one low-level transaction, touching
            // only live links and the root. The generated pop does the free.
            let old = self.state.nodes[id];
            let prev = live[pos + 1];
            let top = *live.last().unwrap();
            let code = |i: usize| self.state.nodes[i].generation * 8 + i as u32 + 1;
            let root = code(top);
            let mut scratch = B::scratch::<1, 3>();
            let mut tx = self.db.begin(&mut scratch).unwrap();
            tx.write(M::SCHEME.state(prev) + 3, old.links[0]).unwrap();
            tx.write(M::SCHEME.state(id) + 3, root).unwrap();
            tx.write(M::SCHEME.base(), code(id)).unwrap();
            tx.commit().unwrap();
            self.state.nodes[prev].links[0] = old.links[0];
            self.state.nodes[id].links[0] = root;
            live.remove(pos);
            live.push(id);
            self.verify();
        }
        self.op(Op::Pop(false), usize::MAX).unwrap();
    }

    fn fill(&mut self) {
        while !self.state.free.is_empty() {
            let n = self.state.live.len();
            self.op(push(100 + n as u32), n).unwrap();
        }
    }

    fn published(&mut self) {
        let id = self.state.k;
        self.state.publish();
        self.addresses[id] = self.db.segment_address(id);
        self.verify();
    }

    fn grow(&mut self, err: SegmentedError, cancel: bool) {
        let r = self.db.reserve(err, &mut self.growth);
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        if self.state.k == 3 {
            assert_eq!(r.result.unwrap_err(), GrowthError::Capacity);
            self.verify();
            return;
        }
        let right = r.result.unwrap().unwrap();
        self.state.epoch += 1;
        self.state.reserved = true;
        self.verify();
        let ready = right.prepare(&mut self.growth).unwrap();
        self.verify();
        let blocked = self.db.try_trim(&mut self.trimmer, Spare::None);
        assert_eq!(
            (blocked.result, blocked.attempts, blocked.conflicts),
            (self.state.removal(Spare::None), 1, 0)
        );
        self.verify();
        if cancel {
            let r = ready.cancel(&mut self.growth);
            assert_eq!(
                (r.cause, r.attempts, r.conflicts),
                (CancelCause::Requested, 1, 0)
            );
            r.result.unwrap();
            self.state.reserved = false;
            self.verify();
        } else {
            // A backend lock may require a second publication request.
            // It must reuse the restored allocation and all node generations.
            let r = if self.state.k < self.state.high_water {
                let mut scratch = B::scratch::<1, 0>();
                let held = self.db.begin(&mut scratch).unwrap();
                let result = ready.publish(&mut self.growth);
                held.abort();
                if let Some(last) = locks::reader_conflict::<B>() {
                    let failure = result.result.unwrap_err();
                    assert_eq!(
                        (failure.error, result.attempts, result.conflicts),
                        (GrowthError::Stm(Error::RetryLimit { last }), 2, 2)
                    );
                    self.state.next_table_generation += 2;
                    self.verify();
                    failure.prepared.publish(&mut self.growth)
                } else {
                    result
                }
            } else {
                ready.publish(&mut self.growth)
            };
            assert_eq!((r.attempts, r.conflicts), (1, 0));
            r.result.unwrap();
            self.published();
        }
    }
}

// Zero-based IDs. Exercise interior, trailing and consecutive list removals,
// array compaction with both bands occupied, and sparse worker lists.
fn orders<B: SegmentedBackend, M: Driver>() {
    use TrimOutcome::*;
    for order in [
        &[0, 1][..],
        &[0, 2, 4, 5],
        &[0, 4, 1, 5],
        &[5, 4, 0],
        &[4, 0, 5, 1, 2, 3],
        &[0, 5, 4, 1],
    ] {
        let mut run = Run::<B, M>::new(3);
        run.fill();
        for &id in order {
            run.erase(id);
        }
        if order == [0, 1] {
            assert_eq!(run.trim(Spare::None), Ok(InUse));
            run.erase(5);
            run.erase(4);
        }
        let keep = run.trim(Spare::KeepOne).unwrap();
        if order == [0, 2, 4, 5] || order == [5, 4, 0] {
            assert_eq!(keep, KeptSpare);
            run.trim(Spare::None).unwrap();
        } else {
            assert!(matches!(keep, Removed { id: 2, .. }));
        }
        assert_eq!(run.state.k, 2);
        run.fill();
        let err = run.op(push(99), 0).unwrap_err();
        run.grow(err, false);
        run.fill();
        run.op(push(99), 0).unwrap_err();
    }

    let mut run = Run::<B, M>::new(3);
    for k in [2, 1] {
        run.trim(Spare::KeepOne).unwrap();
        assert_eq!(run.state.k, k);
    }
    assert_eq!(run.trim(Spare::KeepOne), Ok(KeptSpare));
    run.fill();
    run.erase(1);
    run.erase(0);
    run.op(push(8), 0).unwrap();
    assert_eq!(run.trim(Spare::None), Ok(InUse));
    run.erase(0);
    run.trim(Spare::None).unwrap();
    assert_eq!(run.trim(Spare::None), Ok(Empty));
}

fn cycles<B: SegmentedBackend, M: Driver>() {
    let mut run = Run::<B, M>::new(0);
    assert_eq!(run.trim(Spare::KeepOne), Ok(TrimOutcome::Empty));
    for round in 1..=3 {
        for _ in 0..3 {
            let err = run.op(push(1), 0).unwrap_err();
            run.grow(err, false);
            run.fill();
        }
        assert_eq!(run.state.nodes.map(|n| n.generation), [round; 6]);
        for _ in 0..6 {
            run.op(Op::Pop(false), 0).unwrap();
        }
        let mut scratch = B::scratch::<2, 0>();
        let mut held = run.db.begin(&mut scratch).unwrap();
        assert_eq!(held.read(M::SCHEME.base() + 4), Ok(3));
        let r = run.db.try_trim(&mut run.trimmer, Spare::None);
        if let Some(last) = locks::reader_conflict::<B>() {
            held.abort();
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Err(GrowthError::Stm(Error::RetryLimit { last })), 2, 2)
            );
            // 2PLSF fails at commit, after reserving the candidate generation.
            if last == ConflictReason::WriteLock {
                run.state.next_table_generation += 2;
            }
        } else {
            let bytes = run.state.segment;
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Ok(TrimOutcome::Retired { id: 2, bytes }), 1, 0)
            );
            assert_eq!(run.db.storage_info().unwrap().retiring_bytes, bytes);
            assert_eq!(run.db.try_reclaim(), Err(GrowthError::InProgress));
            held.abort();
            assert_eq!(
                run.db.try_reclaim(),
                Ok(Some(TrimOutcome::Removed { id: 2, bytes }))
            );
            run.state.detach(2, &mut run.saved);
            run.addresses[2] = None;
        }
        assert_eq!(run.db.try_reclaim(), Ok(None));
        run.verify();
        for k in (0..run.state.k).rev() {
            run.trim(Spare::None).unwrap();
            assert_eq!(run.state.k, k);
        }
        assert_eq!(run.saved, [round; 6]);
    }
}

fn references<B: SegmentedBackend, M: Driver>() {
    let mut run = Run::<B, M>::new(3);
    run.fill();
    assert_eq!(run.state.live, [0, 1, 2, 3, 4, 5]);
    for round in 0..3 {
        // Vary the generations within the same retiring segment.
        run.erase(5);
        run.op(push(900), 5).unwrap();
        run.erase(5);
        run.extra(
            Auxiliary::Remember(true),
            Err(SegmentedError::Stm(Error::Aborted(17))),
        );
        assert_eq!(run.trim(Spare::None), Ok(TrimOutcome::InUse));

        let old = run.state.nodes[4].generation * 8 + 5;
        run.state
            .apply(Op::Pop(false), 0, run.db.owner_id())
            .unwrap();
        run.state.anchor = Some(3);
        run.state.nodes[3].links[1] = old;
        run.extra(Auxiliary::Remember(false), Ok(1));
        run.trim(Spare::None).unwrap();
        assert_eq!(run.state.k, 2);
        assert_ne!(run.saved[4], run.saved[5]);
        let invalid = Err(SegmentedError::Stm(Error::InvalidRef));
        for stage in 0..3 {
            run.extra(Auxiliary::Probe(0), Ok(103));
            run.extra(Auxiliary::Probe(1), invalid);
            match stage {
                0 => {
                    let err = run.op(push(11), 4).unwrap_err();
                    run.grow(err, true);
                    run.grow(err, false);
                }
                1 => {
                    run.op(push(200 + round), 4).unwrap();
                    run.extra(Auxiliary::Probe(2), Ok(200 + round));
                }
                _ => {
                    run.op(push(300 + round), 5).unwrap();
                    run.extra(Auxiliary::Probe(2), Ok(300 + round));
                }
            }
        }
    }
}

fn parked<B: SegmentedRebase, M: Driver>() {
    let mut run = Run::<B, M>::new(3);
    run.fill();
    // Retire all three before restoring any of their histories.
    for _ in 0..6 {
        run.op(Op::Pop(false), 0).unwrap();
    }
    for _ in 0..3 {
        run.trim(Spare::None).unwrap();
    }
    assert_eq!(run.saved, [1; 6]);
    assert_eq!(run.state.k, 0);
    for _ in 0..3 {
        for cancel in [true, false] {
            let err = run.op(push(1), 0).unwrap_err();
            let r = run.db.reserve(err, &mut run.growth);
            assert_eq!((r.attempts, r.conflicts), (1, 0));
            let right = r.result.unwrap().unwrap();
            run.state.epoch += 1;
            run.state.reserved = true;
            run.verify();
            right.prepare(&mut run.growth).unwrap().park().unwrap();
            assert_eq!(run.trim(Spare::None), Err(GrowthError::InProgress));
            run.db.rebase().unwrap();
            run.verify();
            let Some(Resumed::Prepared(ready)) = run.db.resume_growth().unwrap() else {
                panic!("lost a parked segment");
            };
            if cancel {
                let r = ready.cancel(&mut run.growth);
                r.result.unwrap();
                assert_eq!((r.attempts, r.conflicts), (1, 0));
                run.state.reserved = false;
                run.verify();
            } else {
                let r = ready.publish(&mut run.growth);
                r.result.unwrap();
                assert_eq!((r.attempts, r.conflicts), (1, 0));
                run.published();
            }
            assert!(run.db.resume_growth().unwrap().is_none());
        }
        run.fill();
    }
    assert_eq!(run.state.nodes.map(|n| n.generation), [2; 6]);
}

fn randomized<B: SegmentedBackend, M: Driver>() {
    let seeds = if cfg!(debug_assertions) { 2 } else { 100 };
    let (mut removed, mut restored, mut cancelled) = (0, 0, 0);
    for seed in 0..seeds {
        let mut rng: u32 = seed + 1;
        let mut run = Run::<B, M>::new(0);
        let before = (removed, restored);
        for _ in 0..1000 {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let op = match rng.rotate_left(11) % 20 {
                0..=7 => push(rng),
                8..=14 => Op::Pop(false),
                15 => Op::Pop(true),
                16 => Op::Stale,
                17 => Op::Refill(
                    Pair {
                        first: rng,
                        second: !rng,
                    },
                    rng & 1 != 0,
                ),
                _ => Op::Replace(
                    Pair {
                        first: rng,
                        second: !rng,
                    },
                    rng & 1 != 0,
                ),
            };
            let result = run.op(op, rng as usize);
            if let (Op::Push(_), Err(err @ SegmentedError::PoolExhausted { .. })) = (op, result) {
                let cancel = rng.is_multiple_of(7);
                let k = run.state.k;
                let h = run.state.high_water;
                run.grow(err, cancel);
                restored += usize::from(k < h && k < run.state.k);
                cancelled += usize::from(cancel && k < 3);
            }
            if rng & 3 == 0 {
                let spare = if rng & 4 == 0 {
                    Spare::None
                } else {
                    Spare::KeepOne
                };
                if matches!(run.trim(spare).unwrap(), TrimOutcome::Removed { .. }) {
                    removed += 1;
                }
            }
        }
        run.verify();
        assert!(
            removed >= before.0 + 2 && restored >= before.1 + 2,
            "{} {:?} seed={seed}",
            B::ID,
            M::SCHEME
        );
    }
    eprintln!(
        "trim {} {:?} seeds=0..{seeds} requests=1000 removed={removed} restored={restored} cancelled={cancelled}",
        B::ID,
        M::SCHEME
    );
}

fn cases<B: SegmentedBackend, M: Driver>() {
    orders::<B, M>();
    cycles::<B, M>();
    references::<B, M>();
    randomized::<B, M>();
}

macro_rules! matrix {
    ($name:ident,$m:ty) => {
        #[test]
        fn $name() {
            cases::<GlobalLock, $m>();
            macro_rules! with_maintenance {
                ($b:ty) => {{
                    cases::<$b, $m>();
                    parked::<$b, $m>();
                }};
            }
            with_maintenance!(stm_backends::SsStm);
            with_maintenance!(Tl2);
            with_maintenance!(Norec);
            with_maintenance!(Dctl);
            with_maintenance!(Dcotl);
            with_maintenance!(TwoPlsf);
            with_maintenance!(Multiverse);
            #[cfg(feature = "version32")]
            {
                with_maintenance!(stm_backends::v32::SsStm);
                with_maintenance!(stm_backends::v32::Tl2);
                with_maintenance!(stm_backends::v32::Norec);
                with_maintenance!(stm_backends::v32::Dctl);
                with_maintenance!(stm_backends::v32::Dcotl);
                with_maintenance!(stm_backends::v32::Multiverse);
                with_maintenance!(stm_backends::v32::TwoPlsf);
            }
        }
    };
}
matrix!(free_list, stm::FreeList);
matrix!(indexed, stm::Indexed);
matrix!(bitmap, stm::Bitmap);
matrix!(hierarchical, stm::HierarchicalBitmap);
matrix!(workers, stm::WorkerFreeList<4>);

#[cfg(feature = "version-groups")]
#[test]
fn grouped_pairs_keep_generations_across_trim_rebase_and_regrowth() {
    // The explicit stack fixture uses [state, first, second, next, saved].
    struct Pairs;
    impl stm_spi::VersionGroups for Pairs {
        const NODE_HEADS: &'static [usize] = &[0, 1, 1, 3, 4];
    }
    type B = stm_backends::GroupedSsStm<Pairs>;
    cases::<B, stm::FreeList>();
    parked::<B, stm::FreeList>();
}
