stm::stm_module! {
    pub mod typed_words {
        pub struct Reading { id: u32, value: u32 }

        // One free node among 1,025 exercises all three bitmap levels.
        // Keep the occupied chain at root and use the initially empty tail
        // for a temporary publication visible only within this attempt.
        pub transaction visit(p: Pool<1025, 1, Reading>, x: Reading) -> Reading {
            let fresh = alloc(p);
            let cleared = read(p[fresh].value);
            write(p[fresh].value, x);
            write(p.tail, fresh);
            let q = read(p.tail);
            let local = read(p[q].value);
            write(p.tail, null(p));
            free(p, q);
            check(cleared.id == 0);
            check(cleared.value == 0);
            local
        }
    }
}
