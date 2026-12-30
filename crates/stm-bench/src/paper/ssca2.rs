//! STAMP SSCA2 kernel 1. Directed multigraph and implied reverse edges.
use super::*;

const MAX: usize = 1 << 20;
const NO_EDGE: u32 = u32::MAX;

stm::stm_module! {
    pub mod tx {
        pub shared {
            vertices:u32,
            directed:u32,
            head:[u32;1048576],
            degree:[u32;1048576],
        }
        pub transaction extent(n:u32) -> u32 {
            if read(vertices)<n { write(vertices,n); }
            read(vertices)
        }
        pub transaction contribute(n:u32) -> u32 {
            let total=read(directed)+n;
            write(directed,total);
            total
        }
        pub transaction imply(v:u32, edge:u32) -> u32 {
            let old=read(head[v]);
            let count=read(degree[v])+1;
            write(degree[v],count);
            write(head[v],edge);
            old
        }
    }
}
paper_app!(vertices, directed, head, degree);

fn generate(scale: u32) -> Vec<u64> {
    let n = 1usize << scale;
    let max = 1usize << (scale / 3);
    let mut rng = Mt::new(0);
    let mut perm: Vec<usize> = (0..n).collect();
    for i in 0..n {
        let j = i + rng.next() as usize % (n - i);
        perm.swap(i, j);
    }
    let estimate = (3 * n).div_ceil(2 * max.div_ceil(2));
    let sizes: Vec<_> = (0..estimate)
        .map(|_| 1 + rng.next() as usize % max)
        .collect();
    let mut clique = vec![0; n];
    let mut edges = Vec::with_capacity(n * (max / 3 + 3));
    let mut push = |a: usize, b: usize| edges.push((perm[a] as u64) << 32 | perm[b] as u64);
    let mut base = 0;
    for size in sizes {
        if base == n {
            break;
        }
        let size = size.min(n - base);
        clique[base..base + size].fill(base);
        for i in 0..size {
            for j in 0..i {
                if rng.next() % 1000 >= 500 {
                    push(base + i, base + j);
                } else {
                    push(base + j, base + i);
                }
            }
        }
        // At -u1.0 none of these candidates can add a parallel edge, but
        // the random draws affect all subsequent cliques.
        if size != 1 {
            for _ in 0..rng.next() as usize % (6 * size) {
                let i = rng.next() as usize % size;
                let j = rng.next() as usize % size;
                if i != j {
                    rng.next();
                }
            }
        }
        base += size;
    }
    assert_eq!(base, n);
    for i in 0..n {
        let mut probability = 1f32;
        for k in 0..scale {
            let distance = 1usize << k;
            // The original subtraction is unsigned and wraps modulo n.
            for target in [(i + distance) % n, i.wrapping_sub(distance) % n] {
                if (rng.next() % 1000) as f32 / 1000. <= probability && clique[i] != clique[target]
                {
                    for _ in 0..1 + rng.next() % 3 {
                        push(i, target);
                    }
                }
            }
            probability *= 0.5;
        }
    }
    edges.sort_unstable();
    edges
}

const EDGES_SHA: &str = "6be86e77b20097debd3dadccb64cc90e167ba1910c977e3fbba8889f94fbfe7e";
const SMOKE_SHA: &str = "dcddad18257d2d721b631dc2fd075530becffbea816e6813e7bd51d259b5b72e";

fn canonical(scale: u32) -> Vec<u8> {
    let edges = generate(scale);
    let mut bytes = Vec::with_capacity(edges.len() * 8);
    for e in edges {
        bytes.extend_from_slice(&e.to_le_bytes());
    }
    bytes
}

