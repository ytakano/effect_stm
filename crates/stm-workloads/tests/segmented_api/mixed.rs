// Deliberately collide with implementation-local type and module names.
// The segmented handle is neither the first argument nor the only handle.
stm::stm_module! {
    pub mod mixed {
        pub struct Shape { left:u64, right:bool }
        pub transaction selected(a:Var,p:SegmentedPool<3,17,2,Shape>,x:Shape)->bool {
            let q=alloc(p);
            write(p[q].value,x);
            let value=read(p[q].value.right);
            free(p,q);
            write(a,1);
            value
        }
        pub transaction fixed(p:Pool<2,1>)->u32 {
            let q=alloc(p);
            free(p,q);
            0
        }
    }
}
