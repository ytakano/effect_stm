stm::stm_module! {
    pub mod chains {
        pub struct Reading { id: u32, value: u32 }

        pub transaction prepend(p: Pool<4, 1, Reading>, x: Reading) -> u32 {
            let fresh = alloc(p);
            let head = read(p.root);
            write(p[fresh].value, x);
            write(p[fresh].link[0], head);
            write(p.root, fresh);
            1
        }

        pub transaction pop(p: Pool<4, 1, Reading>) -> Reading {
            let head = read(p.root);
            if is_null(head) { retry(); }
            let old = read(p[head].value);
            let next = read(p[head].link[0]);
            write(p.root, next);
            free(p, head);
            old
        }

        // Search the head and its next two successors. A fourth node keeps
        // the search incomplete even when all three tested keys differ.
        pub transaction erase(p: Pool<4, 1, Reading>, key: u32) -> u32 {
            let head = read(p.root);
            if is_null(head) { return 0; }
            if read(p[head].value.id) == key {
                write(p.root, read(p[head].link[0]));
                free(p, head);
                return 1;
            }
            let mut prev = head;
            for i in 0..2 {
                let curr = read(p[prev].link[0]);
                if is_null(curr) { return 0; }
                if read(p[curr].value.id) == key {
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
        pub transaction insert(p: Pool<3, 2, Reading>, x: Reading) -> u32 {
            let root = read(p.root);
            if is_null(root) {
                let first = alloc(p);
                write(p[first].value, x);
                write(p.root, first);
                return 1;
            }
            let pivot = read(p[root].value.id);
            if x.id == pivot { return 0; }
            let smaller = x.id < pivot;
            if smaller {
                let left = read(p[root].link[0]);
                if !is_null(left) {
                    if read(p[left].value.id) == x.id { return 0; }
                    abort(3);
                }
            }
            if !smaller {
                let right = read(p[root].link[1]);
                if !is_null(right) {
                    if read(p[right].value.id) == x.id { return 0; }
                    abort(3);
                }
            }
            let fresh = alloc(p);
            write(p[fresh].value, x);
            if smaller {
                write(p[root].link[0], fresh);
                return 1;
            }
            write(p[root].link[1], fresh);
            1
        }

        pub transaction remove(p: Pool<3, 2, Reading>, key: u32) -> u32 {
            let root = read(p.root);
            if is_null(root) { return 0; }
            let pivot = read(p[root].value.id);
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
                if read(p[left].value.id) == key {
                    write(p[root].link[0], empty);
                    free(p, left);
                    return 1;
                }
                return 0;
            }
            if is_null(right) { return 0; }
            if read(p[right].value.id) == key {
                write(p[root].link[1], empty);
                free(p, right);
                return 1;
            }
            0
        }

        // A separate single-node pool makes reuse of the same number
        // deterministic, even with different free-space policies.
        pub transaction install(p: Pool<1, 2, Reading>, x: Reading) -> Reading {
            let fresh = alloc(p);
            let cleared = read(p[fresh].value);
            check(is_null(read(p[fresh].link[0])));
            check(is_null(read(p[fresh].link[1])));
            write(p[fresh].value, x);
            write(p.root, fresh);
            cleared
        }

        pub transaction peek(p: Pool<1, 2, Reading>, split: bool) -> Reading {
            let q = read(p.root);
            if is_null(q) { retry(); }
            if split {
                return Reading {
                    id: read(p[q].value.id),
                    value: read(p[q].value.value),
                };
            }
            read(p[q].value)
        }

        fn replacement(p: Pool<1, 2, Reading>, x: Reading, renew: bool) -> Reading {
            let q = read(p.root);
            write(p.root, null(p));
            free(p, q);
            if renew {
                let fresh = alloc(p);
                write(p.root, fresh);
            }
            x
        }

        // Modes 2 and 3 invalidate the destination while evaluating the RHS.
        pub transaction exchange(p: Pool<1, 2, Reading>, x: Reading, mode: u32) -> Reading {
            let q = read(p.root);
            if mode == 1 {
                write(p[q].value.value, x.value);
                return read(p[q].value);
            }
            if 1 < mode {
                if mode < 4 {
                    write(p[q].value, replacement(p, x, mode == 3));
                    return x;
                }
            }
            write(p[q].value, x);
            if mode == 4 { abort(7); }
            read(p[q].value)
        }

        // Mode 7 removes the record. The other modes probe the transition
        // to the next generation and failures on either side of it.
        pub transaction cycle(p: Pool<1, 2, Reading>, mode: u32) -> Reading {
            let q = read(p.root);
            let old = read(p[q].value);
            write(p.root, null(p));
            free(p, q);
            if mode == 7 { return old; }
            if mode == 1 { free(p, q); return old; }
            if mode == 2 { return read(p[q].value); }
            let fresh = alloc(p);
            if same_ref(q, fresh) { abort(9); }
            write(p.root, fresh);
            if mode == 3 {
                return Reading { id: read(p[q].value.id), value: old.value };
            }
            if mode == 4 { write(p[fresh].link[1], q); }
            if mode == 5 { retry(); }
            if mode == 6 { abort(7); }
            read(p[fresh].value)
        }
    }
}
