//! Fixed shared layout for direct SS-STM with inferred version groups.
use super::*;

stm::stm_module! {
    pub mod tx {
        // The low word is the grid index and the high word is its bit mask.
        pub struct Block { a: u64, b: u64, c: u64, d: u64 }
        pub struct Snapshot {
            a: u32, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32, h: u32
        }

        pub shared {
            grid: [u32; 216],
            candidates: [Block; 378],
            head: u32,
            published: [u32; 7],
        }

        pub transaction reset_grid(i: u32, value: u32) -> u32 {
            write(grid[i], value);
            0
        }

        pub transaction reset_head() -> u32 {
            write(head, 0);
            0
        }

        pub transaction publish(id: u32, value: u32) -> u32 {
            write(published[id], value);
            0
        }

        pub transaction pop(limit: u32) -> u32 {
            let n = read(head);
            if n < limit { write(head, n + 1); }
            n
        }

        pub transaction copy_grid(i: u32) -> Snapshot {
            Snapshot {
                a: read(grid[i]), b: read(grid[i + 1]),
                c: read(grid[i + 2]), d: read(grid[i + 3]),
                e: read(grid[i + 4]), f: read(grid[i + 5]),
                g: read(grid[i + 6]), h: read(grid[i + 7])
            }
        }

        pub transaction stage(row: u32, data: Block) -> u32 {
            write(candidates[row], data);
            0
        }

        fn pair(first: u32, i: u32) -> u64 {
            let row = first + i / 4;
            let slot = i % 4;
            if slot == 0 { return read(candidates[row].a); }
            if slot == 1 { return read(candidates[row].b); }
            if slot == 2 { return read(candidates[row].c); }
            read(candidates[row].d)
        }

        // The worker owns its 54 rows throughout both passes.
        pub transaction reserve(first: u32, count: u32) -> bool {
            for i in 0..bounded(count, 216) {
                let p = pair(first, i);
                let word = cast::<u32>(p & 0xffff_ffffu64);
                let mask = cast::<u32>(p >> 32);
                if !((read(grid[word]) & mask) == 0) { return false; }
            }
            for i in 0..bounded(count, 216) {
                let p = pair(first, i);
                let word = cast::<u32>(p & 0xffff_ffffu64);
                let mask = cast::<u32>(p >> 32);
                write(grid[word], read(grid[word]) | mask);
            }
            true
        }
    }
}

const ROWS: usize = WORKERS * STAGE / 8;
const EMPTY: tx::Block = tx::Block {
    a: 0,
    b: 0,
    c: 0,
    d: 0,
};
const BUDGET: u32 = tx::reserve::K;
const _: () = assert!(
    tx::FIXED_CELLS == N
        && tx::reset_grid::K <= BUDGET
        && tx::reset_head::K <= BUDGET
        && tx::publish::K <= BUDGET
        && tx::pop::K <= BUDGET
        && tx::copy_grid::K <= BUDGET
        && tx::stage::K <= BUDGET
);

const INDEX: bool = stm_backends::ss_use_index(3 * WORDS, WORDS);
type Engine = stm_backends::GroupedSsStmFor<tx::__VersionGroups, INDEX>;
type CountedEngine = stm_backends::GroupedSsStmWithCountersFor<tx::__VersionGroups, INDEX>;

// The compiler sums both passes. Each pass uses the same two candidate
// words and grid word per pair. Repeated logical reads share a log slot,
// so even a full-length path fits the original R=648, W=216 capacities.
type Scratch<B = Engine> = tx::Context<B, { 3 * WORDS }, WORDS>;

pub(in crate::stamp) fn coverage() -> (usize, usize) {
    super::super::group_coverage::<tx::__VersionGroups, { tx::FIXED_CELLS }>()
}

fn initial(grid: [u32; WORDS]) -> tx::Initial {
    tx::Initial {
        grid,
        candidates: [EMPTY; ROWS],
        head: 0,
        published: [0; WORKERS],
    }
}

