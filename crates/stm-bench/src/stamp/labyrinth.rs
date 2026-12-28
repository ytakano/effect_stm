//! STAMP Labyrinth. Original algorithm by Chi Cao Minh, Stanford University
//! (2006, 2007). See bench/stamp/inputs/LICENSE for the redistribution terms.

use super::*;
use std::collections::VecDeque;
use std::ops::Range;
use stm::spi::{Counters, ScanDetails};

#[cfg(feature = "version-groups")]
pub(super) mod grouped;

const INPUTS: [(&str, usize, usize); 2] = [
    (
        include_str!("../../../../bench/stamp/inputs/labyrinth/random-x32-y32-z3-n96.txt"),
        32,
        96,
    ),
    (
        include_str!("../../../../bench/stamp/inputs/labyrinth/random-x48-y48-z3-n64.txt"),
        48,
        64,
    ),
];
const WORDS: usize = 48 * 48 * 3 / 32;
const STAGE: usize = 2 * WORDS;
const WORKERS: usize = 7;
const HEAD: usize = WORDS + WORKERS * STAGE;
const PUBLISHED: usize = HEAD + 1;
const N: usize = PUBLISHED + WORKERS;
const BUDGET: u32 = tx::reserve::K;
const _: () = assert!(
    tx::pop::K <= BUDGET
        && tx::copy_grid::K <= BUDGET
        && tx::stage::K <= BUDGET
        && tx::stamp_reset::K <= BUDGET
);
const UNSEEN: u32 = u32::MAX;
const BLOCKED: u32 = 0;

stm::stm_module! {
    pub mod tx {
        pub transaction stamp_reset(cell: Var<u32>, value: u32) -> u32 {
            write(cell, value);
            0
        }

        pub transaction pop(head: Var<u32>, limit: u32) -> u32 {
            let n = read(head);
            if n < limit { write(head, n + 1); }
            n
        }

        pub struct Block {
            a: u32, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32, h: u32
        }

        pub transaction copy_grid(src: Array<8, u32>) -> Block {
            Block {
                a: read(src[0]), b: read(src[1]), c: read(src[2]), d: read(src[3]),
                e: read(src[4]), f: read(src[5]), g: read(src[6]), h: read(src[7])
            }
        }

        pub transaction stage(dst: Array<8, u32>, b: Block) -> u32 {
            write(dst[0], b.a); write(dst[1], b.b); write(dst[2], b.c); write(dst[3], b.d);
            write(dst[4], b.e); write(dst[5], b.f); write(dst[6], b.g); write(dst[7], b.h);
            0
        }

        // One worker owns the candidate slice until this call has returned.
        // The first loop performs no writes, even if the last point conflicts.
        pub transaction reserve(grid: Array<216, u32>, pairs: Array<432, u32>, count: u32) -> bool {
            let mut checked = 0;
            for i in 0..bounded(count, 216) {
                let word = read(pairs[i * 2]);
                let mask = read(pairs[i * 2 + 1]);
                if !((read(grid[word]) & mask) == 0) { break; }
                checked = checked + 1;
            }
            if !(checked == count) { return false; }
            let mut written = 0;
            for i in 0..bounded(count, 216) {
                let word = read(pairs[i * 2]);
                let mask = read(pairs[i * 2 + 1]);
                write(grid[word], read(grid[word]) | mask);
                written = written + 1;
            }
            written == count
        }
    }
}

stamp_app!(tx, N, App::details);

pub(super) fn diagnostic(case: &Case, env: &Env) -> Result<Row> {
    run_with::<stm_backends::SsStmWithCounters>(case, env)
}

fn block(words: &[u32]) -> tx::Block {
    tx::Block {
        a: words[0],
        b: words[1],
        c: words[2],
        d: words[3],
        e: words[4],
        f: words[5],
        g: words[6],
        h: words[7],
    }
}

fn reserve_locked(cells: &mut [u32], base: usize, count: usize) -> bool {
    for i in 0..count {
        let p = base + 2 * i;
        if cells[cells[p] as usize] & cells[p + 1] != 0 {
            return false;
        }
    }
    for i in 0..count {
        let p = base + 2 * i;
        cells[cells[p] as usize] |= cells[p + 1];
    }
    true
}

#[derive(Clone, Copy)]
struct Pair {
    src: usize,
    dst: usize,
}

struct App {
    dims: [usize; 3],
    blocked: [u32; WORDS],
    jobs: Vec<Pair>,
    diagnostic: bool,
}

struct Local {
    grid: [u32; WORDS],
    costs: Vec<u32>,
    frontier: VecDeque<usize>,
    path: Vec<usize>,
    pairs: [u32; STAGE],
    points: Vec<usize>,
    results: Vec<(usize, Range<usize>)>,
    searches: u64,
    reroutes: u64,
    reserve: Option<Box<ReserveStats>>,
}

