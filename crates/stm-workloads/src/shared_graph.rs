stm::stm_module! {
    pub mod graph {
        pub struct Node { value: u32, next: Ref<Node> }
        pub shared {
            nodes: Pool<Node, 3>,
            left: Ref<nodes>,
            right: Ref<nodes>,
        }

        pub transaction setup() -> bool {
            let b = alloc(nodes);
            let a = alloc(nodes);
            let c = alloc(nodes);
            write(nodes[b].value, 42);
            write(nodes[a], Node { value: 1, next: b });
            write(nodes[c], Node { value: 3, next: b });
            write(left, a);
            write(right, c);
            true
        }

        pub transaction remove_b(both: bool) -> u32 {
            let a = read(left);
            let b = read(nodes[a].next);
            let value = read(nodes[b].value);
            write(nodes[a].next, null(nodes));
            if both {
                let c = read(right);
                write(nodes[c].next, null(nodes));
            }
            free(nodes, b);
            value
        }
    }
}
