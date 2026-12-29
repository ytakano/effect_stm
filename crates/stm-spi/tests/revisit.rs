use stm_spi::{Attempt, Fault};

// An existing backend can use the sequence cursor without exposing log positions.
struct CursorOnly([u32; 2]);

impl Attempt for CursorOnly {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.0.get(slot).copied().ok_or(Fault::OutOfBounds)
    }

    fn read_revisit_next(&mut self, slot: usize, cursor: &mut usize) -> Result<u32, Fault> {
        *cursor = cursor.saturating_add(1);
        self.read(slot)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        *self.0.get_mut(slot).ok_or(Fault::OutOfBounds)? = value;
        Ok(())
    }

    fn commit(self) -> Result<(), Fault> {
        Err(Fault::Conflict(stm_spi::ConflictReason::Validation))
    }

    fn abort(self) {}
}

#[test]
fn default_read_only_hint_propagates_commit_failure() {
    let mut tx = CursorOnly([4, 8]);
    tx.write(0, 7).unwrap();
    assert_eq!(
        tx.commit_read_only(),
        Err(Fault::Conflict(stm_spi::ConflictReason::Validation))
    );
}

#[test]
fn default_hints_preserve_cursor_and_write_dispatch_and_clear_stale_positions() {
    let mut tx = CursorOnly([4, 8]);
    assert_eq!(tx.read_single(1), Ok(8));
    assert_eq!(tx.read_single(2), Err(Fault::OutOfBounds));
    let mut cursor = tx.read_prefix_len();
    let mut last = 1;
    assert_eq!(tx.read_revisit_at(1, &mut cursor, &mut last), Ok(8));
    assert_eq!((cursor, last), (1, usize::MAX));
    tx.write_revisit(1, 12, last).unwrap();
    tx.write_revisit(1, 16, 0).unwrap();
    assert_eq!(tx.0, [4, 16]);
    assert_eq!(tx.write_revisit(2, 0, 1), Err(Fault::OutOfBounds));
    tx.write_after_single(0, 17).unwrap();
    assert_eq!(tx.write_after_single(2, 0), Err(Fault::OutOfBounds));
    assert_eq!(tx.0, [17, 16]);
    tx.abort();

    let mut tx = CursorOnly([4, 8]);
    last = 0;
    assert_eq!(
        tx.read_revisit_at(2, &mut cursor, &mut last),
        Err(Fault::OutOfBounds)
    );
    assert_eq!((cursor, last), (2, usize::MAX));
    tx.abort();
}
