stm::stm_module! {
    pub mod word_failures {
        pub struct Sample { valid: bool, count: u64 }

        pub transaction adjust_arena(a: Arena<2, 1, Sample>, n: u64, repair: bool) -> u64 {
            let q = node(a, 0);
            write(a[q].value.count, n);
            if repair { write(a[q].value.valid, true); }
            let x = read(a[q].value);
            x.count + 1u64
        }

        pub transaction adjust_pool(p: Pool<1, 2, Sample>, n: u64, repair: bool) -> u64 {
            let q = read(p.root);
            write(p[q].value.count, n);
            if repair { write(p[q].value.valid, true); }
            let x = read(p[q].value);
            x.count + 1u64
        }
    }
}
