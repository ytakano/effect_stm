use std::time::Instant;

pub fn measure(mut request: impl FnMut()) {
    const BATCH: usize = 100_000;
    for _ in 0..1024 {
        request();
    }
    let mut samples = [0; 15];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..BATCH {
            request();
        }
        *sample = start.elapsed().as_nanos();
    }
    samples.sort_unstable();
    println!(
        "batch_ns={samples:?} median_ns={:.2}",
        samples[7] as f64 / BATCH as f64
    );
}
