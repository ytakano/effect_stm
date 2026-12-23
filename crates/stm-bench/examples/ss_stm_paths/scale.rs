//! Independent stages with a runtime-selected number of workers.
use super::*;

const PRIVATE_STRIDE: usize = 16;
const SAMPLES: usize = 24;
const _: () = assert!(PRIVATE_STRIDE * MAX_WORKERS <= N && TARGET_STRIDE == 4 * PRIVATE_STRIDE);

#[derive(Clone, Copy)]
enum Method {
    First,
    FirstDouble,
    Gather(Width, Search),
}

const METHODS: [(Method, &str); 7] = [
    (Method::First, "first"),
    (Method::FirstDouble, "first_double"),
    (Method::Gather(Width::Max(4), Search::Scan), "max4"),
    (Method::Gather(Width::Max(4), Search::Bulk), "max4_bulk"),
    (Method::Gather(Width::High4, Search::Scan), "high4"),
    (Method::Gather(Width::High4, Search::Static), "high4_static"),
    (Method::Gather(Width::High4, Search::Bulk), "high4_bulk"),
];

fn parse(args: &[String]) -> Option<usize> {
    let [value] = args else { return None };
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let workers = value.parse().ok()?;
    (1..=MAX_WORKERS).contains(&workers).then_some(workers)
}

fn groups(workers: usize) -> Vec<usize> {
    let mut sizes = vec![workers.min(4), workers.min(8), workers];
    sizes.dedup();
    sizes
}

pub(super) fn layout(
    workers: usize,
    group: usize,
    round: usize,
    windows: usize,
) -> (Vec<Worker>, [u32; N]) {
    assert!((1..=MAX_WORKERS).contains(&workers));
    assert!((1..=SAMPLES).contains(&windows));
    assert!((workers.min(4)..=workers).contains(&group));
    // Each private block leaves offset zero unused. The at most 16 hot
    // cells occupy a subset of these holes, separated by 64 slots.
    let team = (0..workers)
        .map(|id| {
            let slots = std::array::from_fn(|i| {
                if i == 0 {
                    TARGET_STRIDE * (id / group)
                } else {
                    PRIVATE_STRIDE * id + i
                }
            });
            Worker::with_slots(id, round, windows * WINDOW, slots)
        })
        .collect();
    let initial = std::array::from_fn(|i| {
        if i.is_multiple_of(TARGET_STRIDE) {
            0
        } else {
            (i % 31 + 1) as u32
        }
    });
    (team, initial)
}

fn direct<B: Backend>(mut team: Vec<Worker>, initial: [u32; N]) -> (Stats, Counts, u128) {
    let workers = team.len();
    let requests = workers * team[0].salts.len();
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let ns = timed::<B, _>(
        &mut team,
        roles(Path::First, workers),
        |worker, cx, role| worker.execute(&db, cx, Path::First, role),
    );
    let stats = verify(&team, initial, db.into_values(), |_, _| None);
    assert_eq!(stats.cold_attempts, 0);
    let counts = Counts::controls(&stats, requests, 0);
    counts.check(&stats, requests);
    (stats, counts, ns)
}

fn stage(
    method: Method,
    workers: usize,
    group: usize,
    round: usize,
    windows: usize,
) -> (Stats, Counts, u128) {
    let (team, initial) = layout(workers, group, round, windows);
    match method {
        Method::First => direct::<SsStm>(team, initial),
        Method::FirstDouble => direct::<SsStmDouble>(team, initial),
        Method::Gather(mode, search) => {
            let mut selectors = vec![Selector::new(mode); workers];
            measure::<false>(mode, search, &mut selectors, group, team, initial)
        }
    }
}

pub(crate) fn run(args: &[String]) {
    let Some(workers) = parse(args) else {
        eprintln!("usage: ss_stm_paths --scale P (1 <= P <= {MAX_WORKERS})");
        std::process::exit(2);
    };
    header::<false>();
    for (index, group) in groups(workers).into_iter().enumerate() {
        for round in 0..METHODS.len() {
            let mut order = METHODS;
            order.rotate_left(round);
            for (method, name) in order {
                stage(method, workers, group, round, 4);
                let (stats, counts, ns) = stage(method, workers, group, round, SAMPLES);
                print_row::<false>(
                    (round, index, group),
                    name,
                    workers,
                    SAMPLES * WINDOW * workers,
                    (&stats, &counts, ns),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_bounded_worker_count_is_required() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["4".into(), "5".into()]), None);
        for invalid in ["", "0", "65", "-1", "8x", "9999999999999999999999999999"] {
            assert_eq!(parse(&[invalid.into()]), None);
        }
        for valid in [1, 13, 18, 32, 64] {
            assert_eq!(parse(&[valid.to_string()]), Some(valid));
        }
        assert_eq!(groups(1), vec![1]);
        assert_eq!(groups(4), vec![4]);
        assert_eq!(groups(7), vec![4, 7]);
        assert_eq!(groups(8), vec![4, 8]);
        assert_eq!(groups(13), vec![4, 8, 13]);
    }

    #[test]
    fn layout_and_tickets_extend_to_worker_63_without_aliasing() {
        // Exercise the high-worker layouts without spawning any threads.
        for workers in [1, 13, 18, 32, 64] {
            for group in groups(workers) {
                let (team, initial) = layout(workers, group, 1, 1);
                let mut private = [false; N];
                let mut sharing = [0; TARGETS];
                for (id, worker) in team.iter().enumerate() {
                    let hot = worker.slots[0];
                    assert_eq!(hot, TARGET_STRIDE * (id / group));
                    assert_eq!(initial[hot], 0);
                    sharing[hot / TARGET_STRIDE] += 1;
                    for &slot in &worker.slots[1..] {
                        assert_ne!(initial[slot], 0);
                        assert!(!private[slot]);
                        private[slot] = true;
                    }
                    for i in [0, 1, WINDOWS * WINDOW - 1] {
                        assert_eq!(Ticket::new(id, i).position(), (id, i));
                    }
                }
                let last = (workers - 1) / group;
                assert!(sharing[..last].iter().all(|&n| n == group));
                assert_eq!(sharing[last], workers - last * group);
            }
        }
    }

    #[test]
    fn scale_controls_and_gathering_replay_with_partial_groups() {
        for (workers, group) in [(1, 1), (13, 4), (18, 8)] {
            for (method, _) in METHODS {
                let (stats, counts, _) = stage(method, workers, group, 0, 2);
                assert_eq!(stats.successes + stats.exhausted, workers * 2 * WINDOW);
                assert!(counts.batches[group.min(4)..].iter().all(|&n| n == 0));
                assert_eq!(counts.chosen[3], 0);
                if workers == 1 {
                    assert_eq!(stats.hot_attempts, (2 * WINDOW) as u64);
                    assert_eq!(stats.exhausted, 0);
                }
            }
        }
    }
}
