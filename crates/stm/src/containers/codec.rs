//! Canonical cell encodings. Ordering uses the logical value, never its raw cells.
use super::{Failure, Result};
use core::sync::atomic::{AtomicU32, Ordering};

#[doc(hidden)]
pub trait Codec: Copy {
    const WORDS: usize;
    fn encode(self, out: &mut [u32]);
    fn decode(input: &[u32]) -> Result<Self>;
    fn valid(&self, _symbols: u64) -> bool {
        true
    }
}
// Local copies borrow the input register and write directly into the worker slice.
pub(super) fn encode_array<T: Codec, const L: usize>(values: &[T; L], out: &mut [u32]) {
    if <[T; L]>::WORDS == 0 || out.len() != <[T; L]>::WORDS {
        return;
    }
    for (value, words) in values.iter().zip(out.chunks_exact_mut(T::WORDS)) {
        value.encode(words);
    }
}

impl<T: Codec, const L: usize> Codec for [T; L] {
    // Zero marks an invalid array width and is rejected before storage access.
    const WORDS: usize = match T::WORDS.checked_mul(L) {
        Some(n @ 1..=4096) => n,
        _ => 0,
    };

    fn encode(self, out: &mut [u32]) {
        encode_array(&self, out);
    }

    fn decode(input: &[u32]) -> Result<Self> {
        if Self::WORDS == 0 || input.len() != Self::WORDS {
            return Err(Failure::Invalid);
        }
        let (first, rest) = input.split_at(T::WORDS);
        let mut values = [T::decode(first)?; L];
        for (value, words) in values[1..].iter_mut().zip(rest.chunks_exact(T::WORDS)) {
            *value = T::decode(words)?;
        }
        Ok(values)
    }

    fn valid(&self, symbols: u64) -> bool {
        Self::WORDS != 0 && self.iter().all(|value| value.valid(symbols))
    }
}

impl Codec for () {
    const WORDS: usize = 0;
    fn encode(self, _: &mut [u32]) {}
    fn decode(_: &[u32]) -> Result<Self> {
        Ok(())
    }
}
// Preserve the narrow two's-complement bit pattern without sign extension.
macro_rules! small_integer {
    ($t:ty, $bits:ty) => {
        impl Codec for $t {
            const WORDS: usize = 1;
            fn encode(self, out: &mut [u32]) {
                if let [word] = out {
                    *word = u32::from(self as $bits);
                }
            }
            fn decode(input: &[u32]) -> Result<Self> {
                let &[word] = input else {
                    return Err(Failure::Invalid);
                };
                let bits = <$bits>::try_from(word).map_err(|_| Failure::Invalid)?;
                Ok(bits as Self)
            }
        }
    };
}
small_integer!(u8, u8);
small_integer!(i8, u8);
small_integer!(u16, u16);
small_integer!(i16, u16);

macro_rules! integer {
    ($t:ty,$words:literal) => {
        impl Codec for $t {
            const WORDS: usize = $words;
            #[inline]
            fn encode(self, out: &mut [u32]) {
                for (i, w) in out.iter_mut().enumerate() {
                    *w = ((self as u64) >> (32 * i)) as u32;
                }
            }
            #[inline]
            fn decode(input: &[u32]) -> Result<Self> {
                if input.len() != Self::WORDS {
                    return Err(Failure::Invalid);
                }
                Ok(input
                    .iter()
                    .rev()
                    .fold(0u64, |a, &w| a << 32 | u64::from(w)) as Self)
            }
        }
    };
}
integer!(u32, 1);
integer!(i32, 1);
integer!(u64, 2);
integer!(i64, 2);

// Storage preserves every bit, including the sign of zero and NaN payloads.
macro_rules! float {
    ($t:ty, $bits:ty) => {
        impl Codec for $t {
            const WORDS: usize = <$bits>::WORDS;
            fn encode(self, out: &mut [u32]) {
                if out.len() == Self::WORDS {
                    self.to_bits().encode(out);
                }
            }
            fn decode(input: &[u32]) -> Result<Self> {
                <$bits>::decode(input).map(Self::from_bits)
            }
        }
    };
}
float!(f32, u32);
float!(f64, u64);

