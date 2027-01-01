fixtures! {
    (local { cursor: u32 = end })
    (local { acc: u32 = 0 })
    (
        local { queue: Queue<u32, 32>, seen: BitSet<32>, reached: u32 = start }
        seen.insert(start);
        queue.push_back(start);
        reached = 0;
    )
}
