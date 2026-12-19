// Exercise the tail and both links. Start a mixed/clear pair with an empty
// pool, a disjoint array and an additional scalar cell.
stm::stm_module! {
    pub mod layout {
        pub transaction mixed(p: Pool<2, 2>, a: Array<3>, cell: Var, x: u32) -> u32 {
            let q = alloc(p);
            write(p.tail, q);
            write(p[q].link[1], q);
            check(is_null(read(p[q].link[0])));
            write(p[q].value, x);
            let r = read(p.tail);
            let s = read(p[r].link[1]);
            write(a[2], read(p[s].value));
            write(cell, x + 1);
            read(a[2])
        }

        pub transaction clear(p: Pool<2, 2>) -> u32 {
            let q = read(p.tail);
            write(p.tail, null(p));
            free(p, q);
            let r = alloc(p);
            check(!same_ref(q, r));
            check(is_null(read(p[r].link[0])));
            check(is_null(read(p[r].link[1])));
            write(p.root, r);
            read(p[r].value)
        }

        pub transaction regular(a: Array<3>, x: Var) -> u32 {
            read(a[2]) + read(x)
        }
    }
}
