//! STAMP Intruder. The immutable packet stream and signatures are prepared once.
//! The original signature list is distributed under bench/stamp/inputs/LICENSE.
//! Each fragment updates the assembly buffer and may enqueue one completed flow.

use super::mt::Mt;
use super::*;
use sha2::{Digest, Sha256};

const SIGNATURES: &str = include_str!("../../../../bench/stamp/inputs/intruder-signatures.txt");
const MAX_FLOWS: usize = 4096;
const CAPTURE: usize = 0;
const HEAD: usize = 1;
const TAIL: usize = 2;
const QUEUE: usize = 3;
const TABLE: usize = QUEUE + MAX_FLOWS;
const WIDTH: usize = 5;
const N: usize = TABLE + WIDTH * MAX_FLOWS;
const BUDGET: u32 = 256;

stm::stm_module! {
    pub mod tx {
        pub transaction stamp_reset(cell: Var<u32>, value: u32) -> u32 {
            write(cell, value);
            0
        }

        pub transaction capture(cursor: Var<u32>, count: u32) -> u32 {
            let i = read(cursor);
            if i < count { write(cursor, i + 1); }
            i
        }

        pub struct Fragment { flow: u32, bit: u32, full: u32, a: u32, b: u32, c: u32, d: u32 }
        pub transaction assemble(
            row: Array<5, u32>, tail: Var<u32>, queue: Array<4096, u32>, packet: Fragment
        ) -> u32 {
            let mask = read(row[0]);
            check((mask & packet.bit) == 0);
            let next = mask | packet.bit;
            write(row[0], next);
            if !(packet.a == 0) { write(row[1], read(row[1]) | packet.a); }
            if !(packet.b == 0) { write(row[2], read(row[2]) | packet.b); }
            if !(packet.c == 0) { write(row[3], read(row[3]) | packet.c); }
            if !(packet.d == 0) { write(row[4], read(row[4]) | packet.d); }
            if next == packet.full {
                let end = read(tail);
                write(queue[end], packet.flow);
                write(tail, end + 1);
            }
            next
        }

        pub struct Decoded { flow: u32, a: u32, b: u32, c: u32, d: u32 }
        pub transaction take(
            head: Var<u32>, tail: Var<u32>, queue: Array<4096, u32>, table: Array<20480, u32>
        ) -> Decoded {
            let index = read(head);
            if index == read(tail) {
                return Decoded { flow: 4096, a: 0, b: 0, c: 0, d: 0 };
            }
            let flow = read(queue[index]);
            let base = flow * 5;
            write(head, index + 1);
            Decoded {
                flow: flow, a: read(table[base + 1]), b: read(table[base + 2]),
                c: read(table[base + 3]), d: read(table[base + 4])
            }
        }

        pub transaction consumed(head: Var<u32>) -> u32 { read(head) }
    }
}

const _: () = assert!(
    tx::stamp_reset::K <= BUDGET
        && tx::capture::K <= BUDGET
        && tx::assemble::K <= BUDGET
        && tx::take::K <= BUDGET
        && tx::consumed::K <= BUDGET
);

stamp_app!(tx, N, App::details);

struct Packet {
    flow: u32,
    index: u8,
    count: u8,
    offset: u8,
    len: u8,
    data: [u8; 16],
}

impl Packet {
    fn fragment(&self) -> tx::Fragment {
        let mut bytes = [0; 16];
        let start = self.offset as usize;
        bytes[start..start + self.len as usize].copy_from_slice(&self.data[..self.len as usize]);
        let words: &[[u8; 4]; 4] = bytes.as_chunks::<4>().0.try_into().unwrap();
        let [a, b, c, d] = words.map(u32::from_le_bytes);
        tx::Fragment {
            flow: self.flow,
            bit: 1 << self.index,
            full: (1 << self.count) - 1,
            a,
            b,
            c,
            d,
        }
    }
}

struct Flow {
    data: [u8; 16],
    attack: bool,
    mask: u32,
}

struct App {
    dictionary: Vec<&'static [u8]>,
    packets: Vec<Packet>,
    expected: Vec<Flow>,
    hash: [u8; 32],
}

struct Local {
    // Zero is unobserved, one is clean, two is a signature match.
    detected: Vec<u8>,
    hash: [u8; 32],
    attacks: usize,
    ready: usize,
    packet_count: usize,
}

