use stm::{Error, Policy, Report};
use stm_backends::SsStmMultiCellDouble;
use stm_k3::{Adapter, K3, Role, Selector};

stm::stm_module! {
    pub mod intruder {
        pub transaction dequeue(cell: Var<u32>) -> u32 {
            let next = read(cell) + 1;
            write(cell, next);
            next
        }

        pub transaction merge(cell: Var<u32>, mask: u32) -> u32 {
            let next = read(cell) | mask;
            write(cell, next);
            next
        }
    }
}

const N: usize = crate::FLOWS + 1;
struct Store(intruder::Stm<SsStmMultiCellDouble, N>);

impl Adapter for Store {
    type Context = intruder::Context<SsStmMultiCellDouble, 1, 1>;
    type Request = (usize, u32);
    type Output = u32;

    fn key(&self, (index, _): Self::Request) -> Option<usize> {
        Some(index)
    }

    fn conflict_key(&self, cx: &Self::Context, _: Self::Request) -> Option<usize> {
        cx.last_conflict_slot()
    }

    fn alternate_keys(&self, (index, _): Self::Request) -> Option<[usize; 3]> {
        // Each transaction touches one cell. K3 skips duplicate keys when probing.
        Some([index; 3])
    }

    fn run(
        &self,
        cx: &mut Self::Context,
        (index, mask): Self::Request,
        policy: Policy,
    ) -> Report<u32> {
        let db = &self.0;
        let cell = db.values().at(index).unwrap();
        if index == 0 {
            intruder::dequeue::bind(db, cell).unwrap().run(cx, policy)
        } else {
            intruder::merge::bind(db, cell, mask)
                .unwrap()
                .run(cx, policy)
        }
    }
}

pub fn run(workers: usize, packets: &[(usize, u32)]) -> crate::Stats {
    let db = intruder::Stm::<SsStmMultiCellDouble>::with_layout(intruder::Layout::fixed([0; N]))
        .unwrap();
    let group = K3::new(Store(db), workers, N, 16).unwrap();
    crate::measure(workers, packets, |id: usize| {
        let mut worker = group.worker(id).unwrap();
        let mut cx = intruder::Context::<SsStmMultiCellDouble, 1, 1>::new();
        let mut selector = Selector::uniform();
        move |index: usize, mask: u32| {
            let mut conflicts = 0u32;
            let mut joined = false;
            loop {
                let enabled = selector.enabled();
                let (report, role) = worker.run(&mut cx, (index, mask), enabled);
                selector.observe(1, &report, role);
                conflicts = conflicts.checked_add(report.conflicts).unwrap();
                joined |= !matches!(role, Role::Solo);
                match report.result {
                    Ok(value) => return (value, conflicts, joined),
                    Err(Error::RetryLimit { .. }) => continue,
                    Err(error) => panic!("transaction failed: {error:?}"),
                }
            }
        }
    })
}

#[test]
fn queue_and_flow_use_separate_single_cell_requests() {
    let db = intruder::Stm::<SsStmMultiCellDouble>::with_layout(intruder::Layout::fixed([0; N]))
        .unwrap();
    let store = Store(db);
    let mut cx = intruder::Context::<SsStmMultiCellDouble, 1, 1>::new();
    let policy = Policy::max_attempts(1).unwrap();
    let flow = crate::FLOWS;
    for (request, expected) in [((0, 0), 1), ((flow, 4), 4), ((0, 0), 2), ((flow, 1), 5)] {
        assert_eq!(store.key(request), Some(request.0));
        assert_eq!(store.alternate_keys(request), Some([request.0; 3]));
        assert_eq!(store.run(&mut cx, request, policy).result, Ok(expected));
    }
}
