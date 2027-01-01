//! Bounded graph queries without an allocator. Bit j of row i denotes i -> j.

stm::stm_module! {
    pub mod search {
        pub shared {
            links: [u32; 8] = [6, 9, 9, 6, 32, 16, 0, 0],
            labels: [u32; 8] = [8; 8],
        }

        // Discover each vertex once. A leftover work item is a failed attempt.
        pub transaction distance(start: u32, end: u32, limit: u32) -> u32 {
            local {
                frontier: Queue<u32, 8>,
                seen: BitSet<8>,
                depth: [u32; 8],
            }
            seen.insert(start);
            frontier.push_back(start);
            for i in 0..bounded(limit, 8) {
                if frontier.is_empty() { break; }
                let v = frontier.pop_front();
                let row = read(links[v]);
                for j in 0..8 {
                    if (row & (1 << j)) != 0 {
                        if seen.insert(j) {
                            depth.set(j, depth.get(v) + 1);
                            frontier.push_back(j);
                        }
                    }
                }
            }
            if seen.contains(end) { return depth.get(end); }
            0xffffffff
        }

        fn smaller(a: u32, b: u32) -> u32 {
            if a < b { return a; }
            b
        }

        // On an undirected graph, label the component with its smallest ID.
        pub transaction label(start: u32, limit: u32) -> u32 {
            local {
                pending: Stack<u32, 8>,
                seen: BitSet<8>,
                members: Vec<u32, 8>,
                root: u32 = start,
            }
            pending.push(start);
            seen.insert(start);
            for i in 0..bounded(limit, 8) {
                if pending.is_empty() { break; }
                let v = pending.pop();
                members.push(v);
                let row = read(links[v]);
                for j in 0..bounded(8, 8) {
                    if (row & (1 << j)) != 0 {
                        if seen.insert(j) { pending.push(j); }
                    }
                }
                root = smaller(root, v);
            }
            for i in 0..bounded(members.len(), 8) {
                write(labels[members.get(i)], root);
            }
            members.len()
        }
    }
}

// Keep the typed frontier separate so existing workers retain their layout.
stm::stm_module! {
    pub mod wide_search {
        pub struct Visit { vertex: u32, distance: u64 }
        pub shared { links: [u32; 8] = [6, 9, 9, 6, 32, 16, 0, 0] }

        // Sum distances from start, excluding unreachable vertices.
        pub transaction sum(start: u32, limit: u32) -> u64 {
            local {
                pending: Queue<Visit, 8>,
                seen: BitSet<8>,
                totals: [u64; 8] = [0u64; 8],
                total: u64 = 0u64,
            }
            seen.insert(start);
            pending.push_back(Visit { vertex: start, distance: 0u64 });
            for i in 0..bounded(limit, 8) {
                if pending.is_empty() { break; }
                let visit = pending.pop_front();
                let row = read(links[visit.vertex]);
                for j in 0..bounded(8, 8) {
                    if (row & (1 << j)) != 0 {
                        if seen.insert(j) {
                            let depth = visit.distance + 1u64;
                            pending.push_back(Visit { vertex: j, distance: depth });
                            totals.set(j, depth);
                        }
                    }
                }
            }
            for k in 0..bounded(8, 8) { total = total + totals.get(k); }
            total
        }
    }
}
