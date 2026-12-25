//! STAMP K-means. Input terms are in bench/stamp/inputs/LICENSE.kmeans.
//! A contribution commits the membership, count and all coordinates together.

use super::mt::Mt;
use super::*;
use sha2::{Digest, Sha256};

#[cfg(feature = "version-groups")]
pub(super) mod grouped;

const INPUT: &str = include_str!("../../../../bench/stamp/inputs/random-n2048-d16-c16.txt");
const POINTS: usize = 2048;
const DIMS: usize = 16;
const WIDTH: usize = DIMS + 1;
const MAX_CLUSTERS: usize = 40;
const CHUNK: usize = 3;
const LIMIT: usize = 501;
const NEXT: usize = 0;
const DELTA: usize = 1;
const EPOCH: usize = 2;
const MEMBERS: usize = 3;
const SUMS: usize = MEMBERS + POINTS;
const N: usize = SUMS + MAX_CLUSTERS * WIDTH;
const BUDGET: u32 = 256;
const SCALE: f64 = 262_144.0;
const BIAS: f64 = 4.0;
const THRESHOLD: f64 = 0.05;
const TAG_STRIDE: u32 = 64;
type Point = [u32; DIMS];
type Center = [f64; DIMS];

stm::stm_module! {
    pub mod tx {
        pub transaction stamp_reset(cell: Var<u32>, value: u32) -> u32 {
            write(cell, value);
            0
        }

        pub transaction add(cell: Var<u32>, increment: u32) -> u32 {
            let before = read(cell);
            write(cell, before + increment);
            before
        }

        pub transaction load(cell: Var<u32>) -> u32 { read(cell) }

        // The DSL allows sixteen scalar fields. The high word carries the
        // membership tag on entry or the point count on return.
        pub struct Vector {
            first: u64, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32, h: u32,
            i: u32, j: u32, k: u32, l: u32, m: u32, n: u32, o: u32, p: u32
        }

        pub transaction contribute(
            count: Var<u32>, member: Var<u32>,
            a: Var<u32>, b: Var<u32>, c: Var<u32>, d: Var<u32>,
            e: Var<u32>, f: Var<u32>, g: Var<u32>, h: Var<u32>,
            i: Var<u32>, j: Var<u32>, k: Var<u32>, l: Var<u32>,
            m: Var<u32>, n: Var<u32>, o: Var<u32>, p: Var<u32>,
            x: Vector
        ) -> u32 {
            let previous = read(member);
            write(member, cast::<u32>(x.first >> 32));
            write(count, read(count) + 1);
            write(a, read(a) + cast::<u32>(x.first & 0xffffffffu64));
            write(b, read(b) + x.b);
            write(c, read(c) + x.c);
            write(d, read(d) + x.d);
            write(e, read(e) + x.e);
            write(f, read(f) + x.f);
            write(g, read(g) + x.g);
            write(h, read(h) + x.h);
            write(i, read(i) + x.i);
            write(j, read(j) + x.j);
            write(k, read(k) + x.k);
            write(l, read(l) + x.l);
            write(m, read(m) + x.m);
            write(n, read(n) + x.n);
            write(o, read(o) + x.o);
            write(p, read(p) + x.p);
            previous
        }

        pub transaction aggregate(row: Array<17, u32>) -> Vector {
            Vector {
                first: (cast::<u64>(read(row[0])) << 32) | cast::<u64>(read(row[1])),
                b: read(row[2]), c: read(row[3]), d: read(row[4]), e: read(row[5]),
                f: read(row[6]), g: read(row[7]), h: read(row[8]), i: read(row[9]),
                j: read(row[10]), k: read(row[11]), l: read(row[12]), m: read(row[13]),
                n: read(row[14]), o: read(row[15]), p: read(row[16])
            }
        }

        pub transaction clear(row: Array<17, u32>) -> u32 {
            for i in 0..17 { write(row[i], 0); }
            0
        }

        pub transaction advance(next: Var<u32>, delta: Var<u32>, epoch: Var<u32>, start: u32) -> u32 {
            write(next, start);
            write(delta, 0);
            write(epoch, read(epoch) + 1);
            0
        }
    }
}

