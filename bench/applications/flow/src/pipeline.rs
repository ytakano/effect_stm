//! Bounded transport. All four buffers circulate through the active stages.
//! Dropping either endpoint wakes the other end on failure or unwind.
use crate::{BATCH, model::*, pin};
use sha2::{Digest, Sha256};
use std::{sync::mpsc::sync_channel, thread};

#[derive(Clone, Copy, Debug, Default)]
pub struct Record {
    pub job: Job,
    pub code: u32,
}

pub struct Trace {
    pub digest: Sha256,
    pub count: usize,
    pub reference: Option<Graph>,
}

impl Trace {
    pub fn new(reference: Option<Graph>) -> Self {
        Self {
            digest: Sha256::new(),
            count: 0,
            reference,
        }
    }

    fn record(&mut self, chunk: &[Record]) {
        for &Record { job, code } in chunk {
            if let Some(g) = &mut self.reference {
                let (expected, k) = g.step(job.event);
                assert_eq!(
                    (expected.a, expected.b, k),
                    (job.a, job.b, code),
                    "candidate {}: {:?}",
                    self.count,
                    job
                );
            }
            job.trace(code, &mut self.digest);
            self.count += 1;
        }
    }
}

fn fill(stream: &mut Stream, chunk: &mut Vec<Record>) -> bool {
    chunk.clear();
    while chunk.len() < BATCH {
        let Some(event) = stream.next() else { break };
        chunk.push(Record {
            job: Job {
                event,
                ..Job::default()
            },
            code: 0,
        });
    }
    !chunk.is_empty()
}

const BUFFERS: usize = 4;

pub fn run(
    stream: Stream,
    trace: Trace,
    draw_cpu: Option<usize>,
    trace_cpu: Option<usize>,
    mut update: impl FnMut(&mut [Record]) -> bool,
) -> (usize, Trace) {
    thread::scope(|scope| {
        let (mut output, mut input) = sync_channel(BUFFERS);
        for _ in 0..BUFFERS {
            output.send(Vec::with_capacity(BATCH)).unwrap();
        }

        let mut local_stream = Some(stream);
        let producer = draw_cpu.map(|cpu| {
            let mut stream = local_stream.take().unwrap();
            let (tx, rx) = sync_channel(BUFFERS);
            let recycle = std::mem::replace(&mut input, rx);
            scope.spawn(move || {
                pin(cpu);
                while let Ok(mut chunk) = recycle.recv() {
                    if !fill(&mut stream, &mut chunk) || tx.send(chunk).is_err() {
                        break;
                    }
                }
                stream.count
            })
        });

        let mut local_trace = Some(trace);
        let sink = trace_cpu.map(|cpu| {
            let mut trace = local_trace.take().unwrap();
            let (tx, rx) = sync_channel(BUFFERS);
            let recycle = std::mem::replace(&mut output, tx);
            scope.spawn(move || {
                pin(cpu);
                while let Ok(chunk) = rx.recv() {
                    trace.record(&chunk);
                    // A producer at EOF no longer accepts recycled buffers.
                    let _ = recycle.send(chunk);
                }
                trace
            })
        });

        while let Ok(mut chunk) = input.recv() {
            if let Some(src) = &mut local_stream
                && !fill(src, &mut chunk)
            {
                break;
            }
            if !update(&mut chunk) {
                break;
            }
            if let Some(trace) = &mut local_trace {
                trace.record(&chunk);
                let _ = output.send(chunk);
            } else {
                output.send(chunk).expect("trace worker stopped");
            }
        }
        drop(output);
        drop(input);
        let trace = match sink {
            Some(handle) => handle.join().unwrap(),
            None => local_trace.unwrap(),
        };
        let drawn = match producer {
            Some(handle) => handle.join().unwrap(),
            None => local_stream.unwrap().count,
        };
        (drawn, trace)
    })
}
