//! Run with `cargo run -p effect-stm --example version_groups`.

#![forbid(unsafe_code)]

use effect_stm::prelude::*;

stm_module! {
    pub mod points {
        pub shared {
            count: [u32; 2] = [0; 2],
            sum_x: [u32; 2] = [0; 2],
            sum_y: [u32; 2] = [0; 2],
        }

        // Each update writes all three words at the same index, so each
        // row can use one version. Different rows remain independent.
        pub transaction add(i: u32, x: u32, y: u32) -> u32 {
            write(count[i], read(count[i]) + 1);
            write(sum_x[i], read(sum_x[i]) + x);
            write(sum_y[i], read(sum_y[i]) + y);
            read(count[i])
        }

        // Reading just one member does not split the group.
        pub transaction count_at(i: u32) -> u32 {
            read(count[i])
        }
    }
}

fn main() -> Result<(), Failure> {
    let db: effect_stm::DefaultStm<points::Initial> = points::new()?;
    let mut worker = db.worker();
    for (i, x, y) in [(0, 2, 3), (1, 8, 9), (0, 4, 7)] {
        worker.add(i, x, y)?;
    }
    assert_eq!(worker.count_at(0)?, 2);
    let values = db.into_values();
    assert_eq!(values.count, [2, 1]);
    assert_eq!(values.sum_x, [6, 8]);
    assert_eq!(values.sum_y, [10, 9]);
    for i in 0..2 {
        println!(
            "row {i}, count = {}, sums = ({}, {})",
            values.count[i], values.sum_x[i], values.sum_y[i]
        );
    }
    Ok(())
}
