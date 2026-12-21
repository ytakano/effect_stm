stm::stm_module! {
    pub mod journal {
        pub enum Event { Empty, Update { delta: i8, seq: u16 } }
        pub shared {
            latest: Event = Event::Empty,
            records: Queue<Event, 2>,
            index: Map<i8, u16, 4>,
        }
        fn advance(n: u16) -> u16 { n + 1u16 }
        pub transaction push(delta: i8, n: u16) -> bool {
            let entry = Event::Update { delta, seq: n };
            records.push_back(entry);
            write(latest, entry);
            index.insert(delta, advance(n))
        }
        pub transaction first_key() -> i8 { index.at(0, 4) }
        pub transaction pop() -> u16 {
            match records.pop_front() {
                Event::Empty => { cast::<u16>(255u8 + 1u8) }
                Event::Update { delta, seq } => {
                    check(index.get(delta) == advance(seq));
                    index.remove(delta)
                }
            }
        }
    }
}
