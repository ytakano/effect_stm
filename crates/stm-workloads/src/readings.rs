stm::stm_module! {
    pub mod readings {
        pub struct Reading { id: u32, value: u32 }

        pub transaction replace(a: Arena<2, 1, Reading>, x: Reading) -> Reading {
            let first = node(a, 0);
            let old = read(a[first].value);
            write(a[first].value, x);
            old
        }

        pub transaction observe(a: Arena<2, 1, Reading>, index: u32, split: bool) -> Reading {
            let p = node(a, index);
            if split {
                return Reading {
                    id: read(a[p].value.id),
                    value: read(a[p].value.value),
                };
            }
            read(a[p].value)
        }

        fn adjust(a: Arena<2, 1, Reading>, index: u32, x: Reading, stop: bool) -> Reading {
            let p = node(a, index);
            write(a[p].value, x);
            if stop { abort(7); }
            let id = read(a[p].value.id);
            write(a[p].value.value, id + read(a[p].value.value));
            write(a[p].value.id, id ^ 1);
            read(a[p].value)
        }

        pub transaction revise(a: Arena<2, 1, Reading>, index: u32, x: Reading, stop: bool) -> Reading {
            adjust(a, index, x, stop)
        }

        pub transaction connect(a: Arena<2, 1, Reading>, start: u32, end: u32) -> Reading {
            let first = node(a, start);
            write(a.root, first);
            write(a[first].link[0], node(a, end));
            let head = read(a.root);
            let next = read(a[head].link[0]);
            read(a[next].value)
        }

        pub transaction follow(a: Arena<2, 1, Reading>, advance: bool) -> Reading {
            let head = read(a.root);
            let next = read(a[head].link[0]);
            if advance { write(a.root, next); }
            read(a[next].value)
        }
    }
}
