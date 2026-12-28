//! Fixed shared state for automatic version grouping. Each cluster occupies
//! the same seventeen consecutive words as in the cell-addressed workload.

use super::*;

stm::stm_module! {
    pub mod tx {
        pub struct Row {
            count: u32, a: u64, b: u64, c: u64, d: u64,
            e: u64, f: u64, g: u64, h: u64
        }

        pub shared {
            next: u32,
            delta: u32,
            epoch: u32,
            members: [u32; 2048],
            rows: [Row; 40],
        }

        pub transaction contribute(index: u32, cluster: u32, tag: u32, x: Row) -> u32 {
            let previous = read(members[index]);
            write(members[index], tag);
            let row = read(rows[cluster]);
            write(rows[cluster], Row {
                count: row.count + 1,
                a: row.a + x.a, b: row.b + x.b, c: row.c + x.c, d: row.d + x.d,
                e: row.e + x.e, f: row.f + x.f, g: row.g + x.g, h: row.h + x.h
            });
            previous
        }

        pub transaction claim_chunk(size: u32) -> u32 {
            let before = read(next);
            write(next, before + size);
            before
        }

        pub transaction publish(changes: u32) -> u32 {
            let before = read(delta);
            write(delta, before + changes);
            before
        }

        pub transaction changes() -> u32 { read(delta) }
        pub transaction aggregate(cluster: u32) -> Row { read(rows[cluster]) }

        pub transaction clear(cluster: u32) -> u32 {
            write(rows[cluster], Row {
                count: 0, a: 0u64, b: 0u64, c: 0u64, d: 0u64,
                e: 0u64, f: 0u64, g: 0u64, h: 0u64
            });
            0
        }

        pub transaction advance(start: u32) -> u32 {
            write(next, start);
            write(delta, 0);
            write(epoch, read(epoch) + 1);
            0
        }

        pub transaction reset_next(start: u32) -> u32 { write(next, start); 0 }
        pub transaction reset_delta() -> u32 { write(delta, 0); 0 }
        pub transaction reset_epoch() -> u32 { write(epoch, 0); 0 }
        pub transaction reset_member(index: u32) -> u32 { write(members[index], 0); 0 }
    }
}

const _: () = assert!(
    tx::FIXED_CELLS == N
        && tx::contribute::K <= BUDGET
        && tx::claim_chunk::K <= BUDGET
        && tx::publish::K <= BUDGET
        && tx::changes::K <= BUDGET
        && tx::aggregate::K <= BUDGET
        && tx::clear::K <= BUDGET
        && tx::advance::K <= BUDGET
        && tx::reset_next::K <= BUDGET
        && tx::reset_delta::K <= BUDGET
        && tx::reset_epoch::K <= BUDGET
        && tx::reset_member::K <= BUDGET
);

const INDEX: bool = stm_backends::ss_use_index(tx::READ_BOUND, tx::WRITE_BOUND);
type Grouped = stm_backends::GroupedSsStmFor<tx::__VersionGroups, INDEX>;

pub(in crate::stamp) fn coverage() -> (usize, usize) {
    super::super::group_coverage::<tx::__VersionGroups, { tx::FIXED_CELLS }>()
}

// Pair coordinates to stay within the DSL's sixteen-field limit. load_points
// bounds each by u32::MAX / POINTS. Disjoint chunks assign each point once
// per iteration, and every row starts at zero, so no low sum can carry.
fn pack(count: u32, point: Point) -> tx::Row {
    let [a, b, c, d, e, f, g, h] = std::array::from_fn(|i| {
        let [lo, hi] = point.as_chunks::<2>().0[i];
        u64::from(lo) | (u64::from(hi) << 32)
    });
    tx::Row {
        count,
        a,
        b,
        c,
        d,
        e,
        f,
        g,
        h,
    }
}

fn unpack(row: tx::Row) -> (u32, Point) {
    let pairs = [row.a, row.b, row.c, row.d, row.e, row.f, row.g, row.h];
    let mut point = [0; DIMS];
    for (pair, value) in point.as_chunks_mut::<2>().0.iter_mut().zip(pairs) {
        *pair = [value as u32, (value >> 32) as u32];
    }
    (row.count, point)
}

