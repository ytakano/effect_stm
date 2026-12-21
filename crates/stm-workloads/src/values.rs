stm::stm_module! {
    pub mod values {
        fn invert(flag: bool) -> bool {
            let mut flipped = flag;
            for i in 0..3 {
                flipped = !flipped;
            }
            flipped
        }

        pub transaction enable(cell: Var<u32>, enabled: bool, confirm: bool) -> bool {
            let previous = !(read(cell) == 0);
            if invert(enabled) == true {
                write(cell, 0);
                check(confirm);
                return previous;
            }
            write(cell, 1);
            check(!(confirm == false));
            previous
        }

        pub struct Update { next: u32, enabled: bool }
        pub struct Receipt { current: u32, previous: u32, enabled: bool }

        fn stage(cell: Var<u32>, x: Update) -> Update {
            if !x.enabled { return x; }
            write(cell, x.next);
            let mut staged = x;
            for i in 0..2 {
                staged = Update { enabled: staged.enabled, next: staged.next + 1 };
            }
            staged
        }

        fn install(cell: Var<u32>, x: Update) -> u32 {
            let old = read(cell);
            let final_value = stage(cell, x);
            if final_value.enabled { write(cell, final_value.next); }
            old
        }

        pub transaction advance(cell: Var<u32>, x: Update) -> Receipt {
            Receipt {
                previous: install(cell, x),
                current: read(cell),
                enabled: x.enabled,
            }
        }

        fn encode_flag(enabled: bool) -> u32 {
            if enabled { return 1; }
            0
        }

        pub transaction scatter(a: Array<2, u32>, x: Update) -> bool {
            let previous = read(a[0]);
            write(a[0], encode_flag(x.enabled));
            write(a[x.next], 2);
            !(previous == 0)
        }
    }
}
