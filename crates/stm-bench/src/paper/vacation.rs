//! STAMP Vacation high. Original algorithm by Chi Cao Minh, Stanford University.
//! See bench/stamp/inputs/LICENSE and LICENSE.mt19937ar.
use super::*;

const ROWS: usize = 1_048_576;
const REQUESTS: usize = 4_194_304;
const RANGE: usize = 629_146;
const INLINE_KEYS: usize = 36;
const OVERFLOW_KEYS: usize = 2_048;
const _: () = assert!(3 * RANGE <= 1 << 21);
const ID_MASK: u32 = (1 << 21) - 1;
const ACTIVE: u32 = 1 << 31;
const NONE: u32 = u32::MAX;
const BLOCK: u32 = 1 << 20;

// The tests instantiate the exact same transactions with smaller tables.
macro_rules! vacation_transactions {
    ($items:tt, $accounts:tt, $overflow:tt) => {
        stm::stm_module! {
            pub mod tx {
                pub struct Account { mask: u64, bill: u32 }
                pub struct Updates { a:u32, b:u32, c:u32, d:u32 }
                pub struct CancelKeys {
                    a: u64, b: u64, c: u64, d: u64, e: u64, f: u64,
                    g: u64, h: u64, i: u64, j: u64, k: u64, l: u64
                }
                pub shared {
                    stock: [u32; $items],
                    customers: [Account; $accounts],
                    cancel_keys: [u32; $overflow],
                }

                fn better(old:u32,token:u32)->u32 {
                    if token >= 0x80000000 { return token; }
                    if (read(stock[token & 2097151]) & 127) > (read(stock[old & 2097151]) & 127) { return token; }
                    old
                }

                pub transaction reserve(id:u32,count:u32,groups:u32,q:Updates)->u32 {
                    local { winners: [u32; 3] }
                    for j in 0..bounded(count,4) {
                        let item = operation(q,j);
                        let slot = (item >> 27) & 3;
                        let best = better(winners.get(slot), item);
                        winners.set(slot, best);
                    }
                    let before = read(customers[id].bill);
                    for i in 0..bounded(groups,3) {
                        let token = winners.get(i);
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

                fn packed_word(keys: CancelKeys, word: u32) -> u64 {
                    if word == 0 { return keys.a; }
                    if word == 1 { return keys.b; }
                    if word == 2 { return keys.c; }
                    if word == 3 { return keys.d; }
                    if word == 4 { return keys.e; }
                    if word == 5 { return keys.f; }
                    if word == 6 { return keys.g; }
                    if word == 7 { return keys.h; }
                    if word == 8 { return keys.i; }
                    if word == 9 { return keys.j; }
                    if word == 10 { return keys.k; }
                    keys.l
                }

                fn inline_count(count: u32) -> u32 {
                    if count > 36 { return 36; }
                    count
                }

                pub transaction cancel(id: u32, start: u32, count: u32, keys: CancelKeys) -> u32 {
                    let old = read(customers[id]);
                    let bill = old.bill;
                    if bill == 0 { return 0; }
                    let mask = old.mask;
                    if mask != 0u64 {
                        let n = inline_count(count);
                        for i in 0..bounded(n, 36) {
                            if (mask & (1u64 << i)) != 0u64 {
                                let packed = packed_word(keys, i / 3);
                                let key = cast::<u32>((packed >> ((i % 3) * 21)) & 2097151u64);
                                write(stock[key], read(stock[key]) + 128);
                            }
                        }
                        for i in 0..bounded(count - n, 28) {
                            if (mask & (1u64 << (36 + i))) != 0u64 {
                                let key = read(cancel_keys[start+i]);
                                write(stock[key], read(stock[key]) + 128);
                            }
                        }
                    }
                    write(customers[id].mask, 0u64);
                    write(customers[id].bill, 0);
                    (bill & 0x7fffffff) + 1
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

                pub transaction update(count:u32,q:Updates)->u32 {
                    local { changes: u32 = 0 }
                    for i in 0..bounded(count,4) {
                        let token=operation(q,i);
                        let changed=update_item(token & 2097151,token >> 21);
                        changes = changes + changed;
                    }
                    changes
                }
            }
        }
    };
}
vacation_transactions!(1887438, 629146, 2048);
const _: () = assert!(tx::READ_BOUND == 95 && tx::WRITE_BOUND == 67);

paper_app!(stock, customers, cancel_keys);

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

#[derive(Clone, Copy)]
struct Cancellation {
    start: u32,
    count: u32,
    keys: tx::CancelKeys,
}

impl Cancellation {
    fn prepare(candidates: &[u32], overflow: &mut Vec<u32>) -> Result<Self> {
        ensure!(candidates.len() <= 64, "Vacation reservation mask overflow");
        ensure!(
            candidates.iter().all(|&key| (key as usize) < 3 * RANGE),
            "Vacation resource key out of range"
        );
        let (head, tail) = candidates.split_at(candidates.len().min(INLINE_KEYS));
        let start = overflow.len();
        ensure!(
            start + tail.len() <= OVERFLOW_KEYS,
            "Vacation cancellation table overflow"
        );
        let mut words = [0u64; INLINE_KEYS / 3];
        for (i, &key) in head.iter().enumerate() {
            words[i / 3] |= u64::from(key) << (21 * (i % 3));
        }
        let [a, b, c, d, e, f, g, h, i, j, k, l] = words;
        overflow.extend_from_slice(tail);
        Ok(Self {
            start: start as u32,
            count: candidates.len() as u32,
            keys: tx::CancelKeys {
                a,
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
            },
        })
    }
}

struct App {
    stock: Vec<u32>,
    requests: Vec<Request>,
    accounts: Vec<Index>,
    keys: Vec<u32>,
    cancel_keys: Vec<u32>,
    cancellations: Vec<Cancellation>,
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
        let mut cancel_keys = Vec::with_capacity(OVERFLOW_KEYS);
        let mut cancellations =
            Vec::with_capacity(accounts.iter().filter(|a| a.delete.is_some()).count());
        for account in &mut accounts {
            if account.delete.is_some() {
                let candidates = keys
                    .get(account.first..account.first + account.count)
                    .context("Vacation cancellation index out of range")?;
                account.delete = Some(cancellations.len());
                cancellations.push(Cancellation::prepare(candidates, &mut cancel_keys)?);
            }
        }
        Ok(Self {
            stock,
            requests: prefault(requests),
            accounts: prefault(accounts),
            keys: prefault(keys),
            cancel_keys,
            cancellations,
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
            cancel_keys: [0; OVERFLOW_KEYS],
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
                    transact!(
                        client,
                        meter,
                        |db| tx::reserve::bind(db, id, count, groups, q),
                        |s| {
                            book(
                                &mut s.stock,
                                &mut s.customers[id as usize],
                                &tokens[..count as usize],
                                groups as usize,
                            )?
                        }
                    )
                }
                Request::Delete { id } => {
                    let index = &self.accounts[id as usize];
                    let arg = self.cancellations[index.delete.ok_or(Fault::Invalid)?];
                    transact!(
                        client,
                        meter,
                        |db| tx::cancel::bind(db, id, arg.start, arg.count, arg.keys),
                        |s| {
                            cancel(
                                &mut s.stock,
                                &mut s.customers[id as usize],
                                arg,
                                &s.cancel_keys,
                            )?
                        }
                    )
                }
                Request::Update { count, tokens } => {
                    let q = arguments(tokens);
                    transact!(client, meter, |db| tx::update::bind(db, count, q), |s| {
                        update(&mut s.stock, &tokens[..count as usize])?
                    })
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
            "remaining_bookings":bookings,"remaining_value":revenue,"cancel_keys":self.cancellations.iter().map(|c| c.count as usize).sum::<usize>(),
            "max_slots":self.accounts.iter().map(|a|a.count).max()}),
        )
    }
}

// Stage checked arithmetic before modifying the global mutex image. All
// indices and group boundaries have been validated by input construction.
fn book(stock: &mut [u32], customer: &mut tx::Account, tokens: &[u32], groups: usize) -> Step<u32> {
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
    for &(key, value) in &pending[..changed] {
        stock[key] = value;
    }
    *customer = account;
    Ok(result)
}

fn cancel(
    stock: &mut [u32],
    customer: &mut tx::Account,
    arg: Cancellation,
    overflow: &[u32],
) -> Step<u32> {
    let row = *customer;
    if row.bill == 0 {
        return Ok(0);
    }
    if row.mask == 0 {
        *customer = tx::Account { mask: 0, bill: 0 };
        return Ok((row.bill & !ACTIVE) + 1);
    }
    let mut pending = [(0, 0); 64];
    let mut changed = 0;
    let tx::CancelKeys {
        a,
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
    } = arg.keys;
    let words = [a, b, c, d, e, f, g, h, i, j, k, l];
    for i in 0..arg.count as usize {
        if row.mask & (1u64 << i) != 0 {
            let key = if i < INLINE_KEYS {
                (words[i / 3] >> (21 * (i % 3))) as u32 & ID_MASK
            } else {
                overflow[arg.start as usize + i - INLINE_KEYS]
            };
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

    mod small {
        vacation_transactions!(128, 1, 64);
    }

    use stm::{Attempt, containers::Failure};
    use stm_backends::Tl2;

    #[test]
    fn generated_resource_bounds_match_the_paper_layout() {
        assert_eq!((tx::FIXED_CELLS, tx::LOCAL_WORDS), (3_776_924, 3));
        use tx::{cancel, reserve, update};
        assert_eq!(
            (reserve::K, reserve::READ_BOUND, reserve::WRITE_BOUND),
            (347, 22, 15)
        );
        assert_eq!(
            (update::K, update::READ_BOUND, update::WRITE_BOUND),
            (219, 4, 4)
        );
        assert_eq!(
            (cancel::K, cancel::READ_BOUND, cancel::WRITE_BOUND),
            (2820, 95, 67)
        );
    }

    // Abort at the first commit per worker, after all tentative writes.
    struct RetryOnce;
    struct RetryTx<'a, T>(T, &'a mut bool);

    impl Backend for RetryOnce {
        const ID: &'static str = "vacation-retry-once";
        type Store<const N: usize> = <Tl2 as Backend>::Store<N>;
        type Scratch<const R: usize, const W: usize> = (<Tl2 as Backend>::Scratch<R, W>, bool);
        type Tx<'a, const N: usize, const R: usize, const W: usize> =
            RetryTx<'a, <Tl2 as Backend>::Tx<'a, N, R, W>>;

        fn init<const N: usize>(values: [u32; N]) -> Self::Store<N> {
            Tl2::init(values)
        }
        fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
            Tl2::into_values(store)
        }
        fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
            (Tl2::scratch(), true)
        }
        fn begin<'a, const N: usize, const R: usize, const W: usize>(
            store: &'a Self::Store<N>,
            scratch: &'a mut Self::Scratch<R, W>,
        ) -> Result<Self::Tx<'a, N, R, W>, stm::Fault> {
            Ok(RetryTx(Tl2::begin(store, &mut scratch.0)?, &mut scratch.1))
        }
    }

    impl<T: Attempt> Attempt for RetryTx<'_, T> {
        fn read(&mut self, i: usize) -> Result<u32, stm::Fault> {
            self.0.read(i)
        }
        fn write(&mut self, i: usize, value: u32) -> Result<(), stm::Fault> {
            self.0.write(i, value)
        }
        fn commit(self) -> Result<(), stm::Fault> {
            if std::mem::take(self.1) {
                self.0.abort();
                return Err(stm::Fault::Conflict(stm::spi::ConflictReason::Validation));
            }
            self.0.commit()
        }
        fn abort(self) {
            self.0.abort()
        }
    }

    fn on_small_table<B: Backend>(conflicts: u32) {
        use small::tx as test;
        let mut stock = [0; 128];
        stock[..5].copy_from_slice(&[
            BLOCK + 12800 + 70,
            BLOCK + 12800 + 70,
            BLOCK + 90,
            BLOCK + 12800 + 60,
            BLOCK + 12800 + 50,
        ]);
        stock[127] = u32::MAX;
        let mut account = tx::Account { mask: 0, bill: 0 };
        let db = test::Stm::<B>::with_initial(test::Initial {
            stock,
            customers: [test::Account { mask: 0, bill: 0 }],
            cancel_keys: [0; 64],
        })
        .unwrap();
        let policy = stm::Policy::max_attempts(2).unwrap();
        let args = |[a, b, c, d]: [u32; 4]| test::Updates { a, b, c, d };
        let mut cx = test::Context::<B>::new();
        let mut reserve = |tokens, count, groups| {
            test::reserve::bind(&db, 0, count, groups, args(tokens))
                .unwrap()
                .run(&mut cx, policy.with_instruction_budget(test::reserve::K))
        };
        let second = ACTIVE | (1 << 27) | (3 << 21) | 3;
        let third = ACTIVE | (2 << 27) | (63 << 21) | 4;
        // The third winner is invalid only after the first two reservations.
        let bad = reserve([ACTIVE, second, third | 128, 0], 3, 3);
        assert_eq!(bad.result, Err(Failure::Stm(stm::Fault::OutOfBounds)));
        assert_eq!(bad.attempts, 1);
        let tie = [ACTIVE, (1 << 21) | 1, second, third];
        let sold_out = [ACTIVE | (1 << 21) | 1, (2 << 21) | 2, 0, 0];
        for (tokens, count, groups, value, retries) in [
            (tie, 4, 3, ACTIVE + 180 * 256 + 3, conflicts),
            (tie, 4, 3, 0, 0),
            (sold_out, 2, 1, 0, 0),
        ] {
            let report = reserve(tokens, count, groups);
            assert_eq!(report.result, Ok(value));
            assert_eq!((report.attempts, report.conflicts), (1 + retries, retries));
            assert_eq!(
                book(
                    &mut stock,
                    &mut account,
                    &tokens[..count as usize],
                    groups as usize
                ),
                Ok(value)
            );
        }
        assert_eq!(account.mask, (1 << 63) | 9);

        let mut cx = test::Context::<B>::new();
        let mut issue = |tokens, count| {
            test::update::bind(&db, count, args(tokens))
                .unwrap()
                .run(&mut cx, policy.with_instruction_budget(test::update::K))
        };
        let bad = issue([(50 << 21) | 5, (90 << 21) | 127, 0, 0], 2);
        assert_eq!(bad.result, Err(Failure::Stm(stm::Fault::Arithmetic)));
        assert_eq!(bad.attempts, 1);
        let repeated = [(50 << 21) | 5, 5, 5, (80 << 21) | 5];
        let report = issue(repeated, 4);
        assert_eq!(report.result, Ok(3));
        assert_eq!(
            (report.attempts, report.conflicts),
            (1 + conflicts, conflicts)
        );
        assert_eq!(update(&mut stock, &repeated), Ok(3));
        assert_eq!(issue([6; 4], 1).result, Ok(0));
        let state = db.into_values();
        assert_eq!(state.stock, stock);
        assert_eq!(
            (state.customers[0].mask, state.customers[0].bill),
            (account.mask, account.bill)
        );
    }

    #[test]
    fn reserve_and_update_reuse_scratch_after_failure_and_retry() {
        on_small_table::<Tl2>(0);
        on_small_table::<stm_backends::SsStm>(0);
        on_small_table::<RetryOnce>(1);
    }

    fn test_keys(keys: tx::CancelKeys) -> small::tx::CancelKeys {
        let tx::CancelKeys {
            a,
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
        } = keys;
        small::tx::CancelKeys {
            a,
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
        }
    }

    #[test]
    fn cancellation_matches_the_original_key_list_and_rolls_back_a_final_overflow() {
        use small::tx as test;
        let policy = stm::Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        for count in [0usize, 1, 35, 36, 37, 55, 64] {
            let keys: Vec<_> = (0..count as u32).map(|i| (17 * i + 11) % 127).collect();
            let mut tail = vec![127; 3];
            let arg = Cancellation::prepare(&keys, &mut tail).unwrap();
            assert_eq!(arg.start, 3);
            assert_eq!(&tail[3..], &keys[count.min(INLINE_KEYS)..]);
            let all = ((1u128 << count) - 1) as u64;
            for mask in [all, all & 0x8040_1018_0000_0001, 0] {
                let bill = ACTIVE + mask.count_ones() * (70 * 256 + 1);
                let mut account = tx::Account { mask, bill };
                let mut stock = [BLOCK + 99 * 128 + 70; 128];
                // The extra key can force the last stock addition to overflow.
                stock[127] = u32::MAX;
                let mut expected = stock;
                for (i, &key) in keys.iter().enumerate() {
                    if mask & (1 << i) != 0 {
                        expected[key as usize] += 128;
                    }
                }
                let bad = if count == 64 && mask == u64::MAX {
                    let mut invalid = keys.clone();
                    invalid[63] = 127;
                    Some(Cancellation::prepare(&invalid, &mut tail).unwrap())
                } else {
                    None
                };
                let mut cancel_keys = [127; 64];
                cancel_keys[..tail.len()].copy_from_slice(&tail);
                let db = test::Stm::<Tl2>::with_initial(test::Initial {
                    stock,
                    customers: [test::Account { mask, bill }],
                    cancel_keys,
                })
                .unwrap();
                let mut cx = test::Context::<Tl2>::new();
                let mut issue = |a: Cancellation| {
                    test::cancel::bind(&db, 0, a.start, a.count, test_keys(a.keys))
                        .unwrap()
                        .run(&mut cx, policy)
                        .result
                };
                if let Some(invalid) = bad {
                    let before = (stock, account);
                    assert_eq!(
                        cancel(&mut stock, &mut account, invalid, &tail),
                        Err(Fault::Capacity)
                    );
                    assert_eq!((stock, account), before);
                    assert_eq!(
                        issue(invalid),
                        Err(stm::containers::Failure::Stm(stm::Fault::Arithmetic))
                    );
                }
                let result = (bill & !ACTIVE) + 1;
                assert_eq!(issue(arg), Ok(result));
                assert_eq!(cancel(&mut stock, &mut account, arg, &tail), Ok(result));
                assert_eq!(issue(arg), Ok(0));
                assert_eq!(stock, expected);
                assert_eq!(account, tx::Account { mask: 0, bill: 0 });
                let state = db.into_values();
                assert_eq!(state.stock, expected);
                assert_eq!(state.customers[0], test::Account { mask: 0, bill: 0 });
                assert_eq!(state.cancel_keys, cancel_keys);
            }
        }
    }

    #[test]
    fn cancellation_table_rejects_unrepresentable_input_before_append() {
        let mut tail = vec![1; OVERFLOW_KEYS - 1];
        let mut keys = [0; 37];
        keys[35] = 3 * RANGE as u32 - 1;
        keys[36] = 7;
        let arg = Cancellation::prepare(&keys, &mut tail).unwrap();
        assert_eq!(arg.keys.l >> 42, u64::from(keys[35]));
        assert_eq!(tail.len(), OVERFLOW_KEYS);
        assert_eq!(tail.last(), Some(&7));
        assert!(Cancellation::prepare(&keys, &mut tail).is_err());
        assert!(Cancellation::prepare(&[0; 65], &mut tail).is_err());
        assert!(Cancellation::prepare(&[3 * RANGE as u32], &mut tail).is_err());
        assert_eq!(tail.len(), OVERFLOW_KEYS);
    }

    #[test]
    #[ignore = "explicit full-size sequential comparison with the original cancellation table"]
    fn full_input_matches_original_vacation_results() {
        std::thread::Builder::new()
            .stack_size(128 << 20)
            .spawn(|| {
                let case: Case = serde_json::from_value(
                    json!({"app":"vacation","workers":1,"mode":"task","engine":"mutex"}),
                )
                .unwrap();
                let app = App::new(&case).unwrap();
                assert_eq!(
                    app.hash,
                    "9e359ce1b8e328c6441f61a2d411c1e8aa59353cdcac1c4a8ed2ae55b484d58c"
                );
                let mut s = app.initial();
                let mut local = app.local(0);
                for &request in &app.requests {
                    let response = match request {
                        Request::Book {
                            id,
                            count,
                            groups,
                            tokens,
                        } => book(
                            &mut s.stock,
                            &mut s.customers[id as usize],
                            &tokens[..count as usize],
                            groups as usize,
                        ),
                        Request::Update { count, tokens } => {
                            update(&mut s.stock, &tokens[..count as usize])
                        }
                        Request::Delete { id } => {
                            let index = &app.accounts[id as usize];
                            let arg = app.cancellations[index.delete.unwrap()];
                            cancel(
                                &mut s.stock,
                                &mut s.customers[id as usize],
                                arg,
                                &s.cancel_keys,
                            )
                        }
                    }
                    .unwrap();
                    local.record(request, response);
                }
                assert_eq!(
                    app.verify(&s, &[local]).unwrap(),
                    json!({
                        "booked":6721257,"cancel_keys":2673177,"canceled":1006946,
                        "charged":489681750,"deleted":200280,"max_slots":55,
                        "paid_bills":73359420,"remaining_bookings":5714311,
                        "remaining_value":416322330,"success":4161789,
                        "units":4194304,"updates":435573
                    })
                );
                assert_eq!(app.cancel_keys.len(), 1847);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    fn cancel_short(stock: &mut [u32], customer: &mut tx::Account, keys: &[u32]) -> Step<u32> {
        let mut overflow = Vec::new();
        let arg = Cancellation::prepare(keys, &mut overflow).unwrap();
        cancel(stock, customer, arg, &overflow)
    }

    #[test]
    fn ties_duplicates_sold_out_and_price_changes() {
        let mut stock = [BLOCK + 12800 + 70, BLOCK + 12800 + 70, BLOCK + 90];
        let mut account = tx::Account { mask: 0, bill: 0 };
        let same_price = [ACTIVE, (1 << 21) | 1];
        assert_eq!(
            book(&mut stock, &mut account, &same_price, 1).unwrap(),
            ACTIVE + 70 * 256 + 1
        );
        assert_eq!(account.mask, 1);
        assert_eq!(book(&mut stock, &mut account, &same_price, 1).unwrap(), 0);
        let sold_out = [ACTIVE | (1 << 21) | 1, (2 << 21) | 2];
        assert_eq!(book(&mut stock, &mut account, &sold_out, 1).unwrap(), 0);
        assert_eq!(update(&mut stock, &[90 << 21]).unwrap(), 1);
        assert_eq!(
            cancel_short(&mut stock, &mut account, &[0, 1, 2]).unwrap(),
            70 * 256 + 2
        );
        assert_eq!(stock[0], 2 * BLOCK + 25600 + 90);
        assert_eq!(
            cancel_short(&mut stock, &mut account, &[0, 1, 2]).unwrap(),
            0
        );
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
            cancel_short(&mut stock, &mut account, &[0, 1]),
            Err(Fault::Capacity)
        ));
        assert_eq!(stock, before);
        assert_eq!(account.mask, 3);
        stock[1] = BLOCK + 99 * 128 + 80;
        assert_eq!(
            cancel_short(&mut stock, &mut account, &[0, 1]).unwrap(),
            130 * 256 + 3
        );
        assert_eq!(account.mask, 0);
    }
}
