use super::*;

type Blocks = Deque<u32, 3, 5, 64, 3>;
const L: Layout = Layout::new(Blocks::HEADER, 3, Blocks::NODE);

fn check_order(tx: &mut Tx<'_, Scratch<{ L.words() }>, true>, expected: &[u32]) -> Result<()> {
    let deque = Blocks::new(0);
    let [head, count] = [tx.read(3)? as usize, tx.read(4)? as usize];
    assert!(head < 3 && count <= 3);
    if expected.is_empty() {
        assert_eq!((head, count), (0, 0));
    }
    let mut next = tx.read(1)?;
    let mut prev = 0;
    for k in 0..3 {
        let id = tx.read(5 + (head + k) % 3)?;
        if k < count {
            assert_eq!(id, next);
            let slot = tx.resolve(0, id)?;
            assert_eq!(tx.read(slot)?, prev);
            next = tx.read(slot + 1)?;
            prev = id;
        } else {
            assert_eq!(id, 0);
        }
    }
    assert_eq!(next, 0);
    assert_eq!(prev, tx.read(2)?);
    assert!(sequence::<u32>(&tx.raw.0, L, 0, Sequence::Blocks(3)).eq(expected.iter().copied()));
    for (i, &item) in expected.iter().enumerate() {
        assert_eq!(deque.read_word_at(tx, i as u32, None, 0)?, item);
    }
    assert_eq!(
        deque.read_word_at(tx, expected.len() as u32, None, 0),
        Err(Failure::Stm(Fault::OutOfBounds))
    );
    Ok(())
}

#[test]
fn links_index_and_recovery_agree_through_wrapping_and_reuse() -> Result<()> {
    let mut values = [0; L.words()];
    L.initialize(&mut values);
    let deque = Blocks::new(0);
    run(&mut values, L, u32::MAX, |tx| {
        check_order(tx, &[])?;
        deque.push_back(tx, 3)?;
        check_order(tx, &[3])?;
        deque.push_front(tx, 2)?;
        check_order(tx, &[2, 3])?;
        deque.push_back(tx, 4)?;
        check_order(tx, &[2, 3, 4])?;
        deque.push_front(tx, 1)?;
        check_order(tx, &[1, 2, 3, 4])?;
        deque.push_back(tx, 5)?;
        assert_eq!(deque.push_front(tx, 0), Err(Failure::Full));
        assert_eq!(tx.read(3)?, 2);
        let middle_id = tx.read(5)?;
        let middle = tx.resolve(0, middle_id)?;
        assert_eq!(tx.read(middle + 3)?, 2);
        check_order(tx, &[1, 2, 3, 4, 5])?;
        deque.write_word_at(tx, 1, None, 0, 20)?;
        deque.write_word_at(tx, 1, None, 0, 21)?;
        check_order(tx, &[1, 21, 3, 4, 5])?;
        assert_eq!(deque.pop_front(tx)?, 1);
        check_order(tx, &[21, 3, 4, 5])?;
        assert_eq!(deque.pop_back(tx)?, 5);
        check_order(tx, &[21, 3, 4])?;
        deque.push_front(tx, 0)?;
        check_order(tx, &[0, 21, 3, 4])?;
        for remaining in [&[0, 21, 3][..], &[0, 21], &[0], &[]] {
            deque.pop_back(tx)?;
            check_order(tx, remaining)?;
        }
        Ok(())
    })
}

#[test]
fn single_block_transfer_rejects_stale_ids_and_generation_exhaustion() -> Result<()> {
    type One = Deque<u32, 1, 1, 64, 1>;
    const POOL: Layout = Layout::new(2 * One::HEADER, 1, One::NODE);
    let mut values = [0; POOL.words()];
    POOL.initialize(&mut values);
    let src = One::new(0);
    let dst = One::new(One::HEADER);
    run(&mut values, POOL, u32::MAX, |tx| {
        src.push_front(tx, 7)?;
        let old = tx.read(5)?;
        let value = src.pop_front(tx)?;
        dst.push_back(tx, value)?;
        assert_eq!(dst.read_word_at(tx, 0, None, 0)?, 7);
        let new = tx.read(One::HEADER + 5)?;
        assert_ne!(new, old);
        assert_eq!(tx.resolve(0, new), Err(Failure::Stm(Fault::InvalidRef)));
        tx.write(One::HEADER + 5, old)?;
        assert_eq!(
            dst.write_word_at(tx, 0, None, 0, 9),
            Err(Failure::Stm(Fault::InvalidRef))
        );
        tx.write(One::HEADER + 5, new)?;
        assert_eq!(dst.pop_back(tx)?, 7);
        Ok(())
    })?;
    assert_eq!(values[..POOL.prefix], [0; POOL.prefix]);
    let state = POOL.prefix + header::WORDS;
    // One node-number bit leaves 31 generation bits.
    values[state] = u32::MAX - 1;
    let before = values;
    assert_eq!(
        run(&mut values, POOL, u32::MAX, |tx| src.push_back(tx, 8)),
        Err(Failure::Stm(Fault::GenerationExhausted))
    );
    assert_eq!(values, before);
    run(&mut values, POOL, u32::MAX, |tx| {
        assert_eq!(src.len(tx)?, 0);
        assert_eq!(dst.len(tx)?, 0);
        Ok(())
    })
}

