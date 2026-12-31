//! One checked fixed-input round per process. See bench/paper/README.md.
#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Mutex, thread};
use stm::{
    Backend,
    dispatch::{BoundCall, SharedError, Store},
};
#[cfg(not(feature = "diagnostic"))]
use stm_backends::{GroupedSsStm as GroupedSs, GroupedTl2 as GroupedTl, SsStm as Ss, Tl2 as Tl};
#[cfg(feature = "diagnostic")]
use stm_backends::{
    GroupedSsStmWithCounters as GroupedSs, GroupedTl2WithCounters as GroupedTl,
    SsStmWithCounters as Ss, Tl2WithCounters as Tl,
};
use stm_bench_clock::{Calibration, Monitor, Trace};
use stm_delegation::{MultiKeyDelegation, Role, Runtime, RuntimeWorker, SingleKeyDelegation};
#[path = "../stamp/mt.rs"]
mod mt;
use mt::Mt;
mod clock;
mod measure;
use measure::{Meter, measure};

// A zero-filled allocation may still be backed by shared zero pages.
// Dirty each 4 KiB page before starting the residency check, even for
// unaligned slices and the last partial page.
fn prefault<T: Copy>(mut buf: Vec<T>) -> Vec<T> {
    assert!((1..=2048).contains(&size_of::<T>()));
    for page in buf.chunks_mut(2048 / size_of::<T>()) {
        page[0] = std::hint::black_box(page[0]);
    }
    if let Some(last) = buf.last_mut() {
        *last = std::hint::black_box(*last);
    }
    std::hint::black_box(&mut buf[..]);
    buf
}

fn hex(hash: impl IntoIterator<Item = u8>) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for b in hash {
        write!(result, "{b:02x}").unwrap();
    }
    result
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    app: String,
    engine: String,
    workers: usize,
    mode: String,
    #[serde(default)]
    smoke: bool,
    #[serde(default)]
    audit: bool,
    #[serde(default)]
    calibration: Vec<Calibration>,
    #[serde(default = "pilot_timeout")]
    timeout: u64,
}
fn pilot_timeout() -> u64 {
    3600
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Invalid,
    Capacity,
    Starved,
    Stopped,
    Bind(stm::containers::Failure),
    Tx(SharedError),
}
type Step<T> = std::result::Result<T, Fault>;
const LIMIT: u32 = 1024;

enum Engine<'a, S: Store<Failure = SharedError>> {
    Direct(S::Context),
    Single(RuntimeWorker<'a, S, SingleKeyDelegation>),
    Multi(RuntimeWorker<'a, S, MultiKeyDelegation>),
}
impl<S: Store<Failure = SharedError> + Copy> Engine<'_, S> {
    #[inline]
    fn issue<C: BoundCall<S>>(
        &mut self,
        db: S,
        call: C,
        m: &mut Meter,
        start: u64,
    ) -> Step<C::Output> {
        macro_rules! delegate {
            ($w:ident) => {{
                let before = $w.delegation_enabled();
                let (report, role) = $w.run_report(call).map_err(|e| Fault::Tx(e.into()))?;
                if report.result.is_ok() {
                    m.finish(start);
                }
                m.delegation(
                    before,
                    $w.delegation_enabled(),
                    $w.last_call_eligible(),
                    role,
                    $w.last_alternate_join(),
                    $w.last_reply_wait(),
                );
                report
            }};
        }
        let r = match self {
            Self::Single(w) => delegate!(w),
            Self::Multi(w) => delegate!(w),
            Self::Direct(cx) => {
                let p = call.prepare(&db).map_err(|e| Fault::Tx(e.into()))?;
                let report = db
                    .run(
                        cx,
                        p.request,
                        stm::Policy::max_attempts(LIMIT)
                            .unwrap()
                            .with_instruction_budget(u32::MAX),
                    )
                    .map(C::decode);
                if report.result.is_ok() {
                    m.finish(start);
                }
                report
            }
        };
        m.call(r.attempts, r.conflicts);
        r.result.map_err(Fault::Tx)
    }
}

macro_rules! transact {
    ($client:expr,$meter:expr,|$db:ident| $bind:expr,|$cells:ident| $body:expr $(,)?) => {{
        let meter = &mut *$meter;
        let issuer = &mut *$client;
        if let Some(lock) = issuer.lock {
            let start = meter.begin()?;
            let mut guard = lock.lock().map_err(|_| Fault::Invalid)?;
            let $cells: &mut tx::Initial = &mut guard;
            let value = $body;
            drop(guard);
            meter.finish(start);
            Step::Ok(value)
        } else {
            let ($db, engine) = issuer.stm.as_mut().ok_or(Fault::Invalid)?;
            let $db = *$db;
            meter.request(|m, start| engine.issue($db, $bind.map_err(Fault::Bind)?, m, start))
        }
    }};
}

