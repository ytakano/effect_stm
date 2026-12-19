stm::stm_module! {
    pub mod pools {
        pub transaction put(p: Pool<1, 1>, x: u32) -> u32 {
            let q = alloc(p);
            write(p[q].value, x);
            write(p.root, q);
            1
        }

        pub transaction take(p: Pool<1, 1>) -> u32 {
            let q = read(p.root);
            if is_null(q) { retry(); }
            let x = read(p[q].value);
            write(p.root, null(p));
            free(p, q);
            x
        }

        pub transaction peek(p: Pool<1, 1>) -> u32 {
            let q = read(p.root);
            if is_null(q) { retry(); }
            read(p[q].value)
        }

        fn release(p: Pool<1, 1>) -> u32 {
            let q = read(p.root);
            write(p.root, null(p));
            free(p, q);
            7
        }

        pub transaction cycle(p: Pool<1, 1>, mode: u32) -> u32 {
            let q = read(p.root);
            if mode == 1 {
                write(p[q].value, release(p));
                return 0;
            }
            write(p.root, null(p));
            free(p, q);
            if mode == 2 { free(p, q); return 0; }
            if mode == 3 { return read(p[q].value); }
            let replacement = alloc(p);
            if same_ref(q, replacement) { abort(9); }
            write(p.root, replacement);
            if mode == 4 { return read(p[q].value); }
            if mode == 5 { write(p[replacement].link[0], q); return 0; }
            if mode == 6 { abort(7); }
            if mode == 7 { retry(); }
            read(p[replacement].value)
        }

        pub transaction put4(p: Pool<4, 1>, x: u32) -> u32 {
            let q = alloc(p);
            let head = read(p.root);
            write(p[q].value, x);
            write(p[q].link[0], head);
            write(p.root, q);
            1
        }

        pub transaction take4(p: Pool<4, 1>) -> u32 {
            let q = read(p.root);
            if is_null(q) { retry(); }
            let x = read(p[q].value);
            let next = read(p[q].link[0]);
            write(p.root, next);
            free(p, q);
            x
        }
    }
}
