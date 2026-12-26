//! One pinned coordinator participates as worker zero. The other workers
//! receive only disjoint jobs. No worker blocks while holding a transaction.
use crate::{
    engine::{self, Machine, Outcome, Worker},
    model::*,
    schedule::Scheduler,
};
use app_instruments::Timer;
use effect_stm::{Fault, containers::Failure};
use nix::{
    sched::{CpuSet, sched_getaffinity, sched_setaffinity},
    unistd::Pid,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
    time::Instant,
};

pub fn pin(cpu: usize) {
    let mut set = CpuSet::new();
    set.set(cpu).expect("invalid CPU");
    let tid = Pid::from_raw(0);
    sched_setaffinity(tid, &set).expect("cannot pin worker");
    assert_eq!(sched_getaffinity(tid).unwrap(), set);
}

struct Metrics<T = Timer> {
    timer: Option<T>,
    clock: Value,
    latency: Vec<u64>,
    commits: usize,
    failed: Vec<u64>,
}

impl Metrics {
    fn new(cpu: usize, diagnose: bool) -> Self {
        Self {
            timer: diagnose.then(|| Timer::start(cpu)),
            clock: Value::Null,
            latency: vec![],
            failed: vec![],
            commits: 0,
        }
    }

    fn execute(&mut self, worker: &mut Worker<'_>, job: Job) -> Outcome {
        let start = self.timer.as_mut().map(Timer::begin);
        let out = worker(job);
        self.record(start, out.code.is_ok());
        out
    }

    fn record(&mut self, start: Option<u64>, success: bool) {
        if let Some(t) = start {
            let ns = self.timer.as_mut().unwrap().end(t);
            if success {
                self.latency.push(ns)
            } else {
                self.failed.push(ns)
            }
        }
        self.commits += usize::from(success);
    }

    fn finish(self) -> Metrics<()> {
        Metrics {
            timer: None,
            clock: self.timer.map_or(Value::Null, Timer::finish),
            latency: self.latency,
            failed: self.failed,
            commits: self.commits,
        }
    }
}

#[derive(Default)]
struct Packet {
    work: Vec<(usize, Job)>,
    done: Vec<(usize, Outcome)>,
}

struct Lane {
    send: SyncSender<Packet>,
    recv: Receiver<Packet>,
    packet: Packet,
}

struct Run {
    data: Value,
    hashes: Sha256,
    scheduled: u64,
    groups: u64,
    requests: u64,
    attempts: u64,
    conflicts: u64,
    limits: u64,
    counts: [u64; 16],
    status: &'static str,
    widths: Vec<u64>,
    generation: u128,
    planning: u128,
    execution: u128,
    waiting: u128,
    publish: u128,
    reference: Option<Graph>,
    observations: Vec<Value>,
    diagnostic: bool,
}

impl Run {
    fn new(c: &Config, g: &Graph, data: Value) -> Self {
        Self {
            data,
            hashes: Sha256::new(),
            scheduled: 0,
            groups: 0,
            requests: 0,
            attempts: 0,
            conflicts: 0,
            limits: 0,
            counts: [0; 16],
            status: "ok",
            widths: vec![0; c.batch + 1],
            generation: 0,
            planning: 0,
            execution: 0,
            waiting: 0,
            publish: 0,
            reference: (c.verify || c.observe).then(|| g.clone()),
            observations: vec![],
            diagnostic: c.diagnostic,
        }
    }

    fn accept(
        &mut self,
        index: usize,
        stage: usize,
        out: Outcome,
        codes: &mut [u32],
        jobs: &[Job],
    ) {
        self.requests += 1;
        self.attempts += u64::from(out.attempts);
        self.conflicts += u64::from(out.conflicts);
        match out.code {
            Ok(code) => {
                codes[index] = code;
                self.counts[code as usize] += 1;
            }
            Err(reason) => {
                let status = match reason {
                    Failure::RetryLimit { .. } => {
                        self.limits += 1;
                        "retry_limit"
                    }
                    Failure::Full
                    | Failure::PoolExhausted
                    | Failure::Stm(Fault::ReadFull | Fault::WriteFull) => "capacity",
                    _ => "invalid",
                };
                if self.status == "ok" || status == "invalid" {
                    self.status = status;
                    self.data["failure"] = json!({"error":format!("{reason:?}"),"job":format!("{:?}",jobs[index]),
                        "candidate":self.scheduled+index as u64,"stage":stage,"attempts":out.attempts});
                }
            }
        }
    }

