stm_fixtures::stm_module! {
    pub mod stack {
        pub struct Pair { first: u32, second: u32 }

        pub struct Node { item: Pair, next: Ref<Node>, saved: Ref<Node> }

        fn put(p: SegmentedPool<3, 2, Node>, x: Pair) -> u32 {
            let a = alloc(p);
            write(p[a].item, x);
            write(p[a].next, read(p.root));
            write(p[a].saved, a);
            write(p.root, a);
            x.first
        }

        pub transaction push(p: SegmentedPool<3, 2, Node>, x: Pair) -> u32 {
            put(p,x)
        }

        pub transaction pop(p: SegmentedPool<3, 2, Node>, twice: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let old = read(p[a].item);
            write(p.root, read(p[a].next));
            free(p,a);
            if twice { free(p,a); }
            old.second
        }

        // Deliberately retain a stale reference in a surviving node.
        pub transaction remember(p: SegmentedPool<3, 2, Node>, cancel: bool) -> u32 {
            let a = read(p.root);
            let b = read(p[a].next);
            write(p.root,b);
            write(p.tail,b);
            write(p[b].saved,a);
            free(p,a);
            if cancel { abort(17); }
            1
        }

        pub transaction probe(p: SegmentedPool<3, 2, Node>, mode: u32) -> u32 {
            let anchor = read(p.tail);
            if mode == 0 { return read(p[anchor].item.first); }
            if mode == 1 {
                let old = read(p[anchor].saved);
                return read(p[old].item.first);
            }
            let current = read(p.root);
            read(p[current].item.first)
        }

        pub transaction replace(p: SegmentedPool<3, 2, Node>, x: Pair, cancel: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let b = read(p[a].next);
            if is_null(b) { retry(); }
            let old = read(p[a].item);
            write(p[a].item, x);
            if cancel { abort(7); }
            write(p[b].item, old);
            old.first
        }

        // Revalidate the original typed destination after its RHS recycles it.
        fn recycle(p: SegmentedPool<3, 2, Node>) -> u32 {
            let a = read(p.root);
            free(p,a);
            let b = alloc(p);
            write(p.root,b);
            9
        }

        pub transaction stale(p: SegmentedPool<3, 2, Node>) -> u32 {
            let a = read(p.root);
            write(p[a].item.first, recycle(p));
            0
        }

        pub transaction refill(p: SegmentedPool<3, 2, Node>, x: Pair, release: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            if release { free(p,a); }
            let b = alloc(p);
            write(p[b].item,x);
            let c = alloc(p);
            abort(13);
        }
    }
}
