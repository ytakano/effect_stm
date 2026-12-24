// Included only in the temporary copy of opacity/explore/segmented.
use super::*;

// Test both serial orders and interrupt each running worker halfway
// through its remaining steps. Completed workers never count as switches.
fn sample<B: SegmentedBackend>() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wm-d4");
    fs::create_dir_all(&dir).unwrap();
    let mut log = fs::File::create(dir.join(format!("{}.txt", B::ID))).unwrap();
    for case in cases() {
        let mut observed = [0; 2];
        let mut conflicts = 0;
        for first in ['0', '1'] {
            let mut prefix = first.to_string();
            for switches in 0..=LIMIT {
                let r = run::<B>(case, &prefix, Some(&mut Vec::new()));
                let choices = &r.schedule.choices;
                writeln!(log, "{} {choices}", case.0).unwrap();
                assert_eq!(r.schedule.switches, switches);
                assert_eq!(r.failure, None, "{r:?}");
                assert_eq!(run::<B>(case, choices, None), r);
                if let [Publish(_), Inspect] = case.2 {
                    count_inspect(&mut observed, &r.results[1]);
                    conflicts += inspect_conflict(&r);
                }
                if switches < LIMIT {
                    let start = prefix.len() - 1;
                    let other = if prefix.ends_with('0') { '1' } else { '0' };
                    let span = choices[start..].find(other).unwrap();
                    assert!(span >= 2);
                    prefix = format!("{}{other}", &choices[..start + span / 2]);
                }
            }
        }
        if let [Publish(rollback), Inspect] = case.2 {
            inspect_coverage::<B>(observed, conflicts, rollback);
            writeln!(
                log,
                "# {} inspect_k={observed:?} conflicts={conflicts}",
                case.0
            )
            .unwrap();
        }
    }
}

macro_rules! check {
    ($test:ident, $backend:ident) => {
        #[test]
        fn $test() {
            super::super::exhaust::<$backend<Recorder>, _>("", super::super::CASES);
            sample::<$backend<Recorder>>();
        }
    };
}

check!(global, Global);
check!(tl2, Tl2Narrow);
check!(tl2_wide, Tl2);
check!(norec, NorecNarrow);
check!(norec_wide, Norec);
check!(dctl, DctlNarrow);
check!(dctl_wide, Dctl);
check!(dcotl, DcotlNarrow);
check!(dcotl_wide, Dcotl);
check!(two_plsf, TwoPlsfNarrow);
check!(two_plsf_wide, TwoPlsf);
check!(multiverse, MultiverseNarrow);
check!(multiverse_wide, Multiverse);
