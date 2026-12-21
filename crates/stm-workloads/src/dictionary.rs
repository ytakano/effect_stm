stm::stm_module! {
    pub mod dictionary {
        pub struct Entry { id: u64, amount: i32, flag: bool }
        pub enum Status { Pending, Sent { seq: u64 } }
        pub store {
            items: TreeMap<FixedStr<12>, Entry, 4, 4>,
            codes: TreeMap<SymbolId, Status, 4, 4>,
            queue: RingDeque<Entry, 2>, pool: Pool<16, ContainerNode>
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
