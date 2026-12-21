stm::stm_module! {
    pub mod seglist {
        pub struct Record { left: u32, right: u32 }

        pub struct Node { item: Record, next: Ref<Node> }

        pub layout List { nodes: SegmentedPool<2, 1, Node, FreeList> }
        pub layout ListWorkers { nodes: SegmentedPool<2, 1, Node, WorkerFreeList> }
        pub layout ListBitmap { nodes: SegmentedPool<2, 1, Node, Bitmap> }
        pub layout ListHierarchy { nodes: SegmentedPool<2, 1, Node, HierarchicalBitmap> }
        pub layout ListIndexed { nodes: SegmentedPool<2, 1, Node, Indexed> }

        pub transaction push(p: SegmentedPool<2, 1, Node>, x: Record) -> u32 {
            let fresh = alloc(p);
            write(p[fresh].item, x);
            write(p[fresh].next, read(p.root));
            write(p.root, fresh);
            x.left
        }

        pub transaction pop(p: SegmentedPool<2, 1, Node>) -> Record {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let old = read(p[a].item);
            write(p.root, read(p[a].next));
            free(p, a);
            old
        }

        pub transaction replace_pair(p: SegmentedPool<2, 1, Node>,
                                     first: Record, second: Record, cancel: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let b = read(p[a].next);
            if is_null(b) { retry(); }
            write(p[a].item, first);
            if cancel { abort(7); }
            write(p[b].item, second);
            first.left
        }

        pub transaction sum(p: SegmentedPool<2, 1, Node>, cancel: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let b = read(p[a].next);
            if is_null(b) { retry(); }
            let x = read(p[a].item);
            let y = read(p[b].item);
            if !(x.left == x.right) { abort(9); }
            if !(y.left == y.right) { abort(9); }
            let total = x.left + y.left;
            if cancel { abort(8); }
            total
        }
    }
}
