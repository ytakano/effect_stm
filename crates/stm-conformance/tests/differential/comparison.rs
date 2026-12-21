//! Both comparison operands have observable, transactional evaluation order.
use super::{
    Definition, Input,
    aot::Mock,
    extensions::{exercise, mapped},
};
use stm_reference::Output;
use stm_spi::Fault;

include!("comparison_dsl.rs");
use ordering::{Context, Item, Ledger, Ord, PartialEq, Stm, ordered};

fn image(rows: [Item; 2], order: u32) -> [u32; 15] {
    let mut cells = [0; 15];
    for (chunk, r) in cells.as_chunks_mut::<7>().0.iter_mut().zip(rows) {
        if let PartialEq::Active { amount } = r.state {
            chunk[0] = 1;
            chunk[1] = amount as u32;
            chunk[2] = (amount >> 32) as u32;
        }
        chunk[3] = r.detail.z as u16 as u32;
        chunk[4] = r.detail.a as u32;
        chunk[5] = (r.detail.a >> 32) as u32;
        chunk[6] = u32::from(r.enabled);
    }
    cells[14] = order;
    cells
}

fn compare<const R: usize>(rows: [Item; 2], expected: Result<bool, Fault>) {
    let d = Definition::compile(
        include_str!("comparison_dsl.rs"),
        "ordered",
        ordered::PROGRAM_HASH,
        ordered::K,
        vec![Input::Array(0), Input::Slot(14)],
    );
    let trace = exercise::<R, 1, _, _>(
        d,
        image(rows, 0),
        |policy| {
            let db = Stm::<Mock>::with_layout(Ledger { rows, order: [0] }).unwrap();
            let r = ordered::bind(&db, db.rows().array(), db.order().at(0).unwrap())
                .unwrap()
                .run(&mut Context::<_, R, 1>::new(), policy);
            let values = db.into_values();
            (mapped(r, Output::Bool), image(values.rows, values.order[0]))
        },
        expected.map(Output::Bool),
    );
    let marks = if expected.is_ok() { 12 } else { 0 };
    assert_eq!(trace.cells, image(rows, marks));
}

#[test]
fn nested_comparison_evaluates_both_operands_once_in_source_order() {
    use PartialEq::{Active, Waiting};
    let item = |state, z, a, enabled| Item {
        enabled,
        detail: Ord { a, z },
        state,
    };
    let active = Active { amount: -1 };
    let rows = [
        item(Waiting, 1, 3, true),
        item(Active { amount: i64::MIN }, 1, 3, true),
        item(active, -1, u64::MAX, true),
        item(active, 0, u32::MAX.into(), true),
        item(active, 0, 1 << 32, false),
        item(active, 0, 1 << 32, true),
    ];
    for &[a, b] in rows.array_windows() {
        compare::<15>([a, b], Ok(true));
        compare::<15>([b, a], Ok(false));
    }
    compare::<15>([rows[5]; 2], Ok(true));
    compare::<14>([rows[0], rows[5]], Err(Fault::ReadFull));
}
