//! Record completed SPI branch operations for both history schedulers.
use super::{Event, Tx, emit};
use crate::replay::Branch;

impl<T: stm::BranchWrites> stm::BranchWrites for Tx<T> {
    fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
        let n = self.0.save_writes(dst)?;
        emit(Event::Branch(Branch::Enter));
        Some(n)
    }

    fn restore_writes(&mut self, saved: &[u32]) -> bool {
        if !self.0.restore_writes(saved) {
            return false;
        }
        emit(Event::Branch(Branch::Restore));
        true
    }

    fn select_branch(&mut self) {
        self.0.select_branch();
        emit(Event::Branch(Branch::Select));
    }
}
