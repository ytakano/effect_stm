stm_fixtures::stm_module! {
    pub mod narrow {
        pub struct Sample { a: i8, b: u8, c: i16, d: u16 }
        pub enum State { Empty, Ready { delta: i8, code: u16 } }

        pub layout FixedData { data: Fixed<2, Sample>, flag: Fixed<1, i8> }
        pub layout Samples { nodes: Arena<1, Sample> }
        pub layout States { nodes: Pool<1, State, FreeList> }

        fn update(x: Sample, change: i8) -> Sample {
            Sample { a: x.a + change, b: x.b - 1u8, c: -x.c, d: x.d + 1u16 }
        }

        pub transaction fixed(data: Array<2, Sample>, target: Var<Sample>,
                              flag: Var<i8>, change: i8) -> Sample {
            write(flag, read(flag) - 1i8);
            let old = read(data[1]);
            write(target, update(old, change));
            read(data[1])
        }

        pub transaction arena(a: Arena<1, Sample>) -> Sample {
            let q = node(a, 0);
            let old = read(a[q]);
            write(a[q].a, old.a >> 1);
            read(a[q])
        }

        pub transaction pool(p: Pool<1, State>) -> State {
            let q = read(p.root);
            let old = read(p[q]);
            let next = match old {
                State::Empty => { State::Ready { delta: -128i8, code: 65535u16 } },
                State::Ready { delta, code } => { State::Ready { delta: delta + 1i8, code: code - 1u16 } },
            };
            write(p[q], next);
            read(p[q])
        }
    }
}
