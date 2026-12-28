//! Only the counter executable aggregates diagnostics. One problem per process,
//! with the final snapshot taken after all workers have joined.
use effect_stm::spi::{Counters, ScanDetails};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static REQUESTS: AtomicU64 = AtomicU64::new(0);
static CAS: AtomicU64 = AtomicU64::new(0);
static VALIDATIONS: AtomicU64 = AtomicU64::new(0);
static SCANS: AtomicU64 = AtomicU64::new(0);
const FIELDS: usize = 23;
static TOTALS: [AtomicU64; FIELDS] = [const { AtomicU64::new(0) }; FIELDS];

fn fields(s: ScanDetails) -> [(&'static str, u64); FIELDS] {
    [
        ("slot_calls", s.slot.calls),
        ("slot_entries", s.slot.entries),
        ("group_calls", s.group.calls),
        ("group_entries", s.group.entries),
        ("pending_calls", s.pending.calls),
        ("pending_entries", s.pending.entries),
        ("link_calls", s.link.calls),
        ("link_entries", s.link.entries),
        ("revalidate_calls", s.revalidate.calls),
        ("revalidate_entries", s.revalidate.entries),
        ("finalize_calls", s.finalize.calls),
        ("finalize_entries", s.finalize.entries),
        ("slot_hits", s.slot_hits),
        ("slot_first", s.slot_first),
        ("slot_collisions", s.slot_collisions),
        ("slot_filtered", s.slot_filtered),
        ("slot_hints", s.slot_hints),
        ("group_hits", s.group_hits),
        ("group_first", s.group_first),
        ("group_collisions", s.group_collisions),
        ("group_filtered", s.group_filtered),
        ("group_hints", s.group_hints),
        ("rereads", s.rereads),
    ]
}

pub fn record(details: Option<ScanDetails>, counts: Counters) {
    if let Some(s) = details {
        assert_eq!(counts.scanned_entries, Some(s.scanned_entries()));
        assert_eq!(
            counts.validations,
            Some(s.revalidate.calls + s.finalize.calls)
        );
        assert_eq!(s.slot.calls, s.slot_hits + s.slot_first);
        assert_eq!(s.group.calls, s.group_hits + s.group_first);
        for (total, (_, value)) in TOTALS.iter().zip(fields(s)) {
            total.fetch_add(value, Relaxed);
        }
    }
    REQUESTS.fetch_add(1, Relaxed);
    CAS.fetch_add(counts.cas_attempts.unwrap(), Relaxed);
    VALIDATIONS.fetch_add(counts.validations.unwrap(), Relaxed);
    SCANS.fetch_add(counts.scanned_entries.unwrap(), Relaxed);
}

pub fn with_counts(mut result: Value) -> Value {
    result["counters"] = json!({
        "requests": REQUESTS.load(Relaxed),
        "cas_attempts": CAS.load(Relaxed),
        "validations": VALIDATIONS.load(Relaxed),
        "scanned_entries": SCANS.load(Relaxed),
    });
    if result["method"].as_str().unwrap().starts_with("ss-") {
        for (total, (name, _)) in TOTALS.iter().zip(fields(ScanDetails::default())) {
            result["counters"]["scans"][name] = json!(total.load(Relaxed));
        }
    }
    result
}
