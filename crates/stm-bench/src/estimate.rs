//! Normal-boot calibration and extrapolation. See bench/README.md.
use crate::input::{Config, Group, Mode, Workload};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

// One seed with 10,000 requests per worker, six rows per point.
// (workers, compressed details bytes, wall microseconds for all six commands).
// The input archive is measured directly when generating the schedule.
#[rustfmt::skip]
fn samples(workload: Workload, mode: Mode) -> &'static [(u64, u64, u64)] {
    use Mode::*;
    use Workload::*;
    match (workload, mode) {
        (Read8, Throughput) => &[(1, 4691, 132045), (2, 50589, 202794), (4, 129135, 353824), (7, 271154, 587238)],
        (PrivateInc, Throughput) => &[(1, 133361, 107062), (2, 253196, 169921), (4, 466743, 299731), (7, 761586, 502366)],
        (HotInc, Throughput) => &[(1, 133311, 106547), (2, 352745, 184456), (4, 642655, 319060), (7, 578057, 493522)],
        (Transfer, Throughput) => &[(1, 83767, 120906), (2, 287818, 201121), (4, 569658, 344702), (7, 924201, 564922)],
        (Mixed, Throughput) => &[(1, 49003, 119733), (2, 173483, 188550), (4, 460992, 323543), (7, 826084, 541455)],
        (BitFlip, Throughput) => &[(1, 21194, 107023), (2, 214489, 181160), (4, 463235, 314366), (7, 521618, 511598)],
        (Ring, Throughput) => &[(1, 125439, 115062), (2, 416234, 211856), (4, 687526, 360927), (7, 961570, 568327)],
        (ArraySum8, Throughput) => &[(1, 108622, 106497), (2, 216189, 159363), (4, 457134, 257016), (7, 768307, 421886)],
        (List8, Throughput) => &[(1, 33658, 110044), (2, 208712, 175849), (4, 512228, 307028), (7, 881878, 510512)],
        (Read8, Latency) => &[(1, 49640, 623148), (2, 95928, 709913), (4, 247563, 880009), (7, 445205, 1150585)],
        (PrivateInc, Latency) => &[(1, 185499, 596723), (2, 222819, 660797), (4, 470891, 799799), (7, 917451, 1008060)],
        (HotInc, Latency) => &[(1, 185800, 598605), (2, 301874, 663298), (4, 857493, 814649), (7, 1712887, 1051515)],
        (Transfer, Latency) => &[(1, 129602, 607677), (2, 261500, 690009), (4, 674362, 849320), (7, 1299671, 1118342)],
        (Mixed, Latency) => &[(1, 93696, 612392), (2, 183170, 695657), (4, 449532, 851248), (7, 868657, 1103254)],
        (BitFlip, Latency) => &[(1, 67333, 596150), (2, 120528, 657604), (4, 440859, 801402), (7, 975083, 1033315)],
        (Ring, Latency) => &[(1, 178861, 606535), (2, 384006, 689769), (4, 963921, 869967), (7, 1806778, 1167481)],
        (ArraySum8, Latency) => &[(1, 154204, 596400), (2, 289088, 661026), (4, 588132, 787396), (7, 1027479, 990179)],
        (List8, Latency) => &[(1, 79605, 601897), (2, 180768, 678184), (4, 438358, 823793), (7, 908898, 1054559)],
        (Read8, Diagnostic) => &[(1, 45385, 470194), (7, 211257, 2208197)],
        (PrivateInc, Diagnostic) => &[(1, 173278, 444243), (7, 1921079, 2211487)],
        (HotInc, Diagnostic) => &[(1, 173028, 440703), (7, 2598815, 2251139)],
        (Transfer, Diagnostic) => &[(1, 124738, 456332), (7, 2228425, 2281481)],
        (Mixed, Diagnostic) => &[(1, 152479, 460107), (7, 1540172, 2225181)],
        (BitFlip, Diagnostic) => &[(1, 60815, 436961), (7, 2425856, 2284707)],
        (Ring, Diagnostic) => &[(1, 342051, 459308), (7, 3587059, 2306410)],
        (ArraySum8, Diagnostic) => &[(1, 148511, 442511), (7, 651827, 2051031)],
        (List8, Diagnostic) => &[(1, 359624, 471066), (7, 3123698, 2281820)],
    }
}

