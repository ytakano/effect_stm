//! Parse one physical execution, including an interrupted final append.
use crate::{bounded_message, digest, hash, metadata::Manifest, verify::Run};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
};

#[derive(Deserialize)]
struct RowId {
    run_id: String,
}

fn journal(path: &Path) -> Result<Option<BufReader<fs::File>>> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "journal must be a regular file");
            // A valid suite contains at most 100,000 compact rows. Bound
            // both the retained records and a single unterminated append.
            ensure!(meta.len() <= 512 * 1024 * 1024, "journal too large");
            Ok(Some(BufReader::new(fs::File::open(path)?)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn line(reader: &mut BufReader<fs::File>, bytes: &mut Vec<u8>, max: u64) -> Result<bool> {
    bytes.clear();
    let n = reader.take(max + 1).read_until(b'\n', bytes)?;
    ensure!(n as u64 <= max, "journal line too large");
    Ok(n > 0)
}

#[derive(Default)]
pub struct Journal {
    starts: BTreeMap<String, String>,
    rows: BTreeMap<String, (String, Result<Run>)>,
    duplicate_starts: BTreeSet<String>,
    duplicates: BTreeSet<String>,
    wrong_start: BTreeSet<String>,
    misplaced: BTreeSet<String>,
    unterminated_start: Option<String>,
    unterminated: Option<String>,
}

impl Journal {
    pub fn read(out: &Path, m: &Manifest, recovering: bool) -> Result<Self> {
        let mut log = Self::default();
        let mut start_log = journal(&out.join("started.txt"))?;
        let mut run_log = journal(&out.join("runs.jsonl"))?;
        ensure!(
            start_log.is_some() || run_log.is_some(),
            "no started.txt or runs.jsonl"
        );
        let expected: Vec<_> = m
            .schedule
            .rows
            .iter()
            .enumerate()
            .filter(|(i, _)| !m.inherited(*i))
            .map(|(_, id)| id.as_str())
            .collect();
        let max_id = m.schedule.rows.iter().map(String::len).max().unwrap_or(0);
        let mut started = Vec::new();
        let mut bytes = Vec::new();
        while let Some(reader) = &mut start_log
            && line(reader, &mut bytes, 256)?
        {
            ensure!(started.len() < 200_000, "too many starts");
            let id = std::str::from_utf8(&bytes)?.trim_end_matches(['\r', '\n']);
            if !bytes.ends_with(b"\n") {
                if expected
                    .get(started.len())
                    .is_some_and(|next| next.starts_with(id) && id != *next)
                {
                    break;
                }
                // Keep complete IDs for duplicate and order checks, even
                // when an earlier gap shifted the torn final append.
                if m.budget.is_some() {
                    log.unterminated_start = Some(id.to_owned());
                }
            }
            if log.starts.insert(id.to_owned(), digest(&bytes)).is_some() {
                log.duplicate_starts.insert(id.to_owned());
            }
            started.push(id.to_owned());
        }
        log.wrong_start = m.schedule.misplaced(&started, |i| m.inherited(i))?;
        let mut actual = Vec::new();
        while let Some(reader) = &mut run_log
            && line(reader, &mut bytes, 1024 * 1024)?
        {
            ensure!(actual.len() < 200_000, "too many run records");
            let (id, row) = match serde_json::from_slice::<Run>(&bytes) {
                Ok(row) => {
                    ensure!(row.run_id.len() <= max_id, "unexpected run IDs");
                    if !bytes.ends_with(b"\n") && m.budget.is_some() {
                        log.unterminated = Some(row.run_id.clone());
                    }
                    (row.run_id.clone(), Ok(row))
                }
                Err(error) => {
                    let id = match serde_json::from_slice::<RowId>(&bytes) {
                        Ok(key) => key.run_id,
                        Err(_)
                            if !bytes.ends_with(b"\n")
                                && error.is_eof()
                                && log.unterminated_start.is_none()
                                && started.len() == actual.len() + 1
                                && started.starts_with(&actual)
                                && started.len() <= expected.len()
                                && started.iter().zip(&expected).all(|(a, b)| a == b) =>
                        {
                            let id = &started[actual.len()];
                            let prefix = format!(
                                r#"{{"schema_version":{},"run_id":"{id}""#,
                                m.schema_version
                            );
                            ensure!(
                                bytes.starts_with(prefix.as_bytes())
                                    || prefix.as_bytes().starts_with(&bytes),
                                "bad run: unexpected torn JSONL prefix"
                            );
                            id.clone()
                        }
                        Err(_) => {
                            return Err(error)
                                .with_context(|| format!("bad run on line {}", actual.len() + 1));
                        }
                    };
                    (
                        id,
                        Err(anyhow::Error::msg(bounded_message(format_args!("{error}")))),
                    )
                }
            };
            ensure!(id.len() <= max_id, "unexpected run IDs");
            actual.push(id.clone());
            if log.rows.insert(id.clone(), (digest(&bytes), row)).is_some() {
                log.duplicates.insert(id);
            }
        }
        log.misplaced = m.schedule.misplaced(&actual, |i| m.inherited(i))?;
        if recovering {
            ensure!(
                log.duplicates.is_empty() && log.duplicate_starts.is_empty(),
                "duplicate journal ID, cannot resume"
            );
            ensure!(
                log.wrong_start.is_empty() && log.misplaced.is_empty(),
                "journal order mismatch, cannot resume"
            );
        }
        Ok(log)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.starts.contains_key(id) || self.rows.contains_key(id)
    }

    pub fn take(
        &mut self,
        run_id: &str,
        id: &str,
        reasons: &mut Vec<String>,
    ) -> Result<(String, Run)> {
        let start = self.starts.get(run_id);
        if self.unterminated_start.as_deref() == Some(run_id) {
            reasons.push(format!("{id} started.txt unterminated ID"));
        }
        if start.is_none()
            || self.duplicate_starts.contains(run_id)
            || self.wrong_start.contains(run_id)
        {
            reasons.push(format!(
                "{id} started.txt missing, duplicate or misplaced ID"
            ));
        }
        let Some((row_hash, row)) = self.rows.remove(run_id) else {
            bail!("missing row in runs.jsonl");
        };
        ensure!(!self.duplicates.contains(run_id), "duplicate rows");
        if self.unterminated.as_deref() == Some(run_id) {
            reasons.push(format!("{id} bad run: unterminated JSONL append"));
        }
        if self.misplaced.contains(run_id) {
            reasons.push(format!("{id} JSONL order mismatch"));
        }
        Ok((hash(&(start, row_hash))?, row.context("bad run")?))
    }
}
