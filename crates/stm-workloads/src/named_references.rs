stm::stm_module! {
    pub mod named_references {
        pub struct Reading { id: u32, value: u64 }
        pub struct Node { next: Ref<Node>, item: Reading, prev: Ref<Node> }

        pub layout Pair { nodes: Arena<2, Node> }
        pub layout List { nodes: Pool<2, Node, FreeList> }
        pub layout ListWorkers { nodes: Pool<2, Node, WorkerFreeList> }
        pub layout ListBitmap { nodes: Pool<2, Node, Bitmap> }
        pub layout ListHierarchy { nodes: Pool<2, Node, HierarchicalBitmap> }

        fn successor(p: Pool<2, Node>, r: Ref<p>) -> Ref<p> {
            read(p[r].next)
        }

        pub transaction pair(p: Pool<2, Node>) -> u32 {
            let a = alloc(p);
            let b = alloc(p);
            let item = Reading { id: 7, value: 4294967298u64 };
            let first = Node { item, prev: null(p), next: b };
            write(p[a], first);
            write(p[b].prev, a);
            write(p.root, a);
            let next = successor(p, a);
            let saved = read(p[a]);
            check(same_ref(saved.next, next));
            check(same_ref(a, read(p[next].prev)));
            saved.item.id
        }

        pub transaction stale(p: Pool<2, Node>) -> u32 {
            let a = read(p.root);
            let saved = read(p[a]);
            let b = saved.next;
            write(p[a].next, null(p));
            free(p, b);
            let fresh = alloc(p);
            write(p[fresh].prev, a);
            write(p[a], saved);
            saved.item.id
        }

        pub transaction swap(a: Arena<2, Node>) -> u64 {
            let first = node(a, 0);
            let other = node(a, 1);
            let x = read(a[first]);
            let y = read(a[other]);
            write(a[other], x);
            write(a[first], y);
            read(a[other].item.value)
        }
    }
}
