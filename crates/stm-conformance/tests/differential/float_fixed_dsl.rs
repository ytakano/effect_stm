stm::stm_module! {
    pub mod fixed_fp {
        pub struct Pair { x: f32, y: f64 }
        pub layout Data { marker: Fixed<1, f32>, samples: Fixed<2, f64> }

        pub transaction update(marker: Var<f32>, samples: Array<2, f64>, alias: Var<f64>,
                               index: u32, x: f32, divisor: f64, count: u32) -> Pair {
            write(marker, x);
            let y = read(samples[index]);
            write(alias, y / divisor);
            write(samples[index], -read(samples[index]));
            let checked = count + 1;
            check(checked > 0);
            Pair { x: read(marker), y: read(alias) }
        }
    }
}
