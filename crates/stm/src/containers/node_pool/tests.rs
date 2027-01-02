use super::*;
use crate::containers::Layout;

// Two roots followed by the head and three slots with two outgoing edges.
const POOL: NodePool = NodePool::new(2, 3, 3, 8, &[0, 2]);
const A: u32 = 5;
const B: u32 = 6;
const C: u32 = 7;
const INVALID_REF: Failure = Failure::Stm(Fault::InvalidRef);
type Words = [u32; 18];

#[derive(Default)]
struct Scratch {
    staged: Words,
    reads: usize,
    writes: usize,
    fail_at: usize,
}

impl Attempt for Scratch {
    fn read(&mut self, slot: usize) -> core::result::Result<u32, Fault> {
        self.reads += 1;
        if self.reads + self.writes == self.fail_at {
            return Err(Fault::ReadFull);
        }
        Ok(self.staged[slot])
    }

    fn write(&mut self, slot: usize, value: u32) -> core::result::Result<(), Fault> {
        self.writes += 1;
        if self.reads + self.writes == self.fail_at {
            return Err(Fault::WriteFull);
        }
        self.staged[slot] = value;
        Ok(())
    }

    fn commit(self) -> core::result::Result<(), Fault> {
        Ok(())
    }

    fn abort(self) {}
}

