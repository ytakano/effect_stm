emit! {
    [pub struct Pair { x: f32, y: f64 }]
    // The two DSLs use different declarations for mutable locals.
    [fn carry(x: f32, y: f64) -> Pair {
        let mut value = x;
        for i in 0..2 {
            value = -value;
        }
        Pair { y, x: value }
    }]
    [fn carry(x: f32, y: f64) -> Pair {
        local { value: f32 = x }
        for i in 0..2 {
            value = -value;
        }
        Pair { y, x: value }
    }]
    fn choose(i: u32) -> Pair {
        if i == 0 { return Pair { x: 1f32, y: 0.5f64 }; }
        if i == 1 { return Pair { x: 2e-3f32, y: 1_0e-1_f64 }; }
        if i == 2 { return Pair { x: -0f32, y: -0.0f64 }; }
        if i == 3 { return Pair { x: 1e-45f32, y: 5e-324f64 }; }
        if i == 4 { return Pair { x: -1e-46f32, y: -1e-400f64 }; }
        if i == 5 { return Pair { x: 3.4028234663852886e38f32, y: 1.7976931348623157e308f64 }; }
        if i == 6 { return Pair { x: 1.000000059604644775390625f32, y: 1.00000000000000011102230246251565404236316680908203125f64 }; }
        if i == 7 { return Pair { x: 1.000000059604644775390625000001f32, y: 1.00000000000000011102230246251565404236316680908203126f64 }; }
        Pair { x: 1.000000059604644775390624999999f32, y: 1.00000000000000011102230246251565404236316680908203124f64 }
    }
    pub transaction constants(i: u32) -> Pair {
        let choice = choose(i);
        carry(choice.x, choice.y)
    }
}

pub const EXPECTED: [(u32, u64); 9] = [
    (0x3f80_0000, 0x3fe0_0000_0000_0000),
    (0x3b03_126f, 0x3ff0_0000_0000_0000),
    (1 << 31, 1 << 63),
    (1, 1),
    (1 << 31, 1 << 63),
    (0x7f7f_ffff, 0x7fef_ffff_ffff_ffff),
    (0x3f80_0000, 0x3ff0_0000_0000_0000),
    // Rounding the f32 token to f64 first would pick 1.0 here.
    (0x3f80_0001, 0x3ff0_0000_0000_0001),
    (0x3f80_0000, 0x3ff0_0000_0000_0000),
];
