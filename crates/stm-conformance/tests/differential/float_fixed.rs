//! Aliased fixed f64 handles must always denote both words.
use super::{
    Definition, Event, Input, Trace,
    aot::Mock,
    extensions::{exercise, mapped},
};
use stm_reference::{Output, Scalar};
use stm_spi::Fault;

include!("float_fixed_dsl.rs");
use fixed_fp::*;

const X: u32 = 0xff80_0017;
const OLD: u64 = 0x3ff0_0000_0000_0001;
const INITIAL: [u32; 5] = [0x8000_0000, 0, 0x8000_0000, 1, 0x3ff0_0000];

fn run<const R: usize, const W: usize>(
    index: u32,
    divisor: u64,
    count: u32,
    expected: Result<u64, Fault>,
) -> Trace<5, Output> {
    let d = Definition::compile(
        include_str!("float_fixed_dsl.rs"),
        "update",
        update::PROGRAM_HASH,
        update::K,
        vec![
            Input::Slot(0),
            Input::Array(1),
            Input::Slot(3),
            Input::Scalar(index),
            Input::F32Bits(X),
            Input::F64Bits(divisor),
            Input::Scalar(count),
        ],
    );
    let id = d.program().type_id("Pair").unwrap();
    let output = |x, y| Output::Struct {
        id,
        fields: vec![Scalar::F32Bits(x), Scalar::F64Bits(y)],
    };
    let t = exercise::<R, W, _, _>(
        d,
        INITIAL,
        |policy| {
            let db = Stm::<Mock>::with_layout(Data {
                marker: [-0.0],
                samples: [-0.0, f64::from_bits(OLD)],
            })
            .unwrap();
            let r = update::bind(
                &db,
                db.marker().at(0).unwrap(),
                db.samples().array(),
                db.samples().at(1).unwrap(),
                index,
                f32::from_bits(X),
                f64::from_bits(divisor),
                count,
            )
            .unwrap()
            .run(&mut Context::<_, R, W>::new(), policy);
            let Data { marker, samples } = db.into_values();
            let [a, b] = samples.map(f64::to_bits);
            (
                mapped(r, |p| output(p.x.to_bits(), p.y.to_bits())),
                [
                    marker[0].to_bits(),
                    a as u32,
                    (a >> 32) as u32,
                    b as u32,
                    (b >> 32) as u32,
                ],
            )
        },
        expected.map(|y| output(X, y)),
    );
    if let Ok(y) = expected {
        assert_eq!(t.cells, [X, 0, 1 << 31, y as u32, (y >> 32) as u32]);
    } else {
        assert_eq!(t.cells, INITIAL);
    }
    t
}

#[test]
fn self_reads_observe_each_overwrite_and_integer_errors_still_abort() {
    run::<2, 3>(1, 0x3ff0_0000_0000_0000, 0, Ok(OLD | (1 << 63)));
    run::<2, 3>(1, 1 << 63, 0, Ok(0x7ff0_0000_0000_0000));
    run::<2, 3>(1, 0x7ff0_0098_7654_3210, 0, Ok(0xfff8_0000_0000_0000));
    run::<2, 3>(1, 0, u32::MAX, Err(Fault::Arithmetic));
    run::<2, 3>(2, 0, 0, Err(Fault::OutOfBounds));
    run::<2, 3>(u32::MAX, 0, 0, Err(Fault::OutOfBounds));
}

#[test]
fn a_missing_high_word_fails_before_publication() {
    let r = run::<1, 3>(1, 0, 0, Err(Fault::ReadFull));
    assert_eq!(
        r.attempts[0].events,
        [
            Event::Begin(Ok(())),
            Event::Write(0, X, Ok(())),
            Event::Read(3, Ok(1)),
            Event::Read(4, Err(Fault::ReadFull)),
            Event::Abort(Some(Fault::ReadFull)),
        ]
    );
    let w = run::<2, 2>(1, 0, 0, Err(Fault::WriteFull));
    assert_eq!(
        w.attempts[0].events,
        [
            Event::Begin(Ok(())),
            Event::Write(0, X, Ok(())),
            Event::Read(3, Ok(1)),
            Event::Read(4, Ok(0x3ff0_0000)),
            Event::Write(3, 0, Ok(())),
            Event::Write(4, 0x7ff0_0000, Err(Fault::WriteFull)),
            Event::Abort(Some(Fault::WriteFull)),
        ]
    );
}