const _: () = assert!(
    tx::stamp_reset::K <= BUDGET
        && tx::add::K <= BUDGET
        && tx::load::K <= BUDGET
        && tx::contribute::K <= BUDGET
        && tx::aggregate::K <= BUDGET
        && tx::clear::K <= BUDGET
        && tx::advance::K <= BUDGET
);

stamp_app!(tx, N, App::details);

fn vector(tag: u32, point: Point) -> tx::Vector {
    let [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p] = point;
    tx::Vector {
        first: (u64::from(tag) << 32) | u64::from(a),
        b,
        c,
        d,
        e,
        f,
        g,
        h,
        i,
        j,
        k,
        l,
        m,
        n,
        o,
        p,
    }
}

fn components(v: tx::Vector) -> (u32, Point) {
    (
        (v.first >> 32) as u32,
        [
            v.first as u32,
            v.b,
            v.c,
            v.d,
            v.e,
            v.f,
            v.g,
            v.h,
            v.i,
            v.j,
            v.k,
            v.l,
            v.m,
            v.n,
            v.o,
            v.p,
        ],
    )
}

// Individual cell arguments avoid a dynamic array index for each of the
// sixteen additions and keep the whole update within the DSL register limit.
fn contribution<B: Backend, const SIZE: usize>(
    db: &tx::Stm<B, SIZE>,
    base: usize,
    member: usize,
    tag: u32,
    point: Point,
) -> Result<tx::contribute::Call<'_, B, SIZE>, stm::Error> {
    tx::contribute::bind(
        db,
        db.values().at(base)?,
        db.values().at(member)?,
        db.values().at(base + 1)?,
        db.values().at(base + 2)?,
        db.values().at(base + 3)?,
        db.values().at(base + 4)?,
        db.values().at(base + 5)?,
        db.values().at(base + 6)?,
        db.values().at(base + 7)?,
        db.values().at(base + 8)?,
        db.values().at(base + 9)?,
        db.values().at(base + 10)?,
        db.values().at(base + 11)?,
        db.values().at(base + 12)?,
        db.values().at(base + 13)?,
        db.values().at(base + 14)?,
        db.values().at(base + 15)?,
        db.values().at(base + 16)?,
        vector(tag, point),
    )
}

