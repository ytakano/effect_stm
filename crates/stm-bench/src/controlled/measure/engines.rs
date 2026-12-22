//! Only the STM participants use generated code. Mutexes operate on ordinary
//! arrays and keep all necessary guards until the last direct update.
use super::*;
use std::sync::Mutex;
use stm_workloads::explicit::batch;

pub(super) trait Engine: Sync + Sized {
    type Scratch;
    fn new(initial: [u32; N]) -> Self;
    fn scratch() -> Self::Scratch;
    fn execute(
        &self,
        cx: &mut Self::Scratch,
        c: Condition,
        req: &Request,
        policy: Policy,
    ) -> Report<u32>;
    fn values(self) -> [u32; N];
    #[cfg(feature = "diagnostic")]
    fn observe(cx: &mut Self::Scratch) -> Diagnostic;
}

fn failed(error: Error) -> Report<u32> {
    Report {
        result: Err(error),
        attempts: 0,
        conflicts: 0,
    }
}

impl<B: Backend> Engine for batch::Stm<B, N> {
    type Scratch = batch::Context<B, 16, 16>;

    fn new(initial: [u32; N]) -> Self {
        batch::Stm::<B>::with_layout(batch::Layout::fixed(initial)).unwrap()
    }
    fn scratch() -> Self::Scratch {
        batch::Context::new()
    }
    fn values(self) -> [u32; N] {
        self.into_values()
    }

    #[inline(never)]
    fn execute(
        &self,
        cx: &mut Self::Scratch,
        c: Condition,
        req: &Request,
        policy: Policy,
    ) -> Report<u32> {
        macro_rules! bind {
            ($name:ident; $($i:literal),+) => {{
                // Range and distinctness are checked before launching workers.
                let call=batch::$name::bind(self,$(self.values().at(req.ids[$i]).unwrap()),+,req.salt,req.limit);
                match call {
                    Ok(call)=>call.run(cx,policy),
                    Err(error)=>failed(error),
                }
            }};
            ($name:ident)=>{bind!($name;0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15)};
        }
        match (c.u, c.w, c.iterations) {
            (4, 1, 0) => bind!(base4;0,1,2,3),
            (8, 1, 0) => bind!(base8;0,1,2,3,4,5,6,7),
            (16, 0, 0) => bind!(read16),
            (16, 16, 0) => bind!(write16),
            (16, 1, 0) => bind!(base),
            (16, 1, 64) => bind!(mix64),
            (16, 1, 512) => bind!(mix512),
            (16, 1, 4096) => bind!(mix4096),
            (16, 1, 32768) => bind!(mix32768),
            _ => failed(Error::OutOfBounds),
        }
    }
    #[cfg(feature = "diagnostic")]
    fn observe(cx: &mut Self::Scratch) -> Diagnostic {
        let counts = crate::diagnostic::take_batch_counts();
        let native = cx.take_counters().unwrap_or_default();
        Diagnostic::Stm {
            conflicts: counts.conflicts,
            read_slots: counts.read_slots,
            write_slots: counts.write_slots,
            cas_attempts: native.cas_attempts,
            validations: native.validations,
            scanned_entries: native.scanned_entries,
            lock_hold_ns: counts.lock_hold_ns,
        }
    }
}

pub(super) type Single = Mutex<[u32; N]>;
#[repr(align(64))]
pub(super) struct Shard(pub(super) Mutex<[u32; STRIDE]>);
pub(super) type Sharded = [Shard; N / STRIDE];

#[derive(Default)]
pub(super) struct LockTimes {
    #[cfg(feature = "diagnostic")]
    wait_ns: u64,
    #[cfg(feature = "diagnostic")]
    hold_ns: u64,
}

impl LockTimes {
    // Nested calls count wait and hold per lock. Holding the first shard
    // includes the interval spent acquiring and releasing the second.
    fn under<T>(
        &mut self,
        lock: &Mutex<T>,
        operation: impl FnOnce(&mut T, &mut Self) -> Result<u32, Error>,
    ) -> Result<u32, Error> {
        #[cfg(feature = "diagnostic")]
        let start = Instant::now();
        let mut guard = lock.lock().map_err(|_| Error::InvalidRef)?;
        #[cfg(feature = "diagnostic")]
        let acquired = Instant::now();
        let result = operation(&mut guard, self);
        drop(guard);
        #[cfg(feature = "diagnostic")]
        {
            self.wait_ns += ns(acquired.duration_since(start));
            self.hold_ns += ns(acquired.elapsed());
        }
        result
    }
    #[cfg(feature = "diagnostic")]
    fn take(&mut self) -> Diagnostic {
        let stats = std::mem::take(self);
        Diagnostic::Mutex {
            wait_ns: stats.wait_ns,
            hold_ns: stats.hold_ns,
        }
    }
}

