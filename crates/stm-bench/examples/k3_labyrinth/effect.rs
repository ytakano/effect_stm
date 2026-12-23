use crate::{Job, N, Req, Stats, T, initial, measure};
use stm::{Error, Policy, Report};
use stm_backends::SsStmMultiCellDouble;
use stm_k3::{Adapter, K3, Role, Selector};

stm::stm_module! {
    pub mod maze {
        pub transaction claim(
            c0: Var<u32>, c1: Var<u32>, c2: Var<u32>, c3: Var<u32>,
            c4: Var<u32>, c5: Var<u32>, c6: Var<u32>, c7: Var<u32>,
            c8: Var<u32>, c9: Var<u32>, c10: Var<u32>, c11: Var<u32>,
            c12: Var<u32>, c13: Var<u32>, c14: Var<u32>, c15: Var<u32>,
            len: u32, owner: u32
        ) -> u32 {
            if 0 < len { if read(c0) != 0 { return 1; } }
            if 1 < len { if read(c1) != 0 { return 2; } }
            if 2 < len { if read(c2) != 0 { return 3; } }
            if 3 < len { if read(c3) != 0 { return 4; } }
            if 4 < len { if read(c4) != 0 { return 5; } }
            if 5 < len { if read(c5) != 0 { return 6; } }
            if 6 < len { if read(c6) != 0 { return 7; } }
            if 7 < len { if read(c7) != 0 { return 8; } }
            if 8 < len { if read(c8) != 0 { return 9; } }
            if 9 < len { if read(c9) != 0 { return 10; } }
            if 10 < len { if read(c10) != 0 { return 11; } }
            if 11 < len { if read(c11) != 0 { return 12; } }
            if 12 < len { if read(c12) != 0 { return 13; } }
            if 13 < len { if read(c13) != 0 { return 14; } }
            if 14 < len { if read(c14) != 0 { return 15; } }
            if 15 < len { if read(c15) != 0 { return 16; } }
            if 0 < len { write(c0, owner); }
            if 1 < len { write(c1, owner); }
            if 2 < len { write(c2, owner); }
            if 3 < len { write(c3, owner); }
            if 4 < len { write(c4, owner); }
            if 5 < len { write(c5, owner); }
            if 6 < len { write(c6, owner); }
            if 7 < len { write(c7, owner); }
            if 8 < len { write(c8, owner); }
            if 9 < len { write(c9, owner); }
            if 10 < len { write(c10, owner); }
            if 11 < len { write(c11, owner); }
            if 12 < len { write(c12, owner); }
            if 13 < len { write(c13, owner); }
            if 14 < len { write(c14, owner); }
            if 15 < len { write(c15, owner); }
            0
        }
    }
}

const _: () = assert!(maze::claim::K <= 256 && maze::claim::WRITE_BOUND > 1);

struct Store(maze::Stm<SsStmMultiCellDouble, N>);

impl Adapter for Store {
    type Context = maze::Context<SsStmMultiCellDouble, 16, 16>;
    type Request = Req;
    type Output = u32;

    fn key(&self, r: Req) -> Option<usize> {
        // Keep fallback tile keys separate from physical conflict slots.
        Some(N + r.key)
    }

    fn conflict_key(&self, cx: &Self::Context, _r: Req) -> Option<usize> {
        cx.last_conflict_slot()
    }

    fn alternate_keys(&self, r: Req) -> Option<[usize; 3]> {
        // BFS returns a simple path spanning the eight columns of the tile.
        let n = r.len as usize;
        Some([r.cells[n / 4], r.cells[n / 2], r.cells[3 * n / 4]])
    }

    fn run(&self, cx: &mut Self::Context, r: Req, policy: Policy) -> Report<u32> {
        let db = &self.0;
        let [
            c0,
            c1,
            c2,
            c3,
            c4,
            c5,
            c6,
            c7,
            c8,
            c9,
            c10,
            c11,
            c12,
            c13,
            c14,
            c15,
        ] = r.cells.map(|i| db.values().at(i).unwrap());
        maze::claim::bind(
            db, c0, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12, c13, c14, c15, r.len,
            r.owner,
        )
        .unwrap()
        .run(cx, policy.with_instruction_budget(4096))
    }
}

pub fn run(workers: usize, jobs: &[Job]) -> (Stats, [u32; N]) {
    let db =
        maze::Stm::<SsStmMultiCellDouble>::with_layout(maze::Layout::fixed(initial())).unwrap();
    let group = K3::new(Store(db), workers, N + T, 16).unwrap();
    let stats = measure(workers, jobs, |id: usize| {
        let mut worker = group.worker(id).unwrap();
        let mut cx = maze::Context::new();
        let mut selector = Selector::uniform();
        move |r: Req| {
            let mut conflicts = 0u32;
            let mut joined = false;
            loop {
                let enabled = selector.enabled();
                let (report, role) = worker.run(&mut cx, r, enabled);
                selector.observe(maze::claim::WRITE_BOUND, &report, role);
                conflicts = conflicts.checked_add(report.conflicts).unwrap();
                joined |= !matches!(role, Role::Solo);
                match report.result {
                    Ok(value) => return (value, conflicts, joined),
                    Err(Error::RetryLimit { .. }) => continue,
                    Err(error) => panic!("transaction failed: {error:?}"),
                }
            }
        }
    });
    (stats, group.into_adapter().0.into_values())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BLOCK, L, search};

    #[test]
    fn path_keys_and_overlapping_claims() {
        // Debug builds move several full-size store images on the stack.
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let store = Store(maze::Stm::with_layout(maze::Layout::fixed(initial())).unwrap());
                let mut cx = maze::Context::new();
                let policy = Policy::max_attempts(1).unwrap();
                let tile = T - 1;
                let base = tile * L;
                let path = |src, dst, owner| {
                    search(
                        Job {
                            tile,
                            src,
                            dst,
                            owner,
                        },
                        [0, BLOCK, BLOCK],
                    )
                    .unwrap()
                };
                let first = path(0, 7, 1);
                assert_eq!(store.key(first), Some(N + tile));
                assert_eq!(store.conflict_key(&cx, first), None);
                assert_eq!(
                    store.alternate_keys(first),
                    Some([base + 5, base + 3, base + 1])
                );
                assert_eq!(store.run(&mut cx, first, policy).result, Ok(0));

                let overlap = path(0, 15, 2);
                assert_eq!(store.run(&mut cx, overlap, policy).result, Ok(2));
                assert_eq!(store.run(&mut cx, path(8, 15, 3), policy).result, Ok(0));
                let mut expected = initial();
                expected[base..base + 8].fill(1);
                expected[base + 8..base + 16].fill(3);
                assert!(store.0.into_values() == expected);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
