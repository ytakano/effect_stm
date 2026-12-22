stm::stm_module! {
    pub mod long {
        fn advance(x: u32, y: u32) -> u32 {
            let a = x + y;
            (a ^ (a >> 3)) & 65535
        }

        // Keep a value across a second call, with duplicated operands.
        pub transaction combine(out: Var<u32>, seed: u32, salt: u32) -> u32 {
            write(out, seed);
            let mut x = seed;
            for i in 0..33 {
                let a = advance(x, x);
                let b = advance(a, salt);
                x = (a ^ b) + i;
            }
            write(out, x);
            x
        }

        pub transaction sum(a: Array<4, u32>, count: u32, width: u32) -> u32 {
            let mut s = 0;
            for i in 0..bounded(count, 64) {
                s = s + read(a[i % width]);
            }
            s
        }

        // A failure after the last write must discard every earlier update.
        pub transaction add(a: Array<4, u32>, seed: u32, count: u32) -> u32 {
            let mut s = seed;
            for i in 0..bounded(count, 64) {
                let j = i % 4;
                write(a[j], read(a[j]) + 1);
                s = s + read(a[j]);
            }
            s
        }

        // The inner break keeps its incoming carry. Its writes still belong
        // to this attempt and are visible to the next outer iteration.
        pub transaction nested(
            a: Array<4, u32>, last: Var<u32>, rows: u32, columns: u32, stop: u32
        ) -> u32 {
            write(last, 0);
            let mut x = 0;
            for i in 0..bounded(rows, 4) {
                let mut y = x;
                for j in 0..bounded(columns, 4) {
                    let v = read(a[j]) + i;
                    write(a[j], v + 1);
                    if j == stop { break; }
                    y = y + v;
                }
                write(last, read(last) + y);
                x = y + 1;
            }
            x
        }
    }
}
