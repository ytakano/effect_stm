use super::*;
use stm_workloads::nodes;

#[derive(Clone, Copy, Debug)]
pub(super) enum Links {
    Detach,
    Reorder,
    BadTail,
}
pub(super) const CASES: &[Links] = &[Links::Detach, Links::Reorder, Links::BadTail];

#[derive(Clone, Copy)]
enum Op {
    Pop,
    Swap,
    Search(u32),
}

impl Op {
    // Compute the exact expected requests in the serial snapshot. Failed
    // reads/writes can stop at any prefix, even before the first observation.
    fn apply(self, cells: &mut [u32; 65], ops: &mut Vec<Event>) -> Result<u32, Error> {
        use Event::{Read, Write};
        ops.push(Read(0));
        let head = cells[0] as usize;
        let link = 2 * head;
        match self {
            Self::Pop => {
                if head == 0 {
                    return Err(Error::WouldBlock);
                }
                ops.extend([
                    Read(link - 1),
                    Read(link),
                    Write(0, cells[link]),
                    Write(link, 0),
                ]);
                cells[0] = cells[link];
                cells[link] = 0;
                Ok(cells[link - 1])
            }
            Self::Swap => {
                let second = cells[link];
                let next = 2 * second as usize;
                ops.extend([
                    Read(link),
                    Read(next),
                    Write(0, second),
                    Write(link, cells[next]),
                    Write(next, cells[0]),
                ]);
                cells[link] = cells[next];
                cells[next] = cells[0];
                cells[0] = second;
                Ok(1)
            }
            Self::Search(key) => {
                let mut cursor = head;
                for _ in 0..8 {
                    if cursor == 0 {
                        return Ok(0);
                    }
                    if cursor > 32 {
                        return Err(Error::OutOfBounds);
                    }
                    ops.push(Read(2 * cursor - 1));
                    if cells[2 * cursor - 1] == key {
                        return Ok(1);
                    }
                    ops.push(Read(2 * cursor));
                    cursor = cells[2 * cursor] as usize;
                }
                match cursor {
                    0 => Ok(0),
                    1..=32 => Err(Error::Aborted(3)),
                    _ => Err(Error::OutOfBounds),
                }
            }
        }
    }
}

impl Scenario<65> for Links {
    fn name(self) -> &'static str {
        match self {
            Self::Detach => "same-head",
            Self::Reorder => "search-swap",
            Self::BadTail => "bad-tail-pop",
        }
    }
    fn initial(self) -> [u32; 65] {
        let mut cells = [0; 65];
        cells[..5].copy_from_slice(&[
            1,
            10,
            2,
            20,
            if matches!(self, Self::BadTail) { 33 } else { 0 },
        ]);
        cells
    }
    fn max_ops(self) -> usize {
        if matches!(self, Self::Reorder) { 6 } else { 5 }
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 65]) {
        let db = crate::fixture::from_snapshot(self.initial(), || {
            nodes::Stm::<crate::fixture::Fixture<B>, 65>::with_typed_arena::<32, nodes::ListNode>(0)
                .unwrap()
        });
        let reports = drive(&|id| {
            let mut cx = nodes::Context::<_, 17, 3>::new();
            let p = Policy::max_attempts(1).unwrap();
            let a = db.typed_arena().unwrap();
            match (self, id) {
                (Self::Reorder, 0) => nodes::swap_front::bind(&db, a).unwrap().run(&mut cx, p),
                (Self::Reorder, 1) => nodes::contains8::bind(&db, a, 20).unwrap().run(&mut cx, p),
                (Self::BadTail, 1) => nodes::contains8::bind(&db, a, 99).unwrap().run(&mut cx, p),
                _ => nodes::pop_front::bind(&db, a).unwrap().run(&mut cx, p),
            }
        });
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<65>) -> bool {
        let programs = match self {
            Self::Detach => [Op::Pop, Op::Pop],
            Self::Reorder => [Op::Swap, Op::Search(20)],
            Self::BadTail => [Op::Pop, Op::Search(99)],
        };
        serial(self.initial(), run, |order| {
            let mut state = self.initial();
            for id in order {
                let mut ops = Vec::new();
                let mut next = state;
                let expected = programs[id].apply(&mut next, &mut ops);
                let actual: Vec<_> = run
                    .events(id)
                    .filter(|e| matches!(e, Event::Read(_) | Event::Write(..)))
                    .collect();
                if !ops.starts_with(&actual) || !report_matches(run, id, expected) {
                    return false;
                }
                if run.reports[id].conflicts == 0 {
                    if actual != ops {
                        return false;
                    }
                    if expected.is_ok() {
                        state = next;
                    }
                }
            }
            state == run.values
        })
    }
}
