stm::stm_module! {
    pub mod ordering {
        pub enum PartialEq { Waiting, Active { amount: i64 } }
        pub struct Ord { z: i16, a: u64 }
        pub struct Item { state: PartialEq, detail: Ord, enabled: bool }
        pub layout Ledger { rows: Fixed<2, Item>, order: Fixed<1, u32> }

        fn index(order: Var<u32>, i: u32) -> u32 {
            write(order, read(order) * 10 + i + 1);
            i
        }

        pub transaction ordered(rows: Array<2, Item>, order: Var<u32>) -> bool {
            read(rows[index(order, 0)]) <= read(rows[index(order, 1)])
        }
    }
}