fn input(smoke: bool) -> Result<Vec<u8>> {
    if smoke {
        return Ok(canonical(12));
    }
    let path = std::path::Path::new("target/paper-stamp/ssca2-20.le");
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let bytes = canonical(20);
            ensure!(
                hex(Sha256::digest(&bytes)) == EDGES_SHA,
                "SSCA2 generator drift"
            );
            if path.parent().is_some_and(|p| p.is_dir()) {
                let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
                std::fs::write(&tmp, &bytes)?;
                std::fs::rename(tmp, path)?;
            }
            Ok(bytes)
        }
        Err(e) => Err(e.into()),
    }
}

struct App {
    hash: String,
    offsets: Vec<usize>,
    targets: Vec<u32>,
    workers: usize,
}

#[derive(Default, Clone, Copy)]
struct Edge {
    target: u32,
    raw: u32,
    previous: u32,
}

struct Local {
    outgoing: Vec<Edge>,
    offsets: Vec<usize>,
    directed: usize,
    implied: usize,
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        let scale = if case.smoke { 12 } else { 20 };
        let bytes = input(case.smoke)?;
        let hash = hex(Sha256::digest(&bytes));
        ensure!(
            hash == if case.smoke { SMOKE_SHA } else { EDGES_SHA },
            "SSCA2 edge hash mismatch"
        );
        let edges = bytes.as_chunks::<8>().0;
        ensure!(edges.len() < (u32::MAX as usize) / case.workers);
        let mut offsets = vec![0usize; (1 << scale) + 1];
        let mut targets = Vec::with_capacity(edges.len());
        for bytes in edges {
            let edge = u64::from_le_bytes(*bytes);
            offsets[(edge >> 32) as usize + 1] += 1;
            targets.push(edge as u32);
        }
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        Ok(Self {
            hash,
            offsets,
            targets,
            workers: case.workers,
        })
    }
    fn input_sha256(&self) -> String {
        self.hash.clone()
    }
    fn initial(&self) -> tx::Initial {
        tx::Initial {
            vertices: 0,
            directed: 0,
            head: [NO_EDGE; MAX],
            degree: [0; MAX],
        }
    }
    fn range(&self, id: usize) -> std::ops::Range<usize> {
        let n = self.offsets.len() - 1;
        id * n / self.workers..(id + 1) * n / self.workers
    }
    fn local(&self, id: usize) -> Local {
        let range = self.range(id);
        let cap = self.offsets[range.end] - self.offsets[range.start];
        Local {
            outgoing: prefault(vec![Edge::default(); cap]),
            offsets: prefault(vec![0; range.len() + 1]),
            directed: 0,
            implied: 0,
        }
    }
    fn row(&self, v: usize) -> &[u32] {
        &self.targets[self.offsets[v]..self.offsets[v + 1]]
    }
    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> Step<()> {
        let range = self.range(id);
        let extent = range.end as u32;
        transact!(client, meter, |db| tx::extent::bind(db, extent), |s| {
            s.vertices = s.vertices.max(extent);
            s.vertices
        })?;
        meter.barrier()?;
        for (i, src) in range.clone().enumerate() {
            if i % 1024 == 0 {
                meter.inspect()?;
            }
            let row = self.row(src);
            for (pos, &target) in row.iter().enumerate() {
                if pos == 0 || row[pos - 1] != target {
                    local.outgoing[local.directed] = Edge {
                        target,
                        raw: (self.offsets[src] + pos) as u32,
                        previous: NO_EDGE,
                    };
                    local.directed += 1;
                }
            }
            local.offsets[i + 1] = local.directed;
        }
        let directed = local.directed as u32;
        transact!(
            client,
            meter,
            |db| tx::contribute::bind(db, directed),
            |s| {
                s.directed = s.directed.checked_add(directed).ok_or(Fault::Capacity)?;
                s.directed
            }
        )?;
        meter.barrier()?;
        for (i, src) in range.enumerate() {
            if i % 512 == 0 {
                meter.inspect()?;
            }
            for k in local.offsets[i]..local.offsets[i + 1] {
                let edge = &mut local.outgoing[k];
                let v = edge.target as usize;
                if self.row(v).binary_search(&(src as u32)).is_err() {
                    let ptr = (k * self.workers + id) as u32;
                    edge.previous = transact!(
                        client,
                        meter,
                        |db| tx::imply::bind(db, edge.target, ptr),
                        |s| {
                            let old = s.head[v];
                            let count = s.degree[v].checked_add(1).ok_or(Fault::Capacity)?;
                            s.degree[v] = count;
                            s.head[v] = ptr;
                            old
                        }
                    )?;
                    local.implied += 1;
                }
            }
        }
        Ok(())
    }
    fn verify(&self, state: &tx::Initial, locals: &[Local]) -> Result<Value> {
        let n = self.offsets.len() - 1;
        let mut implied = 0usize;
        let mut directed = 0usize;
        ensure!(state.vertices as usize == n);
        // A link is uniquely identified by (worker, offset). Mark every
        // published edge, then check the marks against the input independently.
        let mut seen: Vec<_> = locals.iter().map(|l| vec![0u8; l.directed]).collect();
        // Interleave independent chains to avoid serial memory latency.
        for base in (0..n).step_by(32) {
            let mut links = [NO_EDGE; 32];
            links.copy_from_slice(&state.head[base..base + 32]);
            let mut degrees = [0u32; 32];
            let mut pending = u32::MAX;
            while pending != 0 {
                let mut remaining = pending;
                while remaining != 0 {
                    let i = remaining.trailing_zeros() as usize;
                    remaining &= remaining - 1;
                    let link = links[i];
                    if link == NO_EDGE {
                        ensure!(degrees[i] == state.degree[base + i]);
                        implied += degrees[i] as usize;
                        pending &= !(1 << i);
                        continue;
                    }
                    let id = link as usize % self.workers;
                    let k = link as usize / self.workers;
                    ensure!(k < locals[id].directed && seen[id][k] == 0);
                    let edge = locals[id].outgoing[k];
                    ensure!(edge.target as usize == base + i);
                    seen[id][k] = 1;
                    links[i] = edge.previous;
                    degrees[i] += 1;
                }
            }
        }
        // Hash one membership byte per directed edge in canonical order.
        // Expected hashes come from an independent scan of the C generator.
        let mut membership = Sha256::new();
        for (id, local) in locals.iter().enumerate() {
            for (i, src) in self.range(id).enumerate() {
                let mut k = local.offsets[i];
                let row = self.row(src);
                for (j, &v) in row.iter().enumerate() {
                    if j > 0 && row[j - 1] == v {
                        continue;
                    }
                    ensure!(k < local.directed);
                    let edge = local.outgoing[k];
                    ensure!(edge.target == v && edge.raw as usize == self.offsets[src] + j);
                    k += 1;
                }
                ensure!(k == local.offsets[i + 1]);
            }
            directed += local.directed;
            membership.update(&seen[id]);
        }
        let expected = if n == MAX {
            "ad214c837938f6bc36ee696971a50003fbc234a4815ff7599355a4c5b91fe9f4"
        } else {
            "cf72d57c4a2e0dcad3f59d5c3565e93fb9415ef024be1cc6928b79c3d90559e4"
        };
        ensure!(
            hex(membership.finalize()) == expected,
            "SSCA2 implied edges differ from C oracle"
        );
        ensure!(
            state.directed as usize == directed
                && implied == locals.iter().map(|l| l.implied).sum::<usize>()
        );
        Ok(
            json!({"units":self.targets.len(),"success":implied,"directed":directed,"vertices":n,
            "parallel":self.targets.len()-directed,"implied":implied,"iterations":1,
            "max_in_degree":state.degree[..n].iter().max()}),
        )
    }
}

#[test]
fn sequential_generator_matches_original_c_endpoints() {
    let bytes = canonical(12);
    assert_eq!(bytes.len(), 30115 * 8);
    assert_eq!(hex(Sha256::digest(&bytes)), SMOKE_SHA);
}
