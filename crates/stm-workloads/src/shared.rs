//! Standard workloads share the same input image size as the benchmark.
//! Ring and list also have compact variants for smaller deployments.

// C09 also expands this transaction list on its twelve-cell test image.
use stm::stm_module;
include!("shared/bank.rs");

stm::stm_module! {
    pub mod bits {
        pub shared { values: [u32; 1024] }

        pub transaction test_and_set(flags: u32, bit: u32) -> u32 {
            let mask = 1 << bit;
            let old = read(values[flags]);
            write(values[flags], old | mask);
            (old & mask) >> bit
        }

        pub transaction bit_flip(flags: u32, bit: u32) -> u32 {
            let mask = 1 << bit;
            let old = read(values[flags]);
            write(values[flags], old ^ mask);
            (old & mask) >> bit
        }
    }
}

stm::stm_module! {
    pub mod loops {
        pub shared { values: [u32; 1024] }

        pub transaction sum8(base: u32) -> u32 {
            local { total: u32 = 0 }
            for i in 0..8 {
                total = total + read(values[base + i]);
            }
            total
        }

        fn search(base: u32, key: u32) -> u32 {
            for i in 0..8 {
                if read(values[base + i]) == key { return i; }
            }
            8
        }

        pub transaction find8(base: u32, key: u32) -> u32 {
            search(base, key)
        }

        pub transaction fill8(start: u32, base: u32) -> u32 {
            for i in 0..8 {
                write(values[start + i], base + i);
            }
            8
        }
    }
}

macro_rules! ring_workload {
    ($($padding:tt)*) => {
        stm::stm_module! {
            pub mod ring {
                pub shared {
                    queue: [u32; 256],
                    head: u32,
                    tail: u32,
                    $($padding)*
                }

                pub transaction enqueue(x: u32) -> u32 {
                    let h = read(head);
                    let t = read(tail);
                    if !(h < 256) { abort(1); }
                    if !(t < 256) { abort(1); }
                    let next = (t + 1) % 256;
                    if next == h { retry(); }
                    write(queue[t], x);
                    write(tail, next);
                    t
                }

                pub transaction dequeue() -> u32 {
                    let h = read(head);
                    let t = read(tail);
                    if !(h < 256) { abort(1); }
                    if !(t < 256) { abort(1); }
                    if h == t { retry(); }
                    let x = read(queue[h]);
                    write(head, (h + 1) % 256);
                    x
                }
            }
        }
    };
}

macro_rules! list_workload {
    ($($padding:tt)*) => {
        stm::stm_module! {
            pub mod nodes {
                pub struct ListNode { value: u32, next: u32 }
                pub shared {
                    root: u32,
                    nodes: [ListNode; 32],
                    $($padding)*
                }

                pub transaction contains8(key: u32) -> u32 {
                    local { p: u32 = key }
                    p = read(root);
                    for i in 0..8 {
                        if p == 0 { return 0; }
                        let index = p - 1;
                        if read(nodes[index].value) == key { return 1; }
                        p = read(nodes[index].next);
                    }
                    if p == 0 { return 0; }
                    abort(3);
                }

                pub transaction pop_front() -> u32 {
                    let p = read(root);
                    if p == 0 { retry(); }
                    let index = p - 1;
                    let x = read(nodes[index].value);
                    let next = read(nodes[index].next);
                    write(root, next);
                    write(nodes[index].next, 0);
                    x
                }

                pub transaction swap_front() -> u32 {
                    let p = read(root);
                    if p == 0 { retry(); }
                    let i = p - 1;
                    let q = read(nodes[i].next);
                    if q == 0 { retry(); }
                    if p == q { retry(); }
                    let j = q - 1;
                    let tail = read(nodes[j].next);
                    write(root, q);
                    write(nodes[i].next, tail);
                    write(nodes[j].next, p);
                    1
                }
            }
        }
    };
}

ring_workload!();
list_workload!();

/// The padding preserves the 1,024-cell benchmark input and address geometry.
pub mod measured {
    ring_workload!(padding: [u32; 766],);
    list_workload!(padding: [u32; 959],);
}
