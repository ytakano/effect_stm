stm::stm_module! {
    pub mod discard {
        pub struct Payload { n: u32 }

        fn store(a: Var<u32>, x: Payload) -> Payload {
            write(a, x.n);
            x
        }

        pub transaction guarded(a: Var<u32>, save: bool, inspect: bool, x: Payload) -> Payload {
            if save { store(a, x); }
            if inspect { let ignored = Payload { n: read(a) }; }
            x
        }
    }
}
