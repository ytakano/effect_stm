stm::stm_module! {
    pub mod states {
        pub enum State {
            Idle,
            Ready { id: u32 },
            Done { count: u64 },
            Signed { enabled: bool, delta: i32, active: bool },
            Wide { low: u64, high: i64 },
        }

        pub struct Node { state: State, next: Ref<Node> }

        pub layout Pair { nodes: Arena<2, State> }
        pub layout Linked { nodes: Arena<2, Node> }
        pub layout Single { nodes: Pool<1, State, FreeList> }
        pub layout SingleWorkers { nodes: Pool<1, State, WorkerFreeList> }
        pub layout SingleBitmap { nodes: Pool<1, State, Bitmap> }
        pub layout SingleHierarchy { nodes: Pool<1, State, HierarchicalBitmap> }
        pub layout Growing { nodes: SegmentedPool<1, 1, State, FreeList> }
        pub layout GrowingWorkers { nodes: SegmentedPool<1, 1, State, WorkerFreeList> }
        pub layout GrowingBitmap { nodes: SegmentedPool<1, 1, State, Bitmap> }
        pub layout GrowingHierarchy { nodes: SegmentedPool<1, 1, State, HierarchicalBitmap> }
        pub layout GrowingIndexed { nodes: SegmentedPool<1, 1, State, Indexed> }

        // Rebuild the selected variant so the result checks every match binding.
        fn unpack(x: State) -> State {
            match x {
                State::Idle => { State::Idle },
                State::Ready { id } => { State::Ready { id } },
                State::Done { count } => { State::Done { count } },
                State::Signed { enabled, delta, active } => {
                    State::Signed { active, enabled, delta }
                },
                State::Wide { low, high } => { State::Wide { high, low } },
            }
        }

        pub transaction arena(a: Arena<2, State>, x: State, change: bool, stop: bool) -> State {
            let q = node(a, 1);
            if change { write(a[q], x); }
            let seen = unpack(read(a[q]));
            if stop { abort(7); }
            seen
        }

        pub transaction linked(a: Arena<2, Node>, x: State, whole: bool) -> State {
            let q = node(a, 0);
            let other = node(a, 1);
            if whole {
                let value = Node { state: x, next: other };
                write(a[q], value);
                return read(a[q].state);
            }
            write(a[q].state, x);
            let saved = read(a[q]);
            check(same_ref(saved.next, other));
            saved.state
        }

        pub transaction start(p: Pool<1, State>, x: State) -> State {
            let q = alloc(p);
            let cleared = read(p[q]);
            write(p[q], x);
            write(p.root, q);
            cleared
        }

        pub transaction publish(p: Pool<1, State>, x: State, change: bool, stop: bool) -> State {
            let q = read(p.root);
            if change { write(p[q], x); }
            let seen = unpack(read(p[q]));
            if stop { abort(7); }
            seen
        }

        pub transaction renew(p: Pool<1, State>, stale: bool) -> State {
            let old = read(p.root);
            write(p.root, null(p));
            free(p, old);
            let fresh = alloc(p);
            write(p.root, fresh);
            if stale { write(p[old], State::Idle); }
            read(p[fresh])
        }

        pub transaction start_segment(p: SegmentedPool<1, 1, State>, x: State) -> State {
            let q = alloc(p);
            let cleared = read(p[q]);
            write(p[q], x);
            write(p.root, q);
            cleared
        }

        pub transaction publish_segment(p: SegmentedPool<1, 1, State>, x: State,
                                        change: bool, stop: bool) -> State {
            let q = read(p.root);
            if change { write(p[q], x); }
            let seen = unpack(read(p[q]));
            if stop { abort(7); }
            seen
        }

        pub transaction renew_segment(p: SegmentedPool<1, 1, State>, stale: bool) -> State {
            let old = read(p.root);
            write(p.root, null(p));
            free(p, old);
            let fresh = alloc(p);
            write(p.root, fresh);
            if stale { write(p[old], State::Idle); }
            read(p[fresh])
        }
    }
}
