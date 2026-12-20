use stm_compiler::{PoolPolicy, compile, compile_for};

#[test]
fn dynamic_shape_is_nominal_and_selects_only_free_list() {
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
    let h = hash("SegmentedPool<2,3,1>");
    assert_eq!(h, hash("SegmentedPool<2,3,1,u32>"));
    assert_ne!(h, hash("SegmentedPool<3,2,1>"));
    assert_ne!(h, hash("Pool<6,1>"));
    for p in [
        "SegmentedPool<0,3,1>",
        "SegmentedPool<1,0,1>",
        "SegmentedPool<1,1,3>",
        "SegmentedPool<2,1073741824,1>",
        "SegmentedPool<1,2,1,bool>",
        "SegmentedPool<1,1,1>,q:Pool<1,1>",
        "SegmentedPool<1,1,1>,q:SegmentedPool<1,1,1>",
    ] {
        assert!(compile(src(p)).is_err(), "{p}");
    }
    for policy in [
        PoolPolicy::Bitmap,
        PoolPolicy::HierarchicalBitmap,
        PoolPolicy::WorkerFreeList(1),
    ] {
        assert!(
            compile_for(src("SegmentedPool<2,2,1>"), policy)
                .unwrap_err()
                .to_string()
                .contains("requires FreeList")
        );
    }
    let mixed = "pub mod m { fn helper(p:SegmentedPool<3,2,1>)->u32{0} pub transaction f(p:SegmentedPool<2,3,1>)->u32{helper(p)} }";
    assert!(compile(mixed.parse().unwrap()).is_err());
}
