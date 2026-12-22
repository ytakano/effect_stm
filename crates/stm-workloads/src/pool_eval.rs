stm::stm_module! {
    #[worker_lists(7)]
    pub mod pool_eval {
        pub struct Node {
            id: u32,
            head0: Ref<Node>, head1: Ref<Node>, head2: Ref<Node>, head3: Ref<Node>,
            head4: Ref<Node>, head5: Ref<Node>, head6: Ref<Node>,
        }

        pub layout List { nodes: SegmentedPool<4, 64, Node, FreeList> }
        pub layout ListIndexed { nodes: SegmentedPool<4, 64, Node, Indexed> }
        pub layout ListBitmap { nodes: SegmentedPool<4, 64, Node, Bitmap> }
        pub layout ListWorkers { nodes: SegmentedPool<4, 64, Node, WorkerFreeList<7>> }
        pub layout ListHierarchy { nodes: SegmentedPool<4, 64, Node, HierarchicalBitmap> }

        pub transaction init(p: SegmentedPool<4, 64, Node>) -> u32 {
            check(is_null(read(p.root)));
            let root = alloc(p);
            write(p.root, root);
            0
        }

        // One transaction pair per head keeps the log and instruction bounds
        // independent of the worker and avoids touching adjacent head fields.
        pub transaction push0(p: SegmentedPool<4, 64, Node>, id: u32) -> u32 {
            let fresh = alloc(p);
            let root = read(p.root);
            write(p[fresh].id, id);
            write(p[fresh].head0, read(p[root].head0));
            write(p[root].head0, fresh);
            id
        }

        pub transaction pop0(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head0);
            if is_null(old) { retry(); }
            let id = read(p[old].id);
            write(p[root].head0, read(p[old].head0));
            free(p, old);
            id
        }

        pub transaction push1(p: SegmentedPool<4, 64, Node>, id: u32) -> u32 {
            let fresh = alloc(p);
            let root = read(p.root);
            write(p[fresh].id, id);
            write(p[fresh].head0, read(p[root].head1));
            write(p[root].head1, fresh);
            id
        }

        pub transaction pop1(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head1);
            if is_null(old) { retry(); }
            let id = read(p[old].id);
            write(p[root].head1, read(p[old].head0));
            free(p, old);
            id
        }

        pub transaction push2(p: SegmentedPool<4, 64, Node>, id: u32) -> u32 {
            let fresh = alloc(p);
            let root = read(p.root);
            write(p[fresh].id, id);
            write(p[fresh].head0, read(p[root].head2));
            write(p[root].head2, fresh);
            id
        }

        pub transaction pop2(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head2);
            if is_null(old) { retry(); }
            let id = read(p[old].id);
            write(p[root].head2, read(p[old].head0));
            free(p, old);
            id
        }

        pub transaction push3(p: SegmentedPool<4, 64, Node>, id: u32) -> u32 {
            let fresh = alloc(p);
            let root = read(p.root);
            write(p[fresh].id, id);
            write(p[fresh].head0, read(p[root].head3));
            write(p[root].head3, fresh);
            id
        }

        pub transaction pop3(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head3);
            if is_null(old) { retry(); }
            let id = read(p[old].id);
            write(p[root].head3, read(p[old].head0));
            free(p, old);
            id
        }

        pub transaction push4(p: SegmentedPool<4, 64, Node>, id: u32) -> u32 {
            let fresh = alloc(p);
            let root = read(p.root);
            write(p[fresh].id, id);
            write(p[fresh].head0, read(p[root].head4));
            write(p[root].head4, fresh);
            id
        }

        pub transaction pop4(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head4);
            if is_null(old) { retry(); }
            let id = read(p[old].id);
            write(p[root].head4, read(p[old].head0));
            free(p, old);
            id
        }

        pub transaction push5(p: SegmentedPool<4, 64, Node>, id: u32) -> u32 {
            let fresh = alloc(p);
            let root = read(p.root);
            write(p[fresh].id, id);
            write(p[fresh].head0, read(p[root].head5));
            write(p[root].head5, fresh);
            id
        }

        pub transaction pop5(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head5);
            if is_null(old) { retry(); }
            let id = read(p[old].id);
            write(p[root].head5, read(p[old].head0));
            free(p, old);
            id
        }

        pub transaction push6(p: SegmentedPool<4, 64, Node>, id: u32) -> u32 {
            let fresh = alloc(p);
            let root = read(p.root);
            write(p[fresh].id, id);
            write(p[fresh].head0, read(p[root].head6));
            write(p[root].head6, fresh);
            id
        }

        pub transaction pop6(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head6);
            if is_null(old) { retry(); }
            let id = read(p[old].id);
            write(p[root].head6, read(p[old].head0));
            free(p, old);
            id
        }

        pub transaction peek(p: SegmentedPool<4, 64, Node>) -> u32 {
            let root = read(p.root);
            let old = read(p[root].head0);
            if is_null(old) { retry(); }
            read(p[old].id)
        }
    }
}
