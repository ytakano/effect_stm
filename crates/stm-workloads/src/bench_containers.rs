//! Two logical lanes in one store. Only the tested pair is initialized.
//! All pool-backed containers share the free list. Even on distinct lanes,
//! list node and deque block allocation can contend on pool metadata.
//! The composite workload rotates one queue and increments one map entry
//! in a single transaction. All timed updates preserve the item count.

macro_rules! workloads {
    ($(
        $queue:ident $q_len:ident $q_init:ident $q_read:ident $q_write:ident
        $ring:ident $r_len:ident $r_init:ident $r_read:ident $r_write:ident
        $deque:ident $d_len:ident $d_init:ident $d_read:ident $d_write:ident
        $list:ident $l_len:ident $l_init:ident $l_read:ident $l_write:ident
        $index:ident $c_read:ident $c_write:ident
        [$(
            $fanout:tt $map:ident $m_len:ident $m_init:ident $m_read:ident $m_write:ident $m_range:ident
            $set:ident $s_len:ident $s_init:ident $s_read:ident $s_write:ident $s_range:ident
        );+]
    );+) => {
        stm::stm_module! {
            pub mod lanes {
                pub store {
                    $(
                        $queue: RingQueue<u32, 32>,
                        $ring: RingDeque<u32, 32>,
                        $deque: VecDeque<u32, 4>,
                        $list: List<u32>,
                        $(
                            $map: TreeMap<u32, u32, $fanout, 5>,
                            $set: TreeSet<u32, $fanout, 5>,
                        )+
                    )+
                    pool: Pool<64, ContainerNode>,
                }
                $(
                    pub transaction $q_len() -> u32 { $queue.len() }
                    pub transaction $q_init(k: u32) -> u32 { $queue.push_back(k); k }
                    pub transaction $q_read() -> u32 { $queue.peek_front() }
                    pub transaction $q_write() -> u32 {
                        let k = $queue.pop_front();
                        $queue.push_back(k);
                        k
                    }
                    pub transaction $r_len() -> u32 { $ring.len() }
                    pub transaction $r_init(k: u32) -> u32 { $ring.push_back(k); k }
                    pub transaction $r_read() -> u32 { $ring.peek_back() }
                    pub transaction $r_write() -> u32 {
                        let k = $ring.pop_back();
                        $ring.push_front(k);
                        k
                    }
                    pub transaction $d_len() -> u32 { $deque.len() }
                    pub transaction $d_init(k: u32) -> u32 { $deque.push_back(k); k }
                    pub transaction $d_read() -> u32 { $deque.peek_back() }
                    pub transaction $d_write() -> u32 {
                        let k = $deque.pop_back();
                        $deque.push_front(k);
                        k
                    }
                    pub transaction $l_len() -> u32 { $list.len() }
                    pub transaction $l_init(k: u32) -> u32 { $list.push_back(k); k }
                    pub transaction $l_read(k: u32) -> u32 { $list.at(k, 24) }
                    pub transaction $l_write() -> u32 {
                        let k = $list.pop_front();
                        $list.push_back(k);
                        k
                    }
                    pub transaction $c_read() -> u32 { $index.get($queue.peek_front()) }
                    pub transaction $c_write() -> u32 {
                        let k = $queue.pop_front();
                        let n = $index.get(k);
                        $index.insert(k, n + 1);
                        $queue.push_back(k);
                        k
                    }
                    $(
                        pub transaction $m_len() -> u32 { $map.len() }
                        pub transaction $m_init(k: u32) -> u32 { $map.insert(k, 0); k }
                        pub transaction $m_read(k: u32) -> u32 { $map.get(k) }
                        pub transaction $m_write(k: u32) -> u32 {
                            let n = $map.get(k);
                            $map.insert(k, n + 1);
                            n
                        }
                        pub transaction $m_range(lo: u32, hi: u32) -> u32 {
                            $map.range(lo, hi, 24)
                        }
                        pub transaction $s_len() -> u32 { $set.len() }
                        pub transaction $s_init(k: u32) -> u32 { $set.insert(k); k }
                        pub transaction $s_read(k: u32) -> u32 { check($set.contains(k)); k }
                        pub transaction $s_write(k: u32) -> u32 {
                            $set.remove(k);
                            $set.insert(k);
                            k
                        }
                        pub transaction $s_range(lo: u32, hi: u32) -> u32 {
                            $set.range(lo, hi, 24)
                        }
                    )+
                )+
            }
        }
    };
}

workloads! {
    qa qlen_a qi_a qr_a qw_a
    ra rlen_a ri_a rr_a rw_a
    da dlen_a di_a dr_a dw_a
    la llen_a li_a lr_a lw_a
    m8a cr_a cw_a
    [
        4 m4a mlen4_a mi4_a mr4_a mw4_a mg4_a s4a slen4_a si4_a sr4_a sw4_a sg4_a;
        8 m8a mlen8_a mi8_a mr8_a mw8_a mg8_a s8a slen8_a si8_a sr8_a sw8_a sg8_a;
        16 m16a mlen16_a mi16_a mr16_a mw16_a mg16_a s16a slen16_a si16_a sr16_a sw16_a sg16_a
    ];
    qb qlen_b qi_b qr_b qw_b
    rb rlen_b ri_b rr_b rw_b
    db dlen_b di_b dr_b dw_b
    lb llen_b li_b lr_b lw_b
    m8b cr_b cw_b
    [
        4 m4b mlen4_b mi4_b mr4_b mw4_b mg4_b s4b slen4_b si4_b sr4_b sw4_b sg4_b;
        8 m8b mlen8_b mi8_b mr8_b mw8_b mg8_b s8b slen8_b si8_b sr8_b sw8_b sg8_b;
        16 m16b mlen16_b mi16_b mr16_b mw16_b mg16_b s16b slen16_b si16_b sr16_b sw16_b sg16_b
    ]
}
