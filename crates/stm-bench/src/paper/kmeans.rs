//! STAMP K-means. See bench/stamp/inputs/LICENSE.kmeans.
use super::*;

const SOURCE: &str = "target/paper-stamp/kmeans/inputs/random-n65536-d32-c16.txt";
const POINTS: usize = 65_536;
const DIMS: usize = 32;
const K: usize = 15;
const CHUNK: usize = 3;
const ITERATIONS: usize = 501;
const SCALE: f64 = 8192.0;
const THRESHOLD: f64 = 0.00001;
type Point = [u32; DIMS];
type Center = [f64; DIMS];

stm::stm_module! {
    pub mod tx {
        pub struct Quad { a: u32, b: u32, c: u32, d: u32 }
        pub struct Vector { a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64, h: u64 }
        pub struct Aggregate { count: u32, a:u32,b:u32,c:u32,d:u32,e:u32,f:u32,g:u32,h:u32 }
        pub shared {
            next: u32, delta: u32, members: [u32; 65536],
            counts: [u32; 15], sums: [Quad; 120],
        }

        fn lane(v: Vector, i: u32) -> u64 {
            if i == 0 { return v.a; }
            if i == 1 { return v.b; }
            if i == 2 { return v.c; }
            if i == 3 { return v.d; }
            if i == 4 { return v.e; }
            if i == 5 { return v.f; }
            if i == 6 { return v.g; }
            v.h
        }

        pub transaction contribute(index: u32, cluster: u32, x: Vector) -> u32 {
            let old = read(members[index]);
            write(members[index], cluster + 1);
            write(counts[cluster], read(counts[cluster]) + 1);
            for i in 0..bounded(8, 8) {
                let pos = cluster * 8 + i;
                let value = lane(x, i);
                let q = read(sums[pos]);
                write(sums[pos], Quad {
                    a: q.a + cast::<u32>(value & 65535u64),
                    b: q.b + cast::<u32>((value >> 16) & 65535u64),
                    c: q.c + cast::<u32>((value >> 32) & 65535u64),
                    d: q.d + cast::<u32>(value >> 48)
                });
            }
            old
        }

        pub transaction claim() -> u32 {
            let before = read(next);
            write(next, before + 3);
            before
        }

        pub transaction publish(n: u32) -> u32 {
            write(delta, read(delta) + n);
            0
        }

        pub transaction changes() -> u32 { read(delta) }

        pub transaction aggregate(cluster: u32, chunk: u32) -> Aggregate {
            let pos = cluster * 8 + chunk * 2;
            let lo = read(sums[pos]);
            let hi = read(sums[pos+1]);
            Aggregate { count: read(counts[cluster]), a:lo.a,b:lo.b,c:lo.c,d:lo.d,e:hi.a,f:hi.b,g:hi.c,h:hi.d }
        }

        pub transaction clear(cluster: u32) -> u32 {
            write(counts[cluster], 0);
            for i in 0..bounded(8, 8) {
                write(sums[cluster * 8 + i], Quad { a: 0, b: 0, c: 0, d: 0 });
            }
            0
        }

        pub transaction advance(start: u32) -> u32 {
            write(next, start);
            write(delta, 0);
            0
        }
    }
}

paper_app!(
    next, delta, members, counts, sums;
    "legacy" => tx::__LegacyVersionGroups;
    "rlar" => tx::__RlarVersionGroups
);

const ZERO: tx::Quad = tx::Quad {
    a: 0,
    b: 0,
    c: 0,
    d: 0,
};

