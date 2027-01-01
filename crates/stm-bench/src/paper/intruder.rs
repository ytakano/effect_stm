//! STAMP Intruder. See bench/stamp/inputs/LICENSE for the signature list.
use super::*;

const SIGNATURES: &str = include_str!("../../../../bench/stamp/inputs/intruder-signatures.txt");
const FLOWS: usize = 262_144;
const LENGTH: usize = 128;

stm::stm_module! {
    pub mod tx {
        pub shared {
            cursor: u32,
            head: u32,
            tail: u32,
            queue: [u32; 262144],
            received: [u32; 1048576],
            counts: [u32; 262144],
        }

        pub transaction capture(limit: u32) -> u32 {
            let i = read(cursor);
            if i < limit { write(cursor, i + 1); }
            i
        }

        pub transaction assemble(flow: u32, fragment: u32, total: u32) -> bool {
            let word = flow * 4 + fragment / 32;
            let bit = 1 << (fragment % 32);
            let mask = read(received[word]);
            check((mask & bit) == 0);
            let n = read(counts[flow]) + 1;
            write(received[word], mask | bit);
            write(counts[flow], n);
            if n == total {
                let end = read(tail);
                write(queue[end], flow);
                write(tail, end + 1);
            }
            n == total
        }

        pub transaction take() -> u32 {
            let i = read(head);
            if i == read(tail) { return 262144; }
            let flow = read(queue[i]);
            write(head, i + 1);
            flow
        }
    }
}

paper_app!(cursor, head, tail, queue, received, counts);

struct Packet {
    flow: u32,
    offset: u32,
    index: u8,
    count: u8,
    len: u8,
}

impl Packet {
    fn bytes<'a>(&self, payload: &'a [u8]) -> &'a [u8] {
        let start = self.offset as usize;
        &payload[start..start + usize::from(self.len)]
    }

    fn insert(&self, state: &mut tx::Initial) -> Step<bool> {
        let flow = self.flow as usize;
        let bit = 1 << (self.index % 32);
        let mask = &mut state.received[4 * flow + usize::from(self.index / 32)];
        if *mask & bit != 0 {
            return Err(Fault::Invalid);
        }
        let n = state.counts[flow].checked_add(1).ok_or(Fault::Capacity)?;
        let ready = n == u32::from(self.count);
        if ready {
            *state
                .queue
                .get_mut(state.tail as usize)
                .ok_or(Fault::Capacity)? = self.flow;
            state.tail += 1;
        }
        *mask |= bit;
        state.counts[flow] = n;
        Ok(ready)
    }
}

struct Flow {
    first: usize,
    count: usize,
    expected: [u8; LENGTH],
    attack: bool,
}

struct App {
    dictionary: Vec<&'static str>,
    packets: Vec<Packet>,
    payload: Vec<u8>,
    // Map (flow, fragment) to the immutable packet in the shuffled stream.
    slots: Vec<u32>,
    flows: Vec<Flow>,
    hash: String,
}