impl Codec for bool {
    const WORDS: usize = 1;
    fn encode(self, out: &mut [u32]) {
        out[0] = u32::from(self);
    }
    fn decode(input: &[u32]) -> Result<Self> {
        match input {
            [0] => Ok(false),
            [1] => Ok(true),
            _ => Err(Failure::Invalid),
        }
    }
}

/// A string ordered by its UTF-8 bytes. No implicit truncation or normalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct FixedStr<const N: usize> {
    bytes: [u8; N],
    len: u32,
}
impl<const N: usize> FixedStr<N> {
    pub fn new(s: &str) -> Result<Self> {
        if !(1..=124).contains(&N) {
            return Err(Failure::Invalid);
        }
        if s.len() > N {
            return Err(Failure::Full);
        }
        let mut bytes = [0; N];
        bytes[..s.len()].copy_from_slice(s.as_bytes());
        Ok(Self {
            bytes,
            len: s.len() as u32,
        })
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len as usize]).expect("validated UTF-8")
    }
}
impl<const N: usize> Codec for FixedStr<N> {
    const WORDS: usize = 1 + N.div_ceil(4);
    fn encode(self, out: &mut [u32]) {
        out.fill(0);
        out[0] = self.len;
        for (i, &b) in self.bytes.iter().enumerate() {
            out[1 + i / 4] |= u32::from(b) << ((i % 4) * 8);
        }
    }
    fn decode(input: &[u32]) -> Result<Self> {
        if !(1..=124).contains(&N) || input.len() != Self::WORDS || input[0] as usize > N {
            return Err(Failure::Invalid);
        }
        let mut bytes = [0; N];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = (input[1 + i / 4] >> ((i % 4) * 8)) as u8;
        }
        let s = Self::new(
            core::str::from_utf8(&bytes[..input[0] as usize]).map_err(|_| Failure::Invalid)?,
        )?;
        let mut check = [0; 32];
        s.encode(&mut check[..Self::WORDS]);
        if &check[..Self::WORDS] != input {
            return Err(Failure::Invalid);
        }
        Ok(s)
    }
}

/// Identifiers are ordered by registration index, not by text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SymbolId(u32, u32);
impl Codec for SymbolId {
    const WORDS: usize = 2;
    fn encode(self, out: &mut [u32]) {
        out.copy_from_slice(&[self.0, self.1]);
    }
    fn decode(input: &[u32]) -> Result<Self> {
        match input {
            [table, i] if *table != 0 => Ok(Self(*table, *i)),
            _ => Err(Failure::Invalid),
        }
    }
    fn valid(&self, symbols: u64) -> bool {
        self.0 == (symbols >> 32) as u32 && self.1 < symbols as u32
    }
}

