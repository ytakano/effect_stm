stm::stm_module! {
    pub mod bank {
        pub transaction read_one(cell: Var<u32>) -> u32 { read(cell) }

        pub transaction read8(a: Var<u32>, b: Var<u32>, c: Var<u32>, d: Var<u32>, e: Var<u32>, f: Var<u32>, g: Var<u32>, h: Var<u32>) -> u32 {
            read(a) + read(b) + read(c) + read(d) + read(e) + read(f) + read(g) + read(h)
        }

        pub transaction increment(cell: Var<u32>) -> u32 {
            let next = read(cell) + 1;
            write(cell, next);
            next
        }

        pub transaction transfer(from: Var<u32>, to: Var<u32>, amount: u32) -> u32 {
            if same_slot(from, to) { abort(1); }
            let a = read(from);
            if a < amount { abort(2); }
            let b = read(to);
            let left = a - amount;
            write(from, left);
            write(to, b + amount);
            left
        }
    }
}
