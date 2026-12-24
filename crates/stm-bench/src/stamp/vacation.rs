//! STAMP Vacation. Original algorithm by Chi Cao Minh, Stanford University
//! (2006, 2007). See bench/stamp/inputs/LICENSE for the redistribution terms.

use super::mt::Mt;
use super::*;
use std::ops::Range;

const ROWS: usize = 16_384;
const REQUESTS: usize = 4_096;
const ITEMS: usize = 3 * ROWS;
const TOTAL: usize = ITEMS;
const CUSTOMER: usize = TOTAL + ITEMS;
const RECEIPT: usize = CUSTOMER + ROWS;
const QUERY: usize = RECEIPT + REQUESTS * 4;
const N: usize = QUERY + REQUESTS * 4;
const BUDGET: u32 = tx::cancel::K;
const _: () = assert!(
    tx::reserve::K <= BUDGET
        && BUDGET >= 256
        && tx::stamp_reset::K <= BUDGET
        && tx::update::K <= BUDGET
);

stm::stm_module! {
    pub mod tx {
        pub transaction stamp_reset(cell: Var<u32>, value: u32) -> u32 {
            write(cell, value);
            0
        }

        // Each byte of spans encodes the start and length of one query group.
        // The high half of a query word identifies the (customer, item) receipt.
        pub transaction reserve(stock: Array<49152, u32>, receipts: Array<16384, u32>,
            customer: Var<u32>, queries: Array<4, u32>, groups: u32, spans: u32) -> u32 {
            let mut result = 0;
            for group in 0..bounded(groups, 3) {
                let span = (spans >> (group * 8)) & 255;
                let start = span >> 3;
                let count = span & 7;
                let mut best = 0;
                for i in 0..bounded(count, 4) {
                    let item = read(queries[start + i]) & 65535;
                    let price = read(stock[item]) & 127;
                    // Prices are in [0,90], so this is 1 iff price > best price.
                    let higher = (127 + price - (best >> 3)) >> 7;
                    best = higher * (price * 8 + i) + (1 - higher) * best;
                }
                let token = read(queries[start + (best & 7)]);
                let key = token & 65535;
                let slot = token >> 16;
                let entry = read(stock[key]);
                let mut booked = 0;
                for j in 0..1 {
                    if entry < 128 { break; }
                    if read(receipts[slot]) != 0 { break; }
                    write(stock[key], entry - 128);
                    write(receipts[slot], (key << 7) + (entry & 127));
                    booked = (entry & 127) * 256 + 1;
                }
                // Bits 0..1 and 8.. hold booking count and paid price. Bits 2..3
                // count existing candidates, even when all are sold out.
                result = result + booked + (((127 + (best >> 3)) >> 7) * 4);
            }
            if result > 0 {
                if read(customer) == 0 { write(customer, 1); }
            }
            (result & 3) + ((result >> 8) << 8)
        }

        // Return zero for a missing customer. The low byte holds count plus one.
        pub transaction cancel(stock: Array<49152, u32>, receipts: Array<16384, u32>,
            customer: Var<u32>, start: u32, count: u32) -> u32 {
            if read(customer) == 0 { return 0; }
            let mut bill = 0;
            for i in 0..bounded(count, 32) {
                let slot = start + i;
                let record = read(receipts[slot]);
                let mut paid = 0;
                for j in 0..1 {
                    if record == 0 { break; }
                    let key = record >> 7;
                    write(stock[key], read(stock[key]) + 128);
                    write(receipts[slot], 0);
                    paid = (record & 127) * 256 + 1;
                }
                bill = bill + paid;
            }
            write(customer, 0);
            bill + 1
        }

        // An operation is either a nonzero new price or a removal (price zero).
        pub transaction update(stock: Array<49152, u32>, totals: Array<49152, u32>,
            queries: Array<4, u32>, count: u32) -> u32 {
            let mut changed = 0;
            for i in 0..bounded(count, 4) {
                let op = read(queries[i]);
                let key = op & 65535;
                let price = op >> 16;
                let old = read(stock[key]);
                let available = old >> 7;
                let total = read(totals[key]);
                let kind = key >> 14;
                let mut added = 0;
                for a in 0..1 {
                    if price == 0 { break; }
                    write(stock[key], (available + 100) * 128 + price);
                    write(totals[key], total + 100);
                    added = 1;
                }
                let mut removed = 0;
                for b in 0..1 {
                    if price != 0 { break; }
                    if kind != 1 { break; }
                    if total == 0 { break; }
                    if available != total { break; }
                    write(stock[key], 0);
                    write(totals[key], 0);
                    removed = 1;
                }
                let mut reduced = 0;
                for c in 0..1 {
                    if price != 0 { break; }
                    if kind == 1 { break; }
                    if available < 100 { break; }
                    if total == 100 { break; }
                    write(stock[key], old - 12800);
                    write(totals[key], total - 100);
                    reduced = 1;
                }
                let mut cleared = 0;
                for d in 0..1 {
                    if price != 0 { break; }
                    if kind == 1 { break; }
                    if available != 100 { break; }
                    if total != 100 { break; }
                    write(stock[key], 0);
                    write(totals[key], 0);
                    cleared = 1;
                }
                changed = changed + added + removed + reduced + cleared;
            }
            changed
        }
    }
}