fn initial(first_free: u32) -> tx::Initial {
    tx::Initial {
        next: first_free,
        delta: 0,
        epoch: 0,
        members: [0; POINTS],
        rows: [pack(0, [0; DIMS]); MAX_CLUSTERS],
    }
}

fn image(values: tx::Values) -> [u32; N] {
    let mut cells = [0; N];
    cells[NEXT] = values.next;
    cells[DELTA] = values.delta;
    cells[EPOCH] = values.epoch;
    cells[MEMBERS..SUMS].copy_from_slice(&values.members);
    for (dest, row) in cells[SUMS..]
        .as_chunks_mut::<WIDTH>()
        .0
        .iter_mut()
        .zip(values.rows)
    {
        let (count, sums) = unpack(row);
        dest[0] = count;
        dest[1..].copy_from_slice(&sums);
    }
    cells
}

struct Direct<'a> {
    db: &'a tx::Stm<Grouped>,
    cx: tx::Context<Grouped>,
}

impl Transactions for Direct<'_> {
    fn contribute(
        &mut self,
        meter: &mut Meter,
        index: usize,
        cluster: usize,
        tag: u32,
        point: &Point,
    ) -> Step<u32> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::contribute::bind(self.db, index as u32, cluster as u32, tag, pack(1, *point))
        )
    }

    fn claim_chunk(&mut self, meter: &mut Meter) -> Step<u32> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::claim_chunk::bind(self.db, CHUNK as u32)
        )
    }

    fn publish(&mut self, meter: &mut Meter, changes: u32) -> Step<()> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::publish::bind(self.db, changes)
        )?;
        Ok(())
    }

    fn changes(&mut self, meter: &mut Meter) -> Step<u32> {
        grouped_transact!(meter, &mut self.cx, BUDGET, tx::changes::bind(self.db))
    }

    fn aggregate(&mut self, meter: &mut Meter, cluster: usize) -> Step<(u32, Point)> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::aggregate::bind(self.db, cluster as u32)
        )
        .map(unpack)
    }

    fn clear(&mut self, meter: &mut Meter, cluster: usize) -> Step<()> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::clear::bind(self.db, cluster as u32)
        )?;
        Ok(())
    }

    fn advance(&mut self, meter: &mut Meter, first_free: u32) -> Step<()> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::advance::bind(self.db, first_free)
        )?;
        Ok(())
    }
}

fn reset(db: &tx::Stm<Grouped>, first_free: u32, meter: &mut Meter) -> Step<()> {
    let mut cx = tx::Context::<Grouped>::new();
    macro_rules! reset_part {
        ($bind:expr) => {
            $bind
                .map_err(grouped_failure)?
                .run(&mut cx, policy(BUDGET))
                .result
                .map_err(grouped_failure)?;
        };
    }
    meter.inspect();
    reset_part!(tx::reset_next::bind(db, first_free));
    reset_part!(tx::reset_delta::bind(db));
    reset_part!(tx::reset_epoch::bind(db));
    for i in 0..POINTS {
        if (MEMBERS + i).is_multiple_of(256) {
            meter.inspect();
        }
        reset_part!(tx::reset_member::bind(db, i as u32));
    }
    for cluster in 0..MAX_CLUSTERS {
        let base = SUMS + cluster * WIDTH;
        if base.next_multiple_of(256) < base + WIDTH {
            meter.inspect();
        }
        reset_part!(tx::clear::bind(db, cluster as u32));
    }
    Ok(())
}

