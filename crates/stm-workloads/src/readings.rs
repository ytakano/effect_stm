stm::stm_module! {
    pub mod readings {
        pub struct Reading { id: u32, value: u32 }

        pub struct Node { item: Reading, next: Ref<Node> }

        pub layout Pair { nodes: Arena<2, Node> }

        pub transaction replace(a: Arena<2, Node>, x: Reading) -> Reading {
            let first = node(a, 0);
            let old = read(a[first].item);
            write(a[first].item, x);
            old
        }

        pub transaction observe(a: Arena<2, Node>, index: u32, split: bool) -> Reading {
            let p = node(a, index);
            if split {
                return Reading {
                    id: read(a[p].item.id),
                    value: read(a[p].item.value),
                };
            }
            read(a[p].item)
        }

        fn adjust(a: Arena<2, Node>, index: u32, x: Reading, stop: bool) -> Reading {
            let p = node(a, index);
            write(a[p].item, x);
            if stop { abort(7); }
            let id = read(a[p].item.id);
            write(a[p].item.value, id + read(a[p].item.value));
            write(a[p].item.id, id ^ 1);
            read(a[p].item)
        }

        pub transaction revise(a: Arena<2, Node>, index: u32, x: Reading, stop: bool) -> Reading {
            adjust(a, index, x, stop)
        }

        pub transaction connect(a: Arena<2, Node>, start: u32, end: u32) -> Reading {
            let first = node(a, start);
            write(a.root, first);
            write(a[first].next, node(a, end));
            let head = read(a.root);
            let next = read(a[head].next);
            read(a[next].item)
        }

        pub transaction follow(a: Arena<2, Node>, advance: bool) -> Reading {
            let head = read(a.root);
            let next = read(a[head].next);
            if advance { write(a.root, next); }
            read(a[next].item)
        }
    }
}