// One complete round only. The histogram counts successful reservations.
// The scan counters include every reserve attempt, even retries and reroutes.
#[repr(align(128))]
struct ReserveStats {
    successful: [u64; WORDS + 1],
    scans: ScanDetails,
}

impl ReserveStats {
    fn new() -> Self {
        Self {
            successful: [0; WORDS + 1],
            scans: ScanDetails::default(),
        }
    }

    fn add(&mut self, other: &Self) {
        for (total, n) in self.successful.iter_mut().zip(&other.successful) {
            *total += n;
        }
        self.add_scans(&other.scans);
    }

    fn add_scans(&mut self, scans: &ScanDetails) {
        let total = &mut self.scans;
        total.rereads += scans.rereads;
        total.slot_filtered += scans.slot_filtered;
        total.group_filtered += scans.group_filtered;
        total.slot_hints += scans.slot_hints;
        total.group_hints += scans.group_hints;
        total.slot.entries += scans.slot.entries;
        total.slot_hits += scans.slot_hits;
        total.position_hits += scans.position_hits;
        total.loop_prepared += scans.loop_prepared;
        total.loop_extensions += scans.loop_extensions;
        total.predictions += scans.predictions;
        total.prefetched += scans.prefetched;
        total.group.entries += scans.group.entries;
        total.revalidate.entries += scans.revalidate.entries;
        total.revalidate.calls += scans.revalidate.calls;
        total.link.entries += scans.link.entries;
        total.pending.entries += scans.pending.entries;
        total.finalize.entries += scans.finalize.entries;
    }
}

fn bit(index: usize) -> u32 {
    1 << (index % 32)
}

fn workspace<T: Clone>(size: usize, value: T) -> Vec<T> {
    let mut data = vec![value; size];
    std::hint::black_box(&mut data);
    data.clear();
    data
}

impl App {
    fn units_per_round(&self) -> usize {
        self.jobs.len()
    }
    fn new(case: &Case) -> Result<Self> {
        ensure!(
            (1..=WORKERS).contains(&case.workers),
            "Labyrinth worker bound"
        );
        let mut app = Self::input(case.variant)?;
        app.diagnostic = case.series == "reserve-diagnostic";
        Ok(app)
    }

    fn input(variant: usize) -> Result<Self> {
        let &(source, side, requests) = INPUTS.get(variant).context("unknown Labyrinth input")?;
        let app = Self::parse(source)?;
        ensure!(
            app.dims == [side, side, 3] && app.jobs.len() == requests,
            "Labyrinth input mismatch"
        );
        Ok(app)
    }