stamp_app!(tx, N, App::details, input_hash);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Book {
        customer: usize,
        groups: u32,
        spans: u32,
    },
    Delete {
        customer: usize,
    },
    Update {
        count: u32,
    },
}

struct App {
    image: Vec<u32>,
    requests: Vec<Request>,
    pairs: Vec<(usize, u32)>,
    ranges: Vec<Range<usize>>,
    workers: usize,
}

#[derive(Default)]
struct Local {
    done: usize,
    booked: u64,
    charged: u64,
    canceled: u64,
    deleted: u64,
    bills: u64,
    updates: u64,
}

impl Local {
    fn record(&mut self, request: Request, result: u32) {
        self.done += 1;
        match request {
            Request::Book { .. } => {
                self.booked += u64::from(result & 255);
                self.charged += u64::from(result >> 8);
            }
            Request::Delete { .. } if result != 0 => {
                self.deleted += 1;
                self.canceled += u64::from((result & 255) - 1);
                self.bills += u64::from(result >> 8);
            }
            Request::Delete { .. } => {}
            Request::Update { .. } => self.updates += u64::from(result),
        }
    }
}

fn initial_tables() -> Vec<u32> {
    let mut cells = vec![0; N];
    let mut ids: Vec<_> = (0..ROWS).collect();
    let mut random = Mt::new(0);
    for kind in 0..4 {
        for _ in 0..ROWS {
            ids.swap(random.next() as usize % ROWS, random.next() as usize % ROWS);
        }
        for &id in &ids {
            let quantity = (random.next() % 5 + 1) * 100;
            let price = (random.next() % 5) * 10 + 50;
            if kind == 3 {
                cells[CUSTOMER + id] = 1;
            } else {
                let key = kind * ROWS + id;
                cells[key] = quantity * 128 + price;
                cells[TOTAL + key] = quantity;
            }
        }
    }
    cells
}

