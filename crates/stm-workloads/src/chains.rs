stm::stm_module! {
    pub mod chains {
        pub struct Reading { id: u32, value: u32 }

        pub struct ListNode { item: Reading, next: Ref<ListNode> }
        pub struct TreeNode { item: Reading, left: Ref<TreeNode>, right: Ref<TreeNode> }

        pub layout List { nodes: Pool<4, ListNode, FreeList> }
        pub layout ListWorkers { nodes: Pool<4, ListNode, WorkerFreeList> }
        pub layout ListBitmap { nodes: Pool<4, ListNode, Bitmap> }
        pub layout ListHierarchy { nodes: Pool<4, ListNode, HierarchicalBitmap> }
        pub layout Tree { nodes: Pool<3, TreeNode, FreeList> }
        pub layout TreeWorkers { nodes: Pool<3, TreeNode, WorkerFreeList> }
        pub layout TreeBitmap { nodes: Pool<3, TreeNode, Bitmap> }
        pub layout TreeHierarchy { nodes: Pool<3, TreeNode, HierarchicalBitmap> }
        pub layout Single { nodes: Pool<1, TreeNode, FreeList> }
        pub layout SingleWorkers { nodes: Pool<1, TreeNode, WorkerFreeList> }
        pub layout SingleBitmap { nodes: Pool<1, TreeNode, Bitmap> }
        pub layout SingleHierarchy { nodes: Pool<1, TreeNode, HierarchicalBitmap> }

        pub transaction prepend(p: Pool<4, ListNode>, x: Reading) -> u32 {
            let fresh = alloc(p);
            let head = read(p.root);
            write(p[fresh].item, x);
            write(p[fresh].next, head);
            write(p.root, fresh);
            1
        }

        pub transaction pop(p: Pool<4, ListNode>) -> Reading {
            let head = read(p.root);
            if is_null(head) { retry(); }
            let old = read(p[head].item);
            let next = read(p[head].next);
            write(p.root, next);
            free(p, head);
            old
        }

        // Search the head and its next two successors. A fourth node keeps
        // the search incomplete even when all three tested keys differ.
        pub transaction erase(p: Pool<4, ListNode>, key: u32) -> u32 {
            let head = read(p.root);
            if is_null(head) { return 0; }
            if read(p[head].item.id) == key {
                write(p.root, read(p[head].next));
                free(p, head);
                return 1;
            }
            let mut prev = head;
            for i in 0..2 {
                let curr = read(p[prev].next);
                if is_null(curr) { return 0; }
                if read(p[curr].item.id) == key {
                    write(p[prev].next, read(p[curr].next));
                    free(p, curr);
                    return 1;
                }
                prev = curr;
            }
            if is_null(read(p[prev].next)) { return 0; }
            abort(3);
        }

        // The tree has height at most one. Inserting a grandchild exceeds
        // the search bound. Detect duplicates before reserving a node.
        pub transaction insert(p: Pool<3, TreeNode>, x: Reading) -> u32 {
            let root = read(p.root);
            if is_null(root) {
                let first = alloc(p);
                write(p[first].item, x);
                write(p.root, first);
                return 1;
            }
            let pivot = read(p[root].item.id);
            if x.id == pivot { return 0; }
            let smaller = x.id < pivot;
            if smaller {
                let left = read(p[root].left);
                if !is_null(left) {
                    if read(p[left].item.id) == x.id { return 0; }
                    abort(3);
                }
            }
            if !smaller {
                let right = read(p[root].right);
                if !is_null(right) {
                    if read(p[right].item.id) == x.id { return 0; }
                    abort(3);
                }
            }
            let fresh = alloc(p);
            write(p[fresh].item, x);
            if smaller {
                write(p[root].left, fresh);
                return 1;
            }
            write(p[root].right, fresh);
            1
        }

        pub transaction remove(p: Pool<3, TreeNode>, key: u32) -> u32 {
            let root = read(p.root);
            if is_null(root) { return 0; }
            let pivot = read(p[root].item.id);
            let left = read(p[root].left);
            let right = read(p[root].right);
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
                write(p[root].item, read(p[right].item));
                write(p[root].right, empty);
                free(p, right);
                return 1;
            }
            if key < pivot {
                if is_null(left) { return 0; }
                if read(p[left].item.id) == key {
                    write(p[root].left, empty);
                    free(p, left);
                    return 1;
                }
                return 0;
            }
            if is_null(right) { return 0; }
            if read(p[right].item.id) == key {
                write(p[root].right, empty);
                free(p, right);
                return 1;
            }
            0
        }

        // A separate single-node pool makes reuse of the same number
        // deterministic, even with different free-space policies.
        pub transaction install(p: Pool<1, TreeNode>, x: Reading) -> Reading {
            let fresh = alloc(p);
            let cleared = read(p[fresh].item);
            check(is_null(read(p[fresh].left)));
            check(is_null(read(p[fresh].right)));
            write(p[fresh].item, x);
            write(p.root, fresh);
            cleared
        }

        pub transaction peek(p: Pool<1, TreeNode>, split: bool) -> Reading {
            let q = read(p.root);
            if is_null(q) { retry(); }
            if split {
                return Reading {
                    id: read(p[q].item.id),
                    value: read(p[q].item.value),
                };
            }
            read(p[q].item)
        }

        fn replacement(p: Pool<1, TreeNode>, x: Reading, renew: bool) -> Reading {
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
        pub transaction exchange(p: Pool<1, TreeNode>, x: Reading, mode: u32) -> Reading {
            let q = read(p.root);
            if mode == 1 {
                write(p[q].item.value, x.value);
                return read(p[q].item);
            }
            if 1 < mode {
                if mode < 4 {
                    write(p[q].item, replacement(p, x, mode == 3));
                    return x;
                }
            }
            write(p[q].item, x);
            if mode == 4 { abort(7); }
            read(p[q].item)
        }

        // Mode 7 removes the record. The other modes probe the transition
        // to the next generation and failures on either side of it.
        pub transaction cycle(p: Pool<1, TreeNode>, mode: u32) -> Reading {
            let q = read(p.root);
            let old = read(p[q].item);
            write(p.root, null(p));
            free(p, q);
            if mode == 7 { return old; }
            if mode == 1 { free(p, q); return old; }
            if mode == 2 { return read(p[q].item); }
            let fresh = alloc(p);
            if same_ref(q, fresh) { abort(9); }
            write(p.root, fresh);
            if mode == 3 {
                return Reading { id: read(p[q].item.id), value: old.value };
            }
            if mode == 4 { write(p[fresh].right, q); }
            if mode == 5 { retry(); }
            if mode == 6 { abort(7); }
            read(p[fresh].item)
        }
    }
}
