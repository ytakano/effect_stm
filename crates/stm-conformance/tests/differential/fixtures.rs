stm::stm_module! {
    pub mod paths {
        pub transaction probe(first: Var<u32>, mode: u32, other: Var<u32>) -> u32 {
            let selected = mode;
            let v = outer(first, selected);
            let early = selected == 0;
            let flag = early;
            if flag { return v; }
            write(other, v);
            write(first, v + 1);
            if mode == 2 { retry(); }
            if mode == 3 { abort(v); }
            read(other)
        }

        fn outer(cell: Var<u32>, n: u32) -> u32 {
            let v = inner(cell, n);
            check(n < 5);
            if n == 4 { return v - 6; }
            v
        }

        fn inner(cell: Var<u32>, n: u32) -> u32 {
            if n == 0 { return read(cell); }
            write(cell, n);
            read(cell)
        }
    }
}