pub(in crate::stamp) fn run(case: &Case, env: &Env) -> Result<Row> {
    let app = App::new(case)?;
    let db = tx::Stm::<Grouped>::with_initial(initial(app.first_free))
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (mut row, locals, complete) = measure(
        case,
        env,
        |id| {
            Ok((
                Direct {
                    db: &db,
                    cx: tx::Context::<Grouped>::new(),
                },
                app.local(id),
            ))
        },
        |id, local, client, meter| app.work(id, local, client, meter),
        |meter| reset(&db, app.first_free, meter),
    )?;
    app.verify(&image(db.into_values()), &locals, complete)
        .context("application verification")?;
    row.details = App::details(&locals);
    row.details["units_per_round"] = serde_json::json!(app.units_per_round());
    row.details["reset_calls"] = serde_json::json!(3 + POINTS + MAX_CLUSTERS);
    row.details["index"] = serde_json::json!(if INDEX {
        stm_backends::SS_INDEX
    } else {
        "none"
    });
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm::containers::Failure;
    use stm_backends::GroupedSsStmWithCounters;
    use stm_spi::VersionGroups;

    struct Identity;
    impl VersionGroups for Identity {}

    #[test]
    fn contribution_locks_one_member_and_one_complete_row() {
        fn count<M: VersionGroups>() -> u64 {
            type Counted<M> = GroupedSsStmWithCounters<M>;
            let db = tx::Stm::<Counted<M>>::with_initial(initial(3)).unwrap();
            let mut cx = tx::Context::<Counted<M>>::new();
            let point = std::array::from_fn(|i| i as u32 + 1);
            let add = tx::contribute::bind(&db, 2047, 39, 40, pack(1, point)).unwrap();
            assert_eq!(add.run(&mut cx, policy(BUDGET)).result, Ok(0));
            let mut expected = [0; N];
            expected[NEXT] = 3;
            expected[SUMS - 1] = 40;
            expected[N - WIDTH] = 1;
            expected[N - DIMS..].copy_from_slice(&point);
            assert_eq!(image(db.into_values()), expected);
            cx.take_counters().unwrap().cas_attempts.unwrap()
        }

        assert_eq!(coverage(), (MAX_CLUSTERS, MAX_CLUSTERS * WIDTH));
        assert_eq!(count::<Identity>(), 18);
        assert_eq!(count::<tx::__VersionGroups>(), 2);
    }

    #[test]
    fn failed_contribution_preserves_membership_and_sums_and_reuses_context() {
        let mut state = initial(3);
        let mut sums = [0; DIMS];
        sums[DIMS - 1] = u32::MAX;
        state.rows[0] = pack(1, sums);
        let db = tx::Stm::<Grouped>::with_initial(state).unwrap();
        let mut cx = tx::Context::<Grouped>::new();
        let add =
            |cluster, point| tx::contribute::bind(&db, 1, cluster, 1, pack(1, point)).unwrap();
        let mut valid = [2; DIMS];
        valid[DIMS - 1] = 0;
        for (call, budget, fault) in [
            (add(0, [1; DIMS]), BUDGET, stm::Fault::Arithmetic),
            (
                add(MAX_CLUSTERS as u32, valid),
                BUDGET,
                stm::Fault::OutOfBounds,
            ),
            (add(0, valid), tx::contribute::K - 1, stm::Fault::Budget),
        ] {
            let report = call.run(&mut cx, policy(budget));
            assert_eq!(report.result, Err(Failure::Stm(fault)));
            assert_eq!((report.attempts, report.conflicts), (1, 0));
        }
        assert_eq!(add(0, valid).run(&mut cx, policy(BUDGET)).result, Ok(0));
        let mut expected = [0; N];
        expected[NEXT] = 3;
        expected[MEMBERS + 1] = 1;
        expected[SUMS..SUMS + DIMS].fill(2);
        expected[SUMS + DIMS] = u32::MAX;
        assert_eq!(image(db.into_values()), expected);
    }

    #[test]
    fn all_points_in_one_cluster_at_the_input_bound_do_not_carry() {
        let db = tx::Stm::<Grouped>::with_initial(initial(3)).unwrap();
        let mut cx = tx::Context::<Grouped>::new();
        let point = std::array::from_fn(|d| u32::MAX / POINTS as u32 - d as u32);
        for index in 0..POINTS {
            let add = tx::contribute::bind(&db, index as u32, 0, 1, pack(1, point)).unwrap();
            assert_eq!(add.run(&mut cx, policy(BUDGET)).result, Ok(0));
        }
        let sums = tx::aggregate::bind(&db, 0)
            .unwrap()
            .run(&mut cx, policy(BUDGET))
            .result
            .unwrap();
        assert_eq!(
            unpack(sums),
            (POINTS as u32, point.map(|x| x * POINTS as u32))
        );
    }
}
