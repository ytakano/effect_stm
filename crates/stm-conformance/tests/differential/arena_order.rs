stm_fixtures::stm_module! {
    pub mod move_root {
        pub struct Pair { id: u32, value: u32 }

        pub struct Node { item: Pair, next: Ref<Node> }

        fn bump(trace: Var<u32>) -> u32 {
            let n = read(trace) + 1;
            write(trace, n);
            n
        }

        fn pack(trace: Var<u32>, a: Arena<2, Node>) -> Pair {
            write(a.root, node(a, 1));
            Pair { value: bump(trace), id: bump(trace) }
        }

        pub transaction install(a: Arena<2, Node>, trace: Var<u32>) -> u32 {
            write(a[read(a.root)].item, pack(trace, a));
            let first = node(a, 0);
            write(a[first].next, read(a.root));
            read(a[first].item).id
        }
    }
}