pub fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .context("storage estimate addition overflow")
}

pub fn multiply(a: u64, b: u64) -> Result<u64> {
    a.checked_mul(b)
        .context("storage estimate multiplication overflow")
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Estimate {
    workload: Workload,
    mode: Mode,
    workers: usize,
    sample_workers: u64,
    input_bytes: u64,
    details_bytes: u64,
    pub fixed_bytes: u64,
    recovery_bytes: u64,
    pub total_bytes: u64,
    pub wall_us: u64,
}

// One entry per workload and parallelism; the configuration orders seeds
// consecutively. The 25% allowance is a forecast, never a compression bound.
impl Estimate {
    pub fn append(points: &mut Vec<Self>, cfg: &Config, group: Group, input: u64) -> Result<u64> {
        let mode = cfg.modes[0];
        let workers = group.workers as u64;
        let &(p, bytes, micros) = samples(group.workload, mode)
            .iter()
            .min_by_key(|(p, _, _)| p.abs_diff(workers))
            .context("missing storage calibration")?;
        let rows = multiply(cfg.backends.len() as u64, cfg.max_attempts.len() as u64)?;
        let requests = multiply(multiply(workers, cfg.requests_per_worker as u64)?, rows)?;
        let scale =
            |amount| Ok::<_, anyhow::Error>(multiply(amount, requests)?.div_ceil(p * 60_000));
        if group.rotation == 0 {
            points.push(Self {
                workload: group.workload,
                mode,
                workers: group.workers,
                sample_workers: p,
                input_bytes: 0,
                details_bytes: 0,
                fixed_bytes: 0,
                recovery_bytes: 0,
                total_bytes: 0,
                wall_us: 0,
            });
        }
        let point = points.last_mut().context("missing first seed")?;
        let previous = point.total_bytes;
        point.input_bytes = add(point.input_bytes, input)?;
        point.details_bytes = add(point.details_bytes, scale(bytes)?)?;
        point.wall_us = add(point.wall_us, scale(micros)?)?;
        point.fixed_bytes = add(point.fixed_bytes, multiply(rows, 128 * 1024)?)?;
        let archives = add(point.input_bytes, point.details_bytes)?;
        point.recovery_bytes = archives.div_ceil(4);
        point.total_bytes = add(add(archives, point.fixed_bytes)?, point.recovery_bytes)?;
        Ok(point.total_bytes - previous)
    }
}

#[test]
fn six_full_plans_scale_all_ninety_calibration_points() -> Result<()> {
    let mut points = Vec::new();
    let mut total = 0;
    for config in [
        include_str!("../../../bench/full.toml"),
        include_str!("../../../bench/full-extended.toml"),
    ] {
        for mode in [Mode::Throughput, Mode::Latency, Mode::Diagnostic] {
            let cfg = toml::from_str::<Config>(config)?.resolve(mode, 7)?;
            for group in cfg.groups() {
                total = add(total, Estimate::append(&mut points, &cfg, group, 101)?)?;
            }
        }
    }
    let sum = |value: fn(&Estimate) -> u64| points.iter().map(value).sum::<u64>();
    assert_eq!(points.len(), 90);
    assert!(
        points
            .iter()
            .all(|point| point.workers as u64 == point.sample_workers)
    );
    assert_eq!(sum(|p| p.total_bytes), total);
    assert_eq!(sum(|p| p.details_bytes), 51_875_500 * 120);
    assert_eq!(sum(|p| p.input_bytes), 90 * 12 * 101);
    assert_eq!(sum(|p| p.wall_us), 63_165_547 * 120);
    assert_eq!(sum(|p| p.fixed_bytes), 6480 * 128 * 1024);
    assert!(
        points
            .iter()
            .all(|p| p.recovery_bytes == (p.input_bytes + p.details_bytes).div_ceil(4))
    );
    Ok(())
}
