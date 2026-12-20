stm::stm_module! {
    pub mod samples {
        pub struct Sample { valid: bool, count: u64 }
        pub struct Packet {
            active: bool,
            offset: i32,
            tag: u32,
            total: i64,
            done: bool,
            count: u64,
        }

        pub transaction assign(a: Arena<2, 1, Sample>, index: u32, x: Sample, split: bool, stop: bool) -> Sample {
            let q = node(a, index);
            let old = read(a[q].value);
            if split {
                write(a[q].value.valid, x.valid);
                write(a[q].value.count, x.count);
            }
            if !split { write(a[q].value, x); }
            if stop { abort(7); }
            old
        }

        pub transaction fetch(a: Arena<2, 1, Sample>, index: u32, split: bool) -> Sample {
            let q = node(a, index);
            if split {
                return Sample {
                    valid: read(a[q].value.valid),
                    count: read(a[q].value.count),
                };
            }
            read(a[q].value)
        }

        pub transaction start(p: Pool<1, 2, Sample>, x: Sample) -> Sample {
            let fresh = alloc(p);
            let cleared = read(p[fresh].value);
            check(is_null(read(p[fresh].link[0])));
            check(is_null(read(p[fresh].link[1])));
            write(p[fresh].value, x);
            write(p.root, fresh);
            cleared
        }

        pub transaction inspect(p: Pool<1, 2, Sample>, split: bool) -> Sample {
            let q = read(p.root);
            if is_null(q) { retry(); }
            if split {
                return Sample {
                    valid: read(p[q].value.valid),
                    count: read(p[q].value.count),
                };
            }
            read(p[q].value)
        }

        fn changed(p: Pool<1, 2, Sample>, count: u64) -> u64 {
            let old = read(p.root);
            write(p.root, null(p));
            free(p, old);
            let fresh = alloc(p);
            write(p.root, fresh);
            count
        }

        // Mode 2 replaces the destination while computing the right-hand side.
        pub transaction publish(p: Pool<1, 2, Sample>, x: Sample, mode: u32) -> Sample {
            let q = read(p.root);
            if is_null(q) { retry(); }
            if mode == 2 {
                write(p[q].value.count, changed(p, x.count));
                return x;
            }
            let split = mode == 1;
            if split {
                write(p[q].value.valid, x.valid);
                write(p[q].value.count, x.count);
            }
            if !split { write(p[q].value, x); }
            if mode == 3 { abort(7); }
            read(p[q].value)
        }

        pub transaction recycle(p: Pool<1, 2, Sample>, remove: bool) -> Sample {
            let q = read(p.root);
            if is_null(q) { retry(); }
            let old = read(p[q].value);
            write(p.root, null(p));
            free(p, q);
            if remove { return old; }
            let fresh = alloc(p);
            check(is_null(read(p[fresh].link[0])));
            check(is_null(read(p[fresh].link[1])));
            write(p.root, fresh);
            read(p[fresh].value)
        }

        pub transaction revise_packet(a: Arena<2, 2, Packet>, index: u32, x: Packet, split: bool) -> Packet {
            let q = node(a, index);
            let old = read(a[q].value);
            write(a.root, q);
            write(a[q].link[1], q);
            if split {
                write(a[q].value.active, x.active);
                write(a[q].value.offset, x.offset);
                write(a[q].value.tag, x.tag);
                write(a[q].value.total, x.total);
                write(a[q].value.done, x.done);
                write(a[q].value.count, x.count);
                return old;
            }
            write(a[q].value, x);
            old
        }

        // The stack uses the second link so the link offsets follow all eight words.
        pub transaction push_packet(p: Pool<2, 2, Packet>, x: Packet) -> Packet {
            let fresh = alloc(p);
            let cleared = read(p[fresh].value);
            let head = read(p.root);
            write(p[fresh].value, x);
            write(p[fresh].link[1], head);
            write(p.root, fresh);
            cleared
        }

        pub transaction take_packet(p: Pool<2, 2, Packet>) -> Packet {
            let q = read(p.root);
            if is_null(q) { retry(); }
            let old = Packet {
                active: read(p[q].value.active),
                offset: read(p[q].value.offset),
                tag: read(p[q].value.tag),
                total: read(p[q].value.total),
                done: read(p[q].value.done),
                count: read(p[q].value.count),
            };
            write(p.root, read(p[q].link[1]));
            free(p, q);
            old
        }
    }
}
