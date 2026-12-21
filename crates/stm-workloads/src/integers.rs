stm::stm_module! {
    pub mod integers {
        pub enum Op { Add, Sub, Mul, Div, Rem, Shl, Shr, And, Or, Xor, Not, Neg }
        pub struct Signed32 { value: i32, less: bool, equal: bool }
        pub struct Unsigned64 { value: u64, less: bool, equal: bool }
        pub struct Signed64 { value: i64, less: bool, equal: bool }

        pub enum Number {
            I32 { n: i32 },
            U32 { n: u32 },
            I64 { n: i64 },
            U64 { n: u64 },
        }
        pub enum Width { I32, U32, I64, U64 }

        // The low bit records a committed calculation. All failing operations
        // below are evaluated after the write has been logged.
        pub transaction signed32(marker: Var<u32>, op: Op, a: i32, b: i32, shift: u32) -> Signed32 {
            write(marker, read(marker) ^ 1);
            let value = match op {
                Op::Add => { a + b },
                Op::Sub => { a - b },
                Op::Mul => { a * b },
                Op::Div => { a / b },
                Op::Rem => { a % b },
                Op::Shl => { a << shift },
                Op::Shr => { a >> shift },
                Op::And => { a & b },
                Op::Or => { a | b },
                Op::Xor => { a ^ b },
                Op::Not => { !a },
                Op::Neg => { -a },
            };
            Signed32 { value: value, less: a < b, equal: a == b }
        }

        pub transaction unsigned64(marker: Var<u32>, op: Op, a: u64, b: u64, shift: u32) -> Unsigned64 {
            write(marker, read(marker) ^ 1);
            let value = match op {
                Op::Add => { a + b },
                Op::Sub => { a - b },
                Op::Mul => { a * b },
                Op::Div => { a / b },
                Op::Rem => { a % b },
                Op::Shl => { a << shift },
                Op::Shr => { a >> shift },
                Op::And => { a & b },
                Op::Or => { a | b },
                Op::Xor => { a ^ b },
                Op::Not => { !a },
                Op::Neg => { 0u64 - a },
            };
            Unsigned64 { value: value, less: a < b, equal: a == b }
        }

        pub transaction signed64(marker: Var<u32>, op: Op, a: i64, b: i64, shift: u32) -> Signed64 {
            write(marker, read(marker) ^ 1);
            let value = match op {
                Op::Add => { a + b },
                Op::Sub => { a - b },
                Op::Mul => { a * b },
                Op::Div => { a / b },
                Op::Rem => { a % b },
                Op::Shl => { a << shift },
                Op::Shr => { a >> shift },
                Op::And => { a & b },
                Op::Or => { a | b },
                Op::Xor => { a ^ b },
                Op::Not => { !a },
                Op::Neg => { -a },
            };
            Signed64 { value: value, less: a < b, equal: a == b }
        }

        pub transaction convert(marker: Var<u32>, source: Number, target: Width) -> Number {
            write(marker, read(marker) ^ 1);
            match source {
                Number::I32 { n } => {
                    match target {
                        Width::I32 => { Number::I32 { n: cast::<i32>(n) } },
                        Width::U32 => { Number::U32 { n: cast::<u32>(n) } },
                        Width::I64 => { Number::I64 { n: cast::<i64>(n) } },
                        Width::U64 => { Number::U64 { n: cast::<u64>(n) } },
                    }
                },
                Number::U32 { n } => {
                    match target {
                        Width::I32 => { Number::I32 { n: cast::<i32>(n) } },
                        Width::U32 => { Number::U32 { n: cast::<u32>(n) } },
                        Width::I64 => { Number::I64 { n: cast::<i64>(n) } },
                        Width::U64 => { Number::U64 { n: cast::<u64>(n) } },
                    }
                },
                Number::I64 { n } => {
                    match target {
                        Width::I32 => { Number::I32 { n: cast::<i32>(n) } },
                        Width::U32 => { Number::U32 { n: cast::<u32>(n) } },
                        Width::I64 => { Number::I64 { n: cast::<i64>(n) } },
                        Width::U64 => { Number::U64 { n: cast::<u64>(n) } },
                    }
                },
                Number::U64 { n } => {
                    match target {
                        Width::I32 => { Number::I32 { n: cast::<i32>(n) } },
                        Width::U32 => { Number::U32 { n: cast::<u32>(n) } },
                        Width::I64 => { Number::I64 { n: cast::<i64>(n) } },
                        Width::U64 => { Number::U64 { n: cast::<u64>(n) } },
                    }
                },
            }
        }
    }
}
