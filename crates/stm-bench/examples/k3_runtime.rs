//! Run with `cargo run -p stm-bench --features ss-stm --example k3_runtime`.
#![forbid(unsafe_code)]

use stm_backends::SsStmMultiCellDouble;
use stm_k3::{MultiKeyK3, Runtime, Uniform};

stm::stm_module! {
    pub mod counters {
        pub transaction bump(a: Var<u32>, b: Var<u32>, c: Var<u32>) -> u32 {
            let x = read(a);
            let y = read(b);
            let z = read(c);
            write(a, x + 1);
            write(b, y + 1);
            write(c, z + 1);
            x + 1
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    const WORKERS: usize = 8;
    const CALLS: u32 = 4096;
    let db = counters::Stm::<SsStmMultiCellDouble>::with_layout(counters::Layout::fixed([0; 3]))?;
    let runtime = Runtime::builder()
        .backend::<SsStmMultiCellDouble>()
        .selector(Uniform)
        .delegation(MultiKeyK3)
        .workers(WORKERS)
        .max_attempts(16)
        .build(&db)?;

    let committed = std::thread::scope(|scope| {
        let db = &db;
        let mut threads = Vec::new();
        for id in 0..WORKERS {
            let mut worker = runtime.worker(id)?;
            threads.push(scope.spawn(move || -> Result<u32, stm::Error> {
                let cells = db.values();
                let mut successes = 0;
                for _ in 0..CALLS {
                    let call = counters::bump::bind(db, cells.at(0)?, cells.at(1)?, cells.at(2)?)?;
                    match worker.run(call) {
                        Ok(_) => successes += 1,
                        Err(stm::Error::RetryLimit { .. }) => continue,
                        Err(error) => return Err(error),
                    }
                }
                Ok(successes)
            }));
        }
        let mut total = 0;
        for thread in threads {
            total += thread.join().expect("worker panicked")?;
        }
        Ok::<_, Box<dyn std::error::Error>>(total)
    })?;
    drop(runtime);
    let cells = db.into_values();
    assert_eq!(cells, [committed; 3]);
    let limited = WORKERS as u32 * CALLS - committed;
    println!("committed={committed} limited={limited} cells={cells:?}");
    Ok(())
}
