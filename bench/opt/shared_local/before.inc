fixtures! {
    (let mut cursor = end;)
    (let mut acc = 0;)
    (
        local { queue: Queue<u32, 32>, seen: BitSet<32> }
        seen.insert(start);
        queue.push_back(start);
        let mut reached = 0;
    )
}
