use super::*;

pub(super) const SOURCE: &str = include_str!("../../../../bench/codegen.toml");

#[test]
fn schedule_preserves_workloads_caps_and_alternating_order() -> Result<()> {
    let transfer = Schedule::resolve(SOURCE, Stage::Transfer)?;
    let smoke = Schedule::resolve(SOURCE, Stage::Smoke)?;
    assert_eq!(transfer.pairs, smoke.pairs[..1]);
    assert_eq!(smoke.pairs.len(), 60);
    assert!(smoke.storage_bytes <= 512 * 1024 * 1024);
    for group in smoke.pairs.as_chunks::<12>().0 {
        for (i, pair) in group.iter().enumerate() {
            assert_eq!(pair.seed, i as u64 + 1);
            assert_eq!(pair.order[i % 2], Body::Generated);
            assert_eq!(pair.order[1 - i % 2], Body::Handwritten);
            assert_eq!(
                pair.read_cap,
                if pair.workload == Workload::Transfer {
                    16
                } else {
                    17
                }
            );
            assert_eq!(pair.requests, 1000);
        }
    }
    for (old, new) in [
        ("max_attempts = 1", "max_attempts = 2"),
        ("256", "15"),
        ("11, 12", "12, 12"),
        ("tl2-bounded", "global-try"),
        ("version_bits = 64", "version_bits = 32"),
        ("100000", "99999"),
        ("17", "16"),
    ] {
        assert!(Schedule::resolve(&SOURCE.replace(old, new), Stage::Smoke).is_err());
    }
    Ok(())
}