    fn parse(source: &str) -> Result<Self> {
        let mut app = Self {
            dims: [0; 3],
            blocked: [0; WORDS],
            jobs: Vec::new(),
            diagnostic: false,
        };
        for line in source
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let mut fields = line.split_whitespace();
            let kind = fields.next().context("empty Labyrinth line")?;
            let values = fields
                .map(str::parse::<usize>)
                .collect::<Result<Vec<_>, _>>()?;
            let index = |x, y, z| -> Result<usize> {
                let [w, h, d] = app.dims;
                ensure!(x < w && y < h && z < d, "invalid Labyrinth point");
                Ok(x + w * (y + h * z))
            };
            match (kind, values.as_slice()) {
                ("d", &[w, h, d]) => {
                    ensure!(
                        app.dims == [0; 3]
                            && (1..=48).contains(&w)
                            && (1..=48).contains(&h)
                            && (1..=3).contains(&d),
                        "invalid Labyrinth dimensions"
                    );
                    app.dims = [w, h, d];
                }
                ("w", &[x, y, z]) => {
                    let p = index(x, y, z)?;
                    app.blocked[p / 32] |= bit(p);
                }
                ("p", &[x, y, z, u, v, t]) => {
                    let (src, dst) = (index(x, y, z)?, index(u, v, t)?);
                    ensure!(
                        src != dst && app.jobs.len() < 96,
                        "invalid Labyrinth request"
                    );
                    app.jobs.push(Pair { src, dst });
                }
                _ => anyhow::bail!("invalid Labyrinth input line"),
            }
        }
        ensure!(!app.jobs.is_empty(), "missing Labyrinth requests");
        for job in &app.jobs {
            for p in [job.src, job.dst] {
                ensure!(
                    app.blocked[p / 32] & bit(p) == 0,
                    "Labyrinth endpoint on a wall"
                );
            }
        }
        // Endpoints may be shared between jobs but never used as interior points.
        for job in &app.jobs {
            for p in [job.src, job.dst] {
                app.blocked[p / 32] |= bit(p);
            }
        }
        // The C sorted list inserts before the first equal-distance request.
        app.jobs.reverse();
        let dims = app.dims;
        app.jobs
            .sort_by_key(|pair| std::cmp::Reverse(distance_squared(dims, pair.src, pair.dst)));
        Ok(app)
    }

    fn initial(&self) -> [u32; N] {
        let mut cells = [0; N];
        cells[..WORDS].copy_from_slice(&self.blocked);
        cells
    }

    fn local(&self, _id: usize) -> Local {
        let size = self.dims.iter().product();
        Local {
            grid: [0; WORDS],
            costs: vec![UNSEEN; size],
            frontier: VecDeque::from(workspace(4 * size, usize::MAX)),
            path: workspace(size, usize::MAX),
            pairs: [0; STAGE],
            points: workspace(size + 2 * self.jobs.len(), usize::MAX),
            results: workspace(self.jobs.len(), (usize::MAX, 0..0)),
            searches: 0,
            reroutes: 0,
            reserve: self.diagnostic.then(|| Box::new(ReserveStats::new())),
        }
    }

    // Direction order is the C traceback order. usize::MAX denotes a boundary.
    fn neighbors(&self, p: usize) -> [usize; 6] {
        let [w, h, d] = self.dims;
        let plane = w * h;
        let (x, y, z) = (p % w, (p / w) % h, p / plane);
        let mut n = [usize::MAX; 6];
        if x + 1 < w {
            n[0] = p + 1;
        }
        if y + 1 < h {
            n[1] = p + w;
        }
        if z + 1 < d {
            n[2] = p + plane;
        }
        if x > 0 {
            n[3] = p - 1;
        }
        if y > 0 {
            n[4] = p - w;
        }
        if z > 0 {
            n[5] = p - plane;
        }
        n
    }

    fn search(&self, local: &mut Local, job: Pair) -> Result<bool, Fault> {
        local.path.clear();
        local.frontier.clear();
        for (i, cost) in local.costs.iter_mut().enumerate() {
            *cost = if local.grid[i / 32] & bit(i) == 0 {
                UNSEEN
            } else {
                BLOCKED
            };
        }
        // Offset costs by one so that zero is reserved for occupied cells.
        local.costs[job.src] = 1;
        local.costs[job.dst] = UNSEEN;
        local.frontier.push_back(job.src);
        while let Some(p) = local.frontier.pop_front() {
            if p == job.dst {
                self.traceback(local, job)?;
                return Ok(true);
            }
            let neighbors = self.neighbors(p);
            for dir in [0, 3, 1, 4, 2, 5] {
                let n = neighbors[dir];
                let cost = local.costs[p] + if dir % 3 == 2 { 2 } else { 1 };
                if n != usize::MAX && local.costs[n] > cost {
                    if local.frontier.len() == local.frontier.capacity() {
                        return Err(Fault::Capacity);
                    }
                    local.costs[n] = cost;
                    local.frontier.push_back(n);
                }
            }
        }
        Ok(false)
    }

    fn traceback(&self, local: &mut Local, job: Pair) -> Result<(), Fault> {
        let (mut p, mut momentum) = (job.dst, None);
        loop {
            local.path.push(p);
            let mut limit = local.costs[p];
            local.costs[p] = BLOCKED;
            if p == job.src {
                return Ok(());
            }
            let mut next = None;
            for bend in [1, 0] {
                for (dir, n) in self.neighbors(p).into_iter().enumerate() {
                    if n == usize::MAX {
                        continue;
                    }
                    let cost = local.costs[n];
                    let penalty = if Some(dir) == momentum { 0 } else { bend };
                    if cost != UNSEEN && cost != BLOCKED && cost + penalty <= limit {
                        // STAMP compares against the unpenalized cost of the last winner.
                        limit = cost;
                        next = Some((n, Some(dir)));
                    }
                }
                if next.is_some() {
                    break;
                }
            }
            (p, momentum) = next.ok_or(Fault::Invalid)?;
        }
    }

    fn work(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut impl Grid,
        meter: &mut Meter,
    ) -> Result<(), Fault> {
        local.results.clear();
        local.points.clear();
        if meter.round == 0 {
            local.searches = 0;
            local.reroutes = 0;
            if let Some(stats) = local.reserve.as_deref_mut() {
                *stats = ReserveStats::new();
                std::hint::black_box(stats);
            }
        }
        let mut routed = 0;
        let limit = self.jobs.len() as u32;
        while meter.poll() {
            let index = client.pop(meter, limit)?;
            if index == limit {
                // A fixed slot replaces the global list of worker path vectors.
                client.publish(meter, id, routed + 1)?;
                break;
            }
            let index = index as usize;
            let job = *self.jobs.get(index).ok_or(Fault::Invalid)?;
            let mut attempts = 0;
            let found = loop {
                // Every rejected candidate implies another job was committed
                // since this search began. Occupancy only grows in a round.
                if attempts == limit {
                    return Err(Fault::Invalid);
                }
                attempts += 1;
                local.searches += 1;
                let words = local.costs.len().div_ceil(32);
                for i in (0..words).step_by(8) {
                    local.grid[i..i + 8].copy_from_slice(&client.copy_grid(meter, i)?);
                }
                if !self.search(local, job)? {
                    break false;
                }
                if commit_path(id, local, client, meter)? {
                    break true;
                }
                local.reroutes += 1;
            };
            let start = local.points.len();
            if found {
                routed += 1;
                local.points.extend_from_slice(&local.path);
            }
            local.results.push((index, start..local.points.len()));
            meter.complete(found);
        }
        Ok(())
    }

    fn details(locals: &[Local]) -> serde_json::Value {
        let size = locals[0].costs.len();
        let (source, _, requests) = INPUTS[usize::from(size == 48 * 48 * 3)];
        let finished = locals.iter().map(|l| l.results.len()).sum::<usize>();
        let mut details = serde_json::json!({
            "input_sha256": crate::digest(source),
            "requests_per_round": requests,
            "unfinished_in_last_round": requests - finished,
            "no_route_in_last_round": locals.iter().flat_map(|l| &l.results).filter(|(_, range)|range.is_empty()).count(),
            "searches": locals.iter().map(|l| l.searches).sum::<u64>(),
            "reroutes": locals.iter().map(|l| l.reroutes).sum::<u64>(),
        });
        if locals[0].reserve.is_some() {
            let mut total = ReserveStats::new();
            for l in locals {
                total.add(l.reserve.as_ref().unwrap());
            }
            let scans = total.scans;
            details["reserve"] = serde_json::json!({
                "m": total.successful.as_slice(),
                "rereads": scans.rereads,
                "slot_filtered": scans.slot_filtered,
                "group_filtered": scans.group_filtered,
                "slot_hints": scans.slot_hints,
                "group_hints": scans.group_hints,
                "slot_entries": scans.slot.entries,
                "slot_hits": scans.slot_hits,
                "position_hits": scans.position_hits,
                "loop_prepared": scans.loop_prepared,
                "loop_extensions": scans.loop_extensions,
                "predictions": scans.predictions,
                "prefetched": scans.prefetched,
                "group_entries": scans.group.entries,
                "revalidate_entries": scans.revalidate.entries,
                "revalidate_calls": scans.revalidate.calls,
                "link_entries": scans.link.entries,
                "pending_entries": scans.pending.entries,
                "finalize_entries": scans.finalize.entries,
                "scanned_entries": scans.scanned_entries(),
            });
        }
        details
    }

    fn verify(&self, values: &[u32], locals: &[Local], complete: bool) -> Result<()> {
        ensure!(
            values.len() == N && locals.len() <= WORKERS,
            "Labyrinth layout"
        );
        let size = self.dims.iter().product::<usize>();
        let mut grid = self.blocked;
        let mut seen = vec![false; self.jobs.len()];
        let mut declined = Vec::new();
        let next = values[HEAD] as usize;
        ensure!(
            next <= self.jobs.len() && (!complete || next == self.jobs.len()),
            "Labyrinth queue head"
        );
        for (worker, local) in locals.iter().enumerate() {
            let mut routed = 0;
            let mut lengths = [0u64; WORDS + 1];
            for (i, range) in &local.results {
                ensure!(
                    *i < next && !seen[*i],
                    "invalid or duplicate Labyrinth request"
                );
                seen[*i] = true;
                let job = self.jobs[*i];
                let path = local
                    .points
                    .get(range.clone())
                    .context("invalid Labyrinth path range")?;
                if path.is_empty() {
                    declined.push(job);
                    continue;
                }
                routed += 1;
                let mut touched = [false; WORDS];
                ensure!(
                    path.first() == Some(&job.dst) && path.last() == Some(&job.src),
                    "incorrect Labyrinth endpoints"
                );
                for &p in &path[1..path.len() - 1] {
                    ensure!(
                        p < size && grid[p / 32] & bit(p) == 0,
                        "Labyrinth interior blocked or overlapping"
                    );
                    grid[p / 32] |= bit(p);
                    touched[p / 32] = true;
                }
                lengths[touched.iter().filter(|&&v| v).count()] += 1;
                for edge in path.windows(2) {
                    ensure!(
                        distance_squared(self.dims, edge[0], edge[1]) == 1,
                        "disconnected Labyrinth path"
                    );
                }
            }
            if let Some(stats) = &local.reserve {
                ensure!(
                    complete && lengths == stats.successful,
                    "reserve histogram mismatch"
                );
            }
            let published = values[PUBLISHED + worker];
            ensure!(
                (!complete && published == 0)
                    || (next == self.jobs.len() && published == routed + 1),
                "Labyrinth result publication"
            );
        }
        ensure!(seen[..next].iter().all(|b| *b), "missing Labyrinth result");
        ensure!(values[..WORDS] == grid, "Labyrinth occupancy mismatch");
        for job in declined {
            ensure!(
                !self.reachable(&grid, job),
                "Labyrinth rejected a reachable request"
            );
        }
        Ok(())
    }

    // Independent, unweighted depth-first search on the final grid. Later
    // commits cannot reopen a route that was disconnected at search time.
    fn reachable(&self, occupied: &[u32; WORDS], job: Pair) -> bool {
        let mut visited = *occupied;
        let mut stack = vec![job.src];
        while let Some(p) = stack.pop() {
            for n in self.neighbors(p) {
                if n == job.dst {
                    return true;
                }
                if n != usize::MAX && visited[n / 32] & bit(n) == 0 {
                    visited[n / 32] |= bit(n);
                    stack.push(n);
                }
            }
        }
        false
    }
}