fn candidate(words: &[u32]) -> tx::Block {
    let pair = |i: usize| u64::from(words[i]) | (u64::from(words[i + 1]) << 32);
    tx::Block {
        a: pair(0),
        b: pair(2),
        c: pair(4),
        d: pair(6),
    }
}

struct Shared<'a, B: Backend> {
    db: &'a tx::Stm<B>,
    cx: Scratch<B>,
}

impl<B: Backend> Grid for Shared<'_, B> {
    #[inline]
    fn take_scans(&mut self) -> Step<Option<ScanDetails>> {
        let Some(details) = self.cx.scan_details() else {
            return Ok(None);
        };
        checked_scans(details, self.cx.take_counters())
    }

    fn pop(&mut self, meter: &mut Meter, limit: u32) -> Step<u32> {
        grouped_transact!(meter, &mut self.cx, BUDGET, tx::pop::bind(self.db, limit))
    }

    fn publish(&mut self, meter: &mut Meter, id: usize, value: u32) -> Step<()> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::publish::bind(self.db, id as u32, value)
        )?;
        Ok(())
    }

    fn copy_grid(&mut self, meter: &mut Meter, start: usize) -> Step<[u32; 8]> {
        let b = grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::copy_grid::bind(self.db, start as u32)
        )?;
        Ok([b.a, b.b, b.c, b.d, b.e, b.f, b.g, b.h])
    }

    fn stage(&mut self, meter: &mut Meter, row: usize, chunk: &[u32]) -> Step<()> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::stage::bind(self.db, row as u32, candidate(chunk))
        )?;
        Ok(())
    }

    fn reserve(&mut self, meter: &mut Meter, first: usize, count: usize) -> Step<bool> {
        grouped_transact!(
            meter,
            &mut self.cx,
            BUDGET,
            tx::reserve::bind(self.db, first as u32, count as u32)
        )
    }
}

fn reset<B: Backend>(db: &tx::Stm<B>, grid: &[u32; WORDS], meter: &mut Meter) -> Step<()> {
    let mut cx = Scratch::<B>::new();
    macro_rules! restore {
        ($call:expr) => {
            $call
                .map_err(grouped_failure)?
                .run(&mut cx, policy(BUDGET))
                .result
                .map_err(grouped_failure)?
        };
    }

    meter.inspect();
    for (i, &value) in grid.iter().enumerate() {
        restore!(tx::reset_grid::bind(db, i as u32, value));
    }
    for row in 0..ROWS {
        if (WORDS + 8 * row).is_multiple_of(256) {
            meter.inspect();
        }
        restore!(tx::stage::bind(db, row as u32, EMPTY));
    }
    restore!(tx::reset_head::bind(db));
    for id in 0..WORKERS {
        restore!(tx::publish::bind(db, id as u32, 0));
    }
    Ok(())
}

pub(in crate::stamp) fn run(case: &Case, env: &Env) -> Result<Row> {
    if case.series == "reserve-diagnostic" {
        run_with::<CountedEngine>(case, env)
    } else {
        run_with::<Engine>(case, env)
    }
}

