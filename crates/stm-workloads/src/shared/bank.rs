stm_module! {
    pub mod bank {
        pub shared { values: [u32; 1024] }

        pub transaction read_one(cell: u32) -> u32 { read(values[cell]) }

        pub transaction read8(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32, h: u32) -> u32 {
            read(values[a]) + read(values[b]) + read(values[c]) + read(values[d])
                + read(values[e]) + read(values[f]) + read(values[g]) + read(values[h])
        }

        pub transaction increment(cell: u32) -> u32 {
            let next = read(values[cell]) + 1;
            write(values[cell], next);
            next
        }

        pub transaction transfer(from: u32, to: u32, amount: u32) -> u32 {
            if from == to { abort(1); }
            let a = read(values[from]);
            if a < amount { abort(2); }
            let b = read(values[to]);
            let left = a - amount;
            write(values[from], left);
            write(values[to], b + amount);
            left
        }
    }
}
