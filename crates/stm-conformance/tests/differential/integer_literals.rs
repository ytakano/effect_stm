stm::stm_module! {
    pub mod literals {
        // The old helper syntax and explicit conversion must remain distinct.
        fn cast(x: i32) -> i64 { cast::<i64>(x) * 2i64 }

        pub transaction guarded(dst: Var<u32>, mode: u32, start: i64, delta: i32, bits: u64) -> i64 {
            write(dst, 17);
            if mode == 1 { return -(-9223372036854775808i64); }
            if mode == 2 { return -9223372036854775808i64 / -1i64; }
            if mode == 3 { return cast::<i64>(-2147483648i32 % -1i32); }
            if mode == 4 { return cast::<i64>(1u64 << 64); }
            if mode == 5 { return cast::<i64>(0xffff_ffff_ffff_ffffu64); }
            if mode == 6 { return 1i64 / 0i64; }
            if mode == 7 { return cast::<i64>(1u64 % 0u64); }
            if mode == 8 { return cast::<i64>(-0x8000_0000i32); }
            if mode == 9 { return -9_223_372_036_854_775_808i64; }
            let mut sum = start;
            for i in 0..2 {
                sum = sum + cast(delta);
            }
            sum + cast::<i64>(bits >> 1u32)
        }
    }
}
