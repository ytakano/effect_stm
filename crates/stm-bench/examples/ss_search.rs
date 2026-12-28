//! Synthetic SS-STM access patterns and fixed DSL regression workloads.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
#[path = "ss_search/control.rs"]
mod control;
#[cfg(target_os = "linux")]
#[path = "ss_search/loops.rs"]
mod loops;
#[cfg(target_os = "linux")]
#[path = "ss_search/short.rs"]
mod short;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("control" | "resources" | "loop-resources") if args.len() == 1 => {
            // The sparse layout for deliberate 64-bit collisions uses a
            // large fixed store. Keep its constructor out of worker stacks.
            std::thread::Builder::new()
                .stack_size(32 << 20)
                .spawn(move || match args[0].as_str() {
                    "control" => control::run(),
                    "resources" => control::resources(),
                    "loop-resources" => loops::resources(),
                    _ => unreachable!(),
                })?
                .join()
                .expect("control worker failed");
            Ok(())
        }
        Some("loops") if args.len() == 1 => {
            loops::run();
            Ok(())
        }
        Some("short") => short::run(&args[1..]),
        Some("verify") => short::verify(),
        _ => anyhow::bail!("expected control, loops, resources, loop-resources, short or verify"),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("this benchmark requires Linux");
}
