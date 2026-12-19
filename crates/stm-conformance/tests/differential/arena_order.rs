stm::stm_module! {
    pub mod move_root {
        pub struct Pair { id: u32, value: u32 }

        fn bump(trace: Var) -> u32 {
            let n = read(trace) + 1;
            write(trace, n);
            n
        }

        fn pack(trace: Var, a: Arena<2, 2, Pair>) -> Pair {
            write(a.root, node(a, 1));
            Pair { value: bump(trace), id: bump(trace) }
        }

        pub transaction install(a: Arena<2, 2, Pair>, trace: Var) -> u32 {
            write(a[read(a.root)].value, pack(trace, a));
            let first = node(a, 0);
            write(a[first].link[1], read(a.root));
            read(a[first].value).id
        }
    }
}
