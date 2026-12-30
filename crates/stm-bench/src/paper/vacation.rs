//! STAMP Vacation high. Original algorithm by Chi Cao Minh, Stanford University.
//! See bench/stamp/inputs/LICENSE and LICENSE.mt19937ar.
use super::*;

const ROWS: usize = 1_048_576;
const REQUESTS: usize = 4_194_304;
const RANGE: usize = 629_146;
const CANCEL_KEYS: usize = 2_700_000;
const ID_MASK: u32 = (1 << 21) - 1;
const ACTIVE: u32 = 1 << 31;
const NONE: u32 = u32::MAX;
const BLOCK: u32 = 1 << 20;

stm::stm_module! {
    pub mod tx {
        pub struct Account { mask: u64, bill: u32 }
        pub struct Updates { a:u32, b:u32, c:u32, d:u32 }
        pub shared {
            stock: [u32; 1887438],
            customers: [Account; 629146],
            cancel_keys: [u32; 2700000],
            changes: [u32; 7],
            selected: [u32; 21],
        }

        fn better(slot:u32,token:u32)->u32 {
            if token >= 0x80000000 { return token; }
            let old = read(selected[slot]);
            if (read(stock[token & 2097151]) & 127) > (read(stock[old & 2097151]) & 127) { return token; }
            old
        }

        pub transaction reserve(id:u32,base:u32,count:u32,groups:u32,q:Updates)->u32 {
            for j in 0..bounded(count,4) {
                let item = operation(q,j);
                let slot = base + ((item >> 27) & 3);
                write(selected[slot], better(slot,item));
            }
            let before = read(customers[id].bill);
            for i in 0..bounded(groups,3) {
                let token = read(selected[base+i]);
                let key = token & 2097151;
                let entry = read(stock[key]);
                let price = entry & 127;
                if price > 0 {
                    let old = read(customers[id]);
                    let bit = 1u64 << ((token >> 21) & 63);
                    let registered = old.bill | 0x80000000;
                    write(customers[id].bill, registered);
                    if (entry & 0xfffff) >= 128 {
                        if (old.mask & bit) == 0u64 {
                            write(stock[key], entry - 128);
                            write(customers[id].mask, old.mask | bit);
                            write(customers[id].bill, registered + price * 256 + 1);
                        }
                    }
                }
            }
            read(customers[id].bill) - before
        }

        pub transaction cancel(id:u32,start:u32,count:u32)->u32 {
            let old = read(customers[id]);
            if old.bill == 0 { return 0; }
            for i in 0..bounded(count,64) {
                if (old.mask & (1u64 << i)) != 0u64 {
                    let key = read(cancel_keys[start+i]);
                    write(stock[key], read(stock[key]) + 128);
                }
            }
            write(customers[id],Account {mask:0u64,bill:0});
            (old.bill & 0x7fffffff) + 1
        }

        fn operation(q:Updates,i:u32)->u32 {
            if i==0 { return q.a; }
            if i==1 { return q.b; }
            if i==2 { return q.c; }
            q.d
        }

        fn update_item(key:u32,price:u32)->u32 {
            let old=read(stock[key]);
            if price != 0 {
                write(stock[key],(old & 0xffffff80) + 1048576 + 12800 + price);
                return 1;
            }
            if old == 0 { return 0; }
            let available = (old >> 7) & 8191;
            let total = old >> 20;
            if key / 629146 == 1 {
                if available != total * 100 { return 0; }
                write(stock[key],0);
                return 1;
            }
            if available < 100 { return 0; }
            if total == 1 { write(stock[key],0); return 1; }
            write(stock[key],old - 1048576 - 12800);
            1
        }

        pub transaction update(id:u32,count:u32,q:Updates)->u32 {
            write(changes[id],0);
            for i in 0..bounded(count,4) {
                let token=operation(q,i);
                let changed=update_item(token & 2097151,token >> 21);
                write(changes[id],read(changes[id])+changed);
            }
            read(changes[id])
        }
    }
}

paper_app!(stock, customers, cancel_keys, changes, selected);

