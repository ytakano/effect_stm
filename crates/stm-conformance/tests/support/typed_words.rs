stm_fixtures::stm_module! {
    pub mod typed_words {
        pub struct Reading { id: u32, value: u32 }

        pub struct Node { item: Reading, next: Ref<Node> }

        // One free node among 1,025 exercises all three bitmap levels.
        // Keep the occupied chain at root and use the initially empty tail
        // for a temporary publication visible only within this attempt.
        pub transaction visit(p: Pool<1025, Node>, x: Reading) -> Reading {
            let fresh = alloc(p);
            let cleared = read(p[fresh].item);
            write(p[fresh].item, x);
            write(p.tail, fresh);
            let q = read(p.tail);
            let local = read(p[q].item);
            write(p.tail, null(p));
            free(p, q);
            check(cleared.id == 0);
            check(cleared.value == 0);
            local
        }
    }
}
