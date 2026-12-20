//! Small CLI fixtures. Recompute both digests so that tests exercise
//! semantic validation even when the replacement JSON is self-consistent.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub fn read(path: impl AsRef<Path>) -> Vec<u8> {
    let path = path.as_ref();
    let bytes = fs::read(path).unwrap();
    if path.extension().is_some_and(|ext| ext == "zst") {
        zstd::decode_all(&bytes[..]).unwrap()
    } else {
        bytes
    }
}

pub fn save_details(path: impl AsRef<Path>, raw: &Value, row: &mut Value) {
    save_bytes(path, &serde_json::to_vec(raw).unwrap(), row);
}

pub fn save_bytes(path: impl AsRef<Path>, bytes: &[u8], row: &mut Value) {
    let compressed = zstd::encode_all(bytes, 3).unwrap();
    let digest = |data: &[u8]| {
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    row["details_sha256"] = json!(digest(bytes));
    row["details_compression"] = json!({
        "codec": "zstd", "level": 3, "bytes": bytes.len(),
        "compressed_bytes": compressed.len(),
        "compressed_sha256": digest(&compressed)
    });
    fs::write(path, compressed).unwrap();
}
