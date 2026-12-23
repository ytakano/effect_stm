//! Single-worker host comparison. Pass a round count or --probe for GDB.
//! The segmented store publishes one segment but the jobs use only scalar cells.
#![forbid(unsafe_code)]

#[path = "../tests/support/backends.rs"]
mod backends;

use std::{hint::black_box, time::Instant};
use stm::{
    Backend, Fault, Policy,
    containers::{Failure, Report},
};

include!("../../../verification/or-else/jobs.rs");
jobs!(fixed,);
jobs!(segmented, #[growable(initial = 1)] list: List<u32, 1>);

#[inline(never)]
extern "C" fn marker(phase: u32) {
    black_box(phase);
}

#[inline(never)]
fn request(run: &mut impl FnMut() -> Report<u32>) -> Report<u32> {
    black_box(run())
}

struct Case {
    name: &'static str,
    path: &'static str,
    prefix: bool,
    rounds: Option<u32>,
}

impl Case {
    fn expected(&self, warm: bool) -> Report<u32> {
        let result = match self.path {
            "left" if matches!(self.name, "nested" | "sequential") => {
                let x = if self.prefix {
                    10
                } else if warm {
                    20
                } else {
                    7
                };
                Ok(1 + x + if warm { 21 } else { 9 })
            }
            "left" => Ok(1),
            "right" => Ok(2),
            "blocked" => Err(Failure::Stm(Fault::WouldBlock)),
            _ => unreachable!(),
        };
        Report {
            result,
            attempts: 1,
            conflicts: 0,
            reasons: [0; 5],
            shortage: None,
        }
    }

    fn measure(&self, mut run: impl FnMut() -> Report<u32>) -> u128 {
        assert_eq!(request(&mut run), self.expected(false));
        let expected = self.expected(true);
        if let Some(rounds) = self.rounds {
            // Include the same complete report check on every timed request.
            let start = Instant::now();
            for _ in 0..rounds {
                assert_eq!(request(&mut run), expected);
            }
            start.elapsed().as_nanos()
        } else {
            marker(0);
            let report = request(&mut run);
            marker(1);
            assert_eq!(report, expected);
            0
        }
    }

    fn check(&self, words: [u32; 3]) {
        let x = if self.prefix { 10 } else { 7 };
        let expected = match self.path {
            "left" => [20, if self.prefix { 11 } else { 8 }, 21],
            "right" => [x, x + 9, 9],
            "blocked" => [7, 8, 9],
            _ => unreachable!(),
        };
        assert_eq!(words, expected);
    }
}

macro_rules! store {
    (fixed, $b:ty, $initial:expr) => {
        (fixed::Stm::<$b>::with_initial($initial).unwrap(), 0)
    };
    (segmented, $b:ty, $initial:expr) => {{
        let builder = segmented::Stm::<$b>::hosted(stm_host::Host);
        let budget = builder.initial_bytes().unwrap();
        (
            builder.budget(budget).with_initial($initial).unwrap(),
            budget,
        )
    }};
}

macro_rules! recover {
    (fixed, $db:ident) => {
        $db.into_values()
    };
    (segmented, $db:ident) => {{
        let values = $db.into_values().unwrap();
        assert!(values.list().eq([]));
        values
    }};
}

macro_rules! compare {
    ($b:ty, $layout:ident, $tx:ident, $rounds:expr) => {{
        use $layout::{$tx as tx, Context, Initial};
        let policy = Policy::max_attempts(1).unwrap().with_instruction_budget(tx::K);
        for prefix in [false, true] {
            for path in ["left", "right", "blocked"] {
                let case = Case { name: stringify!($tx), path, prefix, rounds: $rounds };
                let (left, right) = (path == "left", path != "blocked");
                let initial = Initial { left, right, x: 7, y: 8, z: 9 };
                let (db, budget) = store!($layout, $b, initial);
                let mut cx = Context::<$b>::new();
                let store = size_of_val(&db);
                let elapsed = case.measure(|| {
                    tx::bind(&db, black_box(prefix)).unwrap().run(&mut cx, policy)
                });
                let values = recover!($layout, db);
                assert_eq!((values.left, values.right), (left, right));
                case.check([values.x, values.y, values.z]);
                println!(
                    "case={} backend={} layout={} path={path} prefix={} K={} R={} W={} TEMP_WORDS={} store={store} context={} budget_bytes={budget} rounds={} elapsed_ns={elapsed}",
                    case.name, <$b>::ID, stringify!($layout), u32::from(prefix)*2,
                    tx::K, tx::READ_BOUND, tx::WRITE_BOUND, tx::TEMP_WORDS,
                    size_of_val(&cx), case.rounds.unwrap_or(1)
                );
            }
        }
    }};
}

fn main() {
    let mut args = std::env::args().skip(1);
    let rounds = match args.next().as_deref() {
        Some("--probe") => None,
        Some(s) => Some(s.parse::<u32>().expect("expected rounds or --probe")),
        None => Some(10_000),
    };
    assert!(args.next().is_none() && (1..=1_000_000).contains(&rounds.unwrap_or(1)));
    backends::for_backends!(B => {
        compare!(B, fixed, direct, rounds);
        compare!(B, fixed, choice, rounds);
        compare!(B, fixed, nested, rounds);
        compare!(B, fixed, sequential, rounds);
        compare!(B, segmented, direct, rounds);
        compare!(B, segmented, choice, rounds);
        compare!(B, segmented, nested, rounds);
        compare!(B, segmented, sequential, rounds);
    });
}
