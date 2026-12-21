stm::stm_module! {
    pub mod quota {
        pub struct Request { bytes: u32, own_size: u32 }
        pub enum Admission {
            Granted { remaining: u32 },
            Insufficient,
        }

        pub transaction reserve(capacity: Var<u32>, req: Request) -> Admission {
            let need = req.bytes + req.own_size;
            let available = read(capacity);
            if available < need {
                return Admission::Insufficient;
            }
            let left = available - need;
            write(capacity, left);
            Admission::Granted { remaining: left }
        }

        pub transaction reserve_scalar(capacity: Var<u32>, bytes: u32, own_size: u32) -> u32 {
            let need = bytes + own_size;
            let available = read(capacity);
            if available < need { return 0; }
            write(capacity, available - need);
            1
        }

        pub transaction record(dst: Var<u32>, result: Admission) -> bool {
            match result {
                Admission::Granted { remaining } => {
                    write(dst, remaining);
                    true
                },
                Admission::Insufficient => { false },
            }
        }

        fn classify(capacity: Var<u32>, req: Request) -> Admission {
            let need = req.bytes + req.own_size;
            let available = read(capacity);
            if available < need { return Admission::Insufficient; }
            Admission::Granted { remaining: available - need }
        }

        pub transaction audited(capacity: Var<u32>, counter: Var<u32>, req: Request, strict: bool) -> Admission {
            write(counter, read(counter) + 1);
            let result = classify(capacity, req);
            match result {
                Admission::Granted { remaining: n } => {
                    write(capacity, n);
                    result
                },
                Admission::Insufficient => {
                    if strict { abort(7); }
                    result
                },
            }
        }
    }
}
