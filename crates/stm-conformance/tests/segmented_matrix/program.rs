stm::stm_module! {
    pub mod stack {
        pub struct Pair { first: u32, second: u32 }

        fn put(p: SegmentedPool<3,2,2,Pair>, x: Pair) -> u32 {
            let a = alloc(p);
            write(p[a].value, x);
            write(p[a].link[0], read(p.root));
            write(p[a].link[1], a);
            write(p.root, a);
            x.first
        }

        pub transaction push(p: SegmentedPool<3,2,2,Pair>, x: Pair) -> u32 {
            put(p,x)
        }

        pub transaction pop(p: SegmentedPool<3,2,2,Pair>, twice: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let old = read(p[a].value);
            write(p.root, read(p[a].link[0]));
            free(p,a);
            if twice { free(p,a); }
            old.second
        }

        // Deliberately retain a stale reference in a surviving node.
        pub transaction remember(p: SegmentedPool<3,2,2,Pair>, cancel: bool) -> u32 {
            let a = read(p.root);
            let b = read(p[a].link[0]);
            write(p.root,b);
            write(p.tail,b);
            write(p[b].link[1],a);
            free(p,a);
            if cancel { abort(17); }
            1
        }

        pub transaction probe(p: SegmentedPool<3,2,2,Pair>, mode: u32) -> u32 {
            let anchor = read(p.tail);
            if mode == 0 { return read(p[anchor].value.first); }
            if mode == 1 {
                let old = read(p[anchor].link[1]);
                return read(p[old].value.first);
            }
            let current = read(p.root);
            read(p[current].value.first)
        }

        pub transaction replace(p: SegmentedPool<3,2,2,Pair>, x: Pair, cancel: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let b = read(p[a].link[0]);
            if is_null(b) { retry(); }
            let old = read(p[a].value);
            write(p[a].value, x);
            if cancel { abort(7); }
            write(p[b].value, old);
            old.first
        }

        // Revalidate the original typed destination after its RHS recycles it.
        fn recycle(p: SegmentedPool<3,2,2,Pair>) -> u32 {
            let a = read(p.root);
            free(p,a);
            let b = alloc(p);
            write(p.root,b);
            9
        }

        pub transaction stale(p: SegmentedPool<3,2,2,Pair>) -> u32 {
            let a = read(p.root);
            write(p[a].value.first, recycle(p));
            0
        }

        pub transaction refill(p: SegmentedPool<3,2,2,Pair>, x: Pair, release: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            if release { free(p,a); }
            let b = alloc(p);
            write(p[b].value,x);
            let c = alloc(p);
            abort(13);
        }
    }
}
