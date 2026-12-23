//! Serial execution shared by the single-attempt and waiting history checkers.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Branch {
    Enter,
    Restore,
    Select,
}

pub enum Op {
    Read(usize, u32),
    Write(usize, u32),
    Branch(Branch),
}

/// Replay against a private copy of one candidate predecessor. Restoring an
/// image never removes observations from the sequence being checked.
pub fn replay(ops: &[Op], cells: &mut [u32], committing: bool) -> bool {
    let mut frames = Vec::new();
    let mut retry = false;
    for op in ops {
        if retry && !matches!(op, Op::Branch(Branch::Restore)) {
            return false;
        }
        match *op {
            Op::Read(i, v) if cells.get(i) != Some(&v) => return false,
            Op::Read(..) => {}
            Op::Write(i, v) => {
                let Some(cell) = cells.get_mut(i) else {
                    return false;
                };
                *cell = v;
            }
            Op::Branch(Branch::Enter) => frames.push((cells.to_vec(), false)),
            Op::Branch(Branch::Restore) => {
                let Some((entry, right)) = frames.last_mut() else {
                    return false;
                };
                cells.copy_from_slice(entry);
                // The first retry enters the right branch. The second
                // propagates to the enclosing expression or aborts.
                retry = *right;
                if retry {
                    frames.pop();
                } else {
                    *right = true;
                }
            }
            Op::Branch(Branch::Select) => {
                if frames.pop().is_none() {
                    return false;
                }
            }
        }
    }
    // Live and aborted attempts may stop in either branch.
    !committing || (frames.is_empty() && !retry)
}
