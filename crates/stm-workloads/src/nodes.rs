stm::stm_module! {
    pub mod nodes {
        pub struct ListNode { value: u32, next: Ref<ListNode> }
        pub struct TreeNode { value: u32, left: Ref<TreeNode>, right: Ref<TreeNode> }

        pub layout List {
            nodes: Arena<32, ListNode>,
        }

        pub layout Tree {
            nodes: Arena<3, TreeNode>,
        }

        pub transaction contains8(nodes: Arena<32, ListNode>, key: u32) -> u32 {
            let mut p = read(nodes.root);
            for i in 0..8 {
                if is_null(p) { return 0; }
                if read(nodes[p].value) == key { return 1; }
                p = read(nodes[p].next);
            }
            if is_null(p) { return 0; }
            abort(3);
        }

        pub transaction pop_front(nodes: Arena<32, ListNode>) -> u32 {
            let p = read(nodes.root);
            if is_null(p) { retry(); }
            let x = read(nodes[p].value);
            let next = read(nodes[p].next);
            write(nodes.root, next);
            write(nodes[p].next, null(nodes));
            x
        }

        pub transaction swap_front(nodes: Arena<32, ListNode>) -> u32 {
            let p = read(nodes.root);
            if is_null(p) { retry(); }
            let q = read(nodes[p].next);
            if is_null(q) { retry(); }
            if same_ref(p, q) { retry(); }
            let tail = read(nodes[q].next);
            write(nodes.root, q);
            write(nodes[p].next, tail);
            write(nodes[q].next, p);
            1
        }

        pub transaction edit(a: Arena<3, TreeNode>, field: u32, n: u32, code: u32) -> u32 {
            let p = node(a, n);
            write(a.root, p);
            if field == 0 { write(a[p].value, code); }
            if field == 1 { write(a[p].left, null(a)); }
            if field == 2 {
                if code == 0 { write(a[p].right, null(a)); }
                if 0 < code { write(a[p].right, node(a, code - 1)); }
            }
            let q = read(a[p].right);
            if same_ref(q, null(a)) { return 0; }
            write(a[q].value, read(a[p].value));
            read(a[q].value)
        }

        fn follow(side: u32, tree: Arena<3, TreeNode>, index: u32) -> u32 {
            let p = node(tree, index);
            if side == 0 {
                let left = read(tree[p].left);
                return read(tree[left].value);
            }
            let right = read(tree[p].right);
            read(tree[right].value)
        }

        pub transaction child(nodes: Arena<3, TreeNode>, index: u32, side: u32) -> u32 {
            follow(side, nodes, index)
        }
    }
}
