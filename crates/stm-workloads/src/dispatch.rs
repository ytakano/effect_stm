stm::stm_module! {
    pub mod dispatch {
        pub store {
            incoming: RingQueue<u32, 4>, outgoing: RingQueue<u32, 2>,
            active: TreeMap<u32, u32, 4, 5>, count: Var<u32>,
            ready: List<u32>, done: List<u32>, history: VecDeque<u32, 2>,
            ends: RingDeque<u32, 3>, keys: TreeSet<u32, 4, 5>,
            pool: Pool<32, ContainerNode>
        }
        pub transaction enqueue(x: u32) -> u32 { incoming.push_back(x); incoming.len() }
        pub transaction move_job() -> u32 { incoming.move_to(outgoing); outgoing.len() }
        pub transaction receive() -> u32 { outgoing.pop_front() }
        pub transaction first() -> u32 { incoming.peek_front() }
        pub transaction register(value: u32, cancel: bool) -> u32 {
            let key = incoming.pop_front();
            active.insert(key, value);
            write(count, read(count) + 1);
            if cancel { abort(7); }
            key
        }
        pub transaction completed() -> u32 { read(count) }
        pub transaction put(key: u32, value: u32) -> bool { active.insert(key, value) }
        pub transaction lookup(key: u32) -> u32 { active.get(key) }
        pub transaction erase(key: u32) -> u32 { active.remove(key) }
        pub transaction scan(lo: u32, hi: u32) -> u32 { active.range(lo, hi, 32) }
        pub transaction nth(i: u32) -> u32 { active.at(i, 32) }
        pub transaction select(lo: u32, hi: u32, i: u32) -> u32 { active.range_at(lo, hi, i, 32) }
        pub transaction add_key(k: u32) -> bool { keys.insert(k) }
        pub transaction del_key(k: u32) -> u32 { keys.remove(k); keys.len() }
        pub transaction front(x: u32) -> u32 { history.push_front(x); history.len() }
        pub transaction back(x: u32) -> u32 { history.push_back(x); history.len() }
        pub transaction shift() -> u32 { history.pop_front() }
        pub transaction pop() -> u32 { history.pop_back() }
        pub transaction roll(x: u32) -> u32 {
            history.push_back(x);
            history.push_front(x + 1);
            history.len()
        }
        pub transaction append(x: u32) -> u32 { ready.push_back(x); ready.len() }
        pub transaction found(x: u32) -> bool { ready.contains(x, 32) }
        pub transaction move_node(i: u32) -> u32 { ready.move_to(done, i, 32); done.len() }
        pub transaction finish() -> u32 { done.pop_front() }
        pub transaction left(x: u32) -> u32 { ends.push_front(x); ends.len() }
        pub transaction right() -> u32 { ends.pop_back() }
    }
}
