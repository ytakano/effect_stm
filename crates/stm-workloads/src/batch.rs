// The differential tests stringify the very same macro input. Keep the
// surrounding reads, rejection and write identical at every trip count.
macro_rules! batches {
    ($($name:ident [$($modifier:tt)*] { $($body:tt)* })*) => {
        batch_module! {
            pub mod batch {
                fn mix(x: u32, salt: u32) -> u32 {
                    (x * x + salt) % 65521
                }

                $(
                    pub transaction $name(
                        a0: Var<u32>, a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
                        a4: Var<u32>, a5: Var<u32>, a6: Var<u32>, a7: Var<u32>,
                        a8: Var<u32>, a9: Var<u32>, a10: Var<u32>, a11: Var<u32>,
                        a12: Var<u32>, a13: Var<u32>, a14: Var<u32>, a15: Var<u32>,
                        salt: u32, limit: u32
                    ) -> u32 {
                        let first = read(a0);
                        let $($modifier)* x = (salt + first + read(a1) + read(a2) + read(a3)
                            + read(a4) + read(a5) + read(a6) + read(a7)
                            + read(a8) + read(a9) + read(a10) + read(a11)
                            + read(a12) + read(a13) + read(a14) + read(a15)) % 65521;
                        $($body)*
                        if x > limit { abort(1); }
                        write(a0, first + (1 + (x & 1)));
                        x
                    }
                )*
            }
        }
    };
}

batches! {
    base [] {}
    direct9 [mut] { for i in 0..9 { x = (x * x + salt) % 65521; } }
    direct10 [mut] { for i in 0..10 { x = (x * x + salt) % 65521; } }
    mix6 [mut] { for i in 0..6 { x = mix(x, salt); } }
    mix7 [mut] { for i in 0..7 { x = mix(x, salt); } }
    mix64 [mut] { for i in 0..64 { x = mix(x, salt); } }
    mix512 [mut] { for i in 0..512 { x = mix(x, salt); } }
    mix4096 [mut] { for i in 0..4096 { x = mix(x, salt); } }
    mix32768 [mut] { for i in 0..32768 { x = mix(x, salt); } }
}
