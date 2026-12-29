//! Check every prefix when an indirect address or a value changes between
//! the initial read and a second pass over the same logical addresses.
use super::{Event, Observed, Recorder, failed_cas, race, unlock};
use stm::{Backend, ConflictReason, Error, Fault, Policy};
use stm_backends::model::SsStm;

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
            key
        }
    }
}

fn key_race<B: Backend>(stop: Event, new_key: u32) {
    const INITIAL: [u32; 18] = [
        1, 0, 2, 3, 4, 5, 6, 7, 8, 10, 20, 30, 40, 50, 60, 70, 80, 90,
    ];
    let db = tx::Stm::<Observed<B>>::with_layout(tx::Layout::fixed(INITIAL)).unwrap();
    let mut reader = tx::Context::<_, 4, 3>::new();
    let mut writer = tx::Context::<_, 4, 3>::new();
    let n = 2;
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
    let (read, race) = race(
        stop,
        1,
        || sum().run(&mut reader, policy),
        || assert_eq!(publish.run(&mut writer, policy).result, Ok(new_key)),
    );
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
    let expected = 2 * image[..n as usize]
        .iter()
        .map(|&k| image[9 + k as usize])
        .sum::<u32>();
    for cx in [&mut reader, &mut writer] {
        assert_eq!(sum().run(cx, policy).result, Ok(expected));
    }
    let cells = db.into_values();
    assert_eq!(cells, image);
    race.check(INITIAL, image, cells);
}

fn exercise<B: Backend>() {
    for key in [0, 1] {
        // Publish after the first key or immediately before the second pass.
        key_race::<B>(Event::ReadOut(Ok(1)), key);
        key_race::<B>(Event::ReadOut(Ok(10)), key);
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
    // After acquiring slot 9, let the competitor publish slot 10.
    let (lost, race) = race(
        Event::version_cas::<B>(0),
        1,
        || increment(9, 2).run(&mut first, policy),
        || assert_eq!(increment(10, 1).run(&mut second, policy).result, Ok(21)),
    );
    assert_eq!(
        lost.result,
        Err(Error::RetryLimit {
            last: ConflictReason::WriteLock
        })
    );
    assert_eq!((lost.attempts, lost.conflicts), (1, 1));
    assert_eq!(
        race.after,
        [
            failed_cas::<B>(),
            unlock::<B>(0),
            Event::Committed(Err(Fault::Conflict(ConflictReason::WriteLock))),
        ]
    );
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
    race.check(INITIAL, expected, cells);
}

#[test]
fn second_pass_writes_cas_against_the_retained_version_and_release_earlier_locks() {
    commit_race::<SsStm<Recorder>>();
    #[cfg(feature = "version32")]
    commit_race::<stm_backends::v32::model::SsStm<Recorder>>();
}