fn grouping<M: stm::spi::VersionGroups>(n: usize, enabled: bool) -> Value {
    let mut heads = vec![0u32; n];
    assert!(stm::spi::version_heads::<M>(&mut heads));
    let mut sizes = vec![0u32; n];
    for head in heads {
        sizes[head as usize] += 1;
    }
    let mut groups = 0usize;
    let mut covered = 0usize;
    for count in sizes.into_iter().filter(|&x| x > 1) {
        groups += 1;
        covered += count as usize;
    }
    let active = if enabled { n - covered + groups } else { n };
    json!({"requested":enabled,"inferred_groups":groups,"inferred_cells":covered,
        "groups":if enabled{groups}else{0},"covered":if enabled{covered}else{0},
        "active_bytes":8*active,"reserved_bytes":8*n})
}

fn diagnostics(d: stm::spi::SpecializationDetails, counters: Option<stm::spi::Counters>) -> Value {
    let mut row = json!({
        "attempts":d.attempts,"prefetches":d.prefetches,
        "prefetched_words":d.prefetched_words,"read_only":d.read_only,
        "single_read_hints":d.single_read_hints,"single_write_hints":d.single_write_hints,
        "unlogged_reads":d.unlogged_reads,"single_reads":d.single_reads,
        "single_writes":d.single_writes,"self_validations":d.self_validations,
        "rechecked_versions":d.rechecked_versions,"read_registrations":d.read_registrations,
    });
    row["scans"] = json!(counters.and_then(|c| c.scanned_entries));
    #[cfg(feature = "vg-comparison")]
    {
        // TL2 counts clock reservations as well as physical lock attempts.
        row["cas_attempts"] = json!(counters.and_then(|c| c.cas_attempts));
        row["clock_cas_attempts"] = json!(d.clock_cas_attempts);
        row["validations"] = json!(counters.and_then(|c| c.validations));
    }
    #[cfg(feature = "vg-diagnostic")]
    {
        use stm::ConflictReason::*;
        row["conflict_begin"] = json!(d.conflicts[Begin as usize]);
        row["conflict_read"] = json!(d.conflicts[Read as usize]);
        row["conflict_validation"] = json!(d.conflicts[Validation as usize]);
        row["conflict_write"] = json!(d.conflicts[WriteLock as usize]);
        row["conflict_clock"] = json!(d.conflicts[ClockReservation as usize]);
    }
    row
}

type All<B> = stm_backends::Specialized<B, true, true, true>;
type Both<B> = stm_backends::Specialized<B, false, true, true>;

