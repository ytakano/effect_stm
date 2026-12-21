stm::stm_module! {
    pub mod loops {
        pub transaction sum8(a: Array<8, u32>) -> u32 {
            let mut total = 0;
            for i in 0..8 {
                total = total + read(a[i]);
            }
            total
        }

        fn search(a: Array<8, u32>, key: u32) -> u32 {
            for i in 0..8 {
                if read(a[i]) == key { return i; }
            }
            8
        }

        pub transaction find8(a: Array<8, u32>, key: u32) -> u32 {
            search(a, key)
        }

        pub transaction stop(a: Array<3, u32>, mode: u32) -> u32 {
            let mut total = 0;
            for i in 0..3 {
                write(a[i], total + 1);
                if i == 1 {
                    if mode == 0 { return total; }
                    if mode == 1 { abort(7); }
                    if mode == 2 { retry(); }
                }
                total = total + 1;
            }
            total
        }

        pub transaction fill8(a: Array<8, u32>, base: u32) -> u32 {
            for i in 0..8 {
                write(a[i], base + i);
            }
            8
        }
    }
}
