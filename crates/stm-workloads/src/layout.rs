// Exercise the tail and both links. Start a mixed/clear pair with an empty
// pool, a disjoint array and an additional scalar cell.
stm::stm_module! {
    pub mod layout {
        pub struct Node { value: u32, left: Ref<Node>, right: Ref<Node> }

        pub layout Mixed { items: Fixed<3, u32>, nodes: Pool<2, Node, FreeList>, count: Fixed<1, u32> }
        pub layout MixedWorkers { items: Fixed<3, u32>, nodes: Pool<2, Node, WorkerFreeList>, count: Fixed<1, u32> }
        pub layout MixedBitmap { items: Fixed<3, u32>, nodes: Pool<2, Node, Bitmap>, count: Fixed<1, u32> }
        pub layout MixedHierarchy { items: Fixed<3, u32>, nodes: Pool<2, Node, HierarchicalBitmap>, count: Fixed<1, u32> }

        pub transaction mixed(p: Pool<2, Node>, a: Array<3, u32>, cell: Var<u32>, x: u32) -> u32 {
            let q = alloc(p);
            write(p.tail, q);
            write(p[q].right, q);
            check(is_null(read(p[q].left)));
            write(p[q].value, x);
            let r = read(p.tail);
            let s = read(p[r].right);
            write(a[2], read(p[s].value));
            write(cell, x + 1);
            read(a[2])
        }

        pub transaction clear(p: Pool<2, Node>) -> u32 {
            let q = read(p.tail);
            write(p.tail, null(p));
            free(p, q);
            let r = alloc(p);
            check(!same_ref(q, r));
            check(is_null(read(p[r].left)));
            check(is_null(read(p[r].right)));
            write(p.root, r);
            read(p[r].value)
        }

        pub transaction regular(a: Array<3, u32>, x: Var<u32>) -> u32 {
            read(a[2]) + read(x)
        }
    }
}
