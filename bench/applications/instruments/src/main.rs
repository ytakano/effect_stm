//! Linux supervisor. Measure child startup through exit without a polling loop.
#![forbid(unsafe_code)]

use anyhow::{Context, Result, ensure};
use nix::sched::{CpuSet, sched_getaffinity, sched_setaffinity};
use nix::sys::resource::{Resource, UsageWho, getrusage, setrlimit};
use nix::sys::time::TimeValLike;
use nix::unistd::Pid;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, BufRead};
use std::process::{Command, Stdio};
use stm_bench_clock::raw_ns;

fn launch(plan: Value) -> Result<Value> {
    let me = Pid::from_raw(0);
    let control = sched_getaffinity(me)?;
    let limit = plan["limit"].as_u64().context("address space limit")?;
    setrlimit(Resource::RLIMIT_AS, limit, limit)?;
    let mut commands = Vec::new();
    for item in plan["commands"].as_array().context("commands")? {
        let args: Vec<String> = serde_json::from_value(item["args"].clone())?;
        let cpus: Vec<usize> = serde_json::from_value(item["cpus"].clone())?;
        let mut mask = CpuSet::new();
        for cpu in cpus {
            mask.set(cpu)?;
        }
        let mut command = Command::new(args.first().context("empty command")?);
        let path = item["out"].as_str().context("child output path")?;
        command
            .args(&args[1..])
            .stdin(Stdio::null())
            .stdout(File::create_new(path)?);
        commands.push((mask, command));
    }
    ensure!(!commands.is_empty(), "no children");
    let mut jobs = Vec::with_capacity(commands.len());
    let mut codes = Vec::with_capacity(commands.len());
    let mut begin = 0;
    for (mask, mut command) in commands {
        sched_setaffinity(me, &mask)?;
        ensure!(sched_getaffinity(me)? == mask, "partial CPU mask");
        if jobs.is_empty() {
            begin = raw_ns();
        }
        jobs.push(command.spawn()?);
    }
    sched_setaffinity(me, &control)?;
    for mut job in jobs {
        codes.push(job.wait()?.code());
    }
    let end = raw_ns();
    ensure!(begin > 0 && end > begin, "invalid RAW clock");
    let usage = getrusage(UsageWho::RUSAGE_CHILDREN)?;
    Ok(
        json!({"wall_ns":end-begin, "start_raw_ns":begin, "end_raw_ns":end,
        "cpu_us": usage.user_time().num_microseconds() + usage.system_time().num_microseconds(),
        "rss_kib":usage.max_rss(), "codes":codes}),
    )
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("verify") {
        for line in io::stdin().lock().lines() {
            let result = (|| -> Result<usize> {
                let data: Value = serde_json::from_str(&line?)?;
                let cpus: Vec<usize> = serde_json::from_value(data["cpus"].clone())?;
                app_instruments::verify(&cpus, data["clocks"].as_array().context("no clocks")?)
            })();
            match result {
                Ok(n) => println!("{}", json!({"samples":n})),
                Err(e) => println!("{}", json!({"error":e.to_string()})),
            }
        }
    } else {
        println!("{}", launch(serde_json::from_reader(io::stdin().lock())?)?);
    }
    Ok(())
}
