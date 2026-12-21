// Deliberately collide with implementation-local type and module names.
// The segmented handle is neither the first argument nor the only handle.
stm::stm_module! {
    pub mod mixed {
        pub struct Shape { left:u64, right:bool }
        pub layout Mixed { item: Fixed<1, u32>, nodes: SegmentedPool<3, 17, Shape, FreeList> }
        pub layout MixedWorkers { item: Fixed<1, u32>, nodes: SegmentedPool<3, 17, Shape, WorkerFreeList> }
        pub layout MixedBitmap { item: Fixed<1, u32>, nodes: SegmentedPool<3, 17, Shape, Bitmap> }
        pub layout MixedHierarchy { item: Fixed<1, u32>, nodes: SegmentedPool<3, 17, Shape, HierarchicalBitmap> }
        pub layout MixedIndexed { item: Fixed<1, u32>, nodes: SegmentedPool<3, 17, Shape, Indexed> }
        pub transaction selected(a:Var<u32>,p:SegmentedPool<3, 17, Shape>,x:Shape)->bool {
            let q=alloc(p);
            write(p[q],x);
            let value=read(p[q].right);
            free(p,q);
            write(a,1);
            value
        }
        pub transaction fixed(p:Pool<2, u32>)->u32 {
            let q=alloc(p);
            free(p,q);
            0
        }
    }
}
