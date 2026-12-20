//! Hash the exact JSON bytes as they cross the file boundary. Buffer above
//! the hash layer so serde's small reads and writes share a digest update.
use crate::measure::Measurement;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
};

const BUFFER: usize = 128 * 1024;

struct Hashed<T> {
    file: T,
    hash: Sha256,
}

impl<T: Read> Read for Hashed<T> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(bytes)?;
        self.hash.update(&bytes[..n]);
        Ok(n)
    }
}

impl<T: Write> Write for Hashed<T> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.file.write(bytes)?;
        self.hash.update(&bytes[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn write(file: impl Write, value: &impl serde::Serialize) -> Result<String> {
    let mut output = Hashed {
        file,
        hash: Sha256::new(),
    };
    let mut buffer = BufWriter::with_capacity(BUFFER, &mut output);
    serde_json::to_writer(&mut buffer, value)?;
    buffer.flush()?;
    drop(buffer);
    Ok(crate::hex(output.hash.finalize()))
}

pub fn save(path: &Path, measurement: &Measurement) -> Result<String> {
    write(File::create_new(path)?, measurement)
}

pub fn load(path: &Path) -> Result<(Measurement, String)> {
    let mut input = Hashed {
        file: File::open(path)?,
        hash: Sha256::new(),
    };
    // from_reader consumes trailing whitespace through EOF.
    let data = serde_json::from_reader(BufReader::with_capacity(BUFFER, &mut input))?;
    Ok((data, crate::hex(input.hash.finalize())))
}

#[test]
fn only_accepted_bytes_enter_the_digest() {
    struct Short;
    impl Write for Short {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len().min(7))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let value = "x".repeat(BUFFER + 3);
    assert_eq!(write(Short, &value).unwrap(), crate::hash(&value).unwrap());
    assert!(write(&mut [0u8; 16][..], &value).is_err());
}