#[test]
fn corrupt_index_or_short_header_cannot_reach_another_item() -> Result<()> {
    let mut values = [0; L.words()];
    L.initialize(&mut values);
    let deque = Blocks::new(0);
    run(&mut values, L, u32::MAX, |tx| {
        assert_eq!(Blocks::new(1).len(tx), Err(Failure::Invalid));
        for n in 1..=4 {
            deque.push_back(tx, n)?;
        }
        Ok(())
    })?;
    let before = values;
    for (slot, bad) in [(3, 3), (4, 0), (4, 3), (4, 4), (5, 0), (6, 0)] {
        assert_eq!(
            run(&mut values, L, u32::MAX, |tx| {
                tx.write(slot, bad)?;
                deque.write_word_at(tx, 3, None, 0, 99)
            }),
            Err(Failure::Invalid)
        );
        assert_eq!(values, before);
    }
    assert_eq!(
        run(&mut values, L, u32::MAX, |tx| {
            tx.write(7, 99)?;
            deque.push_front(tx, 0)
        }),
        Err(Failure::Invalid)
    );
    assert_eq!(
        run(&mut values, L, u32::MAX, |tx| {
            tx.write(6, 99)?;
            deque.pop_back(tx)
        }),
        Err(Failure::Invalid)
    );
    assert_eq!(values, before);
    run(&mut values, L, u32::MAX, |tx| {
        check_order(tx, &[1, 2, 3, 4])
    })
}

// Record every cell access, including repeated reads of the published count.
struct Trace<'a> {
    values: &'a mut [u32],
    reads: [usize; 16],
    writes: [usize; 2],
    nr: usize,
    nw: usize,
}

impl Attempt for Trace<'_> {
    fn read(&mut self, slot: usize) -> core::result::Result<u32, Fault> {
        self.reads[self.nr] = slot;
        self.nr += 1;
        Ok(self.values[slot])
    }

    fn write(&mut self, slot: usize, value: u32) -> core::result::Result<(), Fault> {
        self.writes[self.nw] = slot;
        self.nw += 1;
        self.values[slot] = value;
        Ok(())
    }

    fn commit(self) -> core::result::Result<(), Fault> {
        Ok(())
    }

    fn abort(self) {}
}

fn trace_projections<const B: usize, const Q: usize, const N: usize>(
    values: &mut [u32; N],
    layout: Layout,
) -> Result<()> {
    let deque = Deque::<[u64; 2], B, 7, 64, Q>::new(0);
    layout.initialize(values);
    for len in 1..=7 {
        run(values, layout, u32::MAX, |tx| {
            deque.push_back(tx, [123, len])
        })?;
        for index in 0..len as usize {
            // Back-only insertion into an unused pool numbers the blocks in order.
            let state = layout.prefix + header::WORDS + (index / B) * (layout.width + 3);
            let word = state + 1 + 4 + (index % B) * 4 + 2;
            for write in [true, false] {
                let mut log = Trace {
                    values,
                    reads: [0; 16],
                    writes: [0; 2],
                    nr: 0,
                    nw: 0,
                };
                let (management, resolves, ticks) = if B == 1 {
                    (6, 1, 4)
                } else if index < B {
                    (9, 1, 8)
                } else {
                    (14, 2, 12)
                };
                let mut tx =
                    Tx::<_, true>::new(&mut log, layout, management as u32 + ticks + 1 + 2);
                let inner = Some((1, 2, 2));
                let value = (len << 32) + index as u64;
                if write {
                    deque.write_at::<u64, 2, _>(&mut tx, index as u32, inner, 0, value)?;
                } else {
                    assert_eq!(
                        deque.read_at::<u64, 2, _>(&mut tx, index as u32, inner, 0)?,
                        value
                    );
                }
                assert_eq!(tx.remaining, 0);
                let meta = &log.reads[..management];
                assert_eq!(
                    meta.iter()
                        .filter(|&&slot| slot == layout.prefix + header::PUBLISHED)
                        .count(),
                    resolves
                );
                for &slot in meta {
                    if slot >= layout.prefix + header::WORDS {
                        let offset = (slot - layout.prefix - header::WORDS) % (layout.width + 3);
                        assert!(
                            offset == 0
                                || offset == layout.width + 1
                                || (B > 1 && matches!(offset, 3 | 4))
                        );
                    }
                }
                if write {
                    assert_eq!(log.nr, management);
                    assert_eq!(&log.writes[..log.nw], &[word, word + 1]);
                } else {
                    assert_eq!(log.nw, 0);
                    assert_eq!(&log.reads[management..log.nr], &[word, word + 1]);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn projections_resolve_at_most_two_nodes_and_transfer_only_the_selected_words() -> Result<()> {
    const ONE: Layout = Layout::new(5 + 7, 7, 4 + 4);
    const MANY: Layout = Layout::new(5 + 3, 3, 4 + 3 * 4);
    trace_projections::<1, 7, _>(&mut [0; ONE.words()], ONE)?;
    trace_projections::<3, 3, _>(&mut [0; MANY.words()], MANY)
}
