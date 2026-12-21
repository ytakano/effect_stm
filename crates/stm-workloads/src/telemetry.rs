// A failed temperature adjustment must also discard the pending charge.
stm::stm_module! {
    pub mod telemetry {
        pub struct Sensor { battery: u8, temperature: i16 }
        pub shared {
            sensors: [Sensor; 2] = [
                Sensor { battery: 100u8, temperature: -3i16 },
                Sensor { battery: 1u8, temperature: 32_767i16 },
            ],
        }

        pub transaction adjust(i: u32, delta: i16) -> Sensor {
            let battery = read(sensors[i].battery) - 1u8;
            write(sensors[i].battery, battery);
            let temperature = read(sensors[i].temperature) + delta;
            write(sensors[i].temperature, temperature);
            Sensor { battery, temperature }
        }

        pub transaction battery(i: u32) -> u8 { read(sensors[i].battery) }
    }
}
