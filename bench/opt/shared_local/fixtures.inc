macro_rules! fixtures {
    (($($chain:tt)*) ($($sum:tt)*) ($($bfs:tt)*)) => {
        stm::stm_module! {
            pub mod chain {
                pub shared { prev: [u32; 6] = [0, 0, 1, 2, 3, 5] }
                pub transaction walk(end: u32, distance: u32) -> u32 {
                    $($chain)*
                    for i in 0..bounded(distance, 32768) {
                        if cursor == 0 { break; }
                        cursor = read(prev[cursor]);
                    }
                    cursor
                }
            }
        }
        stm::stm_module! {
            pub mod sum {
                pub shared { values: [u32; 8] = [1, 2, 3, 4, 5, 6, 7, 8] }
                pub transaction total(n: u32) -> u32 {
                    $($sum)*
                    for i in 0..bounded(n, 8) {
                        acc = acc + read(values[i]);
                    }
                    acc
                }
            }
        }
        stm::stm_module! {
            pub mod bfs {
                pub shared { edges: [u32; 4] = [10, 5, 10, 5] }
                pub transaction traverse(start: u32) -> u32 {
                    $($bfs)*
                    for i in 0..bounded(4, 4) {
                        if queue.is_empty() { break; }
                        let row = read(edges[queue.pop_front()]);
                        for j in 0..4 {
                            if (row & (1 << j)) != 0 {
                                if seen.insert(j) { queue.push_back(j); }
                            }
                        }
                        reached = reached + 1;
                    }
                    reached
                }
            }
        }
    };
}

include!("declarations.inc");
