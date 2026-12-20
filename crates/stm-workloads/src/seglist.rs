stm::stm_module! {
    pub mod seglist {
        pub struct Record { left: u32, right: u32 }

        pub transaction push(p: SegmentedPool<2,1,1,Record>, x: Record) -> u32 {
            let fresh = alloc(p);
            write(p[fresh].value, x);
            write(p[fresh].link[0], read(p.root));
            write(p.root, fresh);
            x.left
        }

        pub transaction pop(p: SegmentedPool<2,1,1,Record>) -> Record {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let old = read(p[a].value);
            write(p.root, read(p[a].link[0]));
            free(p, a);
            old
        }

        pub transaction replace_pair(p: SegmentedPool<2,1,1,Record>,
                                     first: Record, second: Record, cancel: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let b = read(p[a].link[0]);
            if is_null(b) { retry(); }
            write(p[a].value, first);
            if cancel { abort(7); }
            write(p[b].value, second);
            first.left
        }

        pub transaction sum(p: SegmentedPool<2,1,1,Record>, cancel: bool) -> u32 {
            let a = read(p.root);
            if is_null(a) { retry(); }
            let b = read(p[a].link[0]);
            if is_null(b) { retry(); }
            let x = read(p[a].value);
            let y = read(p[b].value);
            if !(x.left == x.right) { abort(9); }
            if !(y.left == y.right) { abort(9); }
            let total = x.left + y.left;
            if cancel { abort(8); }
            total
        }
    }
}