fn pack(point: Point) -> tx::Vector {
    let [a, b, c, d, e, f, g, h] = std::array::from_fn(|i| {
        let [a, b, c, d] = point.as_chunks::<4>().0[i].map(u64::from);
        a | (b << 16) | (c << 32) | (d << 48)
    });
    tx::Vector {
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

fn unpack(q: tx::Quad) -> [u32; 4] {
    [q.a, q.b, q.c, q.d]
}

fn add(state: &mut tx::Initial, index: usize, cluster: usize, x: tx::Vector) -> Step<u32> {
    let old = state.members[index];
    let count = state.counts[cluster]
        .checked_add(1)
        .ok_or(Fault::Capacity)?;
    let rows = &mut state.sums[cluster * 8..cluster * 8 + 8];
    let mut updated = [ZERO; 8];
    for ((slot, q), packed) in updated
        .iter_mut()
        .zip(rows.iter())
        .zip([x.a, x.b, x.c, x.d, x.e, x.f, x.g, x.h])
    {
        let mut words = unpack(*q);
        for (i, word) in words.iter_mut().enumerate() {
            *word = word
                .checked_add(((packed >> (16 * i)) & 65535) as u32)
                .ok_or(Fault::Capacity)?;
        }
        let [a, b, c, d] = words;
        *slot = tx::Quad { a, b, c, d };
    }
    rows.copy_from_slice(&updated);
    state.counts[cluster] = count;
    state.members[index] = cluster as u32 + 1;
    Ok(old)
}

fn load_points(input: &str, n: usize) -> Result<Vec<Point>> {
    let mut data = Vec::with_capacity(n);
    for (i, line) in input.lines().take(n).enumerate() {
        let mut fields = line.split_ascii_whitespace();
        ensure!(fields.next().context("point ID")?.parse::<usize>()? == i + 1);
        let mut point = [0.0; DIMS];
        for x in &mut point {
            *x = fields
                .next()
                .context("missing coordinate")?
                .parse::<f64>()?;
        }
        ensure!(fields.next().is_none());
        data.push(point);
    }
    ensure!(data.len() == n);
    let mut points = vec![[0u32; DIMS]; n];
    for d in 0..DIMS {
        let mean = data.iter().map(|p| p[d]).sum::<f64>() / n as f64;
        let variance = data.iter().map(|p| (p[d] - mean).powi(2)).sum::<f64>() / n as f64;
        let deviation = variance.sqrt();
        for (source, point) in data.iter().zip(&mut points) {
            let fixed = (((source[d] - mean) / deviation + 4.0) * SCALE).round();
            // Even if every point goes to the same cluster, a sum must fit.
            ensure!((0.0..=f64::from(u16::MAX)).contains(&fixed));
            point[d] = fixed as u32;
        }
    }
    Ok(points)
}

fn nearest(point: &Point, centers: &[Center]) -> usize {
    let mut best = f64::MAX;
    let mut selected = 0;
    for (index, center) in centers.iter().enumerate() {
        let mut distance = 0.0;
        for d in 0..DIMS {
            let difference = f64::from(point[d]) - center[d];
            distance += difference * difference;
        }
        if distance / best < 0.99999 {
            selected = index;
            best = distance;
            if best == 0.0 {
                break;
            }
        }
    }
    selected
}

struct App {
    points: Vec<Point>,
    centers: [Center; K],
    first_free: u32,
    hash: String,
}

struct Local {
    centers: [Center; K],
    changes: Vec<u32>,
    contributions: usize,
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        let source = std::fs::read_to_string(SOURCE)?;
        let n = if case.smoke { 512 } else { POINTS };
        let points = load_points(&source, n)?;
        let mut rng = Mt::new(7);
        let centers = std::array::from_fn(|_| points[rng.next() as usize % n].map(f64::from));
        let mut digest = Sha256::new();
        digest.update(&source);
        digest.update((n as u32).to_le_bytes());
        for x in centers.iter().flatten() {
            digest.update(x.to_le_bytes());
        }
        Ok(Self {
            points,
            centers,
            first_free: (case.workers * CHUNK) as u32,
            hash: hex(digest.finalize()),
        })
    }

    fn input_sha256(&self) -> String {
        self.hash.clone()
    }

    fn initial(&self) -> tx::Initial {
        tx::Initial {
            next: self.first_free,
            delta: 0,
            members: [0; POINTS],
            counts: [0; K],
            sums: [ZERO; K * 8],
        }
    }

    fn local(&self, _id: usize) -> Local {
        let mut changes = prefault(vec![0; ITERATIONS]);
        changes.clear();
        Local {
            centers: self.centers,
            changes,
            contributions: 0,
        }
    }

    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> Step<()> {
        let n = self.points.len();
        for _ in 0..ITERATIONS {
            let mut start = id * CHUNK;
            let mut changes = 0;
            while start < n {
                let stop = (start + CHUNK).min(n);
                for index in start..stop {
                    let point = self.points[index];
                    let cluster = nearest(&point, &local.centers);
                    let x = pack(point);
                    let old = transact!(
                        client,
                        meter,
                        |db| tx::contribute::bind(db, index as u32, cluster as u32, x),
                        |s| { add(s, index, cluster, x)? }
                    )?;
                    changes += u32::from(old != cluster as u32 + 1);
                    local.contributions += 1;
                }
                if stop == n {
                    break;
                }
                start = transact!(client, meter, |db| tx::claim::bind(db), |s| {
                    let start = s.next;
                    s.next = start.checked_add(CHUNK as u32).ok_or(Fault::Capacity)?;
                    start
                })? as usize;
            }
            transact!(client, meter, |db| tx::publish::bind(db, changes), |s| {
                s.delta = s.delta.checked_add(changes).ok_or(Fault::Capacity)?;
                0
            })?;
            meter.barrier()?;
            let delta = transact!(client, meter, |db| tx::changes::bind(db), |s| { s.delta })?;
            local.changes.push(delta);
            for (cluster, center) in local.centers.iter_mut().enumerate() {
                for (chunk, part) in center.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    let row = transact!(
                        client,
                        meter,
                        |db| tx::aggregate::bind(db, cluster as u32, chunk as u32),
                        |s| {
                            let pos = cluster * 8 + chunk * 2;
                            let [a, b, c, d] = unpack(s.sums[pos]);
                            let [e, f, g, h] = unpack(s.sums[pos + 1]);
                            tx::Aggregate {
                                count: s.counts[cluster],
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
                    )?;
                    if row.count > 0 {
                        for (value, sum) in part
                            .iter_mut()
                            .zip([row.a, row.b, row.c, row.d, row.e, row.f, row.g, row.h])
                        {
                            *value = f64::from(sum) / f64::from(row.count);
                        }
                    }
                }
            }
            meter.barrier()?;
            if f64::from(delta) / n as f64 <= THRESHOLD {
                return Ok(());
            }
            if id == 0 {
                for cluster in 0..K {
                    transact!(
                        client,
                        meter,
                        |db| tx::clear::bind(db, cluster as u32),
                        |s| {
                            s.counts[cluster] = 0;
                            s.sums[8 * cluster..8 * cluster + 8].fill(ZERO);
                            0
                        }
                    )?;
                }
                transact!(
                    client,
                    meter,
                    |db| tx::advance::bind(db, self.first_free),
                    |s| {
                        s.next = self.first_free;
                        s.delta = 0;
                        0
                    }
                )?;
            }
            meter.barrier()?;
        }
        Err(Fault::Invalid)
    }

    fn verify(&self, s: &tx::Initial, locals: &[Local]) -> Result<Value> {
        let n = self.points.len();
        let changes = &locals[0].changes;
        let units = n * changes.len();
        ensure!(locals.iter().map(|l| l.contributions).sum::<usize>() == units);
        ensure!(!changes.is_empty() && changes.len() <= ITERATIONS);
        ensure!(
            locals
                .iter()
                .all(|l| l.changes == *changes && l.centers == locals[0].centers)
        );
        ensure!(s.delta == *changes.last().unwrap() && f64::from(s.delta) / n as f64 <= THRESHOLD);
        ensure!(
            changes[..changes.len() - 1]
                .iter()
                .all(|&d| f64::from(d) / n as f64 > THRESHOLD)
        );
        let mut counts = [0; K];
        let mut sums = [[0u64; DIMS]; K];
        let mut sse = 0.0;
        for (&member, point) in s.members.iter().zip(&self.points) {
            ensure!((1..=K as u32).contains(&member));
            let cluster = member as usize - 1;
            let centers = &locals[0].centers;
            ensure!(
                nearest(point, centers) == cluster,
                "K-means membership is not stable"
            );
            counts[cluster] += 1;
            for (d, &x) in point.iter().enumerate() {
                sums[cluster][d] += u64::from(x);
                sse += ((f64::from(x) - centers[cluster][d]) / SCALE).powi(2);
            }
        }
        ensure!(s.counts == counts);
        for (c, &count) in counts.iter().enumerate() {
            for (d, total) in s.sums[c * 8..c * 8 + 8]
                .iter()
                .copied()
                .flat_map(unpack)
                .enumerate()
            {
                ensure!(sums[c][d] == u64::from(total));
                if count > 0 {
                    ensure!(locals[0].centers[c][d] == f64::from(total) / f64::from(count));
                }
            }
        }
        Ok(
            json!({"units":units,"success":units,"points":n,"clusters":K,"iterations":changes.len(),
            "changes":changes,"counts":counts,"sse":sse}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "vg-comparison")]
    #[test]
    fn version_maps_cover_every_cluster_and_keep_members_independent() {
        const COUNTS: usize = 2 + POINTS;
        const SUMS: usize = COUNTS + K;

        fn check<M: stm::spi::VersionGroups>(groups: usize, width: usize) {
            let mut heads = vec![0; tx::FIXED_CELLS];
            assert_eq!(heads.len(), SUMS + K * DIMS);
            assert!(stm::spi::version_heads::<M>(&mut heads));
            for (i, head) in heads.into_iter().enumerate() {
                let expected = if i < SUMS {
                    // The two scalars, every member, and each count have their own heads.
                    i
                } else if width == DIMS + 1 {
                    COUNTS + (i - SUMS) / DIMS
                } else {
                    SUMS + (i - SUMS) / width * width
                };
                assert_eq!(head as usize, expected, "width {width}, slot {i}");
            }
            for enabled in [true, false] {
                let row = grouping::<M>(tx::FIXED_CELLS, enabled);
                assert_eq!(row["requested"], enabled);
                assert_eq!(row["inferred_groups"], groups);
                assert_eq!(row["inferred_cells"], groups * width);
                let active_groups = if enabled { groups } else { 0 };
                assert_eq!(row["groups"], active_groups);
                assert_eq!(row["covered"], active_groups * width);
                assert_eq!(row["reserved_bytes"], 8 * tx::FIXED_CELLS);
                assert_eq!(
                    row["active_bytes"],
                    8 * (tx::FIXED_CELLS - active_groups * (width - 1))
                );
            }
        }

        check::<tx::__LegacyVersionGroups>(120, 4);
        check::<tx::__RlarVersionGroups>(60, 8);
        check::<tx::__VersionGroups>(15, 33);
    }

    #[cfg(all(feature = "vg-comparison", feature = "diagnostic"))]
    #[test]
    fn contribution_counts_member_and_physical_locks_separately_from_clock() {
        fn check<B: Backend>(locks: u64, clock: u64) {
            let db = tx::Stm::<B>::with_initial(tx::Initial {
                next: 3,
                delta: 0,
                members: [0; POINTS],
                counts: [0; K],
                sums: [ZERO; K * 8],
            })
            .unwrap();
            let mut cx = tx::Context::<B>::new();
            let result =
                tx::contribute::bind(&db, (POINTS - 1) as u32, (K - 1) as u32, pack([1; DIMS]))
                    .unwrap()
                    .run(
                        &mut cx,
                        stm::Policy::max_attempts(1)
                            .unwrap()
                            .with_instruction_budget(u32::MAX),
                    );
            assert_eq!(result.result, Ok(0));
            let row = diagnostics(cx.specialization_details().unwrap(), cx.take_counters());
            assert_eq!(row["attempts"], 1);
            for field in [
                "conflict_begin",
                "conflict_read",
                "conflict_validation",
                "conflict_write",
                "conflict_clock",
            ] {
                if cfg!(feature = "vg-diagnostic") {
                    assert_eq!(row[field], 0);
                } else {
                    assert!(row.get(field).is_none());
                }
            }
            assert_eq!(row["cas_attempts"], locks + clock);
            assert_eq!(row["clock_cas_attempts"], clock);
            assert!(row["validations"].as_u64().unwrap() >= 1);
            assert_eq!(row["read_registrations"], 34);
            let rechecked = row["rechecked_versions"].as_u64().unwrap();
            if clock == 0 {
                // All observed heads are locked by this update. Prefix hints
                // may also elide some of the checks during reads.
                assert!(rechecked <= locks * (locks - 1) / 2);
            } else {
                assert_eq!(rechecked, 34);
            }
            assert!(row["scans"].as_u64().unwrap() >= rechecked.max(1));
            let values = db.into_values();
            assert_eq!(values.members[POINTS - 1], K as u32);
            assert_eq!(values.counts[K - 1], 1);
            for q in &values.sums[(K - 1) * 8..] {
                assert_eq!(unpack(*q), [1; 4]);
            }
        }

        fn grouped<M: stm::spi::VersionGroups>(locks: u64) {
            check::<All<GroupedSs<M>>>(locks, 0);
            check::<Both<GroupedTl<M>>>(locks, 1);
        }

        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                check::<All<Ss>>(34, 0);
                check::<Both<Tl>>(34, 1);
                grouped::<tx::__LegacyVersionGroups>(10);
                grouped::<tx::__RlarVersionGroups>(6);
                grouped::<tx::__VersionGroups>(2);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "vg-diagnostic")]
    #[test]
    fn diagnostics_include_intermediate_and_terminal_conflicts_after_dispatch() {
        use stm::{Attempt, ConflictReason, ConflictReason::*, Policy, spi::SpecializationDetails};

        // Inject a deterministic sequence of failed attempts, retaining the
        // real worker counters and the generated transaction/retry loop.
        struct Script<B>(std::marker::PhantomData<B>);
        impl<B: Backend> Backend for Script<B> {
            const ID: &'static str = "conflict-script";
            const RETRY_BACKOFF: bool = B::RETRY_BACKOFF;
            type Store<const N: usize> = B::Store<N>;
            type Scratch<const R: usize, const W: usize> =
                (B::Scratch<R, W>, &'static [ConflictReason]);
            type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;

            fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
                B::init(initial)
            }
            fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
                B::into_values(store)
            }
            fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
                (B::scratch(), &[])
            }
            fn begin<'a, const N: usize, const R: usize, const W: usize>(
                store: &'a Self::Store<N>,
                scratch: &'a mut Self::Scratch<R, W>,
            ) -> Result<Self::Tx<'a, N, R, W>, stm::Fault> {
                let tx = B::begin(store, &mut scratch.0)?;
                if let Some((&reason, rest)) = scratch.1.split_first() {
                    scratch.1 = rest;
                    tx.abort();
                    return Err(stm::Fault::Conflict(reason));
                }
                Ok(tx)
            }
            fn record_conflicts<const R: usize, const W: usize>(
                scratch: &mut Self::Scratch<R, W>,
                reasons: [u32; 5],
            ) {
                B::record_conflicts(&mut scratch.0, reasons);
            }
            fn specialization_details<const R: usize, const W: usize>(
                scratch: &Self::Scratch<R, W>,
            ) -> Option<SpecializationDetails> {
                B::specialization_details(&scratch.0)
            }
            fn take_counters<const R: usize, const W: usize>(
                scratch: &mut Self::Scratch<R, W>,
            ) -> Option<stm::spi::Counters> {
                B::take_counters(&mut scratch.0)
            }
        }

        fn check<B: Backend>() {
            let db = tx::Stm::<Script<B>>::with_initial(tx::Initial {
                next: 3,
                delta: 0,
                members: [0; POINTS],
                counts: [0; K],
                sums: [ZERO; K * 8],
            })
            .unwrap();
            let mut cx = tx::Context::<Script<B>>::new();
            let policy = Policy::max_attempts(6)
                .unwrap()
                .with_instruction_budget(u32::MAX);
            cx.scratch().1 = &[Begin, Read, Read, Validation, WriteLock, WriteLock];
            let call = tx::contribute::bind(&db, 0, 0, pack([1; DIMS])).unwrap();
            let failed = (&db).run(&mut cx, call.prepare(&&db).unwrap().request, policy);
            assert!(matches!(
                failed.result,
                Err(SharedError::Stm(stm::Error::RetryLimit { last: WriteLock }))
            ));
            assert_eq!((failed.attempts, failed.conflicts), (6, 6));

            cx.scratch().1 = &[Validation, Validation, WriteLock, WriteLock];
            let read = tx::changes::bind(&db).unwrap().run(&mut cx, policy);
            assert_eq!(read.result, Ok(0));
            cx.scratch().1 = &[ClockReservation; 5];
            let claim = tx::claim::bind(&db).unwrap().run(&mut cx, policy);
            assert_eq!(claim.result, Ok(3));

            let row = diagnostics(cx.specialization_details().unwrap(), cx.take_counters());
            let mut sum = 0;
            for (field, count) in [
                ("conflict_begin", 1),
                ("conflict_read", 2),
                ("conflict_validation", 3),
                ("conflict_write", 4),
                ("conflict_clock", 5),
            ] {
                assert_eq!(row[field], count);
                sum += row[field].as_u64().unwrap();
            }
            assert_eq!(
                sum,
                u64::from(failed.conflicts + read.conflicts + claim.conflicts)
            );
            assert_eq!(row["attempts"], sum + 2);
            assert_eq!(
                cx.specialization_details().unwrap(),
                SpecializationDetails::default()
            );
            let state = db.into_values();
            assert_eq!(state.next, 6);
            assert_eq!(state.members[0], 0);
            assert_eq!(state.counts[0], 0);
            assert_eq!(state.sums[0], ZERO);
        }
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                check::<All<Ss>>();
                check::<Both<Tl>>();
                check::<All<GroupedSs<tx::__VersionGroups>>>();
                check::<Both<GroupedTl<tx::__VersionGroups>>>();
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn ties_and_zero_distance_prefer_the_first_center() {
        assert_eq!(nearest(&[1; DIMS], &[[0.0; DIMS], [2.0; DIMS]]), 0);
        assert_eq!(nearest(&[1; DIMS], &[[1.0; DIMS]; 2]), 0);
    }

    #[test]
    fn last_coordinate_overflow_leaves_membership_and_sums_reusable() {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                let initial = || {
                    let mut state = tx::Initial {
                        next: 3,
                        delta: 0,
                        members: [0; POINTS],
                        counts: [0; K],
                        sums: [ZERO; K * 8],
                    };
                    state.sums[7].d = u32::MAX;
                    state
                };
                let db = tx::Stm::<stm_backends::Tl2>::with_initial(initial()).unwrap();
                let mut cx = tx::Context::<stm_backends::Tl2>::new();
                let mut locked = initial();
                let mut update = |x| {
                    tx::contribute::bind(&db, 0, 0, x)
                        .unwrap()
                        .run(
                            &mut cx,
                            stm::Policy::max_attempts(1)
                                .unwrap()
                                .with_instruction_budget(u32::MAX),
                        )
                        .result
                };
                let mut point = [u32::from(u16::MAX); DIMS];
                assert!(matches!(
                    add(&mut locked, 0, 0, pack(point)),
                    Err(Fault::Capacity)
                ));
                assert_eq!(
                    update(pack(point)),
                    Err(stm::containers::Failure::Stm(stm::Fault::Arithmetic))
                );
                point[DIMS - 1] = 0;
                assert_eq!(add(&mut locked, 0, 0, pack(point)).unwrap(), 0);
                assert_eq!(update(pack(point)), Ok(0));
                let values = db.into_values();
                assert_eq!(values.counts[0], 1);
                assert_eq!(values.members[0], 1);
                assert_eq!(values.sums, locked.sums);
                assert_eq!(values.sums[0].a, point[0]);
                assert_eq!(values.sums[7].d, u32::MAX);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
