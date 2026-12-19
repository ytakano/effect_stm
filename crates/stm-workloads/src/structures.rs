stm::stm_module! {
    pub mod structures {
        fn add_front(p: Pool<4, 1>, x: u32) -> u32 {
            let fresh = alloc(p);
            let head = read(p.root);
            write(p[fresh].value, x);
            write(p[fresh].link[0], head);
            write(p.root, fresh);
            1
        }

        pub transaction push(p: Pool<4, 1>, x: u32) -> u32 {
            add_front(p, x)
        }

        pub transaction pop(p: Pool<4, 1>) -> u32 {
            let head = read(p.root);
            if is_null(head) { retry(); }
            let x = read(p[head].value);
            let next = read(p[head].link[0]);
            write(p.root, next);
            free(p, head);
            x
        }

        pub transaction enqueue(p: Pool<4, 1>, x: u32) -> u32 {
            let fresh = alloc(p);
            let tail = read(p.tail);
            write(p[fresh].value, x);
            let empty = is_null(tail);
            if empty { write(p.root, fresh); }
            if !empty { write(p[tail].link[0], fresh); }
            write(p.tail, fresh);
            1
        }

        pub transaction dequeue(p: Pool<4, 1>) -> u32 {
            let head = read(p.root);
            if is_null(head) { retry(); }
            let x = read(p[head].value);
            let next = read(p[head].link[0]);
            write(p.root, next);
            if is_null(next) { write(p.tail, next); }
            free(p, head);
            x
        }

        pub transaction prepend(p: Pool<4, 1>, x: u32) -> u32 {
            add_front(p, x)
        }

        // Search the head and its next two successors. A fourth node keeps
        // the search incomplete even when all three tested keys differ.
        pub transaction erase(p: Pool<4, 1>, key: u32) -> u32 {
            let head = read(p.root);
            if is_null(head) { return 0; }
            if read(p[head].value) == key {
                write(p.root, read(p[head].link[0]));
                free(p, head);
                return 1;
            }
            let mut prev = head;
            for i in 0..2 {
                let curr = read(p[prev].link[0]);
                if is_null(curr) { return 0; }
                if read(p[curr].value) == key {
                    write(p[prev].link[0], read(p[curr].link[0]));
                    free(p, curr);
                    return 1;
                }
                prev = curr;
            }
            if is_null(read(p[prev].link[0])) { return 0; }
            abort(3);
        }

        // The tree has height at most one. Inserting a grandchild exceeds
        // the search bound. Detect duplicates before reserving a node.
        pub transaction insert(p: Pool<3, 2>, key: u32) -> u32 {
            let root = read(p.root);
            if is_null(root) {
                let first = alloc(p);
                write(p[first].value, key);
                write(p.root, first);
                return 1;
            }
            let pivot = read(p[root].value);
            if key == pivot { return 0; }
            let smaller = key < pivot;
            if smaller {
                let left = read(p[root].link[0]);
                if !is_null(left) {
                    if read(p[left].value) == key { return 0; }
                    abort(3);
                }
            }
            if !smaller {
                let right = read(p[root].link[1]);
                if !is_null(right) {
                    if read(p[right].value) == key { return 0; }
                    abort(3);
                }
            }
            let fresh = alloc(p);
            write(p[fresh].value, key);
            if smaller {
                write(p[root].link[0], fresh);
                return 1;
            }
            write(p[root].link[1], fresh);
            1
        }

        pub transaction remove(p: Pool<3, 2>, key: u32) -> u32 {
            let root = read(p.root);
            if is_null(root) { return 0; }
            let pivot = read(p[root].value);
            let left = read(p[root].link[0]);
            let right = read(p[root].link[1]);
            let empty = null(p);
            if key == pivot {
                if is_null(left) {
                    write(p.root, right);
                    free(p, root);
                    return 1;
                }
                if is_null(right) {
                    write(p.root, left);
                    free(p, root);
                    return 1;
                }
                // Both children are leaves, so the right child is the
                // in-order successor and has no subtree to reattach.
                write(p[root].value, read(p[right].value));
                write(p[root].link[1], empty);
                free(p, right);
                return 1;
            }
            if key < pivot {
                if is_null(left) { return 0; }
                if read(p[left].value) == key {
                    write(p[root].link[0], empty);
                    free(p, left);
                    return 1;
                }
                return 0;
            }
            if is_null(right) { return 0; }
            if read(p[right].value) == key {
                write(p[root].link[1], empty);
                free(p, right);
                return 1;
            }
            0
        }
    }
}
