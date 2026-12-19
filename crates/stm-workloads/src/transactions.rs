stm::stm_module! {
    pub mod bank {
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