fn distance_squared([w, h, _]: [usize; 3], a: usize, b: usize) -> usize {
    let plane = w * h;
    (a % w).abs_diff(b % w).pow(2)
        + (a / w % h).abs_diff(b / w % h).pow(2)
        + (a / plane).abs_diff(b / plane).pow(2)
}

impl Local {
    // Reuse the snapshot after traceback. Each affected word occurs once.
    fn pack(&mut self) -> usize {
        self.grid.fill(0);
        for &p in &self.path[1..self.path.len() - 1] {
            self.grid[p / 32] |= bit(p);
        }
        let mut count = 0;
        for (i, &mask) in self.grid.iter().enumerate() {
            if mask != 0 {
                self.pairs[2 * count] = i as u32;
                self.pairs[2 * count + 1] = mask;
                count += 1;
            }
        }
        count
    }
}

fn checked_scans(details: ScanDetails, counters: Option<Counters>) -> Step<Option<ScanDetails>> {
    let counters = counters.ok_or(Fault::Invalid)?;
    let validations = details
        .revalidate
        .calls
        .saturating_add(details.finalize.calls);
    if counters.scanned_entries != Some(details.scanned_entries())
        || counters.validations != Some(validations)
    {
        return Err(Fault::Invalid);
    }
    Ok(Some(details))
}