/// Construct an immutable dictionary outside all transactions.
pub struct Symbols<'a, const N: usize> {
    entries: [&'a str; N],
    id: u32,
}
impl<'a, const N: usize> Symbols<'a, N> {
    pub fn new(entries: [&'a str; N]) -> Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        if N > u32::MAX as usize
            || entries
                .iter()
                .enumerate()
                .any(|(i, s)| entries[..i].contains(s))
        {
            return Err(Failure::Invalid);
        }
        let id = NEXT
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1))
            .map_err(|_| Failure::Limit)?;
        Ok(Self { entries, id })
    }
    pub fn id(&self, s: &str) -> Result<SymbolId> {
        self.entries
            .iter()
            .position(|&v| v == s)
            .map(|i| SymbolId(self.id, i as u32))
            .ok_or(Failure::Missing)
    }
    pub fn get(&self, id: SymbolId) -> Result<&'a str> {
        if !id.valid(self.key()) {
            return Err(Failure::Invalid);
        }
        Ok(self.entries[id.1 as usize])
    }
    #[doc(hidden)]
    pub fn key(&self) -> u64 {
        u64::from(self.id) << 32 | N as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrays_preserve_element_order_and_check_each_value() {
        let input = [0x1234_5678_9abc_def0u64, 0xfedc_ba98_7654_3210];
        let mut words = [0; 4];
        input.encode(&mut words);
        assert_eq!(words, [0x9abc_def0, 0x1234_5678, 0x7654_3210, 0xfedc_ba98]);
        assert_eq!(<[u64; 2]>::decode(&words), Ok(input));
        assert_eq!(<[u64; 2]>::decode(&words[..3]), Err(Failure::Invalid));
        input.encode(&mut words[..3]);
        assert_eq!(<[u64; 2]>::decode(&words), Ok(input));
        assert_eq!(<[bool; 2]>::decode(&[0, 2]), Err(Failure::Invalid));
        assert_eq!(<[u8; 0]>::decode(&[]), Err(Failure::Invalid));
        assert_eq!(<[(); 1]>::decode(&[]), Err(Failure::Invalid));
        let key = 1u64 << 32 | 2;
        assert!([SymbolId(1, 0), SymbolId(1, 1)].valid(key));
        assert!(![SymbolId(1, 0), SymbolId(1, 2)].valid(key));
    }

    #[test]
    fn overflowing_array_width_is_rejected_before_decoding() {
        #[derive(Clone, Copy)]
        struct Huge;
        impl Codec for Huge {
            const WORDS: usize = usize::MAX / 2 + 2;
            fn encode(self, _: &mut [u32]) {
                unreachable!()
            }
            fn decode(_: &[u32]) -> Result<Self> {
                unreachable!()
            }
        }
        assert!(matches!(
            <[Huge; 2]>::decode(&[0; 2]),
            Err(Failure::Invalid)
        ));
    }

    #[test]
    fn float_codecs_preserve_all_bits_low_word_first() {
        for bits in [0, 1, 0x8000_0000, 0x7f80_0000, 0xff80_0123, u32::MAX] {
            let mut words = [0];
            f32::from_bits(bits).encode(&mut words);
            assert_eq!(words, [bits]);
            assert_eq!(f32::decode(&words).map(f32::to_bits), Ok(bits));
        }
        for (bits, expected) in [
            (0, [0, 0]),
            (1, [1, 0]),
            (0x8000_0000_0000_0000, [0, 0x8000_0000]),
            (0x3ff0_0000_0000_0001, [1, 0x3ff0_0000]),
            (0xfff0_1234_5678_9abc, [0x5678_9abc, 0xfff0_1234]),
            (u64::MAX, [u32::MAX; 2]),
        ] {
            let mut words = [0; 2];
            f64::from_bits(bits).encode(&mut words);
            assert_eq!(words, expected);
            assert_eq!(f64::decode(&words).map(f64::to_bits), Ok(bits));
        }
        for len in 0..=3 {
            let mut words = [42; 3];
            let out = &mut words[..len];
            if len != 1 {
                assert_eq!(f32::decode(out), Err(Failure::Invalid));
                1.0f32.encode(out);
            }
            if len != 2 {
                assert_eq!(f64::decode(out), Err(Failure::Invalid));
                1.0f64.encode(out);
            }
            assert_eq!(words, [42; 3]);
        }
    }

    #[test]
    fn small_integers_use_one_canonical_word() {
        macro_rules! check {
            ($t:ty) => {{
                assert_eq!(<$t>::WORDS, 1);
                <$t>::MAX.encode(&mut []);
                let mut oversized = [1, 2];
                <$t>::MAX.encode(&mut oversized);
                assert_eq!(oversized, [1, 2]);
                let limit = 1u32 << <$t>::BITS;
                for word in 0..limit {
                    let value = word as $t;
                    let mut encoded = [u32::MAX];
                    value.encode(&mut encoded);
                    assert_eq!(encoded, [word]);
                    assert_eq!(<$t>::decode(&[word]), Ok(value));
                    assert_eq!(<$t>::decode(&[word | limit]), Err(Failure::Invalid));
                }
                for bit in <$t>::BITS..32 {
                    assert_eq!(<$t>::decode(&[1 << bit]), Err(Failure::Invalid));
                }
                for input in [&[][..], &[0, 0], &[u32::MAX]] {
                    assert_eq!(<$t>::decode(input), Err(Failure::Invalid));
                }
            }};
        }
        check!(u8);
        check!(i8);
        check!(u16);
        check!(i16);
    }
}