    fn observe_before(&mut self, time: f64) {
        if let Some(g) = &self.reference {
            for t in [1, 10, 100].into_iter().skip(self.observations.len()) {
                if f64::from(t) >= time {
                    break;
                }
                let mut point = g.observe().expect("reference invariant");
                point["time"] = json!(t);
                self.observations.push(point);
            }
        }
    }

    fn output(&mut self, j: Job, code: u32, observe: bool) {
        if observe {
            self.observe_before(j.event.time);
        }
        if let Some(g) = &mut self.reference {
            let (actual, expected) = g.step(j.event);
            if (actual.a, actual.b, expected) != (j.a, j.b, code) && self.status == "ok" {
                self.status = "invalid";
                self.data["failure"] = json!({"candidate":self.scheduled,"job":format!("{j:?}"),
                    "reference":format!("{actual:?}"),"observed_code":code,"expected_code":expected});
            }
        }
        j.trace(code, &mut self.hashes);
        self.scheduled += 1;
    }

    fn sequential(&mut self, c: &Config, g: &mut Graph, stream: &mut Stream) -> Vec<Metrics<()>> {
        let mut metrics = Metrics::new(c.cpus[0], c.diagnostic);
        while self.status == "ok" {
            let start = self.diagnostic.then(Instant::now);
            let Some(ev) = stream.next() else { break };
            self.generation += ns(start);
            let start = self.diagnostic.then(Instant::now);
            let t = metrics.timer.as_mut().map(Timer::begin);
            let (j, code) = g.step(ev);
            metrics.record(t, true);
            self.execution += ns(start);
            self.counts[code as usize] += 1;
            self.requests += 1;
            self.attempts += 1;
            self.output(j, code, c.observe);
        }
        vec![metrics.finish()]
    }

    fn stage(
        &mut self,
        s: &Scheduler,
        i: usize,
        codes: &mut [u32],
        local: &mut Worker<'_>,
        measure: &mut Metrics,
        lanes: &mut [Lane],
    ) {
        let tasks = s.stage(i);
        let n = tasks.len().min(1 + lanes.len());
        self.widths[tasks.len()] += 1;
        let start = self.diagnostic.then(Instant::now);
        for (k, lane) in lanes[..n - 1].iter_mut().enumerate() {
            lane.packet.work.extend(
                tasks
                    .iter()
                    .skip(k + 1)
                    .step_by(n)
                    .map(|&id| (id, s.jobs[id])),
            );
            lane.send.send(std::mem::take(&mut lane.packet)).unwrap();
        }
        for &id in tasks.iter().step_by(n) {
            let out = measure.execute(local, s.jobs[id]);
            self.accept(id, i, out, codes, &s.jobs);
            if self.status != "ok" {
                break;
            }
        }
        self.execution += ns(start);
        let wait = self.diagnostic.then(Instant::now);
        for lane in &mut lanes[..n - 1] {
            lane.packet = lane.recv.recv().unwrap();
            for (id, out) in lane.packet.done.drain(..) {
                self.accept(id, i, out, codes, &s.jobs);
            }
        }
        self.waiting += ns(wait);
    }

