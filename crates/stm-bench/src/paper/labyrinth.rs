//! STAMP Labyrinth. Original algorithm by Chi Cao Minh, Stanford University
//! (2006, 2007). See bench/stamp/inputs/LICENSE for the redistribution terms.

use super::*;
use std::collections::VecDeque;
use std::ops::Range;

const SOURCE: &str = "target/paper-stamp/labyrinth/inputs/random-x512-y512-z7-n512.txt";
const SMALL: &str =
    include_str!("../../../../bench/stamp/inputs/labyrinth/random-x32-y32-z3-n96.txt");
const WORDS: usize = 512 * 512 * 7 / 32;
const STAGE: usize = 1024;
const WORKERS: usize = 7;
const UNSEEN: u32 = u32::MAX;
const BLOCKED: u32 = 0;
stm::stm_module! {
    pub mod tx {
        // Each run encodes the grid word, starting bit and right shift.
        pub struct Block { a: u32, b: u32, c: u32, d: u32 }
        pub struct Snapshot {
            a: u32, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32, h: u32
        }

        pub shared {
            grid: [u32; 57344],
            candidates: [Block; 1792],
            head: u32,
            published: [u32; 7],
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

        fn run_at(first: u32, i: u32) -> u32 {
            let row = first + i / 4;
            let slot = i % 4;
            if slot == 0 { return read(candidates[row].a); }
            if slot == 1 { return read(candidates[row].b); }
            if slot == 2 { return read(candidates[row].c); }
            read(candidates[row].d)
        }

        // Validate the entire candidate before writing even the first word.
        pub transaction reserve(first: u32, count: u32) -> bool {
            local { checked: Vec<u32, 1024> }
            for i in 0..bounded(count, 1024) {
                let run = run_at(first, i);
                let word = run >> 16;
                let mask = (0xffffffff >> ((run >> 5) & 31)) << (run & 31);
                if (read(grid[word]) & mask) != 0 { return false; }
                checked.push(run);
            }
            for i in 0..bounded(count, 1024) {
                let run = checked.get(i);
                let word = run >> 16;
                let mask = (0xffffffff >> ((run >> 5) & 31)) << (run & 31);
                // Other runs in this word may have been written by this attempt.
                write(grid[word], read(grid[word]) | mask);
            }
            true
        }
    }
}

const ROWS: usize = WORKERS * STAGE / 4;
const _: () = assert!(tx::LOCAL_WORDS == STAGE + 1);
const _: () = assert!(tx::READ_BOUND == 3072 && tx::WRITE_BOUND == 1024);
const EMPTY: tx::Block = tx::Block {
    a: 0,
    b: 0,
    c: 0,
    d: 0,
};
paper_app!(grid, candidates, head, published);
fn candidate(words: &[u32]) -> tx::Block {
    tx::Block {
        a: words[0],
        b: words[1],
        c: words[2],
        d: words[3],
    }
}

#[derive(Clone, Copy)]
struct Pair {
    src: usize,
    dst: usize,
}

struct App {
    dims: [usize; 3],
    blocked: Vec<u32>,
    hash: String,
    jobs: Vec<Pair>,
}

struct Local {
    grid: Vec<u32>,
    costs: Vec<u32>,
    frontier: VecDeque<usize>,
    path: Vec<usize>,
    pairs: [u32; STAGE],
    points: Vec<usize>,
    results: Vec<(usize, Range<usize>)>,
    searches: u64,
    reroutes: u64,
    stage_requests: u64,
    largest: usize,
}

fn bit(index: usize) -> u32 {
    1 << (index % 32)
}

fn workspace<T: Copy>(size: usize, value: T) -> Vec<T> {
    let mut data = prefault(vec![value; size]);
    data.clear();
    data
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        ensure!((1..=WORKERS).contains(&case.workers));
        if case.smoke {
            return Self::parse(SMALL);
        }
        let input = std::fs::read_to_string(SOURCE)?;
        let app = Self::parse(&input)?;
        ensure!(app.dims == [512, 512, 7] && app.jobs.len() == 512);
        Ok(app)
    }

    fn input_sha256(&self) -> String {
        self.hash.clone()
    }
    fn parse(source: &str) -> Result<Self> {
        let mut app = Self {
            dims: [0; 3],
            blocked: prefault(vec![0; WORDS]),
            hash: hex(Sha256::digest(source)),
            jobs: Vec::new(),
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
                            && (1..=512).contains(&w)
                            && (1..=512).contains(&h)
                            && (1..=7).contains(&d),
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
                        src != dst && app.jobs.len() < 512,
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

    fn initial(&self) -> tx::Initial {
        tx::Initial {
            grid: self.blocked.as_slice().try_into().unwrap(),
            candidates: [EMPTY; ROWS],
            head: 0,
            published: [0; WORKERS],
        }
    }
    fn local(&self, _id: usize) -> Local {
        let size: usize = self.dims.iter().product();
        // Range is not Copy, so touch each result slot before clearing it.
        let mut results: Vec<_> = (0..self.jobs.len())
            .map(|_| std::hint::black_box((usize::MAX, 0..0)))
            .collect();
        std::hint::black_box(&mut results[..]);
        results.clear();
        Local {
            grid: prefault(vec![0; WORDS]),
            costs: prefault(vec![BLOCKED; self.dims.map(|d| d + 2).iter().product()]),
            frontier: VecDeque::from(workspace(size.min(262144), usize::MAX)),
            path: workspace(size, usize::MAX),
            pairs: std::hint::black_box([0; STAGE]),
            points: workspace(size + 2 * self.jobs.len(), usize::MAX),
            results,
            searches: 0,
            reroutes: 0,
            stage_requests: 0,
            largest: 0,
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

    fn search(
        &self,
        local: &mut Local,
        job: Pair,
        mut inspect: impl FnMut() -> Step<()>,
    ) -> Result<bool, Fault> {
        local.path.clear();
        local.frontier.clear();
        // A blocked one-cell border lets the hot loop visit all six
        // neighbors without divisions or boundary branches.
        let [w, h, d] = self.dims;
        let row = w + 2;
        let plane = row * (h + 2);
        let padded = |p: usize| (p / (w * h) + 1) * plane + (p / w % h + 1) * row + p % w + 1;
        for z in 0..d {
            for y in 0..h {
                let start = (z * h + y) * w;
                let base = (z + 1) * plane + (y + 1) * row + 1;
                for (i, cost) in local.costs[base..base + w].iter_mut().enumerate() {
                    let cell = start + i;
                    *cost = if local.grid[cell / 32] & bit(cell) == 0 {
                        UNSEEN
                    } else {
                        BLOCKED
                    };
                }
            }
        }
        let src = padded(job.src);
        let dst = padded(job.dst);
        local.costs[src] = 1;
        local.costs[dst] = UNSEEN;
        local.frontier.push_back(src);
        let mut expanded = 0usize;
        while let Some(p) = local.frontier.pop_front() {
            expanded += 1;
            if expanded.is_multiple_of(8192) {
                inspect()?;
            }
            if p == dst {
                self.traceback(local, Pair { src, dst })?;
                return Ok(true);
            }
            let c = local.costs[p];
            for (n, cost) in [
                (p + 1, c + 1),
                (p - 1, c + 1),
                (p + row, c + 1),
                (p - row, c + 1),
                (p + plane, c + 2),
                (p - plane, c + 2),
            ] {
                if local.costs[n] > cost {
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
        let [w, h, _] = self.dims;
        let row = w + 2;
        let plane = row * (h + 2);
        let (mut p, mut momentum) = (job.dst, None);
        loop {
            let cell = ((p / plane - 1) * h + (p / row % (h + 2) - 1)) * w + (p % row - 1);
            local.path.push(cell);
            let mut limit = local.costs[p];
            local.costs[p] = BLOCKED;
            if p == job.src {
                return Ok(());
            }
            let mut next = None;
            for bend in [1, 0] {
                for (dir, n) in [p + 1, p + row, p + plane, p - 1, p - row, p - plane]
                    .into_iter()
                    .enumerate()
                {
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

    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> Result<(), Fault> {
        local.results.clear();
        local.points.clear();

        let mut routed = 0;
        let limit = self.jobs.len() as u32;
        loop {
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
                let words = self.dims.iter().product::<usize>().div_ceil(32);
                for i in (0..words).step_by(8) {
                    local.grid[i..i + 8].copy_from_slice(&client.copy_grid(meter, i)?);
                }
                if !self.search(local, job, || meter.inspect())? {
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
        }
        Ok(())
    }

    fn verify(&self, values: &tx::Initial, locals: &[Local]) -> Result<Value> {
        let size = self.dims.iter().product::<usize>();
        let mut grid = self.blocked.clone();
        let mut seen = vec![false; self.jobs.len()];
        let mut declined = Vec::new();
        let next = values.head as usize;
        ensure!(next == self.jobs.len(), "Labyrinth queue head");
        for (worker, local) in locals.iter().enumerate() {
            let mut routed = 0;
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
                }
                for edge in path.windows(2) {
                    ensure!(
                        distance_squared(self.dims, edge[0], edge[1]) == 1,
                        "disconnected Labyrinth path"
                    );
                }
            }
            let published = values.published[worker];
            ensure!(published == routed + 1, "Labyrinth result publication");
        }
        ensure!(seen[..next].iter().all(|b| *b), "missing Labyrinth result");
        ensure!(grid == values.grid, "Labyrinth occupancy mismatch");
        for &job in &declined {
            ensure!(
                !self.reachable(&grid, job),
                "Labyrinth rejected a reachable request"
            );
        }

        let searches = locals.iter().map(|l| l.searches).sum::<u64>();
        let reroutes = locals.iter().map(|l| l.reroutes).sum::<u64>();
        ensure!(searches == self.jobs.len() as u64 + reroutes);
        let request_counts = json!({
            "pop": next + locals.len(),
            "copy_grid": searches * size.div_ceil(32 * 8) as u64,
            "stage": locals.iter().map(|l| l.stage_requests).sum::<u64>(),
            "reserve": searches - declined.len() as u64,
            "publish": locals.len(),
        });
        Ok(
            json!({"units":next,"success":next-declined.len(),"no_route":declined.len(),
            "searches":searches,"reroutes":reroutes,"request_counts":request_counts,
            "path_points":locals.iter().map(|l|l.points.len()).sum::<usize>(),
            "max_candidate_runs":locals.iter().map(|l|l.largest).max()}),
        )
    }

    // Independent, unweighted depth-first search on the final grid. Later
    // commits cannot reopen a route that was disconnected at search time.
    fn reachable(&self, occupied: &[u32], job: Pair) -> bool {
        let mut visited = occupied.to_vec();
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
    // Reuse the snapshot after traceback. Disjoint runs in a word are staged separately.
    fn pack(&mut self) -> Step<usize> {
        self.grid.fill(0);
        for &p in &self.path[1..self.path.len() - 1] {
            self.grid[p / 32] |= bit(p);
        }
        let mut count = 0;
        for (i, &word) in self.grid.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                if count == STAGE {
                    return Err(Fault::Capacity);
                }
                let start = bits.trailing_zeros();
                let shift = 32 - (bits >> start).trailing_ones();
                self.pairs[count] = ((i as u32) << 16) | (shift << 5) | start;
                bits &= !((u32::MAX >> shift) << start);
                count += 1;
            }
        }
        self.largest = self.largest.max(count);
        self.stage_requests += count.div_ceil(4) as u64;
        Ok(count)
    }
}

impl<B: Backend> Client<'_, '_, B> {
    fn pop(&mut self, meter: &mut Meter, limit: u32) -> Step<u32> {
        transact!(self, meter, |db| tx::pop::bind(db, limit), |s| {
            let n = s.head;
            if n < limit {
                s.head += 1;
            }
            n
        })
    }
    fn publish(&mut self, meter: &mut Meter, id: usize, value: u32) -> Step<()> {
        transact!(
            self,
            meter,
            |db| tx::publish::bind(db, id as u32, value),
            |s| {
                s.published[id] = value;
                0
            }
        )?;
        Ok(())
    }
    fn copy_grid(&mut self, meter: &mut Meter, start: usize) -> Step<[u32; 8]> {
        let b = transact!(
            self,
            meter,
            |db| tx::copy_grid::bind(db, start as u32),
            |s| {
                let [a, b, c, d, e, f, g, h] = s.grid[start..start + 8].try_into().unwrap();
                tx::Snapshot {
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
        Ok([b.a, b.b, b.c, b.d, b.e, b.f, b.g, b.h])
    }
    fn stage(&mut self, meter: &mut Meter, row: usize, chunk: &[u32]) -> Step<()> {
        let data = candidate(chunk);
        transact!(
            self,
            meter,
            |db| tx::stage::bind(db, row as u32, data),
            |s| {
                s.candidates[row] = data;
                0
            }
        )?;
        Ok(())
    }
    fn reserve(&mut self, meter: &mut Meter, first: usize, count: usize) -> Step<bool> {
        transact!(
            self,
            meter,
            |db| tx::reserve::bind(db, first as u32, count as u32),
            |s| { reserve(&mut s.grid, &s.candidates[first..], count)? }
        )
    }
}

fn reserve(grid: &mut [u32], blocks: &[tx::Block], count: usize) -> Step<bool> {
    if count > blocks.len() * 4 {
        return Err(Fault::Capacity);
    }
    let pairs = blocks
        .iter()
        .flat_map(|b| [b.a, b.b, b.c, b.d])
        .take(count)
        .map(|p| {
            (
                (p >> 16) as usize,
                (u32::MAX >> ((p >> 5) & 31)) << (p & 31),
            )
        });
    for (word, mask) in pairs.clone() {
        if *grid.get(word).ok_or(Fault::Invalid)? & mask != 0 {
            return Ok(false);
        }
    }
    for (word, mask) in pairs {
        grid[word] |= mask;
    }
    Ok(true)
}
fn commit_path<B: Backend>(
    id: usize,
    local: &mut Local,
    client: &mut Client<'_, '_, B>,
    meter: &mut Meter,
) -> Step<bool> {
    let first = (STAGE / 4) * id;
    let count = local.pack()?;
    for i in (0..count).step_by(4) {
        client.stage(meter, first + i / 4, &local.pairs[i..i + 4])?;
    }
    client.reserve(meter, first, count)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let app = App::parse(
                [
                    SMALL,
                    include_str!(
                        "../../../../bench/stamp/inputs/labyrinth/random-x48-y48-z3-n64.txt"
                    ),
                ][variant],
            )
            .unwrap();
            let mut local = app.local(0);
            let mut cells = app.initial();
            let mut labels = vec![0u8; app.dims.iter().product()];
            for pair in &app.jobs {
                labels[pair.src] = 1;
                labels[pair.dst] = 1;
            }
            let mut successes = 0;
            for (i, job) in app.jobs.iter().copied().enumerate() {
                local.grid.copy_from_slice(&cells.grid);
                let start = local.points.len();
                local.searches += 1;
                if app.search(&mut local, job, || Ok(())).unwrap() {
                    successes += 1;
                    local.pack().unwrap();
                    for &p in &local.path[1..local.path.len() - 1] {
                        assert_eq!(labels[p], 0);
                        labels[p] = successes + 1;
                        cells.grid[p / 32] |= bit(p);
                    }
                    local.points.extend_from_slice(&local.path);
                }
                local.results.push((i, start..local.points.len()));
                cells.head += 1;
            }
            assert_eq!(successes, routed);
            assert_eq!(hex(Sha256::digest(&labels)), digest);
            cells.published[0] = u32::from(successes) + 1;
            let details = app.verify(&cells, &[local]).unwrap();
            let counts = &details["request_counts"];
            assert_eq!(counts["pop"], app.jobs.len() + 1);
            assert_eq!(counts["publish"], 1);
            assert_eq!(counts["reserve"], routed);
            assert_eq!(
                counts["copy_grid"],
                app.jobs.len() * labels.len().div_ceil(256)
            );
            assert!(counts["stage"].as_u64().unwrap() >= u64::from(routed));
        }
    }

    #[test]
    fn full_candidate_reuses_the_context_and_combines_disjoint_runs() {
        // The production grid and the backend's store exceed the default test stack.
        thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(|| {
                let first = ROWS - STAGE / 4;
                let mut initial = App::parse(SMALL).unwrap().initial();
                initial.grid.fill(0);
                for (i, block) in initial.candidates[first..].iter_mut().enumerate() {
                    let run = (i as u32) << 16 | (31 << 5);
                    *block = candidate(&[run, run | 2, run | 4, run | 31]);
                }
                // Another issuer's candidate conflicts only on the last bit.
                initial.candidates.copy_within(first.., 0);
                let end = STAGE / 4 - 1;
                initial.candidates[end].d -= 1;
                initial.grid[end] = bit(30);
                let mut expected = initial.grid;
                assert!(!reserve(&mut expected, &initial.candidates, STAGE).unwrap());
                assert_eq!(expected, initial.grid);
                assert!(reserve(&mut expected, &initial.candidates[first..], STAGE).unwrap());
                assert!(expected[..end].iter().all(|&v| v == 0x8000_0015));
                assert_eq!(expected[end], 0xc000_0015);

                let db = tx::Stm::<stm_backends::Tl2>::with_initial(initial).unwrap();
                let mut cx = tx::Context::<stm_backends::Tl2>::new();
                let policy = stm::Policy::max_attempts(1)
                    .unwrap()
                    .with_instruction_budget(tx::reserve::K);
                let mut issue = |first: usize, count| {
                    tx::reserve::bind(&db, first as u32, count)
                        .unwrap()
                        .run(&mut cx, policy)
                        .result
                };
                assert_eq!(
                    issue(0, STAGE as u32 + 1),
                    Err(stm::containers::Failure::Stm(stm::Fault::OutOfBounds))
                );
                assert_eq!(issue(0, STAGE as u32), Ok(false));
                assert_eq!(issue(0, 0), Ok(true));
                assert_eq!(issue(first, STAGE as u32), Ok(true));
                assert_eq!(db.into_values().grid, expected);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn last_conflict_does_not_publish_a_prefix() {
        let mut grid = [0, 0, 1];
        let block = candidate(&[31 << 5, (1 << 16) | (31 << 5), (2 << 16) | (31 << 5), 0]);
        assert!(!reserve(&mut grid, &[block], 3).unwrap());
        assert_eq!(grid, [0, 0, 1]);
        assert!(reserve(&mut grid, &[block], 2).unwrap());
        assert_eq!(grid, [1, 1, 1]);
    }
}