fn load_points() -> Result<Vec<Point>> {
    let mut data = Vec::with_capacity(POINTS);
    for (i, line) in INPUT.lines().enumerate() {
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
    ensure!(data.len() == POINTS);
    let mut points = vec![[0u32; DIMS]; POINTS];
    for d in 0..DIMS {
        let mean = data.iter().map(|p| p[d]).sum::<f64>() / POINTS as f64;
        let variance = data.iter().map(|p| (p[d] - mean).powi(2)).sum::<f64>() / POINTS as f64;
        let deviation = variance.sqrt();
        for (source, point) in data.iter().zip(&mut points) {
            let fixed = (((source[d] - mean) / deviation + BIAS) * SCALE).round();
            // Even if every point goes to the same cluster, a sum must fit.
            ensure!((0.0..=f64::from(u32::MAX / POINTS as u32)).contains(&fixed));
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

struct Iteration {
    members: Vec<u32>,
    rows: Vec<[u32; WIDTH]>,
    centers: Vec<Center>,
    changes: u32,
    objective: f64,
}

// Sequential oracle. Accumulation in f64 is exact for the integer inputs and
// independent of the STM's 32-bit row encoding, worker order and chunk queue.
fn reference(points: &[Point], start: &[Center]) -> Result<Vec<Iteration>> {
    let mut centers = start.to_vec();
    let mut previous = vec![usize::MAX; points.len()];
    let mut passes = Vec::new();
    for epoch in 0..LIMIT {
        let mut sums = vec![[0.0; DIMS]; centers.len()];
        let mut counts = vec![0u32; centers.len()];
        let mut changes = 0;
        let mut members = Vec::with_capacity(points.len());
        for (point, last) in points.iter().zip(&mut previous) {
            let mut closest = 0;
            let mut minimum = f64::INFINITY;
            for (id, center) in centers.iter().enumerate() {
                let norm = center
                    .iter()
                    .zip(point)
                    .map(|(c, x)| (*c - f64::from(*x)).powi(2))
                    .sum::<f64>();
                if norm < 0.99999 * minimum {
                    closest = id;
                    minimum = norm;
                }
            }
            changes += u32::from(*last != closest);
            *last = closest;
            members.push(epoch as u32 * TAG_STRIDE + closest as u32 + 1);
            counts[closest] += 1;
            for (sum, &x) in sums[closest].iter_mut().zip(point) {
                *sum += f64::from(x);
            }
        }
        let mut rows = vec![[0; WIDTH]; centers.len()];
        for (id, center) in centers.iter_mut().enumerate() {
            rows[id][0] = counts[id];
            rows[id][1..].copy_from_slice(&sums[id].map(|x| x as u32));
            if counts[id] > 0 {
                *center = sums[id].map(|x| x / f64::from(counts[id]));
            }
        }
        let objective = points
            .iter()
            .zip(&previous)
            .map(|(point, &id)| {
                point
                    .iter()
                    .zip(centers[id])
                    .map(|(&x, c)| ((f64::from(x) - c) / SCALE).powi(2))
                    .sum::<f64>()
            })
            .sum();
        passes.push(Iteration {
            members,
            rows,
            centers: centers.clone(),
            changes,
            objective,
        });
        if f64::from(changes) / points.len() as f64 <= THRESHOLD {
            return Ok(passes);
        }
    }
    anyhow::bail!("K-means failed to converge in {LIMIT} iterations")
}

struct App {
    points: Vec<Point>,
    start: Vec<Center>,
    passes: Vec<Iteration>,
    first_free: u32,
    hash: [u8; 32],
}

struct Local {
    centers: Vec<Center>,
    hash: [u8; 32],
    iterations: usize,
    total_iterations: usize,
    last_objective: Option<f64>,
    converged: usize,
    epoch: usize,
    published: u32,
}

trait Transactions {
    fn contribute(
        &mut self,
        meter: &mut Meter,
        index: usize,
        cluster: usize,
        tag: u32,
        point: &Point,
    ) -> Step<u32>;
    fn claim_chunk(&mut self, meter: &mut Meter) -> Step<u32>;
    fn publish(&mut self, meter: &mut Meter, changes: u32) -> Step<()>;
    fn changes(&mut self, meter: &mut Meter) -> Step<u32>;
    fn aggregate(&mut self, meter: &mut Meter, cluster: usize) -> Step<(u32, Point)>;
    fn clear(&mut self, meter: &mut Meter, cluster: usize) -> Step<()>;
    fn advance(&mut self, meter: &mut Meter, first_free: u32) -> Step<()>;
}

impl<B: Backend> Transactions for Client<'_, '_, B> {
    fn contribute(
        &mut self,
        meter: &mut Meter,
        index: usize,
        cluster: usize,
        tag: u32,
        point: &Point,
    ) -> Step<u32> {
        let base = SUMS + cluster * WIDTH;
        let member = MEMBERS + index;
        transact!(
            self,
            meter,
            |db| contribution(db, base, member, tag, *point),
            |cells| {
                let old = cells[member];
                cells[member] = tag;
                cells[base] += 1;
                for (sum, &x) in cells[base + 1..base + WIDTH].iter_mut().zip(point) {
                    *sum += x;
                }
                old
            }
        )
    }

    fn claim_chunk(&mut self, meter: &mut Meter) -> Step<u32> {
        transact!(
            self,
            meter,
            |db| tx::add::bind(db, db.values().at(NEXT).unwrap(), CHUNK as u32),
            |cells| {
                let old = cells[NEXT];
                cells[NEXT] += CHUNK as u32;
                old
            }
        )
    }

    fn publish(&mut self, meter: &mut Meter, changes: u32) -> Step<()> {
        transact!(
            self,
            meter,
            |db| tx::add::bind(db, db.values().at(DELTA).unwrap(), changes),
            |cells| {
                let old = cells[DELTA];
                cells[DELTA] += changes;
                old
            }
        )?;
        Ok(())
    }

    fn changes(&mut self, meter: &mut Meter) -> Step<u32> {
        transact!(
            self,
            meter,
            |db| tx::load::bind(db, db.values().at(DELTA).unwrap()),
            |cells| { cells[DELTA] }
        )
    }

    fn aggregate(&mut self, meter: &mut Meter, cluster: usize) -> Step<(u32, Point)> {
        let base = SUMS + cluster * WIDTH;
        let row = transact!(
            self,
            meter,
            |db| tx::aggregate::bind(db, db.values().slice(base).unwrap()),
            |cells| {
                vector(
                    cells[base],
                    cells[base + 1..base + WIDTH].try_into().unwrap(),
                )
            }
        )?;
        Ok(components(row))
    }

    fn clear(&mut self, meter: &mut Meter, cluster: usize) -> Step<()> {
        let base = SUMS + cluster * WIDTH;
        transact!(
            self,
            meter,
            |db| tx::clear::bind(db, db.values().slice(base).unwrap()),
            |cells| {
                cells[base..base + WIDTH].fill(0);
                0
            }
        )?;
        Ok(())
    }

    fn advance(&mut self, meter: &mut Meter, first_free: u32) -> Step<()> {
        transact!(
            self,
            meter,
            |db| tx::advance::bind(
                db,
                db.values().at(NEXT).unwrap(),
                db.values().at(DELTA).unwrap(),
                db.values().at(EPOCH).unwrap(),
                first_free
            ),
            |cells| {
                cells[NEXT] = first_free;
                cells[DELTA] = 0;
                cells[EPOCH] += 1;
                0
            }
        )?;
        Ok(())
    }
}

impl App {
    fn units_per_round(&self) -> usize {
        POINTS * self.passes.len()
    }
    fn new(case: &Case) -> Result<Self> {
        Self::prepare(case.variant, case.workers)
    }

    fn prepare(variant: usize, workers: usize) -> Result<Self> {
        let points = load_points()?;
        let k = [40, 15][variant];
        let mut rng = Mt::new(7);
        let start: Vec<_> = (0..k)
            .map(|_| points[rng.next() as usize % POINTS].map(f64::from))
            .collect();
        let passes = reference(&points, &start)?;
        let mut digest = Sha256::new();
        digest.update(INPUT);
        for center in &start {
            for x in center {
                digest.update(x.to_le_bytes());
            }
        }
        Ok(Self {
            points,
            start,
            passes,
            first_free: (workers * CHUNK) as u32,
            hash: digest.finalize().into(),
        })
    }

    fn initial(&self) -> [u32; N] {
        let mut values = [0; N];
        values[NEXT] = self.first_free;
        values
    }

    fn local(&self, _id: usize) -> Local {
        Local {
            centers: self.start.clone(),
            hash: self.hash,
            iterations: 0,
            total_iterations: 0,
            last_objective: None,
            converged: 0,
            epoch: 0,
            published: 0,
        }
    }

    fn previous(&self, epoch: usize, index: usize) -> u32 {
        if epoch == 0 {
            0
        } else {
            self.passes[epoch - 1].members[index]
        }
    }

    fn work(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut impl Transactions,
        meter: &mut Meter,
    ) -> Step<()> {
        if meter.round == 0 {
            local.total_iterations = 0;
            local.converged = 0;
            local.last_objective = None;
        }
        local.centers.copy_from_slice(&self.start);
        local.iterations = 0;
        for epoch in 0..LIMIT {
            local.epoch = epoch;
            local.published = 0;
            let pass = self.passes.get(epoch).ok_or(Fault::Invalid)?;
            let mut changes = 0;
            let mut start = id * CHUNK;
            while start < POINTS {
                let stop = (start + CHUNK).min(POINTS);
                for index in start..stop {
                    if !meter.poll() {
                        return Ok(());
                    }
                    let point = &self.points[index];
                    let cluster = nearest(point, &local.centers);
                    let tag = epoch as u32 * TAG_STRIDE + cluster as u32 + 1;
                    let previous = client.contribute(meter, index, cluster, tag, point)?;
                    if previous != self.previous(epoch, index) || tag != pass.members[index] {
                        return Err(Fault::Invalid);
                    }
                    changes += u32::from(previous % TAG_STRIDE != tag % TAG_STRIDE);
                    meter.complete(true);
                }
                if stop == POINTS {
                    break;
                }
                start = client.claim_chunk(meter)? as usize;
            }
            client.publish(meter, changes)?;
            local.published = changes;
            meter.sync()?;
            // No writes until all workers have built their next private centers.
            let delta = client.changes(meter)?;
            if delta != pass.changes {
                return Err(Fault::Invalid);
            }
            for (cluster, center) in local.centers.iter_mut().enumerate() {
                let (count, sums) = client.aggregate(meter, cluster)?;
                if count != pass.rows[cluster][0] || sums != pass.rows[cluster][1..] {
                    return Err(Fault::Invalid);
                }
                if count != 0 {
                    *center = sums.map(|x| f64::from(x) / f64::from(count));
                }
                if *center != pass.centers[cluster] {
                    return Err(Fault::Invalid);
                }
            }
            meter.sync()?;
            local.iterations += 1;
            local.total_iterations += 1;
            if f64::from(delta) / POINTS as f64 <= THRESHOLD {
                if local.iterations != self.passes.len() {
                    return Err(Fault::Invalid);
                }
                local.converged += 1;
                local.last_objective = Some(pass.objective);
                return Ok(());
            }
            if id == 0 {
                for cluster in 0..local.centers.len() {
                    client.clear(meter, cluster)?;
                }
                client.advance(meter, self.first_free)?;
            }
            meter.sync()?;
        }
        Err(Fault::Invalid)
    }

    fn verify(&self, values: &[u32], locals: &[Local], complete: bool) -> Result<()> {
        let epoch = values[EPOCH] as usize;
        let pass = self
            .passes
            .get(epoch)
            .context("unexpected K-means iteration")?;
        let mut rows = vec![[0u32; WIDTH]; self.start.len()];
        let mut changes = 0;
        let mut contributed = 0;
        for (i, &tag) in values[MEMBERS..SUMS].iter().enumerate() {
            let previous = self.previous(epoch, i);
            if tag == previous {
                continue;
            }
            ensure!(tag == pass.members[i], "wrong membership of point {i}");
            let row = &mut rows[(tag % TAG_STRIDE - 1) as usize];
            row[0] += 1;
            for (sum, &x) in row[1..].iter_mut().zip(&self.points[i]) {
                *sum += x;
            }
            changes += u32::from(tag % TAG_STRIDE != previous % TAG_STRIDE);
            contributed += 1;
        }
        for (row, actual) in rows
            .iter()
            .zip(values[SUMS..].as_chunks::<WIDTH>().0.iter())
        {
            ensure!(row == actual, "cluster count or coordinate sum mismatch");
        }
        let published: u32 = locals
            .iter()
            .filter(|l| l.epoch == epoch)
            .map(|l| l.published)
            .sum();
        ensure!(values[DELTA] == published && published <= changes);
        if complete {
            ensure!(
                contributed == POINTS && changes == published && epoch + 1 == self.passes.len()
            );
            ensure!(f64::from(changes) / POINTS as f64 <= THRESHOLD);
            ensure!(locals.iter().all(|l| l.centers == pass.centers
                && l.iterations == epoch + 1
                && l.last_objective == Some(pass.objective)));
        }
        Ok(())
    }

    fn details(locals: &[Local]) -> serde_json::Value {
        let l = &locals[0];
        serde_json::json!({
            "clusters": l.centers.len(),
            "input_sha256": crate::hex(l.hash),
            "total_iterations": l.total_iterations,
            "iterations_in_last_round": l.iterations,
            "converged_rounds": l.converged,
            "last_converged_sse": l.last_objective,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_inputs_converge_with_unique_contributions_and_recomputed_centers() {
        for variant in [0, 1] {
            let app = App::prepare(variant, 3).unwrap();
            let mut local = app.local(0);
            let expected: &[u32] = if variant == 0 {
                &[2048, 271, 120, 58]
            } else {
                &[2048, 241, 27]
            };
            assert_eq!(
                app.passes.iter().map(|p| p.changes).collect::<Vec<_>>(),
                expected
            );
            for (epoch, pass) in app.passes.iter().enumerate() {
                let mut cells = app.initial();
                cells[EPOCH] = epoch as u32;
                local.epoch = epoch;
                for (i, point) in app.points.iter().enumerate().rev() {
                    let id = nearest(point, &local.centers);
                    cells[MEMBERS + i] = epoch as u32 * TAG_STRIDE + id as u32 + 1;
                    let base = SUMS + id * WIDTH;
                    cells[base] += 1;
                    for (sum, &x) in cells[base + 1..base + WIDTH].iter_mut().zip(point) {
                        *sum += x;
                    }
                }
                local.published = pass.changes;
                cells[DELTA] = pass.changes;
                local.iterations = epoch + 1;
                local.centers.copy_from_slice(&pass.centers);
                local.last_objective = Some(pass.objective);
                let last = epoch + 1 == app.passes.len();
                app.verify(&cells, std::slice::from_ref(&local), last)
                    .unwrap();
                cells[SUMS + 1] ^= 1;
                assert!(
                    app.verify(&cells, std::slice::from_ref(&local), false)
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn last_coordinate_overflow_rolls_back_membership_and_all_sums() {
        use stm_backends::Tl2;
        let mut values = [0; WIDTH + 1];
        values[DIMS] = u32::MAX;
        let db = tx::Stm::<Tl2>::with_layout(tx::Layout::fixed(values)).unwrap();
        let mut cx = tx::Context::<_, 18, 18>::new();
        let policy = stm::Policy::max_attempts(8).unwrap();
        let mut add = |tag, point| {
            contribution(&db, 0, WIDTH, tag, point)
                .unwrap()
                .run(&mut cx, policy)
                .result
        };
        assert_eq!(add(1, [1; DIMS]), Err(stm::Error::Arithmetic));
        let mut point = [2; DIMS];
        point[DIMS - 1] = 0;
        assert_eq!(add(2, point), Ok(0));
        values[0] = 1;
        values[1..DIMS].fill(2);
        values[WIDTH] = 2;
        assert_eq!(db.into_values(), values);
    }

    #[test]
    fn ties_favor_earlier_center_and_empty_clusters_keep_their_centers() {
        let p = [1; DIMS];
        let centers = [[0.0; DIMS], [2.0; DIMS]];
        assert_eq!(nearest(&p, &centers), 0);
        let passes = reference(&[p, p], &centers).unwrap();
        assert_eq!(passes.len(), 2);
        assert_eq!(passes[1].rows[1], [0; WIDTH]);
        assert_eq!(passes[1].centers[1], centers[1]);
        assert_eq!(passes[1].objective, 0.0);
    }
}