// The higher-ranked return lifetime is tied to this particular borrow of
// the guarded arrays. No reference survives the next access.
fn update<const U: usize, const W: usize, const I: u32, T>(
    req: &Request,
    mut data: T,
    at: impl Fn(&mut T, usize) -> &mut u32,
) -> Result<u32, Error> {
    let mut x = req.salt;
    for &id in &req.ids[..U] {
        x = x.checked_add(*at(&mut data, id)).ok_or(Error::Arithmetic)?;
    }
    x %= 65521;
    // The checked input range implies x*x + salt <= 65520*65521.
    for _ in 0..I {
        x = (x * x + req.salt) % 65521;
    }
    if x > req.limit {
        return Err(Error::Aborted(1));
    }
    let delta = 1 + (x & 1);
    for &id in &req.ids[..W] {
        at(&mut data, id)
            .checked_add(delta)
            .ok_or(Error::Arithmetic)?;
    }
    for &id in &req.ids[..W] {
        *at(&mut data, id) += delta;
    }
    Ok(x)
}

// Select the fixed transaction before acquiring any guards, just as the
// STM path selects the generated entry before bind and begin.
trait Locked {
    fn locked<const U: usize, const W: usize, const I: u32>(
        &self,
        cx: &mut LockTimes,
        req: &Request,
    ) -> Result<u32, Error>;

    #[inline]
    fn dispatch(&self, cx: &mut LockTimes, c: Condition, req: &Request) -> Report<u32> {
        let result = match (c.u, c.w, c.iterations) {
            (4, 1, 0) => self.locked::<4, 1, 0>(cx, req),
            (8, 1, 0) => self.locked::<8, 1, 0>(cx, req),
            (16, 0, 0) => self.locked::<16, 0, 0>(cx, req),
            (16, 16, 0) => self.locked::<16, 16, 0>(cx, req),
            (16, 1, 0) => self.locked::<16, 1, 0>(cx, req),
            (16, 1, 64) => self.locked::<16, 1, 64>(cx, req),
            (16, 1, 512) => self.locked::<16, 1, 512>(cx, req),
            (16, 1, 4096) => self.locked::<16, 1, 4096>(cx, req),
            (16, 1, 32768) => self.locked::<16, 1, 32768>(cx, req),
            _ => Err(Error::OutOfBounds),
        };
        Report {
            result,
            attempts: 0,
            conflicts: 0,
        }
    }
}

impl Locked for Single {
    fn locked<const U: usize, const W: usize, const I: u32>(
        &self,
        cx: &mut LockTimes,
        req: &Request,
    ) -> Result<u32, Error> {
        cx.under(self, |values, _| {
            update::<U, W, I, _>(req, values, |v, id| &mut v[id])
        })
    }
}

impl Locked for Sharded {
    fn locked<const U: usize, const W: usize, const I: u32>(
        &self,
        cx: &mut LockTimes,
        req: &Request,
    ) -> Result<u32, Error> {
        // Every admitted pattern touches at most two regions, including reads.
        let mut lo = req.ids[0] / STRIDE;
        let mut hi = lo;
        for &id in &req.ids[1..U] {
            lo = lo.min(id / STRIDE);
            hi = hi.max(id / STRIDE);
        }
        cx.under(&self[lo].0, |first, times| {
            if hi == lo {
                return update::<U, W, I, _>(req, first, |v, id| &mut v[id % STRIDE]);
            }
            times.under(&self[hi].0, |second, _| {
                update::<U, W, I, _>(req, [first, second], |v, id| {
                    &mut v[usize::from(id / STRIDE == hi)][id % STRIDE]
                })
            })
        })
    }
}

impl Engine for Single {
    type Scratch = LockTimes;
    fn new(initial: [u32; N]) -> Self {
        Mutex::new(initial)
    }
    fn scratch() -> LockTimes {
        LockTimes::default()
    }
    fn values(self) -> [u32; N] {
        self.into_inner().unwrap_or_else(|e| e.into_inner())
    }
    #[inline(never)]
    fn execute(&self, cx: &mut LockTimes, c: Condition, req: &Request, _: Policy) -> Report<u32> {
        self.dispatch(cx, c, req)
    }
    #[cfg(feature = "diagnostic")]
    fn observe(cx: &mut LockTimes) -> Diagnostic {
        cx.take()
    }
}

impl Engine for Sharded {
    type Scratch = LockTimes;
    fn new(initial: [u32; N]) -> Self {
        std::array::from_fn(|i| {
            Shard(Mutex::new(
                initial[i * STRIDE..][..STRIDE].try_into().unwrap(),
            ))
        })
    }
    fn scratch() -> LockTimes {
        LockTimes::default()
    }
    fn values(self) -> [u32; N] {
        let mut values = [0; N];
        for (dest, shard) in values.as_chunks_mut::<STRIDE>().0.iter_mut().zip(self) {
            dest.copy_from_slice(&shard.0.into_inner().unwrap_or_else(|e| e.into_inner()));
        }
        values
    }
    #[inline(never)]
    fn execute(&self, cx: &mut LockTimes, c: Condition, req: &Request, _: Policy) -> Report<u32> {
        self.dispatch(cx, c, req)
    }
    #[cfg(feature = "diagnostic")]
    fn observe(cx: &mut LockTimes) -> Diagnostic {
        cx.take()
    }
}
