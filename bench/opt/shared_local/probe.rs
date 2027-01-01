#![forbid(unsafe_code)]

use std::{hint::black_box, mem::size_of};
use stm::Policy;
use stm_backends::SsStm;

include!("fixtures.inc");

mod timing;

macro_rules! run {
    ($name:ident, $tx:ident, $local:expr, $expected:expr, $($input:expr),+) => {{
        use $name::$tx as tx;
        type Worker = $name::Context<SsStm>;
        if $local == 0 {
            // No LOCAL_WORDS constant exists in modules without a workspace.
            type Base = stm::containers::Context<SsStm, { $name::READ_BOUND }, { $name::WRITE_BOUND }>;
            assert_eq!(size_of::<Worker>(), size_of::<Base>());
        }
        let mut worker = Worker::new();
        let db = $name::Stm::<SsStm>::new().unwrap();
        let policy = Policy::max_attempts(1).unwrap().with_instruction_budget(tx::K);
        let call = tx::bind(&db, $(black_box($input)),+).unwrap();
        print!("{} K={} temp={} local={} read={} write={} worker={} hash={:016x} ",
            stringify!($name), tx::K, tx::TEMP_WORDS, $local, tx::READ_BOUND, tx::WRITE_BOUND,
            size_of::<Worker>(), tx::PROGRAM_HASH);
        #[inline(never)]
        fn $name(request: &mut impl FnMut()) { request(); }
        let mut request = || {
            let report = black_box(call.run(&mut worker, policy));
            assert_eq!(report.result, Ok($expected));
            assert_eq!(report.attempts, 1);
        };
        timing::measure(|| $name(&mut request));
    }};
}

fn main() {
    assert_eq!(chain::walk::K, 229_378);
    run!(chain, walk, 0, 0, 4, 32768);
    run!(sum, total, 0, 36, 8);
    run!(bfs, traverse, bfs::traverse::LOCAL_WORDS, 4, 0);
}
