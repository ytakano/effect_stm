// The differential tests stringify the very same macro input. Keep the
// surrounding reads, rejection and write identical at every trip count.
macro_rules! batches {
    ($($name:ident [$($modifier:tt)*] { $($body:tt)* })*) => {
        batch_module! {
            pub mod batch {
                fn mix(x: u32, salt: u32) -> u32 {
                    (x * x + salt) % 65521
                }

                pub transaction base4(
                    a0: Var<u32>, a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
                    salt: u32, limit: u32
                ) -> u32 {
                    let first = read(a0);
                    let x = (salt + first + read(a1) + read(a2) + read(a3)) % 65521;
                    if x > limit { abort(1); }
                    write(a0, first + (1 + (x & 1)));
                    x
                }

                pub transaction base8(
                    a0: Var<u32>, a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
                    a4: Var<u32>, a5: Var<u32>, a6: Var<u32>, a7: Var<u32>,
                    salt: u32, limit: u32
                ) -> u32 {
                    let first = read(a0);
                    let x = (salt + first + read(a1) + read(a2) + read(a3)
                        + read(a4) + read(a5) + read(a6) + read(a7)) % 65521;
                    if x > limit { abort(1); }
                    write(a0, first + (1 + (x & 1)));
                    x
                }

                pub transaction read16(
                    a0: Var<u32>, a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
                    a4: Var<u32>, a5: Var<u32>, a6: Var<u32>, a7: Var<u32>,
                    a8: Var<u32>, a9: Var<u32>, a10: Var<u32>, a11: Var<u32>,
                    a12: Var<u32>, a13: Var<u32>, a14: Var<u32>, a15: Var<u32>,
                    salt: u32, limit: u32
                ) -> u32 {
                    let x = (salt + read(a0) + read(a1) + read(a2) + read(a3)
                        + read(a4) + read(a5) + read(a6) + read(a7)
                        + read(a8) + read(a9) + read(a10) + read(a11)
                        + read(a12) + read(a13) + read(a14) + read(a15)) % 65521;
                    if x > limit { abort(1); }
                    x
                }

                pub transaction write16(
                    a0: Var<u32>, a1: Var<u32>, a2: Var<u32>, a3: Var<u32>,
                    a4: Var<u32>, a5: Var<u32>, a6: Var<u32>, a7: Var<u32>,
                    a8: Var<u32>, a9: Var<u32>, a10: Var<u32>, a11: Var<u32>,
                    a12: Var<u32>, a13: Var<u32>, a14: Var<u32>, a15: Var<u32>,
                    salt: u32, limit: u32
                ) -> u32 {
                    let v0 = read(a0);
                    let v1 = read(a1);
                    let v2 = read(a2);
                    let v3 = read(a3);
                    let v4 = read(a4);
                    let v5 = read(a5);
                    let v6 = read(a6);
                    let v7 = read(a7);
                    let v8 = read(a8);
                    let v9 = read(a9);
                    let v10 = read(a10);
                    let v11 = read(a11);
                    let v12 = read(a12);
                    let v13 = read(a13);
                    let v14 = read(a14);
                    let v15 = read(a15);
                    let x = (salt + v0 + v1 + v2 + v3 + v4 + v5 + v6 + v7
                        + v8 + v9 + v10 + v11 + v12 + v13 + v14 + v15) % 65521;
                    if x > limit { abort(1); }
                    let delta = 1 + (x & 1);
                    write(a0, v0 + delta);
                    write(a1, v1 + delta);
                    write(a2, v2 + delta);
                    write(a3, v3 + delta);
                    write(a4, v4 + delta);
                    write(a5, v5 + delta);
                    write(a6, v6 + delta);
                    write(a7, v7 + delta);
                    write(a8, v8 + delta);
                    write(a9, v9 + delta);
                    write(a10, v10 + delta);
                    write(a11, v11 + delta);
                    write(a12, v12 + delta);
                    write(a13, v13 + delta);
                    write(a14, v14 + delta);
                    write(a15, v15 + delta);
                    x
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
    direct64 [mut] { for i in 0..64 { x = (x * x + salt) % 65521; } }
    direct512 [mut] { for i in 0..512 { x = (x * x + salt) % 65521; } }
    direct4096 [mut] { for i in 0..4096 { x = (x * x + salt) % 65521; } }
    direct32768 [mut] { for i in 0..32768 { x = (x * x + salt) % 65521; } }
    mix6 [mut] { for i in 0..6 { x = mix(x, salt); } }
    mix7 [mut] { for i in 0..7 { x = mix(x, salt); } }
    mix64 [mut] { for i in 0..64 { x = mix(x, salt); } }
    mix512 [mut] { for i in 0..512 { x = mix(x, salt); } }
    mix4096 [mut] { for i in 0..4096 { x = mix(x, salt); } }
    mix32768 [mut] { for i in 0..32768 { x = mix(x, salt); } }
}