macro_rules! paper_app {
    ($($field:ident),+ $(,)? $(; $variant:literal => $map:ty)*)=>{
        #[cfg(all(test, feature = "vg-comparison"))]
        pub(super) fn check_maps(app: &str) {
            crate::check_version_maps::<tx::__VersionGroups, tx::__LegacyVersionGroups, tx::__RlarVersionGroups>(
                app, tx::FIXED_CELLS,
            );
        }

        struct Client<'a,'db,B: Backend> {
            lock:Option<&'a Mutex<tx::Initial>>,
            stm:Option<(&'db tx::Stm<B>,Engine<'a,&'db tx::Stm<B>>)>,
        }
        pub(super) fn run(case:&Case)->Result<Value> {
            use stm_backends::*;
            type Map=tx::__VersionGroups;
            type Base<B>=Specialized<B,false,false,false>;
            use stm::spi::VersionGroups;
            fn run_grouped<M:VersionGroups>(case:&Case)->Result<Value> {
                let mut row=if case.engine.starts_with("tl2") {
                    run_with::<Both<GroupedTl<M>>>(case)?
                } else {
                    run_with::<All<GroupedSs<M>>>(case)?
                };
                row["versions"]=grouping::<M>(tx::FIXED_CELLS,true);
                Ok(row)
            }
            let grouped=!Map::FIXED.is_empty() || !Map::FAMILIES.is_empty();
            let mut row=match case.engine.as_str() {
                "mutex"|"gl"=>run_with::<Base<GlobalLock>>(case),
                "norec"=>run_with::<Base<Norec>>(case),
                "dctl"=>run_with::<Base<Dctl>>(case),
                "dcotl"=>run_with::<Base<Dcotl>>(case),
                "2plsf"=>run_with::<Base<TwoPlsf>>(case),
                "mv"=>run_with::<Base<Multiverse>>(case),
                "ss"|"single"|"multi"|"tl2" if grouped=>return run_grouped::<Map>(case),
                $(
                    #[cfg(feature="vg-comparison")]
                    concat!("ss-",$variant)|concat!("tl2-",$variant)=>return run_grouped::<$map>(case),
                )*
                "ss"|"single"|"multi"|"ss-all"=>run_with::<All<Ss>>(case),
                "ss-base"=>run_with::<Base<Ss>>(case),
                "ss-pf"=>run_with::<Specialized<Ss,true,false,false>>(case),
                "ss-ro"=>run_with::<Specialized<Ss,false,true,false>>(case),
                "ss-rw"=>run_with::<Specialized<Ss,false,false,true>>(case),
                "ss-both"=>run_with::<Both<Ss>>(case),
                "tl2"|"tl2-both"=>run_with::<Both<Tl>>(case),
                "tl2-base"=>run_with::<Base<Tl>>(case),
                "tl2-ro"=>run_with::<Specialized<Tl,false,true,false>>(case),
                "tl2-rw"=>run_with::<Specialized<Tl,false,false,true>>(case),
                _=>bail!("unknown engine")
            }?;
            let requested=matches!(case.engine.as_str(),"ss"|"single"|"multi"|"tl2");
            if requested || case.engine.starts_with("ss-") || case.engine.starts_with("tl2-") {
                row["versions"]=grouping::<Map>(tx::FIXED_CELLS,requested);
            }
            Ok(row)
        }
        #[inline(never)]
        fn run_with<B:Backend>(case:&Case)->Result<Value> {
            let app=App::new(case)?;
            let hash=app.input_sha256();
            let mutex=case.engine=="mutex";
            let (db,lock)=if mutex {
                (None,Some(Mutex::new(app.initial())))
            } else {
                (Some(tx::Stm::<B>::with_initial(app.initial())?),None)
            };
            let (mut row,locals,coordinator_bytes,issuer_bytes)={
                let builder=||Runtime::builder(db.as_ref().unwrap()).max_attempts(LIMIT).max_delegates(7)
                    .instruction_budget(u32::MAX).yield_hook(thread::yield_now);
                let single=(case.engine=="single").then(||builder().delegation(SingleKeyDelegation).build())
                    .transpose().map_err(|e|anyhow::anyhow!("{e:?}"))?;
                let multi=(case.engine=="multi").then(||builder().build())
                    .transpose().map_err(|e|anyhow::anyhow!("{e:?}"))?;
                let (row,locals)=measure(case,|id|{
                    let stm=if let Some(db)=db.as_ref(){
                        let engine=if let Some(rt)=&single {
                            let mut w=rt.worker().map_err(|_|Fault::Capacity)?;
                            w.set_reply_timing(case.mode=="tx");
                            Engine::Single(w)
                        } else if let Some(rt)=&multi {
                            let mut w=rt.worker().map_err(|_|Fault::Capacity)?;
                            w.set_reply_timing(case.mode=="tx");
                            Engine::Multi(w)
                        } else { Engine::Direct(Store::context(&db)) };
                        Some((db,engine))
                    }else{None};
                    Ok((Client::<B>{lock:lock.as_ref(),stm},app.local(id)))
                },|id,l,c,m|app.work(id,l,c,m),|client|{
                    if cfg!(feature="diagnostic") && let Some((_,Engine::Direct(context)))=&mut client.stm
                        && let Some(d)=context.specialization_details(){
                        return diagnostics(d,context.take_counters());
                    }
                    Value::Null
                })?;
                // Take the registration lock only after measurement and
                // worker teardown. Mailboxes remain allocated for reuse.
                let memory=if let Some(rt)=&single {
                    (rt.allocated_bytes(),rt.worker_bytes())
                }else if let Some(rt)=&multi {
                    (rt.allocated_bytes(),rt.worker_bytes())
                }else{(0,0)};
                (row,locals,memory.0,memory.1)
            };
            if row["work_status"]=="complete" {
                row["details"]=if let Some(db)=db{
                    let values=db.into_values();
                    app.verify(&tx::Initial{$($field:values.$field),+},&locals)?
                }else{app.verify(&lock.unwrap().into_inner().unwrap(),&locals)?};
            }
            row["input_sha256"]=json!(hash);
            row["diagnostic_build"]=json!(cfg!(feature="diagnostic"));
            row["layout"]=json!({"cells":tx::FIXED_CELLS,"reads":tx::READ_BOUND,"writes":tx::WRITE_BOUND,
            "store_bytes":if mutex{size_of::<Mutex<tx::Initial>>()}else{size_of::<tx::Stm<B>>()},
            "context_bytes":if mutex{0}else{size_of::<tx::Context<B>>()},
            "coordinator_bytes":coordinator_bytes,"issuer_bytes":issuer_bytes,
            "pf":B::PREFETCH_READS,"ro":B::READ_ONLY_HINT,"rw":B::SINGLE_WORD_HINT,
            "id":if mutex{"mutex"}else{B::ID},
            "backend":if mutex{"std::sync::Mutex"}else{std::any::type_name::<B>()}});
            Ok(row)
        }
    };
}
macro_rules! apps {
    ($($app:ident),+ $(,)?)=>{
        use super::*;
        $(mod $app;)+
        #[cfg(all(test, feature = "vg-comparison"))]
        pub(super) fn check_maps() {
            $($app::check_maps(stringify!($app));)+
        }
        pub(super) fn select(case:&Case)->Option<Result<Value>>{
            match case.app.as_str(){
                $(stringify!($app)=>Some($app::run(case)),)+
                _=>None
            }
        }
    };
}
#[path = "existing.rs"]
mod existing;
#[path = "new_apps.rs"]
mod new_apps;

#[cfg(all(test, feature = "vg-comparison"))]
fn check_version_maps<
    V: stm::spi::VersionGroups,
    L: stm::spi::VersionGroups,
    R: stm::spi::VersionGroups,
>(
    app: &str,
    n: usize,
) {
    use stm::spi::version_heads;
    let (groups, width) = match app {
        "bayes" => (1, 5),
        "genome" | "intruder" | "yada" => (0, 0),
        "kmeans" => (15, 33),
        "labyrinth" => (1_792, 4),
        "ssca2" => (1_048_576, 2),
        "vacation" => (629_146, 2),
        _ => panic!("missing version map expectations for {app}"),
    };
    // Inspect one app at a time. Reuse the size buffer for both other maps.
    let mut vg = vec![0; n];
    let mut other = vec![0; n];
    assert!(version_heads::<V>(&mut vg));
    for (i, &head) in vg.iter().enumerate() {
        if groups == 0 {
            assert_eq!(head as usize, i, "{app}");
        }
        other[head as usize] += 1;
    }
    let mut shared = 0;
    for &size in &other {
        if size > 1 {
            assert_eq!(size, width, "{app}");
            shared += 1;
        }
    }
    assert_eq!(shared, groups, "{app}");
    assert!(version_heads::<L>(&mut other));
    assert_eq!(vg == other, app != "kmeans", "{app} legacy");
    assert!(version_heads::<R>(&mut other));
    match app {
        // The K-means test also checks each of these heads individually.
        "kmeans" => assert!(vg != other),
        "labyrinth" => assert!(other.iter().enumerate().all(|(i, &h)| i == h as usize)),
        _ => assert!(vg == other, "{app} RLAR"),
    }
}

#[cfg(all(test, feature = "vg-comparison"))]
#[test]
fn paper_version_maps_match_all_eight_applications() {
    existing::check_maps();
    new_apps::check_maps();
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("calibrate") => return clock::calibrate(),
        Some("replay") => return clock::replay(),
        None => (),
        Some(_) => bail!("unknown command"),
    }
    let case: Case = serde_json::from_reader(std::io::stdin().lock())?;
    ensure!(
        matches!(case.workers, 1 | 3 | 5 | 7) && matches!(case.mode.as_str(), "tx" | "task"),
        "invalid case"
    );
    ensure!((1..=6500).contains(&case.timeout), "invalid timeout");
    if !case.calibration.is_empty() || !case.smoke {
        measure::pin(0)?;
        ensure!(case.calibration.len() == 8, "missing calibration");
        stm_bench_clock::check_cores(&case.calibration)?;
        for (i, cal) in case.calibration.iter().enumerate() {
            ensure!(
                cal.cpu == 2 * i && cal.config == Default::default(),
                "incorrect clock"
            );
        }
    }
    let stack = if cfg!(debug_assertions) {
        12usize << 30
    } else {
        // The immutable fixed-store frames are largest on Multiverse.
        // Include separate headroom for construction, extraction and checks.
        let mib = match (case.app.as_str(), case.engine.as_str()) {
            ("vacation" | "yada", "mv") => 1792,
            ("vacation" | "yada", _) => 896,
            ("intruder" | "genome" | "ssca2", "mv") => 576,
            ("intruder" | "genome" | "ssca2", _) => 288,
            _ => 48,
        };
        mib << 20
    };
    let spec = json!({"app":case.app,"mode":case.mode,"engine":case.engine,"workers":case.workers,
        "smoke":case.smoke,"audit":case.audit,"timeout":case.timeout});
    let mut row = thread::Builder::new()
        .stack_size(stack)
        .spawn(move || -> Result<Value> {
            existing::select(&case)
                .or_else(|| new_apps::select(&case))
                .context("unsupported app")?
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("round panicked"))??;
    row["case"] = spec;
    row["control_stack_bytes"] = json!(stack);
    println!("{row}");
    Ok(())
}
