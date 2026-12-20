//! Logical values and physical images for the multiword node workloads.
use crate::pool_oracle::{Allocator, Scheme};
use stm::Error;

pub type Pair = (bool, u64);

fn halves(bytes: [u8; 8]) -> [u32; 2] {
    let [a, b, c, d, e, f, g, h] = bytes;
    [
        u32::from_le_bytes([a, b, c, d]),
        u32::from_le_bytes([e, f, g, h]),
    ]
}

pub fn sample_words((valid, count): Pair) -> [u32; 3] {
    let [lo, hi] = halves(count.to_le_bytes());
    [valid.into(), lo, hi]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub active: bool,
    pub offset: i32,
    pub tag: u32,
    pub total: i64,
    pub done: bool,
    pub count: u64,
}

impl Record {
    pub fn words(self) -> [u32; 8] {
        let [lo, hi] = halves(self.total.to_le_bytes());
        let [count_lo, count_hi] = halves(self.count.to_le_bytes());
        [
            self.active.into(),
            u32::from_le_bytes(self.offset.to_le_bytes()),
            self.tag,
            lo,
            hi,
            self.done.into(),
            count_lo,
            count_hi,
        ]
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Request {
    Start(Pair),
    Inspect(bool),
    Publish(Pair, u32),
    Recycle(bool),
}

pub struct Slot {
    nodes: Allocator<1, 2>,
    pub live: bool,
    value: Pair,
}

impl Slot {
    pub fn new(scheme: Scheme) -> Self {
        Self {
            nodes: Allocator::new(scheme),
            live: false,
            value: Pair::default(),
        }
    }

    pub fn apply(&mut self, request: Request) -> Result<Pair, Error> {
        use Request::*;
        match request {
            Start(_) if self.live => Err(Error::WouldBlock),
            Start(x) => {
                self.nodes.allocate(0).unwrap();
                self.live = true;
                self.value = x;
                Ok(Pair::default())
            }
            _ if !self.live => Err(Error::WouldBlock),
            Inspect(_) => Ok(self.value),
            Publish(x, 0 | 1) => {
                self.value = x;
                Ok(x)
            }
            Publish(_, 2) => Err(Error::InvalidRef),
            Publish(_, 3) => Err(Error::Aborted(7)),
            Publish(_, _) => unreachable!(),
            Recycle(remove) => {
                self.nodes.release(0);
                self.live = !remove;
                if !remove {
                    self.nodes.allocate(0).unwrap();
                    self.value = Pair::default();
                }
                Ok(self.value)
            }
        }
    }

    pub fn cells(&self) -> [u32; 9] {
        let root = if self.live { self.nodes.code(0) } else { 0 };
        self.nodes
            .payload_cells(0, root, 0, &[sample_words(self.value)])
    }

    pub fn audit(&self, cells: &[u32; 9], todo: &mut Vec<u32>) {
        self.nodes.audit_payload_with::<3>(cells, 0, todo);
        assert_eq!(cells[0] != 0, self.live);
        assert_eq!(cells[3..6], sample_words(self.value));
    }
}

pub struct Stack {
    nodes: Allocator<2, 2>,
    order: Vec<(usize, Record)>,
    // Keep the last contents of dead nodes until their next allocation.
    words: [[u32; 8]; 2],
    pub sentinel: Option<u32>,
}

impl Stack {
    pub fn new(scheme: Scheme) -> Self {
        Self {
            nodes: Allocator::new(scheme),
            order: Vec::with_capacity(2),
            words: [[0; 8]; 2],
            sentinel: (scheme != Scheme::Workers(2)).then_some(0xfedc_ba98),
        }
    }

    fn root(&self) -> u32 {
        self.order.last().map_or(0, |&(id, _)| self.nodes.code(id))
    }

    pub fn push(&mut self, worker: usize, x: Record) -> Result<Record, Error> {
        if self.order.len() == 2 {
            return Err(Error::WouldBlock);
        }
        let id = self.nodes.allocate(worker).unwrap();
        self.nodes.links[id][1] = self.root();
        self.order.push((id, x));
        self.words[id] = x.words();
        Ok(Record::default())
    }

    pub fn take(&mut self) -> Result<Record, Error> {
        let (id, x) = self.order.pop().ok_or(Error::WouldBlock)?;
        self.nodes.release(id);
        Ok(x)
    }

    pub fn cells(&self) -> [u32; 26] {
        let mut cells = self.nodes.payload_cells(0, self.root(), 0, &self.words);
        if let Some(sentinel) = self.sentinel {
            cells[25] = sentinel;
        }
        cells
    }

    pub fn audit(&self, cells: &[u32; 26], todo: &mut Vec<u32>) {
        self.nodes.audit_payload_with::<8>(cells, 0, todo);
        let mut code = cells[0];
        for &(_, value) in self.order.iter().rev() {
            assert_ne!(code, 0);
            let start = 3 + 11 * ((code as usize & 3) - 1);
            assert_eq!(cells[start..start + 8], value.words());
            assert_eq!(cells[start + 8], 0);
            code = cells[start + 9];
        }
        assert_eq!(code, 0);
    }
}

#[test]
fn known_words_and_generations() {
    let mut slot = Slot::new(Scheme::List);
    let x = (true, 4_294_967_298);
    assert_eq!(slot.apply(Request::Start(x)), Ok((false, 0)));
    assert_eq!(slot.cells(), [3, 0, 3, 1, 2, 1, 0, 0, 0]);
    assert_eq!(slot.apply(Request::Publish(x, 2)), Err(Error::InvalidRef));
    assert_eq!(slot.apply(Request::Inspect(true)), Ok(x));
    assert_eq!(slot.apply(Request::Recycle(false)), Ok((false, 0)));
    assert_eq!(slot.cells(), [5, 0, 5, 0, 0, 0, 0, 0, 0]);
    let mut todo = Vec::with_capacity(3);
    slot.audit(&slot.cells(), &mut todo);

    let mut stack = Stack::new(Scheme::Workers(2));
    let y = Record {
        active: true,
        offset: i32::MIN,
        tag: 3,
        total: -2,
        done: false,
        count: 1 << 32,
    };
    assert_eq!(stack.push(1, y), Ok(Record::default()));
    assert_eq!(stack.cells()[0], 6);
    let cells = stack.cells();
    assert_eq!(cells[13], 3);
    assert_eq!(
        cells[14..22],
        [1, 0x8000_0000, 3, 0xffff_fffe, u32::MAX, 0, 0, 1]
    );
    assert_eq!(cells[22..], [0, 0, 1, 0]);
    assert_eq!(stack.push(1, Record::default()), Ok(Record::default()));
    assert_eq!(stack.cells()[12], 6);
    stack.audit(&stack.cells(), &mut todo);
    assert_eq!(stack.take(), Ok(Record::default()));
    assert_eq!(stack.take(), Ok(y));
    stack.audit(&stack.cells(), &mut todo);
}