    fn parallel(
        &mut self,
        c: &Config,
        machine: &dyn Machine,
        mut s: Scheduler,
        stream: &mut Stream,
    ) -> Vec<Metrics<()>> {
        thread::scope(|scope| {
            let mut workers = Vec::new();
            let mut lanes = Vec::new();

            let (ready, started) = sync_channel(c.workers);
            for &cpu in &c.cpus[1..] {
                let (send, input) = sync_channel::<Packet>(1);
                let (output, recv) = sync_channel(1);
                lanes.push(Lane {
                    send,
                    recv,
                    packet: Packet::default(),
                });
                let signal = ready.clone();
                workers.push(scope.spawn(move || {
                    pin(cpu);
                    let mut worker = machine.worker();
                    let mut metrics = Metrics::new(cpu, c.diagnostic);
                    signal.send(()).unwrap();
                    drop(signal);
                    while let Ok(mut packet) = input.recv() {
                        for (i, j) in packet.work.drain(..) {
                            let outcome = metrics.execute(&mut worker, j);
                            let failed = outcome.code.is_err();
                            packet.done.push((i, outcome));
                            if failed {
                                break;
                            }
                        }
                        output.send(packet).unwrap();
                    }
                    metrics.finish()
                }));
            }
            let mut local = machine.worker();
            let mut measure = Metrics::new(c.cpus[0], c.diagnostic);
            let mut pending = None;
            let mut codes = Vec::with_capacity(c.batch);
            drop(ready);
            for _ in 1..c.workers {
                started.recv().expect("worker setup failed");
            }
            loop {
                while s.jobs.len() < c.batch {
                    let start = self.diagnostic.then(Instant::now);
                    let Some(event) = pending.take().or_else(|| stream.next()) else {
                        break;
                    };
                    self.generation += ns(start);
                    let start = self.diagnostic.then(Instant::now);
                    let added = s.push(event);
                    self.planning += ns(start);
                    if !added {
                        pending = Some(event);
                        break;
                    }
                }
                if s.jobs.is_empty() {
                    break;
                }
                self.groups += 1;
                let start = self.diagnostic.then(Instant::now);
                s.seal();
                self.planning += ns(start);
                codes.clear();
                codes.resize(s.jobs.len(), 0);
                for i in 0..s.depth {
                    self.stage(&s, i, &mut codes, &mut local, &mut measure, &mut lanes);
                    if self.status != "ok" {
                        break;
                    }
                }
                if self.status != "ok" {
                    break;
                }
                let start = self.diagnostic.then(Instant::now);
                for (&job, &code) in s.jobs.iter().zip(&codes) {
                    self.output(job, code, c.observe);
                }
                s.complete(&codes);
                self.publish += ns(start);
                if self.status != "ok" {
                    break;
                }
            }
            drop(lanes);
            let mut all = vec![measure.finish()];
            for handle in workers {
                all.push(handle.join().unwrap());
            }
            all
        })
    }

