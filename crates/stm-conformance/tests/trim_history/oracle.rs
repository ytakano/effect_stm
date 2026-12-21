//! A deliberately small abstract machine. The bottom of the stack is
//! never removed. At most one published node is free, always number two.
use super::*;

pub(super) type Image = [u32; MAX];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scheme {
    List,
    Worker,
    Index,
    Bits,
    Tree,
}

impl Scheme {
    pub fn base(self) -> usize {
        usize::from(self != Self::Worker)
    }

    pub fn width(self) -> usize {
        match self {
            Self::List | Self::Worker => 3,
            Self::Index | Self::Bits => 4,
            Self::Tree => 5,
        }
    }

    pub fn metadata(self) -> usize {
        match self {
            Self::List => self.base() + 2,
            Self::Worker => 14,
            Self::Index | Self::Bits | Self::Tree => N + 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Status {
    pub published: usize,
    pub high_water: usize,
    pub saved: [Option<u32>; 3],
    pub retiring: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct State {
    pub scheme: Scheme,
    pub k: usize,
    pub reserved: bool,
    pub saved: u32,
    pub budget: u64,
    pub bytes: u64,
    pub deferred: bool,
    pub table_generation: u32,
    pub issued: u32,
    epoch: u32,
    bottom: u32,
    live: bool,
    generation: u32,
    top: u32,
    link: u32,
}

impl State {
    pub fn new<B: SegmentedBackend, M: Driver>(setup: Setup) -> Self {
        let fixed = size_of::<Db<B, M>>()
            + 33 * (size_of::<Vec<B::Cell>>() + 2 * size_of::<usize>() + size_of::<Vec<u32>>());
        let bytes = (M::SCHEME.width() * size_of::<B::Cell>()) as u64;
        // H=2 throughout the scheduled interval. A reservation can
        // either reuse row two or pay for one more history row.
        let mut state = Self {
            scheme: M::SCHEME,
            k: 2,
            reserved: false,
            saved: 0,
            budget: fixed as u64 + 3 * (bytes + 4),
            bytes,
            deferred: matches!(B::ID, "dctl-bounded" | "dcotl-bounded"),
            epoch: 0,
            table_generation: 0,
            issued: 0,
            bottom: 40,
            live: true,
            generation: 1,
            top: 60,
            link: 65,
        };
        if setup != Full {
            state.apply(Pop(false));
        }
        if setup == Readd {
            state.apply(Trim);
            // The prepared replacement is private. Retain only its new
            // initial contents in the invisible suffix of the SPI image.
            state.top = 0;
            state.link = 0;
        }
        if matches!(setup, Reserved | Readd) {
            state.apply(Reserve);
        }
        state
    }

    pub fn tags(self, staged: bool) -> [u8; MAX - N] {
        let width = self.scheme.width();
        let visible = (self.k + usize::from(staged)) * width;
        std::array::from_fn(|i| {
            if i >= visible {
                0
            } else if i >= width && self.saved != 0 {
                (i + width + 1) as u8
            } else {
                (i + 1) as u8
            }
        })
    }

    pub fn keep_one(self) -> TrimOutcome {
        if self.k == 2 && !self.live {
            TrimOutcome::KeptSpare
        } else {
            TrimOutcome::InUse
        }
    }

    pub fn len(self) -> usize {
        N + self.k * self.scheme.width()
    }

    pub fn status(self, retiring: bool) -> Status {
        Status {
            published: self.k,
            high_water: 2,
            saved: [Some(0), Some(self.saved), None],
            retiring: u64::from(retiring) * self.bytes,
        }
    }

    pub fn image(self) -> Image {
        let mut words = [0; MAX];
        let base = self.scheme.base();
        let free = self.k == 2 && !self.live;
        words[base] = if self.live {
            (self.generation << 6) | 2
        } else {
            65
        };
        words[base + 3] = u32::from(free);
        words[base + 4] = self.k as u32;
        words[base + 5] = if self.reserved { self.k as u32 + 1 } else { 0 };
        words[base + 6] = self.epoch;
        words[base + 13] = self.table_generation;
        let used = self.budget - 4 - (3 - self.k) as u64 * self.bytes;
        let reservation = u64::from(self.reserved) * (self.bytes + 4 * u64::from(self.k == 2));
        assert!(used + reservation <= self.budget);
        for (i, value) in [(7, used), (9, reservation), (11, self.budget)] {
            words[base + i] = value as u32;
            words[base + i + 1] = (value >> 32) as u32;
        }
        words[N..N + 3].copy_from_slice(&[3, self.bottom, 0]);
        let tail = N + self.scheme.width();
        words[tail..tail + 3].copy_from_slice(&[
            self.generation * 2 + u32::from(self.live),
            self.top,
            self.link,
        ]);
        if free {
            // The sole free number is 2. Both its bitmap bit and its
            // indexed/list representation happen to have value 2.
            words[self.scheme.metadata()] = 2;
            if self.scheme == Scheme::Tree {
                words[N + 4] = 1;
            }
        }
        words
    }

    pub fn published(self) -> Image {
        let mut visible = self.image();
        visible[self.len()..].fill(0);
        visible
    }

    pub fn apply(&mut self, action: Action) -> Answer {
        use Answer::*;
        use GrowthError::{InProgress, Stm};
        let validation = Error::RetryLimit {
            last: ConflictReason::Validation,
        };
        match action {
            Trim if self.reserved => Trimmed(Err(InProgress)),
            Trim if self.k == 1 || self.live => Trimmed(Ok(TrimOutcome::InUse)),
            Trim => {
                self.issued += 1;
                self.table_generation = self.issued;
                self.k = 1;
                self.saved = self.generation;
                Trimmed(Ok(TrimOutcome::Removed {
                    id: 1,
                    bytes: self.bytes,
                }))
            }
            TrimCommitFault => Trimmed(Err(Stm(validation))),
            TrimWriteFault => Trimmed(Err(Stm(Error::WriteFull))),
            Reserve => {
                self.reserved = true;
                self.epoch += 1;
                Managed(Ok(()))
            }
            Publish(true) => Managed(Err(Stm(validation))),
            Publish(false) => {
                self.issued += 1;
                self.table_generation = self.issued;
                self.k = 2;
                self.reserved = false;
                Managed(Ok(()))
            }
            Cancel => {
                self.reserved = false;
                Managed(Ok(()))
            }
            Push(_) if self.k == 1 => User(Err(SegmentedError::PoolExhausted {
                owner: 0,
                required: 1,
            })),
            Push(x) => {
                self.live = true;
                self.generation += 1;
                self.top = x;
                self.link = 65;
                User(Ok(x))
            }
            Pop(true) | Inspect(true) => User(Err(SegmentedError::Stm(Error::Aborted(7)))),
            Pop(false) => {
                self.live = false;
                if matches!(self.scheme, Scheme::List | Scheme::Worker) {
                    self.link = 0;
                }
                User(Ok(self.top))
            }
            Peek => User(Ok(if self.live { self.top } else { self.bottom })),
            Bump => {
                self.bottom += 1;
                User(Ok(self.bottom))
            }
            Inspect(false) => User(Ok(self.k as u32)),
            Two => unreachable!("only used to obtain a shortage during setup"),
        }
    }
}

impl Answer {
    pub fn success(self) -> bool {
        matches!(
            self,
            Self::User(Ok(_)) | Self::Managed(Ok(())) | Self::Trimmed(Ok(_))
        )
    }

    pub fn report(self) -> Report {
        let conflict = matches!(
            self,
            Self::Managed(Err(GrowthError::Stm(Error::RetryLimit { .. })))
                | Self::Trimmed(Err(GrowthError::Stm(Error::RetryLimit { .. })))
                | Self::User(Err(SegmentedError::Stm(Error::RetryLimit { .. })))
        );
        Report {
            answer: self,
            attempts: 1,
            conflicts: u32::from(conflict),
        }
    }

    pub fn conflict(action: Action, last: ConflictReason) -> Self {
        let error = Error::RetryLimit { last };
        if action.trim() {
            Self::Trimmed(Err(GrowthError::Stm(error)))
        } else if matches!(action, Publish(_) | Reserve | Cancel) {
            Self::Managed(Err(GrowthError::Stm(error)))
        } else {
            Self::User(Err(SegmentedError::Stm(error)))
        }
    }
}