struct Local {
    decoded: Vec<[u8; LENGTH]>,
    detected: Vec<u8>,
    ready: usize,
    processed: usize,
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        Self::generate(if case.smoke { 256 } else { FLOWS })
    }

    fn generate(n: usize) -> Result<Self> {
        let dictionary: Vec<_> = SIGNATURES.lines().collect();
        ensure!(
            dictionary.len() == 71 && dictionary.iter().all(|s| (1..=LENGTH).contains(&s.len()))
        );
        let mut rng = Mt::new(1);
        let mut packets = Vec::with_capacity(32 * n);
        let mut flows = Vec::with_capacity(n);
        let mut payload = Vec::with_capacity(64 * n);
        for flow in 0..n {
            let mut expected = [0; LENGTH];
            let len = if rng.next() % 100 < 10 {
                let sig = dictionary[rng.next() as usize % dictionary.len()].as_bytes();
                expected[..sig.len()].copy_from_slice(sig);
                sig.len()
            } else {
                let len = 1 + rng.next() as usize % LENGTH;
                for byte in &mut expected[..len] {
                    *byte = b' ' + (rng.next() % 95) as u8;
                }
                len
            };
            let count = 1 + rng.next() as usize % len;
            let stride = len / count;
            let lowercase = std::str::from_utf8(&expected[..len])?.to_ascii_lowercase();
            let attack = SIGNATURES.lines().any(|s| lowercase.contains(s));
            flows.push(Flow {
                first: packets.len(),
                count,
                expected,
                attack,
            });
            for index in 0..count {
                let start = index * stride;
                let end = if index + 1 == count {
                    len
                } else {
                    start + stride
                };
                packets.push(Packet {
                    flow: flow as u32,
                    offset: payload.len() as u32,
                    index: index as u8,
                    count: count as u8,
                    len: (end - start) as u8,
                });
                payload.extend_from_slice(&expected[start..end]);
            }
        }
        for _ in 0..packets.len() {
            let i = rng.next() as usize % packets.len();
            let j = rng.next() as usize % packets.len();
            packets.swap(i, j);
        }
        let mut slots = vec![0; packets.len()];
        let mut digest = Sha256::new();
        digest.update(SIGNATURES);
        for (i, p) in packets.iter().enumerate() {
            slots[flows[p.flow as usize].first + usize::from(p.index)] = i as u32;
            digest.update(p.flow.to_le_bytes());
            digest.update([p.index, p.count, p.len]);
            digest.update(p.bytes(&payload));
        }
        Ok(Self {
            dictionary,
            packets,
            payload,
            flows,
            slots,
            hash: hex(digest.finalize()),
        })
    }

    fn input_sha256(&self) -> String {
        self.hash.clone()
    }

    fn initial(&self) -> tx::Initial {
        tx::Initial {
            cursor: 0,
            head: 0,
            tail: 0,
            queue: [0; FLOWS],
            received: [0; 4 * FLOWS],
            counts: [0; FLOWS],
        }
    }

    fn local(&self, _id: usize) -> Local {
        Local {
            decoded: prefault(vec![[0; LENGTH]; self.flows.len()]),
            detected: prefault(vec![0; self.flows.len()]),
            ready: 0,
            processed: 0,
        }
    }

    fn decode(&self, flow: usize, local: &mut Local) -> Step<()> {
        let row = self.flows.get(flow).ok_or(Fault::Invalid)?;
        if local.detected[flow] != 0 {
            return Err(Fault::Invalid);
        }
        let data = &mut local.decoded[flow];
        let mut len = 0;
        for &index in &self.slots[row.first..row.first + row.count] {
            let bytes = self.packets[index as usize].bytes(&self.payload);
            data[len..len + bytes.len()].copy_from_slice(bytes);
            len += bytes.len();
        }
        let mut lower = *data;
        lower[..len].make_ascii_lowercase();
        let text = std::str::from_utf8(&lower[..len]).map_err(|_| Fault::Invalid)?;
        let attack = self.dictionary.iter().any(|&sig| text.contains(sig));
        local.detected[flow] = 1 + u8::from(attack);
        Ok(())
    }

    fn work<B: Backend>(
        &self,
        _id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> Step<()> {
        let limit = self.packets.len() as u32;
        loop {
            let index = transact!(client, meter, |db| tx::capture::bind(db, limit), |s| {
                let i = s.cursor;
                if i < limit {
                    s.cursor += 1;
                }
                i
            })?;
            if index == limit {
                break;
            }
            let p = self.packets.get(index as usize).ok_or(Fault::Invalid)?;
            let ready = transact!(
                client,
                meter,
                |db| tx::assemble::bind(db, p.flow, u32::from(p.index), u32::from(p.count)),
                |s| { p.insert(s)? }
            )?;
            local.ready += usize::from(ready);
            local.processed += 1;
            let flow = transact!(client, meter, |db| tx::take::bind(db), |s| {
                if s.head == s.tail {
                    FLOWS as u32
                } else {
                    let flow = s.queue[s.head as usize];
                    s.head += 1;
                    flow
                }
            })? as usize;
            if flow != FLOWS {
                self.decode(flow, local)?;
            }
        }
        Ok(())
    }

    fn verify(&self, state: &tx::Initial, locals: &[Local]) -> Result<Value> {
        let n = self.flows.len();
        ensure!(state.cursor as usize == self.packets.len());
        ensure!(locals.iter().map(|l| l.processed).sum::<usize>() == self.packets.len());
        ensure!(state.head as usize == n && state.tail == state.head);
        ensure!(locals.iter().map(|l| l.ready).sum::<usize>() == n);
        let mut queued = vec![false; n];
        for &flow in &state.queue[..n] {
            ensure!(
                (flow as usize) < n && !std::mem::replace(&mut queued[flow as usize], true),
                "invalid or duplicate Intruder queue entry"
            );
        }
        for (i, row) in self.flows.iter().enumerate() {
            ensure!(state.counts[i] as usize == row.count);
            for j in 0..4 {
                let bits = row.count.saturating_sub(32 * j).min(32);
                ensure!(
                    state.received[4 * i + j] == ((1u64 << bits) - 1) as u32,
                    "missing Intruder fragment for flow {i}"
                );
            }
            let mut matches = locals.iter().filter(|l| l.detected[i] != 0);
            let l = matches.next().context("missing Intruder detection")?;
            ensure!(
                matches.next().is_none()
                    && l.detected[i] == 1 + u8::from(row.attack)
                    && l.decoded[i] == row.expected,
                "incorrect Intruder flow {i}"
            );
        }
        Ok(
            json!({"units": n, "success": n, "packets": self.packets.len(),
            "signature_matches": self.flows.iter().filter(|r| r.attack).count()}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffled_fragments_reconstruct_exact_bytes_and_signatures() {
        let app = App::generate(256).unwrap();
        let mut local = app.local(0);
        for (i, flow) in app.flows.iter().enumerate() {
            app.decode(i, &mut local).unwrap();
            assert_eq!(local.decoded[i], flow.expected);
            assert_eq!(local.detected[i], 1 + u8::from(flow.attack));
            assert!(app.decode(i, &mut local).is_err());
        }
        assert!(app.flows.iter().any(|f| f.count > 96));
    }
}
