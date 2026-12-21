use stm_compiler::{PoolPolicy, compile, compile_for};

#[test]
fn dynamic_shape_is_nominal_and_selects_each_policy() {
    let src = |p: &str| {
        format!("pub mod m {{ pub transaction f(p:{p})->u32{{let a=alloc(p);0}} }}")
            .parse()
            .unwrap()
    };
    let hash = |p: &str| {
        compile(src(p)).unwrap().transactions[0]
            .program
            .program_hash()
    };
    let h = hash("SegmentedPool<2,3,u32>");
    assert!(compile(src("SegmentedPool<2,3>")).is_err());
    assert_ne!(h, hash("SegmentedPool<3,2,u32>"));
    assert_ne!(h, hash("Pool<6,u32>"));
    for p in [
        "SegmentedPool<0,3,u32>",
        "SegmentedPool<1,0,u32>",
        "SegmentedPool<1,1,3>",
        "SegmentedPool<2,1073741824,u32>",
        "SegmentedPool<1,2,bool>",
        "SegmentedPool<1,1,u32>,q:Pool<1,u32>",
        "SegmentedPool<1,1,u32>,q:SegmentedPool<1,1,u32>",
    ] {
        assert!(compile(src(p)).is_err(), "{p}");
    }
    for policy in [
        PoolPolicy::FreeList,
        PoolPolicy::Bitmap,
        PoolPolicy::HierarchicalBitmap,
        PoolPolicy::WorkerFreeList(1),
        PoolPolicy::Indexed,
    ] {
        let module = compile_for(src("SegmentedPool<2,2,u32>"), policy).unwrap();
        assert_eq!(module.transactions[0].program.pool_policy(), policy);
        assert!(compile_for(src("SegmentedPool<2,2,u32>,q:Pool<1,u32>"), policy).is_err());
    }
    assert!(
        compile_for(src("Pool<4,u32>"), PoolPolicy::Indexed)
            .unwrap_err()
            .to_string()
            .contains("Indexed requires SegmentedPool")
    );
    let mixed = "pub mod m { fn helper(p:SegmentedPool<3,2,u32>)->u32{0} pub transaction f(p:SegmentedPool<2,3,u32>)->u32{helper(p)} }";
    assert!(compile(mixed.parse().unwrap()).is_err());
}

#[test]
fn mixed_modules_reconstruct_each_specialization() {
    use PoolPolicy::*;
    let src = "pub mod m {
        pub transaction f(p:Pool<7,u32>)->u32{let q=alloc(p);0}
        pub transaction g(p:SegmentedPool<2,2,u32>)->u32{let q=alloc(p);0}
    }";
    let (primary, others) =
        stm_compiler::compile_variants(src.parse().unwrap(), &[Bitmap, Indexed, FreeList]).unwrap();
    let policies: Vec<_> = std::iter::once(primary)
        .chain(others)
        .map(|m| {
            (
                m.transactions[0].program.pool_policy(),
                m.transactions[1].program.pool_policy(),
            )
        })
        .collect();
    assert_eq!(
        policies,
        [(Bitmap, FreeList), (FreeList, Bitmap), (Bitmap, Indexed)]
    );
    assert!(compile_for(src.parse().unwrap(), Indexed).is_err());
    assert!(stm_compiler::compile_variants(src.parse().unwrap(), &[] as &[PoolPolicy]).is_err());
    let src = "pub mod m {
        fn unused(p:SegmentedPool<1,2147483647,u32>)->u32{let q=alloc(p);0}
        pub transaction f()->u32{0}
    }";
    assert!(compile(src.parse().unwrap()).is_ok());
    assert!(stm_compiler::compile_variants(src.parse().unwrap(), &[FreeList, Bitmap]).is_err());
    assert!(compile_for(src.parse().unwrap(), Indexed).is_ok());
}

#[test]
fn worker_lists_use_total_capacity_and_check_helpers() {
    use PoolPolicy::*;
    use stm_compiler::Selection::WorkerLists;
    let body = "pub mod m {
        fn take(p:SegmentedPool<3,1,u32>)->u32{let q=alloc(p);free(p,q);0}
        pub transaction f(p:SegmentedPool<3,1,u32>)->u32{take(p)}
    }";
    let default = compile_for(body.parse().unwrap(), WorkerLists).unwrap();
    assert_eq!(
        default.transactions[0].program.pool_policy(),
        WorkerFreeList(3)
    );
    let source = |j| format!("#[worker_lists({j})] {body}").parse().unwrap();
    let annotated = compile_for(source(2), WorkerLists).unwrap();
    let exact = compile_for(body.parse().unwrap(), WorkerFreeList(2)).unwrap();
    assert_eq!(
        annotated.transactions[0].program.program_hash(),
        exact.transactions[0].program.program_hash()
    );
    assert!(compile_for(source(4), WorkerLists).is_err());
    assert!(compile_for(source(2), WorkerFreeList(1)).is_err());
}

#[test]
fn excessive_scans_are_rejected_only_when_selected() {
    use PoolPolicy::*;
    let src = |n: u32| {
        format!(
            "pub mod m {{ pub transaction take(p:SegmentedPool<1,{n},u32>)->u32{{let q=alloc(p);0}} }}"
        )
        .parse()
        .unwrap()
    };
    for (policy, n, limit) in [
        (Bitmap, 57 * 32 + 1, "limit 64"),
        (WorkerFreeList(59), 59, "limit 64"),
        (Bitmap, 0x7fff_ffff, "limit 256"),
        (WorkerFreeList(0x7fff_ffff), 0x7fff_ffff, "limit 256"),
    ] {
        let error = compile_for(src(n), policy).unwrap_err().to_string();
        assert!(
            error.contains(limit) && error.contains(&format!("for {policy:?}")),
            "{error}"
        );
    }
    for policy in [FreeList, HierarchicalBitmap, Indexed] {
        let m = compile_for(src(0x7fff_ffff), policy).unwrap();
        let generated = stm_compiler::generated_source(&m).to_string();
        assert!(!generated.contains("_scan_word"));
        assert_eq!(
            generated.contains("trailing_zeros"),
            policy == HierarchicalBitmap
        );
        assert_eq!(generated.contains("_entry"), policy == Indexed);
    }
}

#[test]
fn indexed_only_mixed_macro_keeps_default_fixed_variants() {
    use PoolPolicy::*;
    let dsl = syn::parse_str::<syn::Macro>(include_str!(
        "../../stm-workloads/tests/segmented_api/mixed.rs"
    ))
    .unwrap();
    let (first, rest) = stm_compiler::compile_variants(dsl.tokens, &[Indexed]).unwrap();
    let mut variants = vec![];
    for m in std::iter::once(first).chain(rest) {
        let p = &m.transactions[0].program;
        assert_eq!(p.pool_policy(), Indexed);
        // The generated Bounds<Indexed> are checked against the same fixture.
        assert_eq!(
            (
                p.program_hash(),
                p.longest_path(),
                p.effects().read_bound(),
                p.effects().write_bound()
            ),
            (4045666594674554380, 50, 16, 13)
        );
        variants.push(m.transactions[1].program.pool_policy());
    }
    assert_eq!(
        variants,
        [FreeList, Bitmap, HierarchicalBitmap, WorkerFreeList(2)]
    );
}