// Both layouts use the same transaction boundaries and worker-owned slots.
// Candidate offsets are in eight-word blocks, relative to the staging area.
trait Grid {
    fn take_scans(&mut self) -> Step<Option<ScanDetails>>;
    fn pop(&mut self, meter: &mut Meter, limit: u32) -> Step<u32>;
    fn publish(&mut self, meter: &mut Meter, id: usize, value: u32) -> Step<()>;
    fn copy_grid(&mut self, meter: &mut Meter, start: usize) -> Step<[u32; 8]>;
    fn stage(&mut self, meter: &mut Meter, row: usize, chunk: &[u32]) -> Step<()>;
    fn reserve(&mut self, meter: &mut Meter, first: usize, count: usize) -> Step<bool>;
}

impl<B: Backend> Grid for Client<'_, '_, B> {
    #[inline]
    fn take_scans(&mut self) -> Step<Option<ScanDetails>> {
        let Executor::Direct(cx) = &mut self.engine else {
            return Ok(None);
        };
        let Some(details) = cx.scan_details() else {
            return Ok(None);
        };
        checked_scans(details, cx.take_counters())
    }

    fn pop(&mut self, meter: &mut Meter, limit: u32) -> Step<u32> {
        transact!(
            self,
            meter,
            |db| tx::pop::bind(db, db.values().at(HEAD).unwrap(), limit),
            |cells| {
                let next = cells[HEAD];
                if next < limit {
                    cells[HEAD] += 1;
                }
                next
            }
        )
    }

    fn publish(&mut self, meter: &mut Meter, id: usize, value: u32) -> Step<()> {
        transact!(
            self,
            meter,
            |db| tx::stamp_reset::bind(db, db.values().at(PUBLISHED + id).unwrap(), value),
            |cells| {
                cells[PUBLISHED + id] = value;
                0
            }
        )?;
        Ok(())
    }

    fn copy_grid(&mut self, meter: &mut Meter, start: usize) -> Step<[u32; 8]> {
        let b = transact!(
            self,
            meter,
            |db| tx::copy_grid::bind(db, db.values().slice(start).unwrap()),
            |cells| { block(&cells[start..]) }
        )?;
        Ok([b.a, b.b, b.c, b.d, b.e, b.f, b.g, b.h])
    }

