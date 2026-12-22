use super::*;
use crate::input::Group;

fn fixed(workload: Workload) -> Input {
    Group {
        workload,
        workers: 1,
        seed: 17,
        rotation: 0,
    }
    .generate(600)
}

#[test]
fn both_bodies_match_replay_including_ring_wrap_and_padding() -> Result<()> {
    use Workload::*;
    for workload in [Transfer, BitFlip, ArraySum8, Ring, List8] {
        let mut input = fixed(workload);
        if matches!(workload, Ring | List8) {
            input.initial[N - 1] = 0xabcdef;
        }
        let (_, generated) = run_pair_side(&input, workload, false)?;
        let (_, handwritten) = run_pair_side(&input, workload, true)?;
        validate(&input, workload, &generated)?;
        assert_eq!(generated, handwritten);
        assert_eq!(generated.len(), 600);
    }
    Ok(())
}

#[test]
fn replay_rejects_corrupt_reports_and_unobserved_cells() -> Result<()> {
    let input = fixed(Workload::Ring);
    let (_, mut details) = run_pair_side(&input, Workload::Ring, false)?;
    let check = |details: &Details| assert!(validate(&input, Workload::Ring, details).is_err());
    details.records.swap(0, 1);
    check(&details);
    details.records.swap(0, 1);
    let saved = details.records[0].clone();
    for changed in [
        Record {
            result: Err("Stm(Arithmetic)".into()),
            ..saved.clone()
        },
        Record {
            result: Ok(u32::MAX),
            ..saved.clone()
        },
        Record {
            kind: Kind::Transfer,
            ..saved.clone()
        },
        Record {
            attempts: 2,
            ..saved.clone()
        },
        Record {
            conflicts: 1,
            ..saved.clone()
        },
    ] {
        details.records[0] = changed;
        check(&details);
    }
    details.records[0] = saved;
    details.final_state[N - 1] ^= 1;
    check(&details);
    details.final_state[N - 1] ^= 1;
    details.records.pop();
    check(&details);
    Ok(())
}

#[test]
fn reject_out_of_range_indices_before_timing() {
    let mut input = fixed(Workload::Transfer);
    input.streams[0].requests[0] = Operation::Transfer(usize::MAX, 0, 1);
    assert!(run_pair_side(&input, Workload::Transfer, true).is_err());
}

#[test]
fn failed_credit_preserves_error_and_reuses_context() -> Result<()> {
    let mut input = fixed(Workload::Transfer);
    input.initial[1] = u32::MAX;
    input.streams[0].requests = vec![Operation::Transfer(0, 1, 1), Operation::Transfer(0, 2, 1)];
    for handwritten in [false, true] {
        let (_, details) = run_once(&input, Workload::Transfer, handwritten)?;
        let mut expected = input.initial.clone();
        expected[0] -= 1;
        expected[2] += 1;
        assert_eq!(details.records[0].result, Err("Stm(Arithmetic)".into()));
        assert_eq!(details.records[0].attempts, 1);
        assert_eq!(details.commits(), 1);
        assert_eq!(details.records[1].result, Ok(expected[0]));
        assert_eq!(details.final_state, expected);
    }
    Ok(())
}
