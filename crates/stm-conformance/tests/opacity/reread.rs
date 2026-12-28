//! Check every prefix when an indirect address or a value changes between
//! prediction, validation and a second pass over the same logical addresses.
use super::{Event, Gate, Observed, Recorder, history, thread};
use stm::{Backend, ConflictReason, Error, Policy};
use stm_backends::model::{SsStm, Step};

stm::stm_module! {
    pub mod tx {
        pub transaction sum(keys: Array<9, u32>, data: Array<9, u32>, n: u32) -> u32 {
            let mut first = 0;
            for i in 0..bounded(n, 9) {
                let key = read(keys[i]);
                let value = read(data[key]);
                if value == 0 { break; }
                first = first + value;
            }
            let mut second = 0;
            for i in 0..bounded(n, 9) {
                let key = read(keys[i]);
                second = second + read(data[key]);
            }
            first + second
        }

        pub transaction increment(data: Array<9, u32>, n: u32) -> u32 {
            let mut sum = 0;
            for i in 0..bounded(n, 9) {
                sum = sum + read(data[i]);
            }
            let mut done = 0;
            for i in 0..bounded(n, 9) {
                write(data[i], read(data[i]) + 1);
                done = done + 1;
            }
            sum + done
        }

        pub transaction publish(keys: Array<9, u32>, data: Array<9, u32>, key: u32) -> u32 {
            write(keys[0], key);
            write(data[0], 88);
            write(data[1], 77);
            write(data[8], 99);
            key
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Stop {
    Prediction,
    Prepared,
    Extending,
    Extended,
    FirstKey,
    SecondPass,
}

fn race<B: Backend>(stop: Stop, new_key: u32) {
    const INITIAL: [u32; 18] = [
        1, 0, 2, 3, 4, 5, 6, 7, 8, 10, 20, 30, 40, 50, 60, 70, 80, 90,
    ];
    let db = tx::Stm::<Observed<B>>::with_layout(tx::Layout::fixed(INITIAL)).unwrap();
    let mut reader = tx::Context::<_, 18, 4>::new();
    let mut writer = tx::Context::<_, 18, 4>::new();
    let n = if matches!(stop, Stop::Extending | Stop::Extended) {
        9
    } else {
        2
    };
    let policy = Policy::max_attempts(1).unwrap();
    let sum = || {
        tx::sum::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(9).unwrap(),
            n,
        )
        .unwrap()
    };
    let publish = tx::publish::bind(
        &db,
        db.values().slice(0).unwrap(),
        db.values().slice(9).unwrap(),
        new_key,
    )
    .unwrap();
    let mut trace = Vec::new();
    let (read, write) = thread::scope(|scope| {
        let (a, first) = Gate::new();
        let (b, second) = Gate::new();
        let left = scope.spawn(|| first.run(|| sum().run(&mut reader, policy)));
        let right = scope.spawn(|| second.run(|| publish.run(&mut writer, policy)));
        let mut observed = 0;
        loop {
            let event = a.next();
            trace.push((0, event));
            observed += usize::from(matches!(event, Event::ReadOut(Ok(_))));
            if match stop {
                Stop::Prediction => event == Event::Atomic(Step::Load(1)),
                Stop::Prepared => event == Event::Prefetched,
                Stop::Extending => observed == 16 && event == Event::Prefetch,
                Stop::Extended => observed == 16 && event == Event::Prefetched,
                Stop::FirstKey => observed == 1,
                Stop::SecondPass => observed == 4,
            } {
                break;
            }
            assert!(!event.terminal(), "missed {stop:?}: {trace:?}");
        }
        if matches!(stop, Stop::Prediction | Stop::Prepared) {
            assert_eq!(observed, 0);
        }
        trace.extend(b.batch(usize::MAX).into_iter().map(|e| (1, e)));
        trace.extend(a.batch(usize::MAX).into_iter().map(|e| (0, e)));
        (left.join().unwrap(), right.join().unwrap())
    });
    assert_eq!(write.result, Ok(new_key));
    assert_eq!(
        read.result,
        Err(Error::RetryLimit {
            last: ConflictReason::Read
        })
    );
    assert_eq!((read.attempts, read.conflicts), (1, 1));
    let mut image = INITIAL;
    image[0] = new_key;
    image[9] = 88;
    image[10] = 77;
    image[17] = 99;
    let expected = 2 * image[..n as usize]
        .iter()
        .map(|&k| image[9 + k as usize])
        .sum::<u32>();
    for cx in [&mut reader, &mut writer] {
        assert_eq!(sum().run(cx, policy).result, Ok(expected));
    }
    let cells = db.into_values();
    assert_eq!(cells, image);
    assert_eq!(
        history::failure(INITIAL, &trace, Some(cells)),
        None,
        "{stop:?}: {trace:?}"
    );
}

fn exercise<B: Backend>() {
    for key in [0, 1] {
        if B::PREFETCH_LOOPS {
            race::<B>(Stop::Prediction, key);
            race::<B>(Stop::Prepared, key);
            // Change both an already observed address and the next chunk.
            // Without revalidation this could admit a mixed snapshot.
            race::<B>(Stop::Extending, key);
            race::<B>(Stop::Extended, key);
        }
        race::<B>(Stop::FirstKey, key);
        race::<B>(Stop::SecondPass, key);
    }
}

#[test]
fn changed_and_same_value_keys_cannot_mix_snapshots() {
    exercise::<SsStm<Recorder>>();
    #[cfg(feature = "version32")]
    exercise::<stm_backends::v32::model::SsStm<Recorder>>();
}

fn commit_race<B: Backend>() {
    const INITIAL: [u32; 19] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100,
    ];
    let db = tx::Stm::<Observed<B>>::with_layout(tx::Layout::fixed(INITIAL)).unwrap();
    let mut first = tx::Context::<_, 4, 16>::new();
    let mut second = tx::Context::<_, 4, 16>::new();
    let policy = Policy::max_attempts(1).unwrap();
    let increment =
        |base, n| tx::increment::bind(&db, db.values().slice(base).unwrap(), n).unwrap();
    let mut trace = Vec::new();
    let (lost, won) = thread::scope(|scope| {
        let (a, left) = Gate::new();
        let (b, right) = Gate::new();
        let both = scope.spawn(|| left.run(|| increment(9, 2).run(&mut first, policy)));
        let one = scope.spawn(|| right.run(|| increment(10, 1).run(&mut second, policy)));
        // After acquiring slot 9, let the competitor publish slot 10.
        loop {
            let event = a.next();
            trace.push((0, event));
            if matches!(event, Event::Atomic(Step::Cas(Ok(0)) | Step::Cas64(Ok(0)))) {
                break;
            }
            assert!(!event.terminal(), "missed first lock: {trace:?}");
        }
        trace.extend(b.batch(usize::MAX).into_iter().map(|e| (1, e)));
        trace.extend(a.batch(usize::MAX).into_iter().map(|e| (0, e)));
        (both.join().unwrap(), one.join().unwrap())
    });
    assert_eq!(won.result, Ok(21));
    assert_eq!(
        lost.result,
        Err(Error::RetryLimit {
            last: ConflictReason::WriteLock
        })
    );
    assert_eq!((lost.attempts, lost.conflicts), (1, 1));
    assert!(trace.iter().any(|event| matches!(
        event,
        (0, Event::Atomic(Step::Cas(Err(2)) | Step::Cas64(Err(2))))
    )));
    // Reusing both contexts for a read of both destinations also checks
    // that the first lock was released and no tentative value escaped.
    for cx in [&mut first, &mut second] {
        let sum = tx::sum::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(9).unwrap(),
            2,
        )
        .unwrap();
        assert_eq!(sum.run(cx, policy).result, Ok(2 * (10 + 21)));
    }
    let cells = db.into_values();
    let mut expected = INITIAL;
    expected[10] = 21;
    assert_eq!(cells, expected);
    assert_eq!(
        history::failure(INITIAL, &trace, Some(cells)),
        None,
        "{trace:?}"
    );
}

#[test]
fn second_pass_writes_cas_against_the_retained_version_and_release_earlier_locks() {
    commit_race::<SsStm<Recorder>>();
    #[cfg(feature = "version32")]
    commit_race::<stm_backends::v32::model::SsStm<Recorder>>();
}
