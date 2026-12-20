stm::stm_module! {
    pub mod words {
        pub transaction take(p: SegmentedPool<1025,1,1>) -> u32 {
            let a = alloc(p);
            write(p[a].link[0],read(p.root));
            write(p.root,a);
            1
        }

        pub transaction give(p: SegmentedPool<1025,1,1>) -> u32 {
            let a = read(p.root);
            write(p.root,read(p[a].link[0]));
            free(p,a);
            2
        }
    }
}
