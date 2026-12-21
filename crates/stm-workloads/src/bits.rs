stm::stm_module! {
    pub mod bits {
        pub transaction test_and_set(flags: Var<u32>, bit: u32) -> u32 {
            let mask = 1 << bit;
            let old = read(flags);
            write(flags, old | mask);
            (old & mask) >> bit
        }

        pub transaction bit_flip(flags: Var<u32>, bit: u32) -> u32 {
            let mask = 1 << bit;
            let old = read(flags);
            write(flags, old ^ mask);
            (old & mask) >> bit
        }

        pub transaction after_write(cell: Var<u32>, op: u32, a: u32, b: u32) -> u32 {
            write(cell, a);
            if op == 0 { return a * b; }
            if op == 1 { return a / b; }
            if op == 2 { return a % b; }
            if op == 3 { return a & b; }
            if op == 4 { return a | b; }
            if op == 5 { return a ^ b; }
            if op == 6 { return !a; }
            if op == 7 { return a << b; }
            if op == 8 { return a >> b; }
            if !(a < b) { return 1; }
            0
        }

        pub transaction guarded(op: u32) -> u32 {
            if op == 0 { return 1 / 0; }
            if op == 1 { return 1 % 0; }
            if op == 2 { return 0xffff_ffff * 2; }
            if op == 3 { return 1 << 32; }
            if op == 4 { return 1 >> 32; }
            0x8000_0000 << 1
        }
    }
}
