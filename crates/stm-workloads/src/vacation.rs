//! Fixed bundle reservation, cancellation and single-stock replenishment.
stm::stm_module! {
    pub mod vacation {
        pub transaction reserve(c: Var<u32>, a: Var<u32>, b: Var<u32>, d: Var<u32>) -> u32 {
            let booked = read(c);
            let cars = read(a);
            let flights = read(b);
            let hotels = read(d);
            if booked != 0 { return 0; }
            if cars == 0 { return 0; }
            if flights == 0 { return 0; }
            if hotels == 0 { return 0; }
            write(c, 1);
            write(a, cars - 1);
            write(b, flights - 1);
            write(d, hotels - 1);
            1
        }

        pub transaction cancel(c: Var<u32>, a: Var<u32>, b: Var<u32>, d: Var<u32>) -> u32 {
            let booked = read(c);
            let cars = read(a);
            let flights = read(b);
            let hotels = read(d);
            if booked != 1 { return 0; }
            write(c, 0);
            write(a, cars + 1);
            write(b, flights + 1);
            write(d, hotels + 1);
            1
        }

        pub transaction replenish(a: Var<u32>) -> u32 {
            let stock = read(a);
            write(a, stock + 1);
            1
        }
    }
}
