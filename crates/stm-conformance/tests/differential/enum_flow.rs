stm::stm_module! {
    pub mod flow {
        pub enum Step { Idle, Active { flag: bool, n: u32 }, Stop }
        pub struct Summary { flag: bool, n: u32 }

        fn put(dst: Var<u32>, n: u32) -> u32 {
            write(dst, n);
            n
        }

        fn advance(dst: Var<u32>, step: Step) -> Step {
            match step {
                Step::Active { n: old, flag } => {
                    if !flag { return Step::Idle; }
                    Step::Active {
                        n: put(dst, old + 1),
                        flag: read(dst) == old + 1,
                    }
                },
                Step::Idle => { Step::Active { n: read(dst), flag: true } },
                Step::Stop => { retry(); },
            }
        }

        pub transaction iterate(dst: Var<u32>, initial: Step) -> Summary {
            let mut state = initial;
            for i in 0..2 {
                state = advance(dst, state);
            }
            let copy = state;
            match copy {
                Step::Idle => { Summary { flag: false, n: 1 / 0 } },
                Step::Stop => { abort(4); },
                Step::Active { flag, n } => {
                    match initial {
                        Step::Stop => { retry(); },
                        Step::Idle => { return Summary { flag: false, n: n }; },
                        Step::Active { flag: first, n: amount } => {
                            Summary { n: n, flag: flag == first }
                        },
                    }
                },
            }
        }
    }
}
