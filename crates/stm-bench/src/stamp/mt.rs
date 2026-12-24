//! MT19937 with the single-seed recurrence used by the STAMP inputs.
//! See bench/stamp/inputs/LICENSE.mt19937ar for the upstream notice.

const PERIOD_WORDS: usize = 624;

pub(super) struct Mt {
    state: [u32; PERIOD_WORDS],
    cursor: usize,
}

impl Mt {
    pub(super) fn new(seed: u32) -> Self {
        let mut state = [0; PERIOD_WORDS];
        let mut word = seed;
        state[0] = seed;
        for (i, slot) in state.iter_mut().enumerate().skip(1) {
            word = (word ^ (word >> 30))
                .wrapping_mul(1_812_433_253)
                .wrapping_add(i as u32);
            *slot = word;
        }
        Self { state, cursor: 0 }
    }

    pub(super) fn next(&mut self) -> u32 {
        // Twist only the requested word, retaining the other words in a ring.
        let i = self.cursor;
        self.cursor = (i + 1) % PERIOD_WORDS;
        let pair = (self.state[i] & 0x8000_0000) | (self.state[self.cursor] & 0x7fff_ffff);
        let correction = (pair & 1) * 0x9908_b0df;
        let mut word = self.state[(i + 397) % PERIOD_WORDS] ^ (pair >> 1) ^ correction;
        self.state[i] = word;
        word ^= word >> 11;
        word ^= (word << 7) & 0x9d2c_5680;
        word ^= (word << 15) & 0xefc6_0000;
        word ^ (word >> 18)
    }
}

#[test]
fn mt19937_reference_sequence() {
    let mut mt = Mt::new(5489);
    assert_eq!(mt.next(), 3_499_211_612);
    assert_eq!(mt.next(), 581_869_302);
    for _ in 2..9999 {
        mt.next();
    }
    assert_eq!(mt.next(), 4_123_659_995);
}
