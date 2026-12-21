stm::stm_module! {
    pub mod words {
        pub struct Node { value: u32, next: Ref<Node> }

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