fn matches_signature(dictionary: &[&[u8]], mut bytes: [u8; 16]) -> bool {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let data = &mut bytes[..end];
    data.make_ascii_lowercase();
    dictionary
        .iter()
        .any(|sig| data.windows(sig.len()).any(|s| s == *sig))
}

fn unpack(decoded: tx::Decoded) -> [u8; 16] {
    let mut data = [0; 16];
    for (chunk, word) in data
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([decoded.a, decoded.b, decoded.c, decoded.d])
    {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    data
}

impl App {
    fn units_per_round(&self) -> usize {
        self.expected.len()
    }
    fn new(case: &Case) -> Result<Self> {
        Self::generate(case.variant, case.seed as u32)
    }

    fn generate(variant: usize, seed: u32) -> Result<Self> {
        let (flows, limit) = [(2048, 4), (4096, 16)][variant];
        let dictionary: Vec<_> = SIGNATURES.lines().map(str::as_bytes).collect();
        ensure!(dictionary.len() == 71 && dictionary.iter().all(|s| (1..=16).contains(&s.len())));
        let mut rng = Mt::new(seed);
        let mut packets = Vec::new();
        let mut expected = Vec::with_capacity(flows);
        for flow in 0..flows {
            let mut data = [0; 16];
            let length = if rng.next() % 100 < 10 {
                let sig = dictionary[rng.next() as usize % dictionary.len()];
                data[..sig.len()].copy_from_slice(sig);
                sig.len()
            } else {
                let n = 1 + rng.next() as usize % limit;
                for byte in &mut data[..n] {
                    *byte = b' ' + (rng.next() % 95) as u8;
                }
                n
            };
            // The sequential oracle sees the original string before fragmentation.
            let lowercase = std::str::from_utf8(&data[..length])?.to_ascii_lowercase();
            let attack = SIGNATURES.lines().any(|sig| lowercase.contains(sig));
            let count = 1 + rng.next() as usize % length.min(limit);
            let stride = length / count;
            expected.push(Flow {
                data,
                attack,
                mask: (1 << count) - 1,
            });
            for index in 0..count {
                let offset = index * stride;
                let len = if index + 1 == count {
                    length - offset
                } else {
                    stride
                };
                let mut fragment = [0; 16];
                fragment[..len].copy_from_slice(&data[offset..offset + len]);
                packets.push(Packet {
                    flow: flow as u32,
                    index: index as u8,
                    count: count as u8,
                    offset: offset as u8,
                    len: len as u8,
                    data: fragment,
                });
            }
        }
        for _ in 0..packets.len() {
            let i = rng.next() as usize % packets.len();
            let j = rng.next() as usize % packets.len();
            packets.swap(i, j);
        }
        let mut digest = Sha256::new();
        digest.update(SIGNATURES);
        for p in &packets {
            digest.update(p.flow.to_le_bytes());
            digest.update([p.index, p.count, p.offset, p.len]);
            digest.update(p.data);
        }
        Ok(Self {
            dictionary,
            packets,
            expected,
            hash: digest.finalize().into(),
        })
    }

    fn initial(&self) -> [u32; N] {
        [0; N]
    }

    fn local(&self, _id: usize) -> Local {
        Local {
            detected: vec![0; self.expected.len()],
            hash: self.hash,
            attacks: 0,
            ready: 0,
            packet_count: self.packets.len(),
        }
    }

    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> std::result::Result<(), Fault> {
        if meter.round == 0 {
            local.attacks = 0;
        }
        local.ready = 0;
        local.detected.fill(0);
        loop {
            if !meter.poll() {
                return Ok(());
            }
            let count = self.packets.len() as u32;
            let idx = transact!(
                client,
                meter,
                |db| tx::capture::bind(db, db.values().at(CAPTURE).unwrap(), count),
                |cells| {
                    let i = cells[CAPTURE];
                    if i < count {
                        cells[CAPTURE] += 1;
                    }
                    i
                }
            )?;
            if idx == count {
                break;
            }
            let packet = self
                .packets
                .get(idx as usize)
                .ok_or(Fault::Invalid)?
                .fragment();
            let base = TABLE + packet.flow as usize * WIDTH;
            let next = transact!(
                client,
                meter,
                |db| tx::assemble::bind(
                    db,
                    db.values().slice(base).unwrap(),
                    db.values().at(TAIL).unwrap(),
                    db.values().slice(QUEUE).unwrap(),
                    packet
                ),
                |cells| {
                    let mask = cells[base];
                    let next = mask | packet.bit;
                    if next == mask || (next == packet.full && cells[TAIL] as usize >= MAX_FLOWS) {
                        return Err(Fault::Invalid);
                    }
                    cells[base] = next;
                    for (i, word) in [packet.a, packet.b, packet.c, packet.d]
                        .into_iter()
                        .enumerate()
                    {
                        if word != 0 {
                            cells[base + i + 1] |= word;
                        }
                    }
                    if next == packet.full {
                        cells[QUEUE + cells[TAIL] as usize] = packet.flow;
                        cells[TAIL] += 1;
                    }
                    next
                }
            )?;
            local.ready += usize::from(next == packet.full);
            let decoded = transact!(
                client,
                meter,
                |db| tx::take::bind(
                    db,
                    db.values().at(HEAD).unwrap(),
                    db.values().at(TAIL).unwrap(),
                    db.values().slice(QUEUE).unwrap(),
                    db.values().slice(TABLE).unwrap()
                ),
                |cells| {
                    if cells[HEAD] == cells[TAIL] {
                        tx::Decoded {
                            flow: MAX_FLOWS as u32,
                            a: 0,
                            b: 0,
                            c: 0,
                            d: 0,
                        }
                    } else {
                        let flow = cells[QUEUE + cells[HEAD] as usize];
                        let base = TABLE + flow as usize * WIDTH;
                        cells[HEAD] += 1;
                        tx::Decoded {
                            flow,
                            a: cells[base + 1],
                            b: cells[base + 2],
                            c: cells[base + 3],
                            d: cells[base + 4],
                        }
                    }
                }
            )?;
            let flow = decoded.flow as usize;
            if flow != MAX_FLOWS {
                let data = unpack(decoded);
                let attack = matches_signature(&self.dictionary, data);
                let oracle = self.expected.get(flow).ok_or(Fault::Invalid)?;
                if data != oracle.data || attack != oracle.attack || local.detected[flow] != 0 {
                    return Err(Fault::Invalid);
                }
                local.detected[flow] = 1 + u8::from(attack);
                local.attacks += usize::from(attack);
                meter.complete(true);
            }
        }
        meter.sync()?;
        if id == 0 {
            let consumed = transact!(
                client,
                meter,
                |db| tx::consumed::bind(db, db.values().at(HEAD).unwrap()),
                |cells| { cells[HEAD] }
            )?;
            if consumed as usize != self.expected.len() {
                return Err(Fault::Invalid);
            }
        }
        Ok(())
    }

    fn verify(&self, values: &[u32], locals: &[Local], complete: bool) -> Result<()> {
        let n = self.expected.len();
        let (count, head, tail) = (
            values[CAPTURE] as usize,
            values[HEAD] as usize,
            values[TAIL] as usize,
        );
        ensure!(locals.iter().map(|l| l.ready).sum::<usize>() == tail);
        ensure!(count <= self.packets.len() && head <= tail && tail <= n);
        ensure!(!complete || (count == self.packets.len() && head == n));
        let mut rows = vec![(0u32, [0u8; 16]); n];
        for packet in &self.packets[..count] {
            let (mask, bytes) = &mut rows[packet.flow as usize];
            ensure!(*mask & (1 << packet.index) == 0, "duplicate fragment");
            *mask |= 1 << packet.index;
            let offset = packet.offset as usize;
            bytes[offset..offset + packet.len as usize]
                .copy_from_slice(&packet.data[..packet.len as usize]);
        }
        let mut queued = vec![None; n];
        for (index, &flow) in values[QUEUE..QUEUE + tail].iter().enumerate() {
            ensure!(
                (flow as usize) < n && queued[flow as usize].replace(index).is_none(),
                "bad or duplicate decoded flow"
            );
        }
        for (i, (mask, bytes)) in rows.into_iter().enumerate() {
            let base = TABLE + i * WIDTH;
            ensure!(values[base] == mask, "fragment mask mismatch for flow {i}");
            for (chunk, &word) in bytes
                .as_chunks::<4>()
                .0
                .iter()
                .zip(&values[base + 1..base + WIDTH])
            {
                ensure!(
                    *chunk == word.to_le_bytes(),
                    "payload mismatch for flow {i}"
                );
            }
            let ready = mask == self.expected[i].mask;
            ensure!(ready == queued[i].is_some());
            ensure!(!ready || bytes == self.expected[i].data);
            let mut detections = locals.iter().map(|l| l.detected[i]).filter(|&x| x != 0);
            let expected = queued[i]
                .filter(|&index| index < head)
                .map(|_| 1 + u8::from(self.expected[i].attack));
            ensure!(
                detections.next() == expected && detections.next().is_none(),
                "missing, duplicate or incorrect detection for flow {i}"
            );
        }
        Ok(())
    }

    fn details(locals: &[Local]) -> serde_json::Value {
        let first = &locals[0];
        let size = first.detected.len();
        let detected = locals
            .iter()
            .flat_map(|l| &l.detected)
            .filter(|&&x| x != 0)
            .count();
        let unique = (0..size)
            .filter(|&i| locals.iter().any(|l| l.detected[i] != 0))
            .count();
        let ready: usize = locals.iter().map(|l| l.ready).sum();
        serde_json::json!({
            "input_sha256": crate::hex(first.hash),
            "flows_per_round": size,
            "packets_per_round": first.packet_count,
            "detections_in_last_round": detected,
            "unfinished_in_last_round": size - detected,
            "signature_matches": locals.iter().map(|l| l.attacks).sum::<usize>(),
            "missing": ready.saturating_sub(unique),
            "duplicates": detected - unique,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffled_fragments_restore_every_original_signature() {
        for (variant, matches) in [(0, 174), (1, 412)] {
            let app = App::generate(variant, 1).unwrap();
            assert_eq!(
                app.expected.iter().filter(|flow| flow.attack).count(),
                matches
            );
            let mut values = app.initial();
            let mut local = app.local(0);
            for p in &app.packets {
                let f = p.fragment();
                let base = TABLE + f.flow as usize * WIDTH;
                values[CAPTURE] += 1;
                assert_eq!(values[base] & f.bit, 0);
                values[base] |= f.bit;
                for (d, part) in [f.a, f.b, f.c, f.d].into_iter().enumerate() {
                    values[base + d + 1] |= part;
                }
                if values[base] == f.full {
                    let data = unpack(tx::Decoded {
                        flow: f.flow,
                        a: values[base + 1],
                        b: values[base + 2],
                        c: values[base + 3],
                        d: values[base + 4],
                    });
                    local.detected[f.flow as usize] =
                        1 + u8::from(matches_signature(&app.dictionary, data));
                    values[QUEUE + values[TAIL] as usize] = f.flow;
                    values[TAIL] += 1;
                    values[HEAD] += 1;
                    local.ready += 1;
                }
            }
            app.verify(&values, std::slice::from_ref(&local), true)
                .unwrap();
            values[TABLE + 1] ^= 1;
            assert!(
                app.verify(&values, std::slice::from_ref(&local), true)
                    .is_err()
            );
            values[TABLE + 1] ^= 1;
            local.detected[0] = 0;
            assert!(app.verify(&values, &[local], true).is_err());
        }
    }

    #[test]
    fn duplicate_fragment_and_full_queue_discard_writes_and_allow_reuse() {
        use stm_backends::Tl2;
        let mut cells = [0; TABLE + WIDTH];
        cells[TAIL] = MAX_FLOWS as u32;
        let db = tx::Stm::<Tl2>::with_layout(tx::Layout::fixed(cells)).unwrap();
        let mut cx = tx::Context::<_, 8, 8>::new();
        let policy = stm::Policy::max_attempts(8).unwrap();
        let attempt = |cx: &mut _, bit, a| {
            let fragment = tx::Fragment {
                flow: 0,
                bit,
                full: 3,
                a,
                b: 0,
                c: 0,
                d: 0,
            };
            tx::assemble::bind(
                &db,
                db.values().slice(TABLE).unwrap(),
                db.values().at(TAIL).unwrap(),
                db.values().slice(QUEUE).unwrap(),
                fragment,
            )
            .unwrap()
            .run(cx, policy)
            .result
        };
        assert_eq!(attempt(&mut cx, 2, 0x4200), Ok(2));
        assert_eq!(attempt(&mut cx, 2, 0xffff), Err(stm::Error::WouldBlock));
        assert_eq!(attempt(&mut cx, 1, 0xff), Err(stm::Error::OutOfBounds));
        tx::stamp_reset::bind(&db, db.values().at(TAIL).unwrap(), 0)
            .unwrap()
            .run(&mut cx, policy)
            .result
            .unwrap();
        assert_eq!(attempt(&mut cx, 1, 0x41), Ok(3));
        let values = db.into_values();
        assert_eq!(
            (values[TAIL], values[TABLE], values[TABLE + 1]),
            (1, 3, 0x4241)
        );
    }
}
