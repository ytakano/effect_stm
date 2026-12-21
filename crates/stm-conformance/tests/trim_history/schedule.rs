//! Allow one worker to run until the next prescribed switch. Always
//! stop at checkpoints so probes cannot be delayed past an unlock.
use super::*;
use std::{
    cell::RefCell,
    sync::mpsc::{self, Receiver, Sender},
    time::Duration,
};

struct Port {
    permit: Receiver<usize>,
    output: Sender<Vec<Mark>>,
    batch: Vec<Mark>,
    limit: usize,
}

struct Gate {
    permit: Sender<usize>,
    output: Receiver<Vec<Mark>>,
}

thread_local! {
    static PORT: RefCell<Option<Port>> = const { RefCell::new(None) };
}

fn checkpoint(mark: Mark) -> bool {
    match mark {
        Mark::Spi(e) => e.terminal(),
        Mark::Retiring | Mark::Dropped(_) | Mark::Released => true,
        _ => false,
    }
}

pub(super) fn emit(mark: Mark) {
    PORT.with_borrow_mut(|slot| {
        let Some(port) = slot else { return };
        port.batch.push(mark);
        let terminal = matches!(mark, Mark::Returned(_));
        if !terminal && !checkpoint(mark) && port.batch.len() < port.limit {
            return;
        }
        // Disconnection must also work during STM cleanup and unwinding.
        if port.output.send(std::mem::take(&mut port.batch)).is_err() || terminal {
            *slot = None;
        } else if let Ok(next) = port.permit.recv() {
            port.limit = next;
        } else {
            *slot = None;
        }
    });
}

pub(super) struct Schedule {
    pub choices: String,
    pub trace: Vec<(usize, Mark)>,
    pub switches: usize,
}

#[derive(Default)]
pub(super) enum Mode<'a> {
    #[default]
    Sample,
    Replay,
    Explore(&'a mut Vec<String>),
}

pub(super) fn drive(
    prefix: &str,
    mut mode: Mode<'_>,
    request: &(dyn Fn(usize) + Sync),
    probe: impl Fn() -> Option<Status>,
) -> Schedule {
    let mut choices = String::new();
    let mut trace = Vec::new();
    let mut switches = 0;
    std::thread::scope(|s| {
        let gates = [0, 1].map(|id| {
            let (tx, permit) = mpsc::channel();
            let (output, rx) = mpsc::channel();
            s.spawn(move || {
                let Ok(limit) = permit.recv() else { return };
                PORT.set(Some(Port {
                    permit,
                    output,
                    limit,
                    batch: Vec::new(),
                }));
                request(id);
            });
            Gate {
                permit: tx,
                output: rx,
            }
        });
        let mut done = [false; 2];
        let mut prev = 0;
        let mut pending = Vec::new().into_iter();
        while done != [true; 2] {
            let default = if done[prev] { 1 - prev } else { prev };
            let may_switch = !choices.is_empty() && !done.contains(&true);
            let id = if let Some(&next) = prefix.as_bytes().get(choices.len()) {
                assert!(matches!(next, b'0' | b'1'));
                usize::from(next - b'0')
            } else {
                if (choices.is_empty() || may_switch && switches < 2)
                    && let Mode::Explore(queue) = &mut mode
                {
                    queue.push(format!("{choices}{}", 1 - default));
                }
                default
            };
            assert!(!done[id], "replay selected finished worker");
            if may_switch && id != prev {
                switches += 1;
                assert!(switches <= 2, "replay exceeds switch bound");
            }
            if pending.len() == 0 {
                let limit = if matches!(mode, Mode::Replay) {
                    1
                } else {
                    prefix
                        .as_bytes()
                        .get(choices.len()..)
                        .and_then(|rest| rest.iter().position(|&v| v != b'0' + id as u8))
                        .unwrap_or(usize::MAX)
                };
                gates[id].permit.send(limit).unwrap();
                pending = gates[id]
                    .output
                    .recv_timeout(Duration::from_secs(10))
                    .expect("worker stalled")
                    .into_iter();
            } else {
                assert_eq!(prev, id);
            }
            let mark = pending.next().unwrap();
            trace.push((id, mark));
            if checkpoint(mark) {
                assert_eq!(pending.len(), 0);
                trace.push((id, Mark::Probe(probe())));
            }
            choices.push(if id == 0 { '0' } else { '1' });
            done[id] = matches!(mark, Mark::Returned(_));
            prev = id;
        }
    });
    assert!(choices.starts_with(prefix));
    if matches!(mode, Mode::Replay) {
        assert_eq!(prefix, choices);
    }
    Schedule {
        choices,
        trace,
        switches,
    }
}
