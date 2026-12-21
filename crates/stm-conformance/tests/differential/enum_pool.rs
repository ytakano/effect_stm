stm_fixtures::stm_module! {
    pub mod edit {
        pub enum Action { Set { next: u32 }, Remove }

        fn replacement(p: Pool<1, u32>, action: Action) -> u32 {
            match action {
                Action::Set { next } => { next },
                Action::Remove => {
                    let current = read(p.root);
                    write(p.root, null(p));
                    free(p, current);
                    0
                },
            }
        }

        pub transaction apply(p: Pool<1, u32>, x: Action) -> Action {
            let q = read(p.root);
            write(p[q], replacement(p, x));
            x
        }
    }
}