#[derive(Clone, Copy)]
enum Request {
    Book {
        id: u32,
        count: u32,
        groups: u32,
        tokens: [u32; 4],
    },
    Delete {
        id: u32,
    },
    Update {
        count: u32,
        tokens: [u32; 4],
    },
}

#[derive(Clone, Copy, Default)]
struct Index {
    first: usize,
    count: usize,
    delete: Option<usize>,
}

struct App {
    stock: Vec<u32>,
    requests: Vec<Request>,
    accounts: Vec<Index>,
    keys: Vec<u32>,
    cancel_keys: Vec<u32>,
    workers: usize,
    hash: String,
}

#[derive(Default)]
struct Local {
    done: usize,
    success: usize,
    booked: u64,
    charged: u64,
    canceled: u64,
    deleted: u64,
    bills: u64,
    updates: u64,
}

impl Local {
    fn record(&mut self, request: Request, response: u32) {
        let result = response & !ACTIVE;
        self.done += 1;
        self.success += usize::from(result != 0);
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

fn initial_stock() -> Vec<u32> {
    let mut stock = vec![0; 3 * ROWS];
    let mut ids: Vec<_> = (0..ROWS).collect();
    let mut rng = Mt::new(0);
    for kind in 0..4 {
        for _ in 0..ROWS {
            ids.swap(rng.next() as usize % ROWS, rng.next() as usize % ROWS);
        }
        for &id in &ids {
            let blocks = rng.next() % 5 + 1;
            let price = rng.next() % 5 * 10 + 50;
            if kind < 3 {
                stock[kind * ROWS + id] = blocks * BLOCK + blocks * 100 * 128 + price;
            }
        }
    }
    stock
}

fn key(rng: &mut Mt) -> u32 {
    rng.next() % 3 * RANGE as u32 + rng.next() % RANGE as u32
}

fn arguments([a, b, c, d]: [u32; 4]) -> tx::Updates {
    tx::Updates { a, b, c, d }
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        let n = if case.smoke { 4096 } else { REQUESTS };
        let stock = initial_stock();
        let mut rng = Mt::new(1);
        let mut requests = Vec::with_capacity(n);
        let mut accounts = vec![Index::default(); RANGE];
        let mut additions = vec![0u32; 3 * RANGE];
        let mut digest = Sha256::new();
        for &item in &stock {
            digest.update(item.to_le_bytes());
        }
        digest.update((ROWS as u32).to_le_bytes());
        digest.update(ACTIVE.to_le_bytes());
        for _ in 0..n {
            let action = rng.next() % 100;
            let mut tokens = [0; 4];
            let mut id = 0;
            let mut count = 0;
            digest.update([action as u8]);
            if action < 90 {
                count = rng.next() % 4 + 1;
                id = rng.next() % RANGE as u32;
                for token in &mut tokens[..count as usize] {
                    *token = key(&mut rng);
                }
                accounts[id as usize].count += count as usize;
                requests.push(Request::Book {
                    id,
                    count,
                    groups: 0,
                    tokens,
                });
            } else if action & 1 != 0 {
                id = rng.next() % RANGE as u32;
                accounts[id as usize].delete = Some(0);
                requests.push(Request::Delete { id });
            } else {
                count = rng.next() % 4 + 1;
                for token in &mut tokens[..count as usize] {
                    *token = key(&mut rng);
                    if rng.next() & 1 != 0 {
                        additions[*token as usize] += 1;
                        *token |= (rng.next() % 5 * 10 + 50) << 21;
                    }
                }
                requests.push(Request::Update { count, tokens });
            }
            for value in [id, count].into_iter().chain(tokens) {
                digest.update(value.to_le_bytes());
            }
        }
        // Even in the order that adds every unit before the first removal,
        // neither the free count nor the block count can overflow its field.
        ensure!(additions.iter().all(|&n| (5 + n) * 100 <= 8191));
        // Assign a compact, unique bit to each (customer, resource) pair.
        // Reserve upper bounds by occurrence count, then deduplicate locally.
        let mut total = 0;
        for account in &mut accounts {
            account.first = total;
            total += account.count;
            account.count = 0;
        }
        let mut keys = vec![0; total];
        for request in &mut requests {
            if let Request::Book {
                id,
                count,
                groups,
                tokens,
            } = request
            {
                let account = &mut accounts[*id as usize];
                let items = &mut tokens[..*count as usize];
                items.sort_by_key(|k| *k as usize / RANGE);
                let mut previous = NONE;
                for item in items {
                    let kind = *item / RANGE as u32;
                    let first = kind != previous;
                    if first {
                        *groups += 1;
                        previous = kind;
                    }
                    let slots = &keys[account.first..account.first + account.count];
                    let slot = if let Some(i) = slots.iter().position(|x| x == item) {
                        i
                    } else {
                        let i = account.count;
                        ensure!(i < 64, "Vacation reservation mask overflow");
                        keys[account.first + i] = *item;
                        account.count += 1;
                        i
                    };
                    *item |= (slot as u32) << 21 | (*groups - 1) << 27 | u32::from(first) << 31;
                }
            }
        }
        let mut cancel_keys = Vec::with_capacity(CANCEL_KEYS.min(total));
        for account in &mut accounts {
            if account.delete.is_some() {
                account.delete = Some(cancel_keys.len());
                cancel_keys.extend_from_slice(&keys[account.first..account.first + account.count]);
            }
        }
        ensure!(
            cancel_keys.len() <= CANCEL_KEYS,
            "Vacation cancellation table overflow"
        );
        Ok(Self {
            stock,
            requests: prefault(requests),
            accounts: prefault(accounts),
            keys: prefault(keys),
            cancel_keys,
            workers: case.workers,
            hash: hex(digest.finalize()),
        })
    }

    fn input_sha256(&self) -> String {
        self.hash.clone()
    }

    fn initial(&self) -> tx::Initial {
        let mut state = tx::Initial {
            stock: [0; 3 * RANGE],
            customers: [tx::Account {
                mask: 0,
                bill: ACTIVE,
            }; RANGE],
            cancel_keys: [0; CANCEL_KEYS],
            selected: [0; 21],
            changes: [0; 7],
        };
        for kind in 0..3 {
            state.stock[kind * RANGE..(kind + 1) * RANGE]
                .copy_from_slice(&self.stock[kind * ROWS..kind * ROWS + RANGE]);
        }
        state.cancel_keys[..self.cancel_keys.len()].copy_from_slice(&self.cancel_keys);
        state
    }

    fn local(&self, _id: usize) -> Local {
        Local::default()
    }

    fn work<B: Backend>(
        &self,
        worker: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> Step<()> {
        for &request in self.requests.iter().skip(worker).step_by(self.workers) {
            let response = match request {
                Request::Book {
                    id,
                    count,
                    groups,
                    tokens,
                } => {
                    let q = arguments(tokens);
                    let base = worker * 3;
                    transact!(
                        client,
                        meter,
                        |db| tx::reserve::bind(db, id, base as u32, count, groups, q),
                        |s| {
                            book(
                                &mut s.stock,
                                &mut s.customers[id as usize],
                                &mut s.selected[base..base + 3],
                                &tokens[..count as usize],
                                groups as usize,
                            )?
                        }
                    )
                }
                Request::Delete { id } => {
                    let index = &self.accounts[id as usize];
                    let start = index.delete.ok_or(Fault::Invalid)?;
                    let count = index.count;
                    transact!(
                        client,
                        meter,
                        |db| tx::cancel::bind(db, id, start as u32, count as u32),
                        |s| {
                            cancel(
                                &mut s.stock,
                                &mut s.customers[id as usize],
                                &s.cancel_keys[start..start + count],
                            )?
                        }
                    )
                }
                Request::Update { count, tokens } => {
                    let q = arguments(tokens);
                    transact!(
                        client,
                        meter,
                        |db| tx::update::bind(db, worker as u32, count, q),
                        |s| {
                            let changed = update(&mut s.stock, &tokens[..count as usize])?;
                            s.changes[worker] = changed;
                            changed
                        }
                    )
                }
            }?;
            local.record(request, response);
        }
        Ok(())
    }

    fn verify(&self, state: &tx::Initial, locals: &[Local]) -> Result<Value> {
        ensure!(locals.len() == self.workers);
        for (i, l) in locals.iter().enumerate() {
            ensure!(l.done == (i..self.requests.len()).step_by(self.workers).len());
        }
        ensure!(state.cancel_keys[..self.cancel_keys.len()] == self.cancel_keys);
        let mut used = vec![0u32; 3 * RANGE];
        let mut bookings = 0u64;
        let mut revenue = 0u64;
        for (index, row) in self.accounts.iter().zip(&state.customers) {
            if row.bill == 0 {
                ensure!(row.mask == 0);
                continue;
            }
            ensure!(row.bill & ACTIVE != 0 && (index.count == 64 || row.mask >> index.count == 0));
            let count = row.mask.count_ones();
            let paid = (row.bill & !ACTIVE) >> 8;
            ensure!(
                row.bill & 255 == count
                    && paid >= count * 50
                    && paid <= count * 90
                    && paid.is_multiple_of(10)
            );
            bookings += u64::from(count);
            revenue += u64::from(paid);
            let mut mask = row.mask;
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                used[self.keys[index.first + bit] as usize] += 1;
                mask &= mask - 1;
            }
        }
        for (&entry, &reserved) in state.stock.iter().zip(&used) {
            let available = (entry >> 7) & 8191;
            let total = (entry >> 20) * 100;
            ensure!(available + reserved == total);
            ensure!(if total == 0 {
                entry == 0
            } else {
                matches!(entry & 127, 50 | 60 | 70 | 80 | 90)
            });
        }
        let sum = |f: fn(&Local) -> u64| locals.iter().map(f).sum::<u64>();
        ensure!(bookings + sum(|l| l.canceled) == sum(|l| l.booked));
        ensure!(revenue + sum(|l| l.bills) == sum(|l| l.charged));
        Ok(
            json!({"units":self.requests.len(),"success":locals.iter().map(|l|l.success).sum::<usize>(),
            "booked":sum(|l|l.booked),"charged":sum(|l|l.charged),"deleted":sum(|l|l.deleted),
            "canceled":sum(|l|l.canceled),"paid_bills":sum(|l|l.bills),"updates":sum(|l|l.updates),
            "remaining_bookings":bookings,"remaining_value":revenue,"cancel_keys":self.cancel_keys.len(),
            "max_slots":self.accounts.iter().map(|a|a.count).max()}),
        )
    }
}

// Stage checked arithmetic before modifying the global mutex image. All
// indices and group boundaries have been validated by input construction.
fn book(
    stock: &mut [u32],
    customer: &mut tx::Account,
    selected: &mut [u32],
    tokens: &[u32],
    groups: usize,
) -> Step<u32> {
    let mut winners = [0u32; 3];
    let price = |token: u32| stock[(token & ID_MASK) as usize] & 127;
    for &token in tokens {
        let slot = &mut winners[((token >> 27) & 3) as usize];
        if token & ACTIVE != 0 || price(token) > price(*slot) {
            *slot = token;
        }
    }
    let mut account = *customer;
    let before = account.bill;
    let mut pending = [(0, 0); 3];
    let mut changed = 0;
    for &token in &winners[..groups] {
        let key = (token & ID_MASK) as usize;
        let entry = stock[key];
        if entry & 127 == 0 {
            continue;
        }
        account.bill |= ACTIVE;
        let bit = 1u64 << ((token >> 21) & 63);
        if entry & (BLOCK - 1) >= 128 && account.mask & bit == 0 {
            account.bill = account
                .bill
                .checked_add((entry & 127) * 256 + 1)
                .ok_or(Fault::Capacity)?;
            account.mask |= bit;
            pending[changed] = (key, entry - 128);
            changed += 1;
        }
    }
    let result = account.bill.checked_sub(before).ok_or(Fault::Invalid)?;
    selected[..groups].copy_from_slice(&winners[..groups]);
    for &(key, value) in &pending[..changed] {
        stock[key] = value;
    }
    *customer = account;
    Ok(result)
}

fn cancel(stock: &mut [u32], customer: &mut tx::Account, keys: &[u32]) -> Step<u32> {
    let row = *customer;
    if row.bill == 0 {
        return Ok(0);
    }
    let mut pending = [(0, 0); 64];
    let mut changed = 0;
    for (i, &key) in keys.iter().enumerate() {
        if row.mask & (1u64 << i) != 0 {
            pending[changed] = (
                key as usize,
                stock[key as usize]
                    .checked_add(128)
                    .ok_or(Fault::Capacity)?,
            );
            changed += 1;
        }
    }
    for &(key, value) in &pending[..changed] {
        stock[key] = value;
    }
    *customer = tx::Account { mask: 0, bill: 0 };
    Ok((row.bill & !ACTIVE) + 1)
}

fn update(stock: &mut [u32], tokens: &[u32]) -> Step<u32> {
    let mut pending = [(0, 0u32); 4];
    let mut changed = 0;
    for &token in tokens {
        let key = (token & ID_MASK) as usize;
        let price = token >> 21;
        let old = pending[..changed]
            .iter()
            .rev()
            .find(|(i, _)| *i == key)
            .map_or(stock[key], |&(_, v)| v);
        let available = (old >> 7) & 8191;
        let total = old >> 20;
        let new = if price != 0 {
            (old & !127)
                .checked_add(BLOCK + 12800 + price)
                .ok_or(Fault::Capacity)?
        } else if key / RANGE == 1 {
            if total == 0 || total * 100 != available {
                continue;
            }
            0
        } else {
            if available < 100 {
                continue;
            }
            if total == 1 {
                0
            } else {
                old.checked_sub(BLOCK + 12800).ok_or(Fault::Invalid)?
            }
        };
        pending[changed] = (key, new);
        changed += 1;
    }
    for &(key, value) in &pending[..changed] {
        stock[key] = value;
    }
    Ok(changed as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ties_duplicates_sold_out_and_price_changes() {
        let mut stock = [BLOCK + 12800 + 70, BLOCK + 12800 + 70, BLOCK + 90];
        let mut account = tx::Account { mask: 0, bill: 0 };
        let mut selected = [0; 3];
        let same_price = [ACTIVE, (1 << 21) | 1];
        assert_eq!(
            book(&mut stock, &mut account, &mut selected, &same_price, 1).unwrap(),
            ACTIVE + 70 * 256 + 1
        );
        assert_eq!(account.mask, 1);
        assert_eq!(
            book(&mut stock, &mut account, &mut selected, &same_price, 1).unwrap(),
            0
        );
        let sold_out = [ACTIVE | (1 << 21) | 1, (2 << 21) | 2];
        assert_eq!(
            book(&mut stock, &mut account, &mut selected, &sold_out, 1).unwrap(),
            0
        );
        assert_eq!(update(&mut stock, &[90 << 21]).unwrap(), 1);
        assert_eq!(
            cancel(&mut stock, &mut account, &[0, 1, 2]).unwrap(),
            70 * 256 + 2
        );
        assert_eq!(stock[0], 2 * BLOCK + 25600 + 90);
        assert_eq!(cancel(&mut stock, &mut account, &[0, 1, 2]).unwrap(), 0);
    }

    #[test]
    fn repeated_updates_and_late_overflow_do_not_leak_partial_changes() {
        let initial = [0, u32::MAX];
        let mut stock = initial;
        assert!(matches!(
            update(&mut stock, &[50 << 21, (90 << 21) | 1]),
            Err(Fault::Capacity)
        ));
        assert_eq!(stock, initial);
        assert_eq!(update(&mut stock, &[50 << 21, 0, 0, 80 << 21]).unwrap(), 3);
        assert_eq!(stock[0], BLOCK + 12800 + 80);
        let mut account = tx::Account {
            mask: 3,
            bill: ACTIVE + 130 * 256 + 2,
        };
        let before = stock;
        assert!(matches!(
            cancel(&mut stock, &mut account, &[0, 1]),
            Err(Fault::Capacity)
        ));
        assert_eq!(stock, before);
        assert_eq!(account.mask, 3);
        stock[1] = BLOCK + 99 * 128 + 80;
        assert_eq!(
            cancel(&mut stock, &mut account, &[0, 1]).unwrap(),
            130 * 256 + 3
        );
        assert_eq!(account.mask, 0);
    }
}
