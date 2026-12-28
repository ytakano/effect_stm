// The driver builder supplies the original update and scan transactions
// and the shared case setup, validation, counters and measurement loop.
macro_rules! transactions {
    ($($cases:tt)*) => {
        stm::stm_module! {
            pub mod tx {
                $($cases)*
                pub transaction reverse(keys: Array<64, u32>, data: Array<64, u32>, n: u32) -> u32 {
                    let mut first = 0;
                    for i in 0..bounded(n, 64) {
                        let key = read(keys[i]);
                        first = first + read(data[key]);
                    }
                    let mut total = first;
                    for i in 0..bounded(n, 64) {
                        let key = read(keys[63 - i]);
                        let value = read(data[key]);
                        write(data[key], value + 1);
                        total = total + value;
                    }
                    total
                }
            }
        }
    };
}

fn extra_cases(diagnostic: bool) {
    for name in ["reverse", "reverse-duplicate"] {
        report(
            Case {
                name,
                n: 64,
                stop: 64,
            },
            diagnostic,
        );
    }
    // The original scan already covers stops at 0, 1 and 16.
    for stop in [7, 8, 15, 31, 32] {
        report(
            Case {
                name: "scan-break",
                n: 64,
                stop,
            },
            diagnostic,
        );
    }
}
