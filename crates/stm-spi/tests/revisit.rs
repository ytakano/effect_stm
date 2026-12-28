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
        Ok(())
    }

    fn abort(self) {}
}

#[test]
fn default_hints_preserve_cursor_and_write_dispatch_and_clear_stale_positions() {
    let mut tx = CursorOnly([4, 8]);
    let mut cursor = 0;
    let mut last = 1;
    assert_eq!(tx.read_revisit_at(1, &mut cursor, &mut last), Ok(8));
    assert_eq!((cursor, last), (1, usize::MAX));
    tx.write_revisit(1, 12, last).unwrap();
    tx.write_revisit(1, 16, 0).unwrap();
    assert_eq!(tx.0, [4, 16]);
    assert_eq!(tx.write_revisit(2, 0, 1), Err(Fault::OutOfBounds));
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
