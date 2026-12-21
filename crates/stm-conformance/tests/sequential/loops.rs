use super::*;
use stm_workloads::explicit::loops;

fn run<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        let mut samples = Samples(seed);
        let mut cells = [0; 8];
        let db =
            loops::Stm::<Inspect<B>>::with_layout(loops::Layout::fixed::<u32, _>(cells)).unwrap();
        let mut cx = loops::Context::<_, 8, 8>::new();
        for i in 0..1000 {
            let base = match samples.next() % 4 {
                0 => u32::MAX - samples.next() % 7,
                1 => u32::MAX - 7,
                _ => samples.next() % 10000,
            };
            let fill = if base > u32::MAX - 7 {
                Err(Error::Arithmetic)
            } else {
                cells = std::array::from_fn(|index| base + index as u32);
                Ok(8)
            };
            let report = loops::fill8::bind(&db, db.values().slice(0).unwrap(), base)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(report, single(fill), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                cells,
                "{} seed={seed} index={i}",
                B::ID
            );

            let sum = cells.iter().map(|&n| u64::from(n)).sum::<u64>();
            let report = loops::sum8::bind(&db, db.values().slice(0).unwrap())
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(
                report,
                single(u32::try_from(sum).map_err(|_| Error::Arithmetic)),
                "{} seed={seed} index={i}",
                B::ID
            );
            assert_eq!(
                Inspect::<B>::snapshot(),
                cells,
                "{} seed={seed} index={i}",
                B::ID
            );

            let key = if samples.next().is_multiple_of(3) {
                samples.next()
            } else {
                cells[samples.next() as usize % 8]
            };
            let found = cells.iter().position(|&v| v == key).unwrap_or(8) as u32;
            let report = loops::find8::bind(&db, db.values().slice(0).unwrap(), key)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(report, single(Ok(found)), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                cells,
                "{} seed={seed} index={i}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), cells);
    }
}

#[test]
fn c09_sum_search_and_fill() {
    run::<GlobalLock>();
    run::<Tl2>();
    run::<Norec>();
}

fn exits<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = loops::Context::<B, 0, 3>::new();
    for seed in 1..=100 {
        let mut samples = Samples(seed);
        for i in 0..1000 {
            let initial = std::array::from_fn::<_, 3, _>(|_| samples.next());
            let db = loops::Stm::<B>::with_layout(loops::Layout::fixed::<u32, _>(initial)).unwrap();
            let mode = samples.next() % 4;
            let (result, cells) = match mode {
                0 => (Ok(1), [1, 2, initial[2]]),
                1 => (Err(Error::Aborted(7)), initial),
                2 => (Err(Error::WouldBlock), initial),
                _ => (Ok(3), [1, 2, 3]),
            };
            let report = loops::stop::bind(&db, db.values().slice(0).unwrap(), mode)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(report, single(result), "{} seed={seed} index={i}", B::ID);
            assert_eq!(db.into_values(), cells, "{} seed={seed} index={i}", B::ID);
        }
    }
}

#[test]
fn c09_early_loop_exit() {
    exits::<GlobalLock>();
    exits::<Tl2>();
    exits::<Norec>();
}