    fn finish(
        mut self,
        c: &Config,
        result: Result<Graph, &'static str>,
        stream: &Stream,
        mut metrics: Vec<Metrics<()>>,
    ) -> Value {
        if c.observe && self.status == "ok" {
            self.observe_before(f64::INFINITY)
        }
        let valid = result.and_then(|g| {
            self.data["state_hash"] = json!(g.hash());
            self.data["final"] = g.observe()?;
            if self.status == "ok" {
                if self.reference.as_ref().is_some_and(|r| *r != g) {
                    return Err("final state mismatch");
                }
                if self.scheduled != stream.count as u64 {
                    return Err("missing candidate");
                }
            }
            Ok(())
        });
        if let Err(reason) = valid {
            self.status = "invalid";
            self.data["invariant_error"] = json!(reason);
        }
        let success: u64 = self.counts.iter().sum();
        let changes: u64 = self.counts[1..=5].iter().sum();
        let mut histogram = json!({});
        for (width, &count) in self.widths.iter().enumerate() {
            if count != 0 {
                histogram[width.to_string()] = json!(count);
            }
        }
        self.data["width_histogram"] = histogram;
        self.data["stages"] = json!(self.widths.iter().sum::<u64>());
        self.data["batches"] = json!(self.groups);
        self.data["requests"] = json!(self.requests);
        self.data["drawn"] = json!(stream.count);
        self.data["changes"] = json!(changes);
        self.data["rejected"] = json!(success - changes);
        self.data["attempts"] = json!(self.attempts);
        self.data["conflicts"] = json!(self.conflicts);
        self.data["retry_limits"] = json!(self.limits);
        self.data["committed"] = json!(success);
        self.data["ordered_prefix"] = json!(self.scheduled);
        self.data["status"] = json!(self.status);
        self.data["invariants"] = json!(valid.is_ok() && self.status != "invalid");
        self.data["trace_hash"] = json!(hex(self.hashes));
        for (name, count) in REASONS.iter().zip(self.counts) {
            self.data["outcomes"][*name] = json!(count);
        }
        self.data["worker_commits"] = json!(metrics.iter().map(|m| m.commits).collect::<Vec<_>>());
        if c.observe {
            self.data["observations"] = json!(self.observations);
        }
        if c.diagnostic {
            let clocks: Vec<_> = metrics.iter_mut().map(|m| m.clock.take()).collect();
            self.data["clocks"] = json!(clocks);
            self.data["generation_ns"] = json!(self.generation);
            self.data["planning_ns"] = json!(self.planning);
            self.data["execution_ns"] = json!(self.execution);
            self.data["barrier_ns"] = json!(self.waiting);
            self.data["publish_ns"] = json!(self.publish);
            let mut samples: Vec<_> = metrics
                .iter_mut()
                .flat_map(|m| m.latency.drain(..))
                .collect();
            self.data["successful_latency_ns"] = quantiles(&mut samples);
            for m in metrics {
                samples.extend(m.failed);
            }
            self.data["latency_ns"] = quantiles(&mut samples);
        }
        self.data
    }
}

fn ns(start: Option<Instant>) -> u128 {
    start.map_or(0, |t| t.elapsed().as_nanos())
}

fn quantiles(samples: &mut [u64]) -> Value {
    samples.sort_unstable();
    let n = samples.len();
    let q = |p: usize| (n > 0).then(|| samples[(n * p).div_ceil(100) - 1]);
    json!({"count":n,"p50":q(50usize),"p99":q(99usize)})
}

pub fn run(c: &Config) -> Value {
    pin(c.cpus[0]);
    let now = Instant::now();
    let mut g = Graph::initial(c);
    let mut stream = Stream::new(&g, c.seed, c.prob, c.clock == "discrete");
    let staged = c.method != "seq";
    let engine = staged.then(|| (engine::create(&g, &c.method), Scheduler::new(&g, c.batch)));
    let mut data = engine.as_ref().map_or_else(
        || json!({"version_mode":"NA","groups":0,"group_words":0,"fallback":null}),
        |(machine, _)| machine.metadata(&c.method),
    );
    let init = now.elapsed().as_nanos();
    data.as_object_mut().unwrap().extend(json!({
        "case":c.case,"size":c.size,"shape":c.shape,"prob":c.prob,"clock":c.clock,"batch":c.batch,
        "method":c.method,"workers":c.workers,"cpus":c.cpus,"initial_seed":c.initial_seed,"seed":c.seed,
        "diagnostic":c.diagnostic,"verify":c.verify,"observe":c.observe,"init_ns":init,"input_hash":g.hash(),
        "initial":g.observe().unwrap(),"rng":"splitmix64-v1",
    }).as_object().unwrap().clone());
    let mut run = Run::new(c, &g, data);
    let start = Instant::now();
    let (state, metrics) = if let Some((machine, s)) = engine {
        let metrics = run.parallel(c, &*machine, s, &mut stream);
        run.data["process_ns"] = json!(start.elapsed().as_nanos());
        (machine.recover(&g), metrics)
    } else {
        let metrics = run.sequential(c, &mut g, &mut stream);
        run.data["process_ns"] = json!(start.elapsed().as_nanos());
        (Ok(g), metrics)
    };
    run.finish(c, state, &stream, metrics)
}
