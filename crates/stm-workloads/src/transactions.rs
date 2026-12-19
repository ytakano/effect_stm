stm::stm_module! {
    pub mod bank {
        pub transaction read_one(cell: Var) -> u32 { read(cell) }

        pub transaction read8(a: Var, b: Var, c: Var, d: Var, e: Var, f: Var, g: Var, h: Var) -> u32 {
            read(a) + read(b) + read(c) + read(d) + read(e) + read(f) + read(g) + read(h)
        }

        pub transaction increment(cell: Var) -> u32 {
            let next = read(cell) + 1;
            write(cell, next);
            next
        }

        pub transaction transfer(from: Var, to: Var, amount: u32) -> u32 {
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