    fn stage(&mut self, meter: &mut Meter, row: usize, chunk: &[u32]) -> Step<()> {
        let start = WORDS + 8 * row;
        transact!(
            self,
            meter,
            |db| tx::stage::bind(db, db.values().slice(start).unwrap(), block(chunk)),
            |cells| {
                cells[start..start + 8].copy_from_slice(chunk);
                0
            }
        )?;
        Ok(())
    }

    fn reserve(&mut self, meter: &mut Meter, first: usize, count: usize) -> Step<bool> {
        let base = WORDS + 8 * first;
        transact!(
            self,
            meter,
            |db| tx::reserve::bind(
                db,
                db.values().slice(0).unwrap(),
                db.values().slice(base).unwrap(),
                count as u32
            ),
            |cells| { reserve_locked(cells, base, count) }
        )
    }
}

fn commit_path(
    id: usize,
    local: &mut Local,
    client: &mut impl Grid,
    meter: &mut Meter,
) -> Step<bool> {
    let first = (STAGE / 8) * id;
    let count = local.pack();
    for i in (0..2 * count).step_by(8) {
        client.stage(meter, first + i / 8, &local.pairs[i..i + 8])?;
    }
    // The ordinary backend specializes both take_scans calls to None.
    client.take_scans()?;
    let accepted = client.reserve(meter, first, count)?;
    if let Some(scans) = client.take_scans()? {
        let stats = local.reserve.as_deref_mut().ok_or(Fault::Invalid)?;
        stats.successful[count] += u64::from(accepted);
        stats.add_scans(&scans);
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_extends_the_prefetch_after_five_complete_triples() {
        use stm_backends::{
            SS_LOOP_PREFETCH, SS_POSITION, SS_REREAD, SS_SELECTIVE, SsStmWithCounters,
        };
        let mut cells = [0; N];
        for i in 0..10 {
            cells[WORDS + 2 * i] = i as u32;
            cells[WORDS + 2 * i + 1] = 1;
        }
        let db = tx::Stm::<SsStmWithCounters>::with_layout(tx::Layout::fixed(cells)).unwrap();
        let mut cx = tx::Context::<_, 30, 10>::new();
        let reserve = tx::reserve::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(WORDS).unwrap(),
            10,
        )
        .unwrap();
        assert_eq!(reserve.run(&mut cx, policy(BUDGET)).result, Ok(true));
        let scans = cx.scan_details().unwrap();
        assert_eq!(checked_scans(scans, cx.take_counters()), Ok(Some(scans)));
        assert_eq!((scans.slot_first, scans.slot_hits), (30, 30));
        // At W = 10 the position can still link each write to its read,
        // but all three reads and the write scan the pending prefix.
        assert_eq!(
            scans.link.entries,
            if stm_backends::SS_ORDERED { 10 } else { 3 * 55 }
        );
        assert_eq!(scans.pending.entries, 4 * 45);
        let prefetch = u64::from(SS_LOOP_PREFETCH);
        assert_eq!(scans.loop_extensions, prefetch);
        assert_eq!(scans.loop_prepared, 30 * prefetch);
        assert_eq!(scans.predictions, 10 * prefetch);
        assert_eq!(scans.prefetched, 30 * prefetch);
        // Two batches of five triples validate the first 15 reads once.
        // Without prefetch the first pass inspects 0 + ... + 29 entries.
        let (calls, entries) = if SS_LOOP_PREFETCH { (1, 15) } else { (30, 435) };
        let second = u64::from(!(SS_REREAD || SS_SELECTIVE || SS_POSITION));
        assert_eq!(scans.revalidate.calls, calls + 30 * second);
        assert_eq!(scans.revalidate.entries, entries + 900 * second);
        cells[..10].fill(1);
        assert_eq!(db.into_values(), cells);

        let mut app = App::parse("d 4 1 1\np 0 0 0 3 0 0").unwrap();
        app.diagnostic = true;
        let mut local = app.local(0);
        local.reserve.as_mut().unwrap().add_scans(&scans);
        assert_eq!(
            App::details(&[local])["reserve"]["loop_extensions"],
            prefetch
        );
    }

    #[test]
    fn reserve_counts_three_repeated_reads_per_distinct_grid_word() {
        use stm_backends::{
            SS_LOOP_PREFETCH, SS_POSITION, SS_REREAD, SS_SELECTIVE, SsStmWithCounters,
        };
        let mut cells = [0; N];
        cells[WORDS..WORDS + 8].copy_from_slice(&[0, 1, 5, 2, 6, 4, 215, 8]);
        let db = tx::Stm::<SsStmWithCounters>::with_layout(tx::Layout::fixed(cells)).unwrap();
        let mut cx = tx::Context::<_, { 3 * WORDS }, WORDS>::new();
        let reserve = |count| {
            tx::reserve::bind(
                &db,
                db.values().slice(0).unwrap(),
                db.values().slice(WORDS).unwrap(),
                count,
            )
            .unwrap()
        };
        assert_eq!(reserve(0).run(&mut cx, policy(BUDGET)).result, Ok(true));
        assert_eq!(
            reserve(217).run(&mut cx, policy(BUDGET)).result,
            Err(stm::Error::OutOfBounds)
        );
        assert_eq!(cx.scan_details(), Some(ScanDetails::default()));
        assert_eq!(reserve(4).run(&mut cx, policy(BUDGET)).result, Ok(true));
        let scans = cx.scan_details().unwrap();
        let reuse = SS_REREAD || SS_SELECTIVE || SS_POSITION;
        assert_eq!(scans.rereads, if reuse { 12 } else { 0 });
        assert_eq!(scans.slot_hits, 12);
        assert_eq!(scans.position_hits, if SS_POSITION { 12 } else { 0 });
        assert_eq!(scans.loop_prepared, if SS_LOOP_PREFETCH { 12 } else { 0 });
        assert_eq!(scans.loop_extensions, 0);
        assert_eq!(scans.predictions, if SS_LOOP_PREFETCH { 4 } else { 0 });
        assert_eq!(scans.prefetched, scans.loop_prepared);
        // First visits validate prefixes of lengths 0..12. The second
        // pass validates the entire log on each read unless it reuses it.
        let first = u64::from(!SS_LOOP_PREFETCH);
        let second = u64::from(!reuse);
        assert_eq!(scans.revalidate.calls, 12 * (first + second));
        assert_eq!(scans.revalidate.entries, 66 * first + 144 * second);
        let counters = cx.take_counters().unwrap();
        assert_eq!(checked_scans(scans, Some(counters)), Ok(Some(scans)));
        let mut invalid = counters;
        invalid.scanned_entries = Some(0);
        assert_eq!(checked_scans(scans, Some(invalid)), Err(Fault::Invalid));
        invalid = counters;
        invalid.validations = Some(0);
        assert_eq!(checked_scans(scans, Some(invalid)), Err(Fault::Invalid));

        let mut app = App::parse("d 4 1 1\np 0 0 0 3 0 0").unwrap();
        app.diagnostic = true;
        let mut locals = [app.local(0), app.local(1)];
        for local in &mut locals {
            local.reserve.as_mut().unwrap().add_scans(&scans);
        }
        let details = App::details(&locals);
        let stats = &details["reserve"];
        assert_eq!(stats["slot_hits"], 24);
        assert_eq!(stats["position_hits"], 2 * scans.position_hits);
        assert_eq!(stats["loop_prepared"], 2 * scans.loop_prepared);
        assert_eq!(stats["predictions"], 2 * scans.predictions);
        assert_eq!(stats["prefetched"], 2 * scans.prefetched);
        assert_eq!(
            stats["slot_entries"],
            if SS_POSITION { 2 * 12 } else { 2 * 78 }
        );
        assert_eq!(stats["group_entries"], 0);
        // Each destination follows its matching read. The grid words
        // increase and all pair slots lie above the last pending word.
        let (links, pending) = if stm_backends::SS_ORDERED {
            (4, 0)
        } else {
            (3 + 6 + 9 + 12, 4 * (1 + 2 + 3))
        };
        assert_eq!(stats["link_entries"], 2 * links);
        assert_eq!(stats["pending_entries"], 2 * pending);
        assert_eq!(stats["finalize_entries"], 2 * 12);
        assert_eq!(stats["revalidate_calls"], 2 * scans.revalidate.calls);
        assert_eq!(stats["revalidate_entries"], 2 * scans.revalidate.entries);
        assert_eq!(
            stats["scanned_entries"],
            2 * counters.scanned_entries.unwrap()
        );
        assert_eq!(reserve(4).run(&mut cx, policy(BUDGET)).result, Ok(false));
        let declined = cx.scan_details().unwrap();
        assert_eq!(declined.rereads, 0);
        assert_eq!(declined.position_hits, 0);
        assert_eq!(declined.loop_prepared, scans.loop_prepared);
        assert_eq!(declined.predictions, scans.predictions);
        assert_eq!(declined.prefetched, if SS_LOOP_PREFETCH { 3 } else { 0 });
    }

    #[test]
    fn reconstructed_paths_validate_distinct_words_and_exclude_endpoints() {
        let mut app = App::parse("d 4 1 1\np 0 0 0 3 0 0").unwrap();
        app.diagnostic = true;
        let mut local = app.local(0);
        local.points.extend([3, 2, 1, 0]);
        local.results.push((0, 0..4));
        let mut cells = app.initial();
        cells[0] |= bit(1) | bit(2);
        cells[HEAD] = 1;
        cells[PUBLISHED] = 2;
        assert!(
            app.verify(&cells, std::slice::from_ref(&local), true)
                .is_err()
        );
        local.reserve.as_mut().unwrap().successful[1] = 1;
        app.verify(&cells, std::slice::from_ref(&local), true)
            .unwrap();
        assert_eq!(App::details(&[local])["reserve"]["m"][1], 1);
    }

    #[test]
    fn sequential_routes_match_original_c_grids() {
        // Original sequential -p output with each printed value incremented
        // by one and serialized as a byte, x varying fastest, then y then z.
        for (variant, routed, digest) in [
            (
                0,
                60,
                "698279939f920ce02eae1e9055844c879a48352c79083617c637c20c4b036bdb",
            ),
            (
                1,
                64,
                "a0e22444b605cf3de8396fc8fcfa852001ac79315d7048bd956c9e3f9cc2157c",
            ),
        ] {
            let app = App::input(variant).unwrap();
            let mut local = app.local(0);
            let mut cells = app.initial();
            let mut labels = vec![0u8; local.costs.len()];
            for pair in &app.jobs {
                labels[pair.src] = 1;
                labels[pair.dst] = 1;
            }
            let mut successes = 0;
            for (i, job) in app.jobs.iter().copied().enumerate() {
                local.grid.copy_from_slice(&cells[..WORDS]);
                let start = local.points.len();
                if app.search(&mut local, job).unwrap() {
                    successes += 1;
                    for &p in &local.path[1..local.path.len() - 1] {
                        assert_eq!(labels[p], 0);
                        labels[p] = successes + 1;
                        cells[p / 32] |= bit(p);
                    }
                    local.points.extend_from_slice(&local.path);
                }
                local.results.push((i, start..local.points.len()));
                cells[HEAD] += 1;
            }
            assert_eq!(successes, routed);
            assert_eq!(crate::digest(&labels), digest);
            cells[PUBLISHED] = u32::from(successes) + 1;
            app.verify(&cells, &[local], true).unwrap();
        }
    }

    #[test]
    fn late_collision_and_oversize_leave_grid_unchanged_before_reuse() {
        use stm_backends::Tl2;
        let mut values = [0; N];
        for i in 0..WORDS {
            values[WORDS + 2 * i] = i as u32;
            values[WORDS + 2 * i + 1] = 1;
        }
        values[WORDS - 1] = 1;
        let mut expected = values;
        assert!(!reserve_locked(&mut expected, WORDS, WORDS));
        assert_eq!(values, expected);
        let db = tx::Stm::<Tl2>::with_layout(tx::Layout::fixed(values)).unwrap();
        let mut context = tx::Context::<
            _,
            { tx::reserve::READ_BOUND as usize },
            { tx::reserve::WRITE_BOUND as usize },
        >::new();
        let policy = stm::Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(BUDGET);
        let mut attempt = |count| {
            tx::reserve::bind(
                &db,
                db.values().slice(0).unwrap(),
                db.values().slice(WORDS).unwrap(),
                count,
            )
            .unwrap()
            .run(&mut context, policy)
            .result
        };
        assert_eq!(attempt(217), Err(stm::Error::OutOfBounds));
        assert_eq!(attempt(216), Ok(false));
        assert_eq!(attempt(215), Ok(true));
        assert_eq!(attempt(0), Ok(true));
        assert!(reserve_locked(&mut expected, WORDS, WORDS - 1));
        assert_eq!(db.into_values(), expected);
    }

    #[test]
    fn endpoints_and_walls_are_reserved_and_declines_are_checked() {
        let app = App::parse("d 4 1 1\nw 2 0 0\np 0 0 0 3 0 0\np 0 0 0 1 0 0").unwrap();
        let mut local = app.local(0);
        local.grid = app.blocked;
        assert!(!app.search(&mut local, app.jobs[0]).unwrap());
        assert!(app.search(&mut local, app.jobs[1]).unwrap());
        assert_eq!(local.pack(), 0);
        local.results.push((0, 0..0));
        let mut cells = app.initial();
        cells[HEAD] = 1;
        app.verify(&cells, std::slice::from_ref(&local), false)
            .unwrap();
        assert!(
            app.verify(&cells, std::slice::from_ref(&local), true)
                .is_err()
        );
        cells[HEAD] = 2;
        local.results.push((1, 0..0));
        assert!(app.verify(&cells, &[local], false).is_err());
        for bad in [
            "d 49 1 1\np 0 0 0 1 0 0",
            "d 2 1 1\np 0 0 0 2 0 0",
            "d 2 1 1\np 0 0 0 0 0 0",
            "d 2 1 1\np 0 0 0 1 0 0\nw 1 0 0",
        ] {
            assert!(App::parse(bad).is_err());
        }
    }
}
