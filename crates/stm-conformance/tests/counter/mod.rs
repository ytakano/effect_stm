// Transactions shared by the API and compile tests.

stm_module! {
    pub mod counter {
        pub transaction add(slot: Var<u32>, delta: u32) -> u32 {
            let current = read(slot);
            if delta == 0 { return current; }
            let next = current + delta;
            write(slot, next);
            next
        }

        pub transaction nested(tx: Var<u32>, state: u32, db: Var<u32>) -> u32 {
            let unused = read(tx);
            let copy = state;
            if copy < 4 {
                let inner = copy + 1;
                if inner == 2 { return read(db); }
                write(tx, inner);
            }
            read(tx)
        }

        pub transaction usize() -> u32 { retry(); }

        pub transaction write_three(a: Var<u32>, x: u32, b: Var<u32>, y: u32, c: Var<u32>, z: u32, selected: Var<u32>) -> u32 {
            write(a, x);
            write(b, y);
            write(c, z);
            read(selected)
        }
    }
}
