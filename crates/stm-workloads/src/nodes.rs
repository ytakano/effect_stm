stm::stm_module! {
    pub mod nodes {
        pub transaction contains8(nodes: Arena<32, 1>, key: u32) -> u32 {
            let mut p = read(nodes.root);
            for i in 0..8 {
                if is_null(p) { return 0; }
                if read(nodes[p].value) == key { return 1; }
                p = read(nodes[p].link[0]);
            }
            if is_null(p) { return 0; }
            abort(3);
        }

        pub transaction pop_front(nodes: Arena<32, 1>) -> u32 {
            let p = read(nodes.root);
            if is_null(p) { retry(); }
            let x = read(nodes[p].value);
            let next = read(nodes[p].link[0]);
            write(nodes.root, next);
            write(nodes[p].link[0], null(nodes));
            x
        }

        pub transaction swap_front(nodes: Arena<32, 1>) -> u32 {
            let p = read(nodes.root);
            if is_null(p) { retry(); }
            let q = read(nodes[p].link[0]);
            if is_null(q) { retry(); }
            if same_ref(p, q) { retry(); }
            let tail = read(nodes[q].link[0]);
            write(nodes.root, q);
            write(nodes[p].link[0], tail);
            write(nodes[q].link[0], p);
            1
        }

        pub transaction edit(a: Arena<3, 2>, raw: Var, n: u32, code: u32) -> u32 {
            let p = node(a, n);
            write(a.root, p);
            write(raw, code);
            let q = read(a[p].link[1]);
            if same_ref(q, null(a)) { return 0; }
            write(a[q].value, read(a[p].value));
            read(a[q].value)
        }

        fn follow(side: u32, tree: Arena<3, 2>, index: u32) -> u32 {
            let p = node(tree, index);
            if side == 0 {
                let left = read(tree[p].link[0]);
                return read(tree[left].value);
            }
            let right = read(tree[p].link[1]);
            read(tree[right].value)
        }

        pub transaction child(nodes: Arena<3, 2>, index: u32, side: u32) -> u32 {
            follow(side, nodes, index)
        }
    }
}