fn run_with<B: Backend>(case: &Case, env: &Env) -> Result<Row> {
    let app = App::new(case)?;
    let db =
        tx::Stm::<B>::with_initial(initial(app.blocked)).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (mut row, locals, complete) = measure(
        case,
        env,
        |id| {
            Ok((
                Shared {
                    db: &db,
                    cx: Scratch::<B>::new(),
                },
                app.local(id),
            ))
        },
        |id, local, client, meter| app.work(id, local, client, meter),
        |meter| reset(&db, &app.blocked, meter),
    )?;

    // Candidate scratch is not part of the verified routing result.
    let values = db.into_values();
    let mut cells = [0; N];
    cells[..WORDS].copy_from_slice(&values.grid);
    cells[HEAD] = values.head;
    cells[PUBLISHED..].copy_from_slice(&values.published);
    app.verify(&cells, &locals, complete)
        .context("application verification")?;
    row.details = App::details(&locals);
    row.details["units_per_round"] = serde_json::json!(app.units_per_round());
    row.details["reset_calls"] = serde_json::json!(WORDS + ROWS + 1 + WORKERS);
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

    #[test]
    fn staging_locks_one_version_per_block_and_preserves_all_words() {
        assert_eq!(coverage(), (ROWS, WORKERS * STAGE));
        let db = tx::Stm::<CountedEngine>::with_initial(initial([0; WORDS])).unwrap();
        let mut cx = Scratch::<CountedEngine>::new();
        let row = (ROWS - 1) as u32;
        let data = candidate(&[0, 1, 5, 2, 6, 4, 215, 0x8000_0000]);
        let put = tx::stage::bind(&db, row, data).unwrap();
        assert_eq!(put.run(&mut cx, policy(BUDGET)).result, Ok(0));
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(1));
        let clear = tx::stage::bind(&db, row, EMPTY).unwrap();
        assert_eq!(
            clear.run_metered(&mut cx, policy(tx::stage::K - 1)).result,
            Err(Failure::Stm(stm::Fault::Budget))
        );
        let reserve = tx::reserve::bind(&db, row, 4).unwrap();
        assert_eq!(reserve.run(&mut cx, policy(BUDGET)).result, Ok(true));
        let scans = cx.scan_details().unwrap();
        assert_eq!(scans.slot_hits, 12);
        assert_eq!(
            scans.slot_filtered > 0,
            matches!(stm_backends::SS_INDEX, "slot" | "both" | "hints")
        );
        assert_eq!(
            scans.group_filtered > 0,
            matches!(stm_backends::SS_INDEX, "group" | "both" | "hints")
        );
        assert_eq!(scans.slot_hints > 0, stm_backends::SS_INDEX == "hints");
        let counters = cx.take_counters().unwrap();
        assert_eq!(counters.cas_attempts, Some(4));
        assert_eq!(checked_scans(scans, Some(counters)), Ok(Some(scans)));
        let mut grid = [0; WORDS];
        grid[0] = 1;
        grid[5] = 2;
        grid[6] = 4;
        grid[215] = 0x8000_0000;
        assert_eq!(db.into_values().grid, grid);
    }

    #[test]
    fn oversize_and_final_collision_leave_the_full_grid_available_for_reuse() {
        let first = (WORKERS - 1) * (STAGE / 8);
        let mut grid = [0; WORDS];
        grid[WORDS - 1] = 1;
        let mut image = initial(grid);
        for (row, data) in image.candidates[first..].iter_mut().enumerate() {
            let i = (4 * row) as u32;
            *data = candidate(&[i, 1, i + 1, 1, i + 2, 1, i + 3, 1]);
        }
        let db = tx::Stm::<Engine>::with_initial(image).unwrap();
        let mut cx = Scratch::new();
        let reserve = |count| tx::reserve::bind(&db, first as u32, count).unwrap();
        assert_eq!(
            reserve(217).run(&mut cx, policy(BUDGET)).result,
            Err(Failure::Stm(stm::Fault::OutOfBounds))
        );
        assert_eq!(reserve(216).run(&mut cx, policy(BUDGET)).result, Ok(false));
        assert_eq!(reserve(0).run(&mut cx, policy(BUDGET)).result, Ok(true));
        tx::reset_grid::bind(&db, 215, 0)
            .unwrap()
            .run(&mut cx, policy(BUDGET))
            .result
            .unwrap();
        assert_eq!(
            reserve(216).run_metered(&mut cx, policy(BUDGET)).result,
            Ok(true)
        );
        assert_eq!(db.into_values().grid, [1; WORDS]);
    }
}
