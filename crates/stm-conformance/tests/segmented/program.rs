stm::stm_module! {
    pub mod grow {
        pub struct Data { ok: bool, count: u64 }

        pub transaction fixed(p: Pool<2,1>) -> u32 {
            let a = alloc(p);
            write(p.root,a);
            read(p[a].value)
        }

        pub transaction impossible(p: SegmentedPool<1,1,1>) -> u32 {
            let a = alloc(p);
            let b = alloc(p);
            0
        }

        pub transaction pair(p: SegmentedPool<2,2,1>, x: u32) -> u32 {
            let a = alloc(p);
            write(p[a].value,x);
            let b = alloc(p);
            write(p[b].value, x+1);
            write(p[a].link[0], b);
            write(p.root,a);
            write(p.tail,b);
            read(p[b].value)
        }

        pub transaction one(p: SegmentedPool<2,2,1>, x: u32) -> u32 {
            let a = alloc(p);
            write(p[a].value, x);
            write(p.root,a);
            read(p[a].value)
        }

        pub transaction free_first(p: SegmentedPool<2,2,1>) -> u32 {
            let a = read(p.root);
            free(p,a);
            let x = alloc(p);
            let y = alloc(p);
            let z = alloc(p);
            0
        }

        pub transaction release_midway(p: SegmentedPool<2,2,1>) -> u32 {
            let a = alloc(p);
            free(p,a);
            let b = alloc(p);
            write(p.root,b);
            read(p[b].value)
        }

        pub transaction invalid(p: SegmentedPool<2,2,1>, mode:u32) -> u32 {
            let a = read(p.root);
            free(p,a);
            if mode == 0 { free(p,a); }
            let b = alloc(p);
            read(p[a].value)
        }

        pub transaction condition(p: SegmentedPool<2,2,1>, x:bool) -> u32 {
            let a = alloc(p);
            check(x);
            retry();
        }

        pub transaction typed(p: SegmentedPool<2,1,2,Data>, x:Data, v:Var) -> Data {
            let a = alloc(p);
            let b = alloc(p);
            write(p[a].value, x);
            write(p[a].link[1],b);
            write(p.root,a);
            write(v,1);
            read(p[a].value)
        }

        fn replace(p: SegmentedPool<2,1,2,Data>) -> u64 {
            let a=read(p.root);
            free(p,a);
            let b=alloc(p);
            write(p.root,b);
            7u64
        }

        pub transaction stale_target(p: SegmentedPool<2,1,2,Data>) -> u32 {
            let q=read(p.root);
            write(p[q].value.count,replace(p));
            1
        }
    }
}
