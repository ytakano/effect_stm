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

        pub struct SampleNode { item: Sample, left: Ref<SampleNode>, right: Ref<SampleNode> }
        pub struct PacketNode { item: Packet, next: Ref<PacketNode> }

        pub layout Readings { nodes: Arena<2, Sample> }
        pub layout Packets { nodes: Arena<2, PacketNode> }
        pub layout Single { nodes: Pool<1, SampleNode, FreeList> }
        pub layout SingleWorkers { nodes: Pool<1, SampleNode, WorkerFreeList> }
        pub layout SingleBitmap { nodes: Pool<1, SampleNode, Bitmap> }
        pub layout SingleHierarchy { nodes: Pool<1, SampleNode, HierarchicalBitmap> }
        pub layout Stack { nodes: Pool<2, PacketNode, FreeList> }
        pub layout StackWorkers { nodes: Pool<2, PacketNode, WorkerFreeList> }
        pub layout StackBitmap { nodes: Pool<2, PacketNode, Bitmap> }
        pub layout StackHierarchy { nodes: Pool<2, PacketNode, HierarchicalBitmap> }

        pub transaction assign(a: Arena<2, Sample>, index: u32, x: Sample, split: bool, stop: bool) -> Sample {
            let q = node(a, index);
            let old = read(a[q]);
            if split {
                write(a[q].valid, x.valid);
                write(a[q].count, x.count);
            }
            if !split { write(a[q], x); }
            if stop { abort(7); }
            old
        }

        pub transaction fetch(a: Arena<2, Sample>, index: u32, split: bool) -> Sample {
            let q = node(a, index);
            if split {
                return Sample {
                    valid: read(a[q].valid),
                    count: read(a[q].count),
                };
            }
            read(a[q])
        }

        pub transaction start(p: Pool<1, SampleNode>, x: Sample) -> Sample {
            let fresh = alloc(p);
            let cleared = read(p[fresh].item);
            check(is_null(read(p[fresh].left)));
            check(is_null(read(p[fresh].right)));
            write(p[fresh].item, x);
            write(p.root, fresh);
            cleared
        }

        pub transaction inspect(p: Pool<1, SampleNode>, split: bool) -> Sample {
            let q = read(p.root);
            if is_null(q) { retry(); }
            if split {
                return Sample {
                    valid: read(p[q].item.valid),
                    count: read(p[q].item.count),
                };
            }
            read(p[q].item)
        }

        fn changed(p: Pool<1, SampleNode>, count: u64) -> u64 {
            let old = read(p.root);
            write(p.root, null(p));
            free(p, old);
            let fresh = alloc(p);
            write(p.root, fresh);
            count
        }

        // Mode 2 replaces the destination while computing the right-hand side.
        pub transaction publish(p: Pool<1, SampleNode>, x: Sample, mode: u32) -> Sample {
            let q = read(p.root);
            if is_null(q) { retry(); }
            if mode == 2 {
                write(p[q].item.count, changed(p, x.count));
                return x;
            }
            let split = mode == 1;
            if split {
                write(p[q].item.valid, x.valid);
                write(p[q].item.count, x.count);
            }
            if !split { write(p[q].item, x); }
            if mode == 3 { abort(7); }
            read(p[q].item)
        }

        pub transaction recycle(p: Pool<1, SampleNode>, remove: bool) -> Sample {
            let q = read(p.root);
            if is_null(q) { retry(); }
            let old = read(p[q].item);
            write(p.root, null(p));
            free(p, q);
            if remove { return old; }
            let fresh = alloc(p);
            check(is_null(read(p[fresh].left)));
            check(is_null(read(p[fresh].right)));
            write(p.root, fresh);
            read(p[fresh].item)
        }

        pub transaction revise_packet(a: Arena<2, PacketNode>, index: u32, x: Packet, split: bool) -> Packet {
            let q = node(a, index);
            let old = read(a[q].item);
            write(a.root, q);
            write(a[q].next, q);
            if split {
                write(a[q].item.active, x.active);
                write(a[q].item.offset, x.offset);
                write(a[q].item.tag, x.tag);
                write(a[q].item.total, x.total);
                write(a[q].item.done, x.done);
                write(a[q].item.count, x.count);
                return old;
            }
            write(a[q].item, x);
            old
        }

        // The stack link follows all eight words of the packet.
        pub transaction push_packet(p: Pool<2, PacketNode>, x: Packet) -> Packet {
            let fresh = alloc(p);
            let cleared = read(p[fresh].item);
            let head = read(p.root);
            write(p[fresh].item, x);
            write(p[fresh].next, head);
            write(p.root, fresh);
            cleared
        }

        pub transaction take_packet(p: Pool<2, PacketNode>) -> Packet {
            let q = read(p.root);
            if is_null(q) { retry(); }
            let old = Packet {
                active: read(p[q].item.active),
                offset: read(p[q].item.offset),
                tag: read(p[q].item.tag),
                total: read(p[q].item.total),
                done: read(p[q].item.done),
                count: read(p[q].item.count),
            };
            write(p.root, read(p[q].next));
            free(p, q);
            old
        }
    }
}
