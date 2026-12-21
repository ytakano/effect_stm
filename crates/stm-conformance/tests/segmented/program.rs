stm_fixtures::stm_module! {
    pub mod grow {
        pub struct Data { ok: bool, count: u64 }

        pub struct Node { value: u32, next: Ref<Node> }
        pub struct DataNode { item: Data, next: Ref<DataNode> }

        pub transaction fixed(p: Pool<2, u32>) -> u32 {
            let a = alloc(p);
            write(p.root,a);
            read(p[a])
        }

        pub transaction impossible(p: SegmentedPool<1, 1, u32>) -> u32 {
            let a = alloc(p);
            let b = alloc(p);
            0
        }

        pub transaction pair(p: SegmentedPool<2, 2, Node>, x: u32) -> u32 {
            let a = alloc(p);
            write(p[a].value,x);
            let b = alloc(p);
            write(p[b].value, x+1);
            write(p[a].next, b);
            write(p.root,a);
            write(p.tail,b);
            read(p[b].value)
        }

        pub transaction one(p: SegmentedPool<2, 2, Node>, x: u32) -> u32 {
            let a = alloc(p);
            write(p[a].value, x);
            write(p.root,a);
            read(p[a].value)
        }

        pub transaction free_first(p: SegmentedPool<2, 2, Node>) -> u32 {
            let a = read(p.root);
            free(p,a);
            let x = alloc(p);
            let y = alloc(p);
            let z = alloc(p);
            0
        }

        pub transaction release_midway(p: SegmentedPool<2, 2, Node>) -> u32 {
            let a = alloc(p);
            free(p,a);
            let b = alloc(p);
            write(p.root,b);
            read(p[b].value)
        }

        pub transaction invalid(p: SegmentedPool<2, 2, Node>, mode:u32) -> u32 {
            let a = read(p.root);
            free(p,a);
            if mode == 0 { free(p,a); }
            let b = alloc(p);
            read(p[a].value)
        }

        pub transaction condition(p: SegmentedPool<2, 2, Node>, x:bool) -> u32 {
            let a = alloc(p);
            check(x);
            retry();
        }

        pub transaction pop(p: SegmentedPool<2, 2, Node>) -> u32 {
            let a=read(p.root);
            let value=read(p[a].value);
            write(p.root,read(p[a].next));
            free(p,a);
            value
        }
        pub transaction push(p: SegmentedPool<2, 2, Node>, x:u32) -> u32 {
            let a=alloc(p);
            write(p[a].value,x);
            write(p[a].next,read(p.root));
            write(p.root,a);
            x
        }

        pub transaction typed(p: SegmentedPool<2, 1, DataNode>, x:Data, v:Var<u32>) -> Data {
            let a = alloc(p);
            let b = alloc(p);
            write(p[a], DataNode { item: x, next: b });
            write(p.root,a);
            write(v,1);
            read(p[a]).item
        }

        pub transaction check_embedded(p: SegmentedPool<2, 1, DataNode>) -> bool {
            let saved = read(p[read(p.root)]);
            is_null(saved.next)
        }

        fn replace(p: SegmentedPool<2, 1, DataNode>) -> u64 {
            let a=read(p.root);
            free(p,a);
            let b=alloc(p);
            write(p.root,b);
            7u64
        }

        pub transaction stale_target(p: SegmentedPool<2, 1, DataNode>) -> u32 {
            let q=read(p.root);
            write(p[q].item.count,replace(p));
            1
        }
    }
}
