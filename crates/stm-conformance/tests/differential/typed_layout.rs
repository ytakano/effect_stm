//! Differential traces include failed attempts and every budget boundary.
use super::{
    Definition, Input,
    aot::Mock,
    extensions::{exercise, mapped},
};
use stm_reference::{Output, Scalar};
use stm_spi::Fault;

include!("fixed_values.rs");
use fixed_values::*;

const DSL: &str = include_str!("fixed_values.rs");

#[test]
fn whole_value_aliases_preserve_offsets_and_abort_all_regions_together() {
    fn post_case<const R: usize, const W: usize>(
        index: u32,
        amount: u64,
        cancel: bool,
        expected: Result<u64, Fault>,
    ) {
        let d = Definition::compile(
            DSL,
            "post",
            post::PROGRAM_HASH,
            post::K,
            vec![
                Input::Array(0),
                Input::Slot(3),
                Input::Slot(6),
                Input::Scalar(index),
                Input::U64(amount),
                Input::Bool(cancel),
            ],
        );
        assert_eq!((post::READ_BOUND, post::WRITE_BOUND), (7, 4));
        let id = d.program().type_id("Account").unwrap();
        let output = |balance, frozen| Output::Struct {
            id,
            fields: vec![Scalar::U64(balance), Scalar::Bool(frozen)],
        };
        let trace = exercise::<R, W, _, _>(
            d,
            [42, 0, 1, u32::MAX, 0, 0, 1],
            |policy| {
                let db = Stm::<Mock>::with_layout(Accounts {
                    accounts: [
                        Account {
                            balance: 42,
                            frozen: true,
                        },
                        Account {
                            balance: u64::from(u32::MAX),
                            frozen: false,
                        },
                    ],
                    flag: [true],
                })
                .unwrap();
                let r = post::bind(
                    &db,
                    db.accounts().array(),
                    db.accounts().at(1).unwrap(),
                    db.flag().at(0).unwrap(),
                    index,
                    amount,
                    cancel,
                )
                .unwrap()
                .run(&mut Context::<_, R, W>::new(), policy);
                let Accounts {
                    accounts: [a, b],
                    flag,
                } = db.into_values();
                let cells = [
                    a.balance as u32,
                    (a.balance >> 32) as u32,
                    u32::from(a.frozen),
                    b.balance as u32,
                    (b.balance >> 32) as u32,
                    u32::from(b.frozen),
                    u32::from(flag[0]),
                ];
                (mapped(r, |a| output(a.balance, a.frozen)), cells)
            },
            expected.map(|balance| output(balance, true)),
        );
        if expected.is_ok() {
            assert_eq!(trace.cells, [42, 0, 1, 1, 1, 1, 0]);
            assert_eq!(trace.attempts[0].reads.len(), 4);
            assert_eq!(trace.attempts[0].writes.len(), 4);
        }
    }

    post_case::<4, 4>(1, 2, false, Ok((1 << 32) + 1));
    post_case::<4, 4>(0, 2, false, Err(Fault::WouldBlock));
    post_case::<4, 4>(2, 2, false, Err(Fault::OutOfBounds));
    post_case::<4, 4>(1, u64::MAX, false, Err(Fault::Arithmetic));
    post_case::<4, 4>(1, 2, true, Err(Fault::Aborted(17)));
    post_case::<3, 4>(1, 2, false, Err(Fault::ReadFull));
    post_case::<4, 3>(1, 2, false, Err(Fault::WriteFull));
}

#[test]
fn signed_and_unsigned_words_and_nested_enum_padding_match_the_model() {
    let d = Definition::compile(
        DSL,
        "swap",
        swap::PROGRAM_HASH,
        swap::K,
        vec![
            Input::Slot(0),
            Input::Slot(1),
            Input::Slot(3),
            Input::Array(5),
            Input::Slot(9),
        ],
    );
    assert_eq!((swap::READ_BOUND, swap::WRITE_BOUND), (12, 12));
    let id = d.program().type_id("Status").unwrap();
    let encode = |value| match value {
        Status::Empty => [0, 0, 0],
        Status::Paid { amount } => [1, amount as u32, (amount >> 32) as u32],
    };
    let trace = exercise::<12, 12, _, _>(
        d,
        [7, u32::MAX, u32::MAX, 0, 1, 42, 0, 0, 0, 1, 5, 1 << 31],
        |policy| {
            let db = Stm::<Mock>::with_layout(Records {
                signed: [7],
                delta: [-1],
                counter: [1 << 32],
                entries: [Entry {
                    meta: Meta { stamp: 42 },
                    status: Status::Empty,
                }],
                last: [Status::Paid {
                    amount: i64::MIN + 5,
                }],
            })
            .unwrap();
            let r = swap::bind(
                &db,
                db.signed().at(0).unwrap(),
                db.delta().at(0).unwrap(),
                db.counter().at(0).unwrap(),
                db.entries().slice::<1>(0).unwrap(),
                db.last().at(0).unwrap(),
            )
            .unwrap()
            .run(&mut Context::<_, 12, 12>::new(), policy);
            let values = db.into_values();
            let [a, b, c] = encode(values.entries[0].status);
            let [x, y, z] = encode(values.last[0]);
            let cells = [
                values.signed[0] as u32,
                values.delta[0] as u32,
                (values.delta[0] >> 32) as u32,
                values.counter[0] as u32,
                (values.counter[0] >> 32) as u32,
                values.entries[0].meta.stamp,
                a,
                b,
                c,
                x,
                y,
                z,
            ];
            (
                mapped(r, |status| match status {
                    Status::Empty => Output::Enum {
                        id,
                        tag: 0,
                        fields: vec![],
                    },
                    Status::Paid { amount } => Output::Enum {
                        id,
                        tag: 1,
                        fields: vec![Scalar::I64(amount)],
                    },
                }),
                cells,
            )
        },
        Ok(Output::Enum {
            id,
            tag: 1,
            fields: vec![Scalar::I64(i64::MIN + 5)],
        }),
    );
    assert_eq!(
        trace.cells,
        [
            (-7i32) as u32,
            0,
            0,
            u32::MAX,
            0,
            42,
            1,
            5,
            1 << 31,
            0,
            0,
            0
        ]
    );
}
