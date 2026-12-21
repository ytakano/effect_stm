//! Fixed-capacity examples. The maximum lengths of searchable collections
//! match their transaction scan limits.

stm::stm_module! {
    pub mod dispatch {
        pub shared {
            incoming: Queue<u32, 4>, outgoing: Queue<u32, 2>,
            active: Map<u32, u32, 32>, count: u32 = 0,
            ready: List<u32, 32>, done: List<u32, 32>, history: Deque<u32, 32>,
            ends: Deque<u32, 3>, keys: Set<u32, 32>,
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

stm::stm_module! {
    pub mod dictionary {
        pub struct Entry { id: u64, amount: i32, flag: bool }
        pub enum Status { Pending, Sent { seq: u64 } }
        pub shared {
            items: Map<FixedStr<12>, Entry, 16>,
            codes: Map<SymbolId, Status, 16>,
            queue: Deque<Entry, 2>,
        }
        pub transaction save(key: FixedStr<12>, item: Entry) -> bool { items.insert(key, item) }
        pub transaction first() -> FixedStr<12> { items.at(0, 16) }
        pub transaction find(key: FixedStr<12>) -> Entry { items.get(key) }
        pub transaction before(a: FixedStr<12>, b: FixedStr<12>) -> bool { a < b }
        pub transaction mark(key: SymbolId, value: Status) -> bool { codes.insert(key, value) }
        pub transaction status(key: SymbolId) -> Status { codes.get(key) }
        pub transaction copy(key: FixedStr<12>) -> u64 {
            let item = items.remove(key);
            queue.push_front(item);
            item.id
        }
        pub transaction take() -> Entry { queue.pop_back() }
    }
}