impl Scratch {
    fn run<T>(
        &mut self,
        values: &mut Words,
        budget: u32,
        body: impl FnOnce(&mut Tx<'_, Self, true>) -> Result<T>,
    ) -> Result<T> {
        self.staged = *values;
        self.reads = 0;
        self.writes = 0;
        let result = body(&mut Tx::new(self, Layout::new(values.len(), 0, 1), budget))?;
        *values = self.staged;
        Ok(result)
    }
}

fn setup() -> Words {
    let mut scratch = Scratch::default();
    POOL.initialize(&mut scratch.staged);
    let mut tx = Tx::<_, false>::new(&mut scratch, Layout::new(18, 0, 1), 0);
    for expected in [A, B, C] {
        assert_eq!(POOL.alloc(&mut tx), Ok(expected));
    }
    POOL.write_root(&mut tx, 0, A).unwrap();
    POOL.write_root(&mut tx, 1, B).unwrap();
    POOL.write(&mut tx, A, 0, &[B, 42, C], &[0, 2]).unwrap();
    assert_eq!(
        scratch.staged,
        [A, B, 0, 3, 1, B, 42, C, 3, 2, 0, 0, 0, 3, 1, 0, 0, 0]
    );
    scratch.staged
}

#[test]
fn initialize_only_owns_its_range_and_never_skips_an_exhausted_head() -> Result<()> {
    let mut values = [99; 18];
    let pair = NodePool::new(1, 2, 1, 0, &[]);
    pair.initialize(&mut values);
    assert_eq!(&values[..9], &[99, 1, 0, 2, 0, 0, 0, 0, 99]);
    let mut scratch = Scratch::default();
    values[2] = ((u32::MAX >> 2) - 1) << 1;
    scratch.run(&mut values, 13, |tx| {
        let last = pair.alloc(tx)?;
        assert_eq!(last, u32::MAX - 2);
        pair.free(tx, last)
    })?;
    let before = values;
    assert_eq!(
        scratch.run(&mut values, 3, |tx| pair.alloc(tx)),
        Err(Failure::Stm(Fault::GenerationExhausted))
    );
    assert_eq!(values, before);
    assert_eq!(values[1..4], [1, (u32::MAX >> 2) << 1, 2]);

    let single = NodePool::new(0, 1, 1, 0, &[]);
    single.initialize(&mut values);
    values[1] = u32::MAX - 3;
    scratch.run(&mut values, 13, |tx| {
        assert_eq!(single.alloc(tx)?, u32::MAX);
        single.free(tx, u32::MAX)
    })
}

#[test]
fn full_stale_and_null_references_abort_even_after_reallocation() -> Result<()> {
    let mut values = setup();
    let before = values;
    let mut scratch = Scratch::default();
    assert_eq!(
        scratch.run(&mut values, 1, |tx| POOL.alloc(tx)),
        Err(Failure::Full)
    );
    for id in [0, 1, 4, 9, u32::MAX] {
        assert_eq!(
            scratch.run(&mut values, 1, |tx| POOL.free(tx, id)),
            Err(INVALID_REF)
        );
    }
    for op in 0..5 {
        let result = scratch.run(&mut values, u32::MAX, |tx| {
            POOL.write_root(tx, 0, 0)?;
            POOL.free(tx, A)?;
            if op == 0 {
                return POOL.free(tx, A);
            }
            assert_eq!(POOL.alloc(tx)?, 9);
            match op {
                1 => POOL.write_root(tx, 1, A),
                2 => POOL.write(tx, B, 2, &[A], &[0]),
                3 => POOL.read(tx, A, 1, &mut [0], &[]),
                _ => POOL.write(tx, A, 1, &[99], &[]),
            }
        });
        assert_eq!(result, Err(INVALID_REF));
        assert_eq!(values, before);
    }
    scratch.run(&mut values, 3, |tx| {
        assert_eq!(POOL.read_root(tx, 0)?, A);
        Ok(())
    })
}

#[test]
fn projections_validate_only_selected_edges_and_skip_unchanged_writes() -> Result<()> {
    let mut values = setup();
    values[5] = 9;
    let mut scratch = Scratch::default();
    scratch.run(&mut values, 8, |tx| {
        POOL.write(tx, A, 1, &[17], &[])?;
        let mut word = [0];
        POOL.read(tx, A, 1, &mut word, &[])?;
        assert_eq!(word, [17]);
        POOL.read(tx, A, 2, &mut word, &[0])?;
        assert_eq!(word, [C]);
        Ok(())
    })?;
    assert_eq!((scratch.reads, scratch.writes), (6, 1));
    let before = values;
    assert_eq!(
        scratch.run(&mut values, 4, |tx| POOL.read(
            tx,
            A,
            0,
            &mut [0; 3],
            &[0, 2]
        )),
        Err(INVALID_REF)
    );
    assert_eq!(
        scratch.run(&mut values, 4, |tx| POOL.write(tx, A, 0, &[9], &[0])),
        Err(INVALID_REF)
    );
    scratch.run(&mut values, 5, |tx| POOL.write(tx, A, 2, &[C], &[0]))?;
    assert_eq!(scratch.writes, 0);
    assert_eq!(values, before);
    Ok(())
}

#[test]
fn every_edge_counts_and_free_checks_incoming_before_outgoing() -> Result<()> {
    let mut values = setup();
    let mut scratch = Scratch::default();
    scratch.run(&mut values, u32::MAX, |tx| {
        POOL.write_root(tx, 1, A)?;
        for source in [A, B, C] {
            POOL.write(tx, source, 0, &[A, 0, A], &[0, 2])?;
        }
        POOL.write_root(tx, 0, A)
    })?;
    assert_eq!([values[4], values[9], values[14]], [8, 0, 0]);
    let before = values;
    assert_eq!(
        scratch.run(&mut values, 2, |tx| POOL.free(tx, A)),
        Err(Failure::StillReferenced)
    );
    assert_eq!((scratch.reads, scratch.writes), (2, 0));
    assert_eq!(values, before);
    scratch.run(&mut values, u32::MAX, |tx| {
        POOL.free(tx, B)?;
        POOL.free(tx, C)?;
        POOL.write_root(tx, 0, 0)?;
        POOL.write_root(tx, 1, 0)
    })?;
    assert_eq!(values[4], 2);
    assert_eq!(
        scratch.run(&mut values, 2, |tx| POOL.free(tx, A)),
        Err(Failure::StillReferenced)
    );
    scratch.run(&mut values, u32::MAX, |tx| {
        POOL.write(tx, A, 0, &[0, 1, 0], &[0, 2])?;
        POOL.free(tx, A)
    })?;
    assert_eq!([values[2], values[4], values[14], values[9]], [1, 3, 2, 0]);
    Ok(())
}

#[test]
fn corrupt_management_words_and_bad_count_updates_are_rejected() {
    let mut scratch = Scratch::default();
    let mut values = [0; 18];
    POOL.initialize(&mut values);
    for (slot, bad) in [(2, 4), (3, 3), (3, 1 << 31), (4, 1), (4, 4)] {
        let before = values;
        assert_eq!(
            scratch.run(&mut values, u32::MAX, |tx| {
                tx.write(slot, bad)?;
                POOL.alloc(tx)
            }),
            Err(Failure::Invalid)
        );
        assert_eq!(values, before);
    }
    values = setup();
    let before = values;
    for (slot, bad) in [(4, 0), (4, 9), (9, 8), (9, 9)] {
        assert_eq!(
            scratch.run(&mut values, u32::MAX, |tx| {
                tx.write(slot, bad)?;
                POOL.write_root(tx, 0, B)
            }),
            Err(Failure::Invalid)
        );
        assert_eq!(values, before);
    }
    for (slot, bad) in [(2, 1), (2, 4), (4, 9), (9, 0)] {
        assert_eq!(
            scratch.run(&mut values, u32::MAX, |tx| {
                POOL.write_root(tx, 0, 0)?;
                tx.write(slot, bad)?;
                POOL.free(tx, A)
            }),
            Err(Failure::Invalid)
        );
        assert_eq!(values, before);
    }
}

fn replace_and_reuse(tx: &mut Tx<'_, Scratch, true>) -> Result<u32> {
    POOL.write_root(tx, 0, B)?;
    POOL.write(tx, A, 0, &[C, 7, B], &[0, 2])?;
    let mut copy = [0; 3];
    POOL.read(tx, A, 0, &mut copy, &[0, 2])?;
    assert_eq!(copy, [C, 7, B]);
    POOL.free(tx, A)?;
    POOL.alloc(tx)
}

#[test]
fn each_budget_and_access_failure_discards_all_updates_and_allows_reuse() -> Result<()> {
    // Root replacement, whole-node swap, read, free and allocation together
    // consume 34 reads, 23 writes and 7 edge ticks, excluding operation entry.
    let before = setup();
    let mut scratch = Scratch::default();
    for budget in 0..64 {
        let mut values = before;
        assert_eq!(
            scratch.run(&mut values, budget, replace_and_reuse),
            Err(Fault::Budget.into())
        );
        assert_eq!(values, before);
    }
    for fail_at in 1..=57 {
        let mut values = before;
        scratch.fail_at = fail_at;
        let result = scratch.run(&mut values, 64, replace_and_reuse);
        assert!(matches!(
            result,
            Err(Failure::Stm(Fault::ReadFull | Fault::WriteFull))
        ));
        assert_eq!(scratch.reads + scratch.writes, fail_at);
        assert_eq!(values, before);
        scratch.fail_at = 0;
        assert_eq!(scratch.run(&mut values, 64, replace_and_reuse)?, 9);
        assert_eq!((scratch.reads, scratch.writes), (34, 23));
        assert_eq!(
            values,
            [B, B, 0, 5, 0, 0, 0, 0, 3, 2, 0, 0, 0, 3, 0, 0, 0, 0]
        );
    }
    Ok(())
}
