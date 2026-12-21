stm::stm_module! {
    pub mod words {
        pub struct Node { value: u32, next: Ref<Node> }

        pub layout Pool31 { nodes: Pool<31, Node, FreeList> }
        pub layout Pool31Workers { nodes: Pool<31, Node, WorkerFreeList> }
        pub layout Pool31Bitmap { nodes: Pool<31, Node, Bitmap> }
        pub layout Pool31Hierarchy { nodes: Pool<31, Node, HierarchicalBitmap> }
        pub layout Pool32 { nodes: Pool<32, Node, FreeList> }
        pub layout Pool32Workers { nodes: Pool<32, Node, WorkerFreeList> }
        pub layout Pool32Bitmap { nodes: Pool<32, Node, Bitmap> }
        pub layout Pool32Hierarchy { nodes: Pool<32, Node, HierarchicalBitmap> }
        pub layout Pool33 { nodes: Pool<33, Node, FreeList> }
        pub layout Pool33Workers { nodes: Pool<33, Node, WorkerFreeList> }
        pub layout Pool33Bitmap { nodes: Pool<33, Node, Bitmap> }
        pub layout Pool33Hierarchy { nodes: Pool<33, Node, HierarchicalBitmap> }
        pub layout Pool1023 { nodes: Pool<1023, Node, FreeList> }
        pub layout Pool1023Workers { nodes: Pool<1023, Node, WorkerFreeList> }
        pub layout Pool1023Bitmap { nodes: Pool<1023, Node, Bitmap> }
        pub layout Pool1023Hierarchy { nodes: Pool<1023, Node, HierarchicalBitmap> }
        pub layout Pool1024 { nodes: Pool<1024, Node, FreeList> }
        pub layout Pool1024Workers { nodes: Pool<1024, Node, WorkerFreeList> }
        pub layout Pool1024Bitmap { nodes: Pool<1024, Node, Bitmap> }
        pub layout Pool1024Hierarchy { nodes: Pool<1024, Node, HierarchicalBitmap> }
        pub layout Pool1025 { nodes: Pool<1025, Node, FreeList> }
        pub layout Pool1025Workers { nodes: Pool<1025, Node, WorkerFreeList> }
        pub layout Pool1025Bitmap { nodes: Pool<1025, Node, Bitmap> }
        pub layout Pool1025Hierarchy { nodes: Pool<1025, Node, HierarchicalBitmap> }

        pub transaction change31(p: Pool<31, Node>, insert: u32) -> u32 {
            if insert == 0 {
                let q = read(p.root);
                if is_null(q) { retry(); }
                let next = read(p[q].next);
                write(p.root, next);
                free(p, q);
                return 0;
            }
            let q = alloc(p);
            let head = read(p.root);
            write(p[q].next, head);
            write(p.root, q);
            1
        }

        pub transaction change32(p: Pool<32, Node>, insert: u32) -> u32 {
            if insert == 0 {
                let q = read(p.root);
                if is_null(q) { retry(); }
                let next = read(p[q].next);
                write(p.root, next);
                free(p, q);
                return 0;
            }
            let q = alloc(p);
            let head = read(p.root);
            write(p[q].next, head);
            write(p.root, q);
            1
        }

        pub transaction change33(p: Pool<33, Node>, insert: u32) -> u32 {
            if insert == 0 {
                let q = read(p.root);
                if is_null(q) { retry(); }
                let next = read(p[q].next);
                write(p.root, next);
                free(p, q);
                return 0;
            }
            let q = alloc(p);
            let head = read(p.root);
            write(p[q].next, head);
            write(p.root, q);
            1
        }

        pub transaction change1023(p: Pool<1023, Node>, insert: u32) -> u32 {
            if insert == 0 {
                let q = read(p.root);
                if is_null(q) { retry(); }
                let next = read(p[q].next);
                write(p.root, next);
                free(p, q);
                return 0;
            }
            let q = alloc(p);
            let head = read(p.root);
            write(p[q].next, head);
            write(p.root, q);
            1
        }

        pub transaction change1024(p: Pool<1024, Node>, insert: u32) -> u32 {
            if insert == 0 {
                let q = read(p.root);
                if is_null(q) { retry(); }
                let next = read(p[q].next);
                write(p.root, next);
                free(p, q);
                return 0;
            }
            let q = alloc(p);
            let head = read(p.root);
            write(p[q].next, head);
            write(p.root, q);
            1
        }

        pub transaction change1025(p: Pool<1025, Node>, insert: u32) -> u32 {
            if insert == 0 {
                let q = read(p.root);
                if is_null(q) { retry(); }
                let next = read(p[q].next);
                write(p.root, next);
                free(p, q);
                return 0;
            }
            let q = alloc(p);
            let head = read(p.root);
            write(p[q].next, head);
            write(p.root, q);
            1
        }
    }
}
