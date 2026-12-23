// Shared by the fixed QEMU probe and hosted storage comparisons.
macro_rules! jobs {
    ($module:ident, $($extra:tt)*) => {
        stm::stm_module! {
            pub mod $module {
                pub shared { left: bool, right: bool, x: u32, y: u32, z: u32, $($extra)* }

                // Prefix writes are distinct, so the first entry has p = 0 or p = S = 2.
                fn prepare(prefix: bool) -> u32 {
                    if prefix { write(x, 10); write(y, 11); }
                    0
                }
                fn first() -> u32 {
                    write(x, 20);
                    write(z, 21);
                    check(read(left));
                    1
                }
                fn second() -> u32 {
                    write(y, read(x) + read(z));
                    check(read(right));
                    2
                }
                fn restored() -> u32 {
                    or_else({
                        write(x, 99);
                        write(z, 98);
                        retry();
                    }, {
                        read(x) + read(z)
                    })
                }

                pub transaction direct(prefix: bool) -> u32 {
                    let setup = prepare(prefix);
                    if read(left) {
                        write(x, 20);
                        write(z, 21);
                        return 1;
                    }
                    second()
                }
                pub transaction choice(prefix: bool) -> u32 {
                    let setup = prepare(prefix);
                    or_else({ first() }, { second() })
                }
                pub transaction nested(prefix: bool) -> u32 {
                    let setup = prepare(prefix);
                    or_else({
                        let before = restored();
                        first() + before
                    }, {
                        second()
                    })
                }
                pub transaction sequential(prefix: bool) -> u32 {
                    let setup = prepare(prefix);
                    let before = restored();
                    or_else({ first() + before }, { second() })
                }
            }
        }
    };
}