impl App {
    fn input_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for v in &self.image {
            h.update(v.to_le_bytes());
        }
        for &r in &self.requests {
            let words = match r {
                Request::Book {
                    customer,
                    groups,
                    spans,
                } => [0, customer as u32, groups, spans],
                Request::Delete { customer } => [1, customer as u32, 0, 0],
                Request::Update { count } => [2, count, 0, 0],
            };
            for v in words {
                h.update(v.to_le_bytes());
            }
        }
        crate::hex(h.finalize())
    }
    fn units_per_round(&self) -> usize {
        self.requests.len()
    }
    fn new(case: &Case) -> Result<Self> {
        Self::input(case.variant, case.seed, case.workers)
    }

    fn input(variant: usize, seed: u64, workers: usize) -> Result<Self> {
        let &(max, percent, user) = [(2, 90, 98), (4, 60, 90)]
            .get(variant)
            .context("unknown Vacation variant")?;
        let range = (ROWS as u32 * percent + 50) / 100;
        let mut random = Mt::new((seed ^ (seed >> 32)) as u32);
        let mut image = initial_tables();
        let mut requests = Vec::with_capacity(REQUESTS);
        let mut pairs = Vec::new();
        for words in image[QUERY..].as_chunks_mut::<4>().0 {
            let action = random.next() % 100;
            if action < user {
                let count = (random.next() % max + 1) as usize;
                let customer = (random.next() % range) as usize;
                for item in &mut words[..count] {
                    *item = random.next() % 3 * ROWS as u32 + random.next() % range;
                    pairs.push((customer, *item));
                }
                // Preserve query order within each type for equal prices.
                words[..count].sort_by_key(|key| key >> 14);
                let mut spans = 0;
                let mut groups = 0;
                let mut start = 0;
                for group in words[..count].chunk_by(|a, b| a >> 14 == b >> 14) {
                    let len = group.len() as u32;
                    spans |= (start * 8 + len) << (groups * 8);
                    groups += 1;
                    start += len;
                }
                requests.push(Request::Book {
                    customer,
                    groups,
                    spans,
                });
            } else if action & 1 != 0 {
                requests.push(Request::Delete {
                    customer: (random.next() % range) as usize,
                });
            } else {
                let count = random.next() % max + 1;
                for op in &mut words[..count as usize] {
                    *op = random.next() % 3 * ROWS as u32 + random.next() % range;
                    if random.next() & 1 != 0 {
                        *op |= (random.next() % 5 * 10 + 50) << 16;
                    }
                }
                requests.push(Request::Update { count });
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        let mut ranges = vec![0..0; ROWS];
        for (index, &(customer, _)) in pairs.iter().enumerate() {
            let range = &mut ranges[customer];
            if range.end == 0 {
                range.start = index;
            }
            range.end = index + 1;
        }
        ensure!(
            ranges.iter().all(|range| range.len() <= 32),
            "Vacation receipt scan exceeds 32"
        );
        for (request, words) in requests.iter().zip(image[QUERY..].as_chunks_mut::<4>().0) {
            if let Request::Book {
                customer,
                groups,
                spans,
            } = *request
            {
                let count = (0..groups).map(|i| (spans >> (i * 8)) & 7).sum::<u32>();
                for key in &mut words[..count as usize] {
                    let slot = pairs
                        .binary_search(&(customer, *key))
                        .expect("registered query");
                    *key |= (slot as u32) << 16;
                }
            }
        }
        Ok(Self {
            image,
            requests,
            pairs,
            ranges,
            workers,
        })
    }

    fn initial(&self) -> [u32; N] {
        self.image.as_slice().try_into().expect("fixed image")
    }

    fn local(&self, _id: usize) -> Local {
        Local::default()
    }

    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> std::result::Result<(), Fault> {
        *local = Local::default();
        for i in (id..self.requests.len()).step_by(self.workers) {
            if !meter.poll() {
                return Ok(());
            }
            let at = QUERY + 4 * i;
            let request = self.requests[i];
            let result = match request {
                Request::Book {
                    customer,
                    groups,
                    spans,
                } => transact!(
                    client,
                    meter,
                    |db| tx::reserve::bind(
                        db,
                        db.values().slice(0).unwrap(),
                        db.values().slice(RECEIPT).unwrap(),
                        db.values().at(CUSTOMER + customer).unwrap(),
                        db.values().slice(at).unwrap(),
                        groups,
                        spans
                    ),
                    |cells| { self.locked(cells, i) }
                )?,
                Request::Delete { customer } => {
                    let range = &self.ranges[customer];
                    transact!(
                        client,
                        meter,
                        |db| tx::cancel::bind(
                            db,
                            db.values().slice(0).unwrap(),
                            db.values().slice(RECEIPT).unwrap(),
                            db.values().at(CUSTOMER + customer).unwrap(),
                            range.start as u32,
                            range.len() as u32
                        ),
                        |cells| { self.locked(cells, i) }
                    )?
                }
                Request::Update { count } => transact!(
                    client,
                    meter,
                    |db| tx::update::bind(
                        db,
                        db.values().slice(0).unwrap(),
                        db.values().slice(TOTAL).unwrap(),
                        db.values().slice(at).unwrap(),
                        count
                    ),
                    |cells| { self.locked(cells, i) }
                )?,
            };
            local.record(request, result);
            meter.complete(result > 0);
        }
        Ok(())
    }

    fn locked(&self, cells: &mut [u32], i: usize) -> u32 {
        let at = QUERY + 4 * i;
        let mut changed = 0;
        match self.requests[i] {
            Request::Book {
                customer,
                groups,
                spans,
            } => {
                for g in 0..groups {
                    let span = ((spans >> (8 * g)) & 255) as usize;
                    let start = at + (span >> 3);
                    let mut best = 0;
                    let mut price = 0;
                    for &token in &cells[start..start + (span & 7)] {
                        let candidate = cells[token as usize & 65535] & 127;
                        if candidate > price {
                            price = candidate;
                            best = token;
                        }
                    }
                    if price == 0 {
                        continue;
                    }
                    cells[CUSTOMER + customer] = 1;
                    let key = best as usize & 65535;
                    let slot = RECEIPT + (best >> 16) as usize;
                    if cells[key] >= 128 && cells[slot] == 0 {
                        cells[key] -= 128;
                        cells[slot] = (key as u32) * 128 + price;
                        changed += 256 * price + 1;
                    }
                }
            }
            Request::Delete { customer } => {
                if cells[CUSTOMER + customer] == 0 {
                    return 0;
                }
                changed = 1;
                for slot in self.ranges[customer].clone() {
                    let record = cells[RECEIPT + slot];
                    if record != 0 {
                        cells[(record >> 7) as usize] += 128;
                        cells[RECEIPT + slot] = 0;
                        changed += (record & 127) * 256 + 1;
                    }
                }
                cells[CUSTOMER + customer] = 0;
            }
            Request::Update { count } => {
                for j in 0..count as usize {
                    let op = cells[at + j];
                    let key = op as usize & 65535;
                    let price = op >> 16;
                    let total = cells[TOTAL + key];
                    let free = cells[key] >> 7;
                    if price > 0 {
                        cells[key] = (free + 100) * 128 + price;
                        cells[TOTAL + key] += 100;
                    } else if key / ROWS == 1 {
                        if free != total || total == 0 {
                            continue;
                        }
                        cells[key] = 0;
                        cells[TOTAL + key] = 0;
                    } else {
                        if free < 100 {
                            continue;
                        }
                        cells[TOTAL + key] -= 100;
                        cells[key] = if total == 100 { 0 } else { cells[key] - 12800 };
                    }
                    changed += 1;
                }
            }
        }
        changed
    }

    fn verify(&self, values: &[u32], locals: &[Local], complete: bool) -> Result<()> {
        ensure!(
            values.len() == N && locals.len() == self.workers,
            "Vacation image size"
        );
        for (id, local) in locals.iter().enumerate() {
            let count = (id..REQUESTS).step_by(self.workers).len();
            ensure!(
                local.done <= count && (!complete || local.done == count),
                "Vacation worker {id} count"
            );
        }
        ensure!(
            values[QUERY..] == self.image[QUERY..],
            "Vacation modified query"
        );
        ensure!(
            values[CUSTOMER..RECEIPT].iter().all(|v| *v <= 1),
            "Vacation customer flag"
        );
        ensure!(
            values[RECEIPT + self.pairs.len()..QUERY]
                .iter()
                .all(|v| *v == 0),
            "Vacation stray booking"
        );
        let mut used = vec![0; ITEMS];
        let mut outstanding = 0u64;
        for (&(customer, key), &record) in self.pairs.iter().zip(&values[RECEIPT..]) {
            if record != 0 {
                ensure!(
                    values[CUSTOMER + customer] == 1
                        && record >> 7 == key
                        && valid_price(record & 127),
                    "Vacation invalid receipt for {customer}, {key}"
                );
                used[key as usize] += 1;
                outstanding += u64::from(record & 127);
            }
        }
        let booked = locals.iter().map(|l| l.booked).sum::<u64>();
        let canceled = locals.iter().map(|l| l.canceled).sum::<u64>();
        let charged = locals.iter().map(|l| l.charged).sum::<u64>();
        let bills = locals.iter().map(|l| l.bills).sum::<u64>();
        ensure!(
            booked == canceled + used.iter().copied().map(u64::from).sum::<u64>(),
            "Vacation booking count"
        );
        ensure!(charged == bills + outstanding, "Vacation total bill");
        for key in 0..ITEMS {
            let total = values[TOTAL + key];
            let free = values[key] >> 7;
            let price = values[key] & 127;
            ensure!(
                total.is_multiple_of(100)
                    && free + used[key] == total
                    && if total == 0 {
                        price == 0
                    } else {
                        valid_price(price)
                    },
                "Vacation inconsistent inventory for {key}"
            );
        }
        Ok(())
    }

    fn details(locals: &[Local]) -> serde_json::Value {
        serde_json::json!({
            "bookings": locals.iter().map(|l| l.booked).sum::<u64>(),
            "cancellations": locals.iter().map(|l| l.canceled).sum::<u64>(),
            "customers_deleted": locals.iter().map(|l| l.deleted).sum::<u64>(),
            "bills": locals.iter().map(|l| l.bills).sum::<u64>(),
            "inventory_changes": locals.iter().map(|l| l.updates).sum::<u64>(),
        })
    }
}

fn valid_price(price: u32) -> bool {
    (50..=90).contains(&price) && price.is_multiple_of(10)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm_backends::GlobalLock;

    // The explicit-layout store is a by-value array, including on the debug path.
    fn large_stack(test: fn()) {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(test)
            .unwrap()
            .join()
            .unwrap();
    }

    fn execute(
        app: &App,
        db: &tx::Stm<GlobalLock, N>,
        cx: &mut tx::Context<GlobalLock, 65, 65>,
        i: usize,
    ) -> std::result::Result<u32, stm::Error> {
        let values = db.values();
        let stock = values.slice(0)?;
        let receipts = values.slice(RECEIPT)?;
        let query = values.slice(QUERY + i * 4)?;
        let policy = stm::Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(BUDGET);
        match app.requests[i] {
            Request::Book {
                customer,
                groups,
                spans,
            } => {
                tx::reserve::bind(
                    db,
                    stock,
                    receipts,
                    values.at(CUSTOMER + customer)?,
                    query,
                    groups,
                    spans,
                )?
                .run(cx, policy)
                .result
            }
            Request::Delete { customer } => {
                let range = &app.ranges[customer];
                tx::cancel::bind(
                    db,
                    stock,
                    receipts,
                    values.at(CUSTOMER + customer)?,
                    range.start as u32,
                    range.len() as u32,
                )?
                .run(cx, policy)
                .result
            }
            Request::Update { count } => {
                tx::update::bind(db, stock, values.slice(TOTAL)?, query, count)?
                    .run(cx, policy)
                    .result
            }
        }
    }

    fn canonical(app: &App, values: &[u32]) -> String {
        let mut bytes = Vec::new();
        for key in 0..ITEMS {
            bytes.extend(values[key].to_le_bytes());
            bytes.extend(values[TOTAL + key].to_le_bytes());
        }
        for &present in &values[CUSTOMER..RECEIPT] {
            bytes.extend(present.to_le_bytes());
        }
        for (&(customer, _), &record) in app.pairs.iter().zip(&values[RECEIPT..]) {
            if record != 0 {
                bytes.extend((customer as u32).to_le_bytes());
                bytes.extend(record.to_le_bytes());
            }
        }
        crate::digest(bytes)
    }

    #[test]
    fn scheduled_inputs_are_frozen_across_worker_counts() {
        let mut bytes = Vec::new();
        let mut max_receipts = 0;
        for variant in 0..=1 {
            let seeds = (1..=6)
                .chain([101, 102])
                .chain((301..=306).filter(|_| variant == 1));
            for seed in seeds {
                let app = App::input(variant, seed, 1).unwrap();
                let parallel = App::input(variant, seed, 7).unwrap();
                assert!(app.image == parallel.image && app.requests == parallel.requests);
                max_receipts = max_receipts.max(app.ranges.iter().map(Range::len).max().unwrap());
                for &word in &app.image {
                    bytes.extend(word.to_le_bytes());
                }
                for request in app.requests {
                    let fields = match request {
                        Request::Book {
                            customer,
                            groups,
                            spans,
                        } => [0, customer as u32, groups, spans],
                        Request::Delete { customer } => [1, customer as u32, 0, 0],
                        Request::Update { count } => [2, count, 0, 0],
                    };
                    for field in fields {
                        bytes.extend(field.to_le_bytes());
                    }
                }
            }
        }
        assert_eq!(
            (crate::digest(bytes), max_receipts),
            (
                "c9852fb9628fd91a6c7c6a3b8541b219bdba03307cc309a7c9b2c8a6a7ce4dde".into(),
                15
            )
        );
    }

    #[test]
    fn full_round_matches_original_c_and_locked_model() {
        large_stack(|| {
            // Normalized from the unmodified single-client workload before checkTables.
            for (variant, expected) in [
                (
                    0,
                    "6dd09dab25735960cccb741d345a0da0e13fe36afc424dac87b38f75f78302d6",
                ),
                (
                    1,
                    "7db49138f91158a7d71c8bb44802faafe5fa9fc3622e000693429366b0b7decf",
                ),
            ] {
                let app = App::input(variant, 0, 1).unwrap();
                let mut cells = app.image.clone();
                let mut local = app.local(0);
                let db =
                    tx::Stm::<GlobalLock>::with_layout(tx::Layout::fixed(app.initial())).unwrap();
                let mut cx = tx::Context::new();
                for i in 0..REQUESTS {
                    let result = app.locked(&mut cells, i);
                    assert_eq!(execute(&app, &db, &mut cx, i), Ok(result), "request {i}");
                    local.record(app.requests[i], result);
                }
                let actual = db.into_values();
                assert!(cells == actual);
                assert_eq!(canonical(&app, &actual), expected);
                app.verify(&cells, std::slice::from_ref(&local), true)
                    .unwrap();
                cells[0] += 128;
                assert!(
                    app.verify(&cells, std::slice::from_ref(&local), true)
                        .is_err()
                );
                cells[0] -= 128;
                let receipt = cells[RECEIPT..QUERY].iter_mut().find(|v| **v != 0).unwrap();
                *receipt = 0;
                assert!(app.verify(&cells, &[local], true).is_err());
            }
        });
    }

    #[test]
    fn ties_duplicates_price_changes_deletion_and_failed_trial_reuse() {
        large_stack(|| {
            let mut app = App::input(0, 0, 1).unwrap();
            app.ranges[0] = 0..3;
            let book = Request::Book {
                customer: 0,
                groups: 2,
                spans: 2 + (17 << 8),
            };
            let delete = Request::Delete { customer: 0 };
            app.requests = vec![
                book,
                book,
                Request::Update { count: 4 },
                delete,
                delete,
                Request::Update { count: 4 },
                book,
            ];
            let flight = ROWS as u32;
            let room = 2 * ROWS as u32;
            for (key, price) in [(0, 60), (1, 60), (ROWS, 80), (2 * ROWS, 70)] {
                app.image[key] = 12800 + price;
                app.image[TOTAL + key] = 100;
            }
            let query = [0, 1 + (1 << 16), flight + (2 << 16), 0];
            for i in [0, 1, 6] {
                app.image[QUERY + i * 4..QUERY + (i + 1) * 4].copy_from_slice(&query);
            }
            app.image[QUERY + 8..QUERY + 12].copy_from_slice(&[flight, 0, 90 << 16, room]);
            app.image[QUERY + 20..QUERY + 24].copy_from_slice(&[
                flight,
                flight,
                0,
                room + (50 << 16),
            ]);
            let db = tx::Stm::<GlobalLock>::with_layout(tx::Layout::fixed(app.initial())).unwrap();
            let mut cx = tx::Context::new();
            // The second group is out of bounds after the first tentative booking.
            app.requests[0] = Request::Book {
                customer: 0,
                groups: 2,
                spans: 2 + (33 << 8),
            };
            assert_eq!(execute(&app, &db, &mut cx, 0), Err(stm::Error::OutOfBounds));
            app.requests[0] = book;
            let mut cells = app.image.clone();
            for (i, expected) in [140 * 256 + 2, 0, 2, 140 * 256 + 3, 0, 3, 90 * 256 + 1]
                .into_iter()
                .enumerate()
            {
                assert_eq!(execute(&app, &db, &mut cx, i), Ok(expected), "request {i}");
                assert_eq!(app.locked(&mut cells, i), expected);
            }
            assert!(cells == db.into_values());
            assert_eq!(cells[RECEIPT], 90);
            assert_eq!(cells[RECEIPT + 1], 0);
            assert_eq!(cells[ROWS], 0);
            assert_eq!(cells[2 * ROWS], 12800 + 50);
        });
    }
}
