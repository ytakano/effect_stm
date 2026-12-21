stm::stm_module! {
    pub mod structures {
        pub struct ListNode { value: u32, next: Ref<ListNode> }
        pub struct TreeNode { value: u32, left: Ref<TreeNode>, right: Ref<TreeNode> }

        pub layout List { nodes: Pool<4, ListNode, FreeList> }
        pub layout ListWorkers { nodes: Pool<4, ListNode, WorkerFreeList> }
        pub layout ListBitmap { nodes: Pool<4, ListNode, Bitmap> }
        pub layout ListHierarchy { nodes: Pool<4, ListNode, HierarchicalBitmap> }
        pub layout Tree { nodes: Pool<3, TreeNode, FreeList> }
        pub layout TreeWorkers { nodes: Pool<3, TreeNode, WorkerFreeList> }
        pub layout TreeBitmap { nodes: Pool<3, TreeNode, Bitmap> }
        pub layout TreeHierarchy { nodes: Pool<3, TreeNode, HierarchicalBitmap> }

        fn add_front(p: Pool<4, ListNode>, x: u32) -> u32 {
            let fresh = alloc(p);
            let head = read(p.root);
            write(p[fresh].value, x);
            write(p[fresh].next, head);
            write(p.root, fresh);
            1
        }

        pub transaction push(p: Pool<4, ListNode>, x: u32) -> u32 {
            add_front(p, x)
        }

        pub transaction pop(p: Pool<4, ListNode>) -> u32 {
            let head = read(p.root);
            if is_null(head) { retry(); }
            let x = read(p[head].value);
            let next = read(p[head].next);
            write(p.root, next);
            free(p, head);
            x
        }

        pub transaction enqueue(p: Pool<4, ListNode>, x: u32) -> u32 {
            let fresh = alloc(p);
            let tail = read(p.tail);
            write(p[fresh].value, x);
            let empty = is_null(tail);
            if empty { write(p.root, fresh); }
            if !empty { write(p[tail].next, fresh); }
            write(p.tail, fresh);
            1
        }

        pub transaction dequeue(p: Pool<4, ListNode>) -> u32 {
            let head = read(p.root);
            if is_null(head) { retry(); }
            let x = read(p[head].value);
            let next = read(p[head].next);
            write(p.root, next);
            if is_null(next) { write(p.tail, next); }
            free(p, head);
            x
        }

        pub transaction prepend(p: Pool<4, ListNode>, x: u32) -> u32 {
            add_front(p, x)
        }

        // Search the head and its next two successors. A fourth node keeps
        // the search incomplete even when all three tested keys differ.
        pub transaction erase(p: Pool<4, ListNode>, key: u32) -> u32 {
            let head = read(p.root);
            if is_null(head) { return 0; }
            if read(p[head].value) == key {
                write(p.root, read(p[head].next));
                free(p, head);
                return 1;
            }
            let mut prev = head;
            for i in 0..2 {
                let curr = read(p[prev].next);
                if is_null(curr) { return 0; }
                if read(p[curr].value) == key {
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
        pub transaction insert(p: Pool<3, TreeNode>, key: u32) -> u32 {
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
                let left = read(p[root].left);
                if !is_null(left) {
                    if read(p[left].value) == key { return 0; }
                    abort(3);
                }
            }
            if !smaller {
                let right = read(p[root].right);
                if !is_null(right) {
                    if read(p[right].value) == key { return 0; }
                    abort(3);
                }
            }
            let fresh = alloc(p);
            write(p[fresh].value, key);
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
            let pivot = read(p[root].value);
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
                write(p[root].value, read(p[right].value));
                write(p[root].right, empty);
                free(p, right);
                return 1;
            }
            if key < pivot {
                if is_null(left) { return 0; }
                if read(p[left].value) == key {
                    write(p[root].left, empty);
                    free(p, left);
                    return 1;
                }
                return 0;
            }
            if is_null(right) { return 0; }
            if read(p[right].value) == key {
                write(p[root].right, empty);
                free(p, right);
                return 1;
            }
            0
        }
    }
}
