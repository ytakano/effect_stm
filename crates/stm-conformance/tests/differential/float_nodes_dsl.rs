stm_fixtures::stm_module! {
    pub mod samples {
        pub enum State { Empty, Single { x: f32 }, Double { x: f64 } }
        pub struct Entry { state: State, sample: f64, next: Ref<Entry> }
        pub struct Reading { payload: f64, sample: f64 }

        pub layout Narrow { values: Arena<2, f32> }
        pub layout Wide { values: Arena<2, f64> }
        pub layout Entries { values: Arena<1, Entry> }
        pub layout FixedSingle { values: Pool<1, f32, FreeList> }
        pub layout FixedDouble { values: Pool<1, f64, FreeList> }
        pub layout GrowSingle { values: SegmentedPool<2, 1, f32, FreeList> }
        pub layout GrowDouble { values: SegmentedPool<2, 1, f64, FreeList> }
        pub layout FixedEntries { rows: Pool<1, Entry, FreeList> }
        pub layout GrowEntries { rows: SegmentedPool<1, 1, Entry, Indexed> }

        fn decode(state: State, sample: f64) -> Reading {
            let payload = match state {
                State::Empty => { 0f64 },
                State::Single { x } => { 1f64 },
                State::Double { x } => { x },
            };
            Reading { payload, sample }
        }

        pub transaction fixed_entry(p: Pool<1, Entry>, create: bool, x: f64) -> Reading {
            if create {
                let q = alloc(p);
                write(p[q], Entry { state: State::Double { x }, sample: -0f64, next: q });
                write(p.root, q);
            }
            let current = read(p.root);
            let item = read(p[current]);
            check(same_ref(item.next, current));
            decode(item.state, item.sample)
        }

        pub transaction segmented_entry(p: SegmentedPool<1, 1, Entry>, create: bool, x: f64) -> Reading {
            if create {
                let q = alloc(p);
                write(p[q], Entry { state: State::Double { x }, sample: -0f64, next: q });
                write(p.root, q);
            }
            let current = read(p.root);
            let item = read(p[current]);
            check(same_ref(item.next, current));
            decode(item.state, item.sample)
        }

        pub transaction copy32(a: Arena<2, f32>) -> f32 {
            let source = node(a, 0);
            let target = node(a, 1);
            write(a[target], read(a[source]));
            read(a[target])
        }

        pub transaction copy64(a: Arena<2, f64>) -> f64 {
            let source = node(a, 0);
            let target = node(a, 1);
            write(a[target], read(a[source]));
            read(a[target])
        }

        pub transaction edit(a: Arena<1, Entry>, x: f32) -> State {
            let first = node(a, 0);
            let old = read(a[first]);
            check(same_ref(old.next, first));
            let number = match old.state {
                State::Empty => { 0f64 },
                State::Single { x: prior } => { -0f64 },
                State::Double { x: prior } => { prior },
            };
            write(a[first].sample, number);
            write(a[first].state, State::Single { x });
            read(a[first].state)
        }

        pub transaction start32(p: Pool<1, f32>, x: f32) -> f32 {
            let q = alloc(p);
            let cleared = read(p[q]);
            write(p[q], x);
            write(p.root, q);
            cleared
        }

        pub transaction start64(p: Pool<1, f64>, x: f64) -> f64 {
            let q = alloc(p);
            let cleared = read(p[q]);
            write(p[q], x);
            write(p.root, q);
            cleared
        }

        pub transaction recycle(p: Pool<1, f64>, stale: bool) -> f64 {
            let old = read(p.root);
            write(p.root, null(p));
            free(p, old);
            let fresh = alloc(p);
            write(p.root, fresh);
            if stale { write(p[old], -1f64); }
            read(p[fresh])
        }

        pub transaction grow32(p: SegmentedPool<2, 1, f32>, x: f32) -> f32 {
            let first = alloc(p);
            let second = alloc(p);
            write(p[first], x);
            write(p[second], read(p[first]));
            write(p.root, second);
            read(p[second])
        }

        pub transaction grow64(p: SegmentedPool<2, 1, f64>, x: f64) -> f64 {
            let first = alloc(p);
            let second = alloc(p);
            write(p[first], x);
            write(p[second], read(p[first]));
            write(p.root, second);
            read(p[second])
        }
    }
}
