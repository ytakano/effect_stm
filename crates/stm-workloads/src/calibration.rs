// The instantaneous signal and accumulated total have different precisions.
stm::stm_module! {
    pub mod calibration {
        pub struct Reading { signal: f32, total: f64 }
        pub shared {
            previous: f64 = -0.0f64,
            samples: [Reading; 2] = [
                Reading { signal: -0f32, total: 0f64 },
                Reading { signal: 1f32, total: 0.5f64 },
            ],
        }

        pub transaction record(i: u32, signal: f32, total: f64) -> Reading {
            write(samples[i].signal, signal);
            write(previous, read(samples[i].total));
            write(samples[i].total, total);
            read(samples[i])
        }

        pub transaction correct(i: u32, gain: f32, offset: f64) -> Reading {
            let old = read(samples[i]);
            let next = Reading { signal: old.signal * gain, total: old.total + offset };
            write(samples[i], next);
            read(samples[i])
        }

        pub transaction signal_at(i: u32) -> f32 { read(samples[i].signal) }
        pub transaction last_total() -> f64 { read(previous) }
    }
}
