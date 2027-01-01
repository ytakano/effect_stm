//! STAMP Genome with interned, lexicographically ordered 64-mers.
use super::*;

const LEN: usize = 64;
const BUCKETS: usize = 4096;
const MAX: usize = 16384;
const EMPTY: u32 = MAX as u32;

stm::stm_module! {
    pub mod tx {
        pub shared {
            seen: [u32; 16385],
            heads: [u32; 262144],
            links: [u32; 1048576],
            start: [u32; 16384],
            end: [u32; 16384],
            next: [u32; 16384],
        }
        pub transaction collect(a:u32,b:u32,c:u32,d:u32,e:u32,f:u32,g:u32,h:u32,i:u32,j:u32,k:u32,l:u32) -> u32 {
            if read(seen[a]) == 0 { write(seen[a],1); }
            if read(seen[b]) == 0 { write(seen[b],1); }
            if read(seen[c]) == 0 { write(seen[c],1); }
            if read(seen[d]) == 0 { write(seen[d],1); }
            if read(seen[e]) == 0 { write(seen[e],1); }
            if read(seen[f]) == 0 { write(seen[f],1); }
            if read(seen[g]) == 0 { write(seen[g],1); }
            if read(seen[h]) == 0 { write(seen[h],1); }
            if read(seen[i]) == 0 { write(seen[i],1); }
            if read(seen[j]) == 0 { write(seen[j],1); }
            if read(seen[k]) == 0 { write(seen[k],1); }
            if read(seen[l]) == 0 { write(seen[l],1); }
            0
        }
        pub transaction init(x:u32) -> bool {
            if read(seen[x]) == 0 { return false; }
            write(start[x],x);
            write(end[x],x);
            true
        }
        pub transaction index(bucket:u32, slot:u32, x:u32) -> u32 {
            let prev = read(heads[bucket]);
            write(links[slot],prev);
            write(heads[bucket],x);
            prev
        }
        pub transaction head(bucket:u32) -> u32 { read(heads[bucket]) }
        pub transaction probe(x:u32, y:u32, equal:bool) -> u32 {
            let after = read(links[y*64+62]);
            if equal {
                let first = read(start[x]);
                let last = read(end[y]);
                if first == y { return after; }
                if read(start[y]) != y { return after; }
                if read(next[x]) != 16384 { return after; }
                write(next[x],y);
                write(start[y],first);
                write(start[last],first);
                write(end[first],last);
                return 16385;
            }
            after
        }
        pub transaction origin(x:u32) -> bool { read(start[x]) == x }
        pub transaction successor(x:u32) -> u32 { read(next[x]) }
    }
}
paper_app!(seen, heads, links, start, end, next);

struct App {
    gene: Vec<u8>,
    dictionary: Vec<[u8; LEN]>,
    fragments: Vec<u16>,
    hash: String,
}

#[derive(Default)]
struct Local {
    unique: usize,
    processed: usize,
    matches: usize,
    probes: usize,
    result: Vec<u8>,
}

