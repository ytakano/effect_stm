stm_fixtures::stm_module! {
    pub mod words {
        pub struct Node { value: u32, next: Ref<Node> }

        pub transaction take(p: SegmentedPool<1025, 1, Node>) -> u32 {
            let a = alloc(p);
            write(p[a].next,read(p.root));
            write(p.root,a);
            1
        }

        pub transaction give(p: SegmentedPool<1025, 1, Node>) -> u32 {
            let a = read(p.root);
            write(p.root,read(p[a].next));
            free(p,a);
            2
        }
    }
}
