use super::{AtomicWriter, Observer, WriterId, version};
use core::sync::atomic::Ordering::SeqCst;

/// Keep test schedules reproducible across allocations of process-wide IDs.
/// The observer sees 0 (initial), 1 (self), 2 (other) or MAX (locked).
/// Only the trace is projected. All comparisons use the actual ID.
pub(super) struct Writer<'a> {
    pub(super) word: &'a AtomicWriter,
    pub(super) me: WriterId,
}

impl Writer<'_> {
    fn label(&self, writer: WriterId) -> WriterId {
        match writer {
            0 | WriterId::MAX => writer,
            id if id == self.me => 1,
            _ => 2,
        }
    }

    #[inline]
    pub(super) fn load<H: Observer>(&self) -> WriterId {
        let writer = self.word.load(SeqCst);
        H::writer_step(version::Load(self.label(writer)));
        writer
    }

    #[inline]
    pub(super) fn store<H: Observer>(&self, writer: WriterId) {
        self.word.store(writer, SeqCst);
        H::writer_step(version::Store(self.label(writer)));
    }

    #[inline]
    pub(super) fn cas<H: Observer>(
        &self,
        old: WriterId,
        new: WriterId,
    ) -> Result<WriterId, WriterId> {
        let result = self.word.compare_exchange(old, new, SeqCst, SeqCst);
        H::writer_step(version::Cas(
            result.map(|v| self.label(v)).map_err(|v| self.label(v)),
        ));
        result
    }
}

#[cfg(test)]
#[test]
fn only_cell_writer_events_label_the_full_id() {
    use crate::atomic::Step;
    use core::sync::atomic::AtomicU32;
    static EVENTS: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            let flag = if step == version::Load(2) { 1 } else { 128 };
            EVENTS.fetch_or(flag, SeqCst);
        }
        fn writer_step(step: Step) {
            let flag = match step {
                version::Load(2) => 2,
                version::Cas(Err(2)) => 4,
                version::Cas(Ok(2)) => 8,
                version::Load(WriterId::MAX) => 16,
                version::Store(1) => 32,
                _ => 128,
            };
            EVENTS.fetch_or(flag, SeqCst);
        }
    }
    let [me, peer] = super::matching_low_halves::<0, 0, ()>(true);
    let word = AtomicWriter::new(peer.me);
    let owner = Writer {
        word: &word,
        me: me.me,
    };
    assert_eq!(version::load::<Trace>(&AtomicWriter::new(2)), 2);
    assert_eq!(owner.load::<Trace>(), peer.me);
    assert_eq!(owner.cas::<Trace>(me.me, WriterId::MAX), Err(peer.me));
    assert_eq!(owner.cas::<Trace>(peer.me, WriterId::MAX), Ok(peer.me));
    assert_eq!(owner.load::<Trace>(), WriterId::MAX);
    owner.store::<Trace>(me.me);
    assert_eq!(word.load(SeqCst), me.me);
    assert_eq!(EVENTS.load(SeqCst), 63);
}