fn bucket_hash(bytes: &[u8]) -> usize {
    bytes.iter().fold(0usize, |h, &c| {
        h.wrapping_mul(65599).wrapping_add(c as usize)
    }) % BUCKETS
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        let (length, count) = if case.smoke {
            (512, 16384)
        } else {
            (MAX, 1 << 24)
        };
        Self::generate(length, count)
    }
    fn generate(length: usize, count: usize) -> Result<Self> {
        let mut rng = Mt::new(0);
        let gene: Vec<u8> = (0..length)
            .map(|_| b"acgt"[(rng.next() % 4) as usize])
            .collect();
        let mut dictionary: Vec<[u8; LEN]> =
            gene.windows(LEN).map(|s| s.try_into().unwrap()).collect();
        dictionary.sort_unstable();
        // Both fixed inputs have full coverage and unambiguous 63-base
        // overlaps. Reject other inputs instead of assuming that property.
        let mut keys: Vec<_> = gene.windows(LEN - 1).collect();
        keys.sort_unstable();
        ensure!(keys.windows(2).all(|w| w[0] != w[1]), "ambiguous overlap");
        let ids: Vec<u16> = gene
            .windows(LEN)
            .map(|s| {
                dictionary
                    .binary_search_by(|v| v.as_slice().cmp(s))
                    .unwrap() as u16
            })
            .collect();
        let mut covered = vec![false; ids.len()];
        let mut fragments = Vec::with_capacity(count);
        let mut hash = Sha256::new();
        hash.update(&gene);
        for _ in 0..count {
            let offset = rng.next() as usize % ids.len();
            covered[offset] = true;
            fragments.push(ids[offset]);
            hash.update((offset as u16).to_le_bytes());
        }
        ensure!(covered.into_iter().all(|x| x), "incomplete 64-mer coverage");
        Ok(Self {
            gene,
            dictionary,
            fragments,
            hash: hex(hash.finalize()),
        })
    }

    fn input_sha256(&self) -> String {
        self.hash.clone()
    }
    fn initial(&self) -> tx::Initial {
        let mut seen = [0; MAX + 1];
        seen[MAX] = 1;
        tx::Initial {
            seen,
            heads: [EMPTY; BUCKETS * LEN],
            links: [EMPTY; MAX * LEN],
            start: [EMPTY; MAX],
            end: [EMPTY; MAX],
            next: [EMPTY; MAX],
        }
    }
    fn local(&self, id: usize) -> Local {
        Local {
            result: prefault(vec![0; if id == 0 { self.gene.len() } else { 0 }]),
            ..Local::default()
        }
    }
    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> Step<()> {
        let p = meter.workers();
        let n = self.fragments.len();
        for chunk in self.fragments[id * n / p..(id + 1) * n / p].chunks(12) {
            let mut keys = [EMPTY; 12];
            for (slot, &key) in keys.iter_mut().zip(chunk) {
                *slot = u32::from(key);
            }
            let [a, b, c, d, e, f, g, h, i, j, k, l] = keys;
            transact!(
                client,
                meter,
                |db| tx::collect::bind(db, a, b, c, d, e, f, g, h, i, j, k, l),
                |s| {
                    for key in keys {
                        let cell = &mut s.seen[key as usize];
                        if *cell == 0 {
                            *cell = 1;
                        }
                    }
                    0u32
                }
            )?;

            local.processed += chunk.len();
        }
        meter.barrier()?;
        let range = (id..self.dictionary.len()).step_by(p);
        for index in range.clone() {
            let x = index as u32;
            let present = transact!(client, meter, |db| tx::init::bind(db, x), |s| {
                if s.seen[index] != 0 {
                    s.start[index] = x;
                    s.end[index] = x;
                    true
                } else {
                    false
                }
            })?;
            if !present {
                return Err(Fault::Invalid);
            }
            local.unique += 1;
            let mut h = 0usize;
            for (j, &base) in self.dictionary[index].iter().enumerate() {
                h = h.wrapping_mul(65599).wrapping_add(base as usize);
                let bucket = j * BUCKETS + h % BUCKETS;
                let node = index * LEN + j;
                transact!(
                    client,
                    meter,
                    |db| tx::index::bind(db, bucket as u32, node as u32, x),
                    |s| {
                        let prev = s.heads[bucket];
                        s.links[node] = prev;
                        s.heads[bucket] = x;
                        prev
                    }
                )?;
            }
        }
        meter.barrier()?;
        for index in range {
            let x = index as u32;
            let suffix = &self.dictionary[index][1..];
            let bucket = (LEN - 2) * BUCKETS + bucket_hash(suffix);
            let mut y = transact!(client, meter, |db| tx::head::bind(db, bucket as u32), |s| {
                s.heads[bucket]
            })?;
            while y != EMPTY {
                let j = y as usize;
                let equal = &self.dictionary[j][..LEN - 1] == suffix;
                local.probes += 1;
                let after = transact!(client, meter, |db| tx::probe::bind(db, x, y, equal), |s| {
                    let after = s.links[j * LEN + LEN - 2];
                    if equal && s.start[index] != y && s.start[j] == y && s.next[index] == EMPTY {
                        let first = s.start[index];
                        let last = s.end[j];
                        s.next[index] = y;
                        s.start[j] = first;
                        s.start[last as usize] = first;
                        s.end[first as usize] = last;
                        EMPTY + 1
                    } else {
                        after
                    }
                })?;
                if after == EMPTY + 1 {
                    local.matches += 1;
                    break;
                }
                y = after;
            }
        }
        meter.barrier()?;
        if id == 0 {
            for j in 0..self.dictionary.len() {
                let mut x = j as u32;
                if transact!(client, meter, |db| tx::origin::bind(db, x), |s| {
                    s.start[j] == x
                })? {
                    local.result[..LEN].copy_from_slice(&self.dictionary[j]);
                    for slot in &mut local.result[LEN..] {
                        x = transact!(client, meter, |db| tx::successor::bind(db, x), |s| {
                            s.next[x as usize]
                        })?;
                        *slot = self.dictionary.get(x as usize).ok_or(Fault::Invalid)?[LEN - 1];
                    }
                    return Ok(());
                }
            }
            return Err(Fault::Invalid);
        }
        Ok(())
    }
    fn verify(&self, state: &tx::Initial, locals: &[Local]) -> Result<Value> {
        let unique: usize = locals.iter().map(|l| l.unique).sum();
        let units: usize = locals.iter().map(|l| l.processed).sum();
        let matched: usize = locals.iter().map(|l| l.matches).sum();
        ensure!(
            unique == self.dictionary.len()
                && matched + 1 == unique
                && units == self.fragments.len()
        );
        ensure!(locals[0].result == self.gene, "gene mismatch");
        ensure!(state.seen[..unique].iter().all(|&x| x == 1));
        let mut visited = vec![false; unique];
        for j in 0..LEN {
            visited.fill(false);
            for (bucket, &first) in state.heads[j * BUCKETS..(j + 1) * BUCKETS]
                .iter()
                .enumerate()
            {
                let mut node = first;
                while node != EMPTY {
                    let x = node as usize;
                    ensure!(x < unique && !visited[x]);
                    visited[x] = true;
                    ensure!(bucket_hash(&self.dictionary[x][..=j]) == bucket);
                    node = state.links[x * LEN + j];
                }
            }
            ensure!(visited.iter().all(|&v| v));
        }
        Ok(
            json!({"units":units,"success":unique,"matches":matched,"iterations":1,"overlap":63,
            "probes":locals.iter().map(|l|l.probes).sum::<usize>(),"reconstructed_bases":self.gene.len(),"exact":true}),
        )
    }
}

#[test]
fn interned_segments_preserve_original_sampling() {
    let app = App::generate(512, 16384).unwrap();
    let mut stream = Mt::new(0);
    for &base in &app.gene {
        assert_eq!(base, b"acgt"[(stream.next() % 4) as usize]);
    }
    for &key in &app.fragments {
        let start = stream.next() as usize % (512 - LEN + 1);
        assert_eq!(app.dictionary[key as usize], app.gene[start..start + LEN]);
    }
    assert!(App::generate(512, 1).is_err());
}
