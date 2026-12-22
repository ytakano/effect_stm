//! A single Zstandard frame per JSON object. Both digests cover exactly
//! the bytes accepted by the next layer, including on short writes.
use crate::input::Mode;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::Path,
};

const BUFFER: usize = 128 * 1024;
const LEVEL: i32 = 3;
const WINDOW_LOG: u32 = 21;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Compression {
    codec: String,
    level: i32,
    pub bytes: u64,
    pub compressed_bytes: u64,
    compressed_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Archive {
    pub sha256: String,
    pub compression: Compression,
}

#[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
impl Archive {
    // A compact pool row retains the digests of the checked raw frame.
    // Its bytes are only available for the pre-publication check.
    pub fn check_receipt(&self, expanded: u64, compressed: u64) -> Result<()> {
        let hash = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        let c = &self.compression;
        ensure!(
            hash(&self.sha256)
                && hash(&c.compressed_sha256)
                && c.codec == "zstd"
                && c.level == LEVEL
                && (1..=expanded).contains(&c.bytes)
                && (1..=compressed).contains(&c.compressed_bytes),
            "invalid raw frame metadata"
        );
        Ok(())
    }
}

// Only use axes from the validated configuration. Allow for the 1024
// cells and provenance, per-worker maps/counters, then the request arrays.
// Latency adds a sample and a possible histogram entry per request.
// Diagnostic adds bounded counters and conflict arrays (u64, <=20 digits).
pub fn worker_limit(mode: Mode, workers: usize, requests: usize) -> Result<u64> {
    let per_request = match mode {
        Mode::Throughput => 128,
        Mode::Latency => 256,
        Mode::Diagnostic => 1024,
    };
    (requests as u64)
        .checked_mul(per_request)
        .and_then(|v| v.checked_add(8192))
        .and_then(|v| v.checked_mul(workers as u64))
        .and_then(|v| v.checked_add(256 * 1024))
        .context("worker detail limit overflow")
}

struct Hashed<T> {
    inner: T,
    hash: Sha256,
    bytes: u64,
    last: Option<u8>,
}

impl<T> Hashed<T> {
    fn new(inner: T) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            bytes: 0,
            last: None,
        }
    }

    fn record(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("byte count overflow"))?;
        self.hash.update(bytes);
        if let Some(&last) = bytes.last() {
            self.last = Some(last);
        }
        Ok(())
    }
}

impl<T: Read> Read for Hashed<T> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(bytes)?;
        self.record(&bytes[..n])?;
        Ok(n)
    }
}

impl<T: Write> Write for Hashed<T> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(bytes)?;
        self.record(&bytes[..n])?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn write(file: impl Write, value: &impl Serialize) -> Result<Archive> {
    let mut encoder = zstd::Encoder::new(Hashed::new(file), LEVEL)?;
    encoder.window_log(WINDOW_LOG)?;
    let mut raw = Hashed::new(encoder);
    {
        let mut buffer = BufWriter::with_capacity(BUFFER, &mut raw);
        serde_json::to_writer(&mut buffer, value)?;
        // Drain serde's buffer without an intermediate Zstandard flush.
        buffer.into_inner().map_err(|e| e.into_error())?;
    }
    let mut compressed = raw.inner.finish()?;
    compressed.flush()?;
    Ok(Archive {
        sha256: crate::hex(raw.hash.finalize()),
        compression: Compression {
            codec: "zstd".into(),
            level: LEVEL,
            bytes: raw.bytes,
            compressed_bytes: compressed.bytes,
            compressed_sha256: crate::hex(compressed.hash.finalize()),
        },
    })
}

pub fn save(
    budget: &crate::budget::Budget,
    path: &Path,
    value: &impl Serialize,
) -> Result<Archive> {
    budget.publish(path, |file| write(file, value))
}

fn open(path: &Path, compression: &Compression) -> Result<File> {
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.len() == compression.compressed_bytes,
        "compressed length mismatch"
    );
    Ok(file)
}

// Verification already owns the regenerated input. Compare the saved
// stream to its trusted digests without allocating a second request array.
pub fn check_input(path: &Path, archive: &Archive) -> Result<()> {
    let meta = &archive.compression;
    let (_, hash) = read_frame(open(path, meta)?, meta, meta.bytes, |reader| {
        io::copy(reader, &mut io::sink())?;
        Ok(())
    })?;
    ensure!(hash == archive.sha256, "input hash mismatch");
    Ok(())
}

pub fn load<T: DeserializeOwned>(
    path: &Path,
    compression: &Compression,
    limit: u64,
) -> Result<(T, String)> {
    decode(open(path, compression)?, compression, limit)
}

fn decode<T: DeserializeOwned>(
    file: impl Read,
    expected: &Compression,
    limit: u64,
) -> Result<(T, String)> {
    read_frame(file, expected, limit, |reader| {
        Ok(serde_json::from_reader(BufReader::with_capacity(
            BUFFER, reader,
        ))?)
    })
}

fn read_frame<T>(
    file: impl Read,
    expected: &Compression,
    limit: u64,
    consume: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<(T, String)> {
    ensure!(
        expected.codec == "zstd" && expected.level == LEVEL,
        "wrong compression settings"
    );
    ensure!(expected.bytes <= limit, "expanded size exceeds plan");
    // Bound compressed work as well. The encoder emits full blocks
    // without intermediate flushes, even for incompressible data.
    ensure!(
        expected.compressed_bytes
            <= expected
                .bytes
                .saturating_mul(2)
                .saturating_add(BUFFER as u64),
        "compressed size exceeds plan"
    );
    let mut compressed = Hashed::new(
        file.take(
            expected
                .compressed_bytes
                .checked_add(1)
                .context("size overflow")?,
        ),
    );
    let mut source = BufReader::with_capacity(BUFFER, &mut compressed);
    let mut decoder = zstd::Decoder::with_buffer(&mut source)?.single_frame();
    decoder.window_log_max(WINDOW_LOG)?;
    // Read one byte beyond the declared length. A Take ending exactly at
    // the JSON boundary could hide a truncated frame or excess output.
    let mut raw =
        Hashed::new(decoder.take(expected.bytes.checked_add(1).context("size overflow")?));
    let data = consume(&mut raw)?;
    ensure!(raw.bytes == expected.bytes, "expanded length mismatch");
    ensure!(raw.last == Some(b'}'), "trailing bytes after JSON");
    let sha256 = crate::hex(raw.hash.finalize());
    drop(raw.inner);
    ensure!(
        source.fill_buf()?.is_empty(),
        "trailing data after Zstandard frame"
    );
    ensure!(
        compressed.bytes == expected.compressed_bytes,
        "compressed length mismatch"
    );
    ensure!(
        crate::hex(compressed.hash.finalize()) == expected.compressed_sha256,
        "compressed hash mismatch"
    );
    Ok((data, sha256))
}

#[cfg(test)]
mod tests;
