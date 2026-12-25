//! HX90 comparison of ordinary, identity-mapped and inferred segmented SS-STM.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
#[path = "growable_groups/measure.rs"]
mod measure;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    measure::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("this benchmark requires Linux");
}
