stm::stm_module! {
    pub mod ring {
        pub layout Ring {
            queue: Fixed<256, u32>,
            head: Fixed<1, u32>,
            tail: Fixed<1, u32>,
        }

        pub transaction enqueue(q: Array<256, u32>, head: Var<u32>, tail: Var<u32>, x: u32) -> u32 {
            let h = read(head);
            let t = read(tail);
            if !(h < 256) { abort(1); }
            if !(t < 256) { abort(1); }
            let next = (t + 1) % 256;
            if next == h { retry(); }
            write(q[t], x);
            write(tail, next);
            t
        }

        pub transaction dequeue(q: Array<256, u32>, head: Var<u32>, tail: Var<u32>) -> u32 {
            let h = read(head);
            let t = read(tail);
            if !(h < 256) { abort(1); }
            if !(t < 256) { abort(1); }
            if h == t { retry(); }
            let x = read(q[h]);
            write(head, (h + 1) % 256);
            x
        }

        pub transaction enqueue3(q: Array<3, u32>, head: Var<u32>, tail: Var<u32>, x: u32) -> u32 {
            let h = read(head);
            let t = read(tail);
            if !(h < 3) { abort(1); }
            if !(t < 3) { abort(1); }
            let next = (t + 1) % 3;
            if next == h { retry(); }
            write(q[t], x);
            write(tail, next);
            t
        }

        pub transaction dequeue3(q: Array<3, u32>, head: Var<u32>, tail: Var<u32>) -> u32 {
            let h = read(head);
            let t = read(tail);
            if !(h < 3) { abort(1); }
            if !(t < 3) { abort(1); }
            if h == t { retry(); }
            let x = read(q[h]);
            write(head, (h + 1) % 3);
            x
        }

        pub transaction copy_at(q: Array<3, u32>, index: Var<u32>, source: Var<u32>) -> u32 {
            write(q[read(index)], read(source));
            read(q[read(index)])
        }

        pub transaction alias(q: Array<3, u32>, other: Array<3, u32>, single: Var<u32>, i: u32) -> u32 {
            write(q[i], 7);
            write(other[0], 8);
            if same_slot(q[i], single) { return 100 + read(single); }
            read(q[i])
        }
    }
}
