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
