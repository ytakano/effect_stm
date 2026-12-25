//! Single-thread cost probe. Pin the process externally for measurements.
//! Run ss_version_groups [EVEN_REQUESTS] with 4,000,000 requests per row by default.
#![forbid(unsafe_code)]

use std::{hint::black_box, ptr, time::Instant};
use stm::{Backend, Policy};
use stm_backends::{GroupedSsStm, SsStm};
use stm_workloads::calibration::{self, Context, Reading, Stm, correct, record, signal_at};

struct Identity;
impl stm_spi::VersionGroups for Identity {}

#[derive(Clone, Copy)]
enum Program {
    Record,
    Correct,
    SignalAt,
}

impl Program {
    fn name(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Correct => "correct",
            Self::SignalAt => "signal_at",
        }
    }

    fn check(self, values: calibration::Values, seed: u32, n: u32) {
        let mut expected = calibration::Initial::default();
        match self {
            Self::Record => {
                // Each slot's previous update was two requests earlier.
                let last = seed + n - 1;
                expected.previous = if n == 2 {
                    expected.samples[(last & 1) as usize].total
                } else {
                    f64::from(last - 2) + 0.25
                };
                for step in [last - 1, last] {
                    expected.samples[(step & 1) as usize] = Reading {
                        signal: (step % 65536) as f32,
                        total: f64::from(step) + 0.25,
                    };
                }
            }
            Self::Correct => {
                for sample in &mut expected.samples {
                    sample.total += f64::from(n / 2);
                }
                if n / 2 % 2 == 1 {
                    let sample = &mut expected.samples[(seed & 1) as usize];
                    sample.signal = -sample.signal;
                }
            }
            Self::SignalAt => {}
        }
        let bits = |r: Reading| (r.signal.to_bits(), r.total.to_bits());
        assert_eq!(values.previous.to_bits(), expected.previous.to_bits());
        assert_eq!(values.samples.map(bits), expected.samples.map(bits));
    }
}

struct Block {
    elapsed_ns: u128,
    checksum: u64,
    db_offset: usize,
    cx_offset: usize,
}

fn run_loop(n: u32, timed: bool, mut request: impl FnMut(u32) -> u64) -> (u128, u64) {
    let mut checksum = 0_u64;
    let start = timed.then(Instant::now);
    for i in 0..n {
        checksum = checksum.rotate_left(7).wrapping_add(black_box(request(i)));
    }
    let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
    (elapsed, checksum)
}

fn reply(reading: Reading) -> u64 {
    reading.total.to_bits() ^ u64::from(reading.signal.to_bits())
}

fn block<B: Backend>(program: Program, seed: u32, n: u32, timed: bool) -> Block {
    let db = Stm::<B>::new().expect("default calibration store");
    let mut cx = Context::<B>::new();
    let db_offset = ptr::from_ref(&db).addr() % 4096;
    let cx_offset = ptr::from_ref(&cx).addr() % 4096;
    let once = Policy::max_attempts(1).expect("one attempt");
    let (elapsed_ns, checksum) = match program {
        Program::Record => {
            let policy = once.with_instruction_budget(record::K);
            run_loop(n, timed, |i| {
                let step = seed + i;
                let (slot, signal, total) =
                    black_box((step & 1, (step & 65535) as f32, f64::from(step) + 0.25));
                let call = record::bind(&db, slot, signal, total).expect("valid record");
                reply(call.run(&mut cx, policy).result.expect("record committed"))
            })
        }
        Program::Correct => {
            let policy = once.with_instruction_budget(correct::K);
            run_loop(n, timed, |i| {
                let gain = if i & 1 == 0 { -1.0 } else { 1.0 };
                let (slot, gain, offset) = black_box(((seed + i) & 1, gain, 1.0));
                let call = correct::bind(&db, slot, gain, offset).expect("valid correction");
                reply(call.run(&mut cx, policy).result.expect("correct committed"))
            })
        }
        Program::SignalAt => {
            let policy = once.with_instruction_budget(signal_at::K);
            run_loop(n, timed, |i| {
                let call = signal_at::bind(&db, black_box((seed + i) & 1)).expect("valid slot");
                let signal = call
                    .run(&mut cx, policy)
                    .result
                    .expect("signal_at committed");
                u64::from(signal.to_bits())
            })
        }
    };
    program.check(db.into_values(), seed, n);
    Block {
        elapsed_ns,
        checksum,
        db_offset,
        cx_offset,
    }
}

fn measure<B: Backend>(program: Program, seed: u32, n: u32) -> Block {
    block::<B>(program, seed, n.min(4096), false);
    block::<B>(program, seed, n, true)
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let n: u32 = args
        .next()
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(4_000_000);
    anyhow::ensure!(
        args.next().is_none() && (2..=1 << 24).contains(&n) && n.is_multiple_of(2),
        "usage: ss_version_groups [EVEN_REQUESTS] (2 to 16777216, default 4000000)"
    );

    type Measure = fn(Program, u32, u32) -> Block;
    let mut modes: [(&str, Measure); 3] = [
        ("ss", measure::<SsStm>),
        ("identity", measure::<GroupedSsStm<Identity>>),
        (
            "inferred",
            measure::<GroupedSsStm<calibration::__VersionGroups>>,
        ),
    ];
    let mut programs = [Program::Record, Program::Correct, Program::SignalAt];
    let mut rows = Vec::with_capacity(108);
    for seed in 1..=6 {
        if seed == 4 {
            modes.reverse();
        }
        for program in programs {
            let mut reference = None;
            for pass in 1..=2 {
                for (position, (backend, measure)) in modes.into_iter().enumerate() {
                    let row = measure(program, seed, n);
                    assert_eq!(*reference.get_or_insert(row.checksum), row.checksum);
                    rows.push((program.name(), seed, pass, position + 1, backend, row));
                }
                modes.reverse();
            }
        }
        modes.rotate_left(1);
        programs.rotate_left(1);
    }
    println!(
        "program,seed,pass,position,backend,requests,elapsed_ns,checksum,db_mod4096,cx_mod4096"
    );
    for (program, seed, pass, position, backend, row) in rows {
        println!(
            "{program},{seed},{pass},{position},{backend},{n},{},{},{},{}",
            row.elapsed_ns, row.checksum, row.db_offset, row.cx_offset
        );
    }
    Ok(())
}

#[test]
fn first_pair_and_overwrite_have_identical_replies() {
    for program in [Program::Record, Program::Correct, Program::SignalAt] {
        for seed in 1..=2 {
            for n in [2, 4] {
                let run =
                    |f: fn(Program, u32, u32, bool) -> Block| f(program, seed, n, false).checksum;
                let ss = run(block::<SsStm>);
                assert_eq!(ss, run(block::<GroupedSsStm<Identity>>));
                assert_eq!(ss, run(block::<GroupedSsStm<calibration::__VersionGroups>>));
            }
        }
    }
}

#[test]
#[should_panic(expected = "assertion `left == right` failed")]
fn final_check_detects_a_lost_zero_sign() {
    let mut values = Stm::<SsStm>::new().expect("default store").into_values();
    values.samples[0].signal = 0.0;
    Program::SignalAt.check(values, 1, 2);
}
