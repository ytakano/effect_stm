// Probe-only fixture in an isolated copy. Never replace a shared cell.
impl<B: SegmentedBackend> Store<B, 14, 5> {
    pub fn probe_replace_second(&mut self, cell: B::Cell) -> B::Cell {
        let mut cells = self.table.segments[0].cells.borrow_mut();
        std::mem::replace(&mut cells.as_mut().unwrap()[1], cell)
    }
}
