use super::*;

const VERSION_FEATURE: &str = if cfg!(feature = "version32") {
    ", \"version64\", \"version32\""
} else {
    ""
};

fn check_borrow(
    package: &Package,
    source: &str,
    backend: &str,
    case: &str,
    (acquire, finish, maintain): (&str, &str, &str),
    name: &str,
) {
    let finished = source.replace("BODY", &format!("{acquire} {finish} {maintain}"));
    let live = source.replace("BODY", &format!("{acquire} {maintain} {finish}"));
    let check = |label: &str, finished: &str, live: &str| {
        package.check_source(&format!("finished_{label}"), finished, None);
        package.check_source(&format!("live_{label}"), live, Some(("E0502", name)));
    };
    check(case, &finished, &live);
    if cfg!(feature = "version32") {
        let narrow = |code: &str| {
            code.replace(
                &format!("use stm_backends::{backend};"),
                &format!("use stm_backends::v32::{backend};"),
            )
        };
        check(
            &format!("narrow_{case}"),
            &narrow(&finished),
            &narrow(&live),
        );
        if finish.contains("m::Context") {
            // Keep the store and bound call wide, then supply the narrow context.
            let mixed = finished.replace("m::Context::<", "m::Context::<stm_backends::v32::");
            package.check_source(
                &format!("mixed_context_{case}"),
                &mixed,
                Some(("E0308", "mismatched types")),
            );
        }
    }
}

#[test]
fn rebase_requires_exclusive_ownership_and_an_opted_in_backend() {
    let package = Package::new();
    let path = package.0.join("Cargo.toml");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let backends = crates.join("stm-backends");
    let spi = crates.join("stm-spi");
    let mut manifest = fs::read_to_string(&path).unwrap();
    manifest.push_str(&format!(
        "stm-backends = {{ package = \"effect-stm-backends\", path = {backends:?}, features = [\"tl2-bounded\", \"global-try\"{VERSION_FEATURE}] }}\nstm-spi = {{ package = \"effect-stm-spi\", path = {spi:?} }}\n"
    ));
    fs::write(&path, manifest).unwrap();
    fs::write(
        package.0.join("src/probe.rs"),
        include_str!("../probe/mod.rs"),
    )
    .unwrap();
    let source = r#"
#[path = "../probe.rs"]
mod probe;
use renamed::{Attempt, Backend, Policy, Rebase};
use stm_backends::GlobalLock;
use stm_backends::Tl2;
renamed::stm_module! {
    pub mod m {
        pub struct Rebase { n: u32 }
        pub struct RebaseError { n: u32 }
        pub layout One { nodes: Pool<1,u32,FreeList> }
        pub transaction rebase(x: Var<u32>) -> u32 {
            let next = read(x) + 1;
            write(x, next);
            next
        }
        pub transaction insert(p: Pool<1,u32>) -> u32 {
            let q = alloc(p);
            write(p.root,q);
            1
        }
    }
}
fn main() {
    BODY
}
"#;
    for (case, acquire, finish, maintain, name) in [
        (
            "tx",
            "let mut store = Tl2::init([1]);
             let mut cx = Tl2::scratch::<1,1>();
             let tx = Tl2::begin(&store, &mut cx).unwrap();",
            "tx.commit().unwrap();",
            "Tl2::rebase(&mut store).unwrap();",
            "`store`",
        ),
        (
            "var",
            "let mut db = m::Stm::<Tl2>::with_layout(m::Layout::fixed::<::core::primitive::u32,1>([1])).unwrap();
             let var = db.values().at(0).unwrap();",
            "let _ = m::rebase::bind(&db, var).unwrap();",
            "db.rebase().unwrap();",
            "`db`",
        ),
        (
            "pool",
            "let mut db = m::Stm::<Tl2>::with_layout(m::One::empty()).unwrap();
             let p = db.nodes();",
            "let _ = m::insert::bind(&db, p).unwrap();",
            "db.rebase().unwrap();",
            "`db`",
        ),
        (
            "call",
            "let mut db = m::Stm::<Tl2>::with_layout(m::Layout::fixed::<::core::primitive::u32,1>([1])).unwrap();
             let call = m::rebase::bind(&db, db.values().at(0).unwrap()).unwrap();",
            "let _ = call.run(&mut m::Context::<Tl2,1,1>::new(), Policy::max_attempts(1).unwrap());",
            "let _: Result<(), renamed::RebaseError> = db.rebase();",
            "`db`",
        ),
    ] {
        check_borrow(
            &package,
            source,
            "Tl2",
            case,
            (acquire, finish, maintain),
            name,
        );
    }
    for (case, backend) in [("global", "GlobalLock"), ("external", "probe::Probe<0>")] {
        let body = format!(
            "let mut db = m::Stm::<{backend}>::with_layout(m::Layout::fixed::<::core::primitive::u32,1>([1])).unwrap();
             let call = m::rebase::bind(&db, db.values().at(0).unwrap()).unwrap();
             let mut cx = m::Context::<{backend},1,1>::new();
             let result = call.run(&mut cx, Policy::max_attempts(1).unwrap()).result;
             assert_eq!(result, Ok(2));"
        );
        package.check_source(case, &source.replace("BODY", &body), None);
        package.check_source(
            &format!("unsupported_{case}"),
            &source.replace("BODY", &format!("{body} db.rebase().unwrap();")),
            Some(("E0599", "`rebase`")),
        );
    }
}

#[test]
fn delegated_shared_rebase_requires_runtime_and_worker_borrows_to_end() {
    let package = Package::features(&["macros"]);
    let path = package.0.join("Cargo.toml");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let backends = crates.join("stm-backends");
    let delegation = crates.join("stm-delegation");
    let mut manifest = fs::read_to_string(&path).unwrap();
    manifest.push_str(&format!(
        "stm-backends = {{ package = \"effect-stm-backends\", path = {backends:?}, features = [\"ss-stm\"{VERSION_FEATURE}] }}\nstm-delegation = {{ package = \"effect-stm-delegation\", path = {delegation:?} }}\n"
    ));
    fs::write(path, manifest).unwrap();
    let source = r#"
use stm_backends::SsStm;
use stm_delegation::Runtime;
renamed::stm_module! {
    pub mod m {
        pub shared { value: u32 = 0 }
        pub transaction increment() -> u32 {
            let next = read(value) + 1;
            write(value, next);
            next
        }
    }
}
fn main() {
    let mut db = m::Stm::<SsStm>::new().unwrap();
    BODY
}
"#;
    for (case, acquire, finish) in [
        ("runtime", "", "drop(runtime.worker().unwrap());"),
        (
            "registered_worker",
            "let mut worker = runtime.worker().unwrap();
             worker.run(m::increment::bind(&db).unwrap()).unwrap();",
            "drop(worker);",
        ),
    ] {
        let start = format!(
            "{{ let runtime = Runtime::builder(&db).max_attempts(16).yield_hook(std::thread::yield_now).build().unwrap(); {acquire}"
        );
        let end = format!("{finish} }}");
        check_borrow(
            &package,
            source,
            "SsStm",
            case,
            (&start, &end, "db.rebase().unwrap();"),
            "`db`",
        );
    }
}

#[test]
fn segmented_rebase_requires_the_entire_owner_and_return_of_growth_rights() {
    let package = Package::with_host();
    let path = package.0.join("Cargo.toml");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let backends = crates.join("stm-backends");
    let mut manifest = fs::read_to_string(&path).unwrap();
    manifest.push_str(&format!(
        "stm-backends = {{ package = \"effect-stm-backends\", path = {backends:?}, features = [\"tl2-bounded\", \"norec-bounded\", \"global-try\"{VERSION_FEATURE}] }}\n"
    ));
    fs::write(&path, manifest).unwrap();
    let source = r#"
use renamed::{Attempt, Backend, Policy, SegmentedError, spi::SegmentedStore};
use stm_backends::{GlobalLock, Tl2};
use stm_backends::Norec;
use stm_host::{Manager, Resumed};
renamed::stm_module! {
    pub mod m {
        pub layout Data { nodes: SegmentedPool<2,1,u32,FreeList> }
        pub transaction push(p: SegmentedPool<2,1,u32>) -> u32 {
            let x = alloc(p);
            write(p.root, x);
            1
        }
    }
}
fn exercise(shortage: SegmentedError) {
    let mut db = m::Stm::<Norec>::with_layout(stm_host::segmented(m::Data::new())).unwrap();
    let policy = Policy::max_attempts(1).unwrap();
    let mut manager = Manager::<Norec>::new(policy).unwrap();
    BODY
}
fn main() {}
"#;
    for (case, acquire, finish) in [
        // A separate SPI owner checks the lifetime of the underlying guard.
        // Application stores only expose the management borrow below.
        (
            "guard",
            "let mut db = stm_host::spi::PoolStore::<Norec,14,2,1>::try_new([0;14],0,4096).unwrap();
             let mut cx = Norec::scratch::<1,1>(); let tx = db.begin(&mut cx).unwrap();",
            "tx.abort();",
        ),
        (
            "management",
            "let management = db.management();",
            "management.storage_info().unwrap();",
        ),
        (
            "handle",
            "let pool = db.nodes();",
            "let _ = m::push::bind(&db, pool);",
        ),
        (
            "bound",
            "let call = m::push::bind(&db, db.nodes()).unwrap();",
            "let _ = call.run(&mut m::Context::<Norec,8,8>::new(), policy);",
        ),
        (
            "reservation",
            "let right = db.management().reserve(shortage, &mut manager).result.unwrap().unwrap();",
            "right.park().unwrap();",
        ),
        (
            "prepared",
            "let right = db.management().reserve(shortage, &mut manager).result.unwrap().unwrap().prepare(&mut manager).unwrap();",
            "right.park().unwrap();",
        ),
        (
            "cancellation",
            "let right = db.management().reserve(shortage, &mut manager).result.unwrap().unwrap().cancel(&mut manager).result.unwrap_err().pending;",
            "assert!(right.park().is_ok());",
        ),
    ] {
        let maintain = "db.rebase().unwrap();";
        check_borrow(
            &package,
            source,
            "Norec",
            case,
            (acquire, finish, maintain),
            "`db`",
        );
    }
    for (case, body, error, name) in [
        (
            "reservation_owner",
            "let right = db.management().reserve(shortage, &mut manager).result.unwrap().unwrap(); let _ = right.db;",
            "E0616",
            "`db`",
        ),
        (
            "private_prefix",
            "let _ = &mut db.owner;",
            "E0616",
            "`owner`",
        ),
        (
            "owner_only",
            "let mut raw = stm_host::spi::Store::<Tl2,1,1>::try_new([0],1,&[]).unwrap(); raw.rebase().unwrap();",
            "E0599",
            "`rebase`",
        ),
        (
            "unsupported",
            "let mut global = m::Stm::<GlobalLock>::with_layout(stm_host::segmented(m::Data::new())).unwrap(); global.rebase().unwrap();",
            "E0599",
            "`rebase`",
        ),
        (
            "twice",
            "let right = db.management().reserve(shortage, &mut manager).result.unwrap().unwrap(); right.park().unwrap(); right.park().unwrap();",
            "E0382",
            "`right`",
        ),
        (
            "cancel_only",
            "if let Some(Resumed::Cancel(r)) = db.resume_growth().unwrap() { r.publish(&mut manager); }",
            "E0599",
            "`publish`",
        ),
    ] {
        package.check_source(case, &source.replace("BODY", body), Some((error, name)));
    }
}

#[cfg(feature = "version32")]
#[test]
fn version_width_is_part_of_the_store_scratch_and_cell_types() {
    let package = Package::new();
    let manifest = package.0.join("Cargo.toml");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let backends = crates.join("stm-backends");
    let spi = crates.join("stm-spi");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str(&format!(
        "stm-backends = {{ package = \"effect-stm-backends\", path = {backends:?}, features = [\"all-backends\", \"version64\", \"version32\"] }}\nstm-spi = {{ package = \"effect-stm-spi\", path = {spi:?} }}\n"
    ));
    fs::write(manifest, text).unwrap();
    let source = r#"
use stm_backends::*;
use stm_spi::{Backend, Rebase};
fn main() {
    type Narrow = v32::NAME;
    type Wide = NAME;
    let mut store = Wide::init([1]);
    let mut scratch = Wide::scratch::<1, 1>();
    CELL_CHECK
    let tx = Wide::begin(&store, &mut scratch).unwrap();
    drop(tx);
    Wide::rebase(&mut store).unwrap();
}
"#;
    let cell_check = r#"
    use stm_spi::SegmentedBackend;
    let cell = Wide::init_cell(1);
    let _: &<Wide as SegmentedBackend>::Cell = &cell;
"#;
    let segmented = ["Norec", "Tl2", "Dctl", "Dcotl", "TwoPlsf", "Multiverse"];
    for name in segmented.into_iter().chain(["SsStm", "SsStmBase"]) {
        let program = source.replace("NAME", name).replace(
            "CELL_CHECK",
            if segmented.contains(&name) {
                cell_check
            } else {
                ""
            },
        );
        package.check_source(&format!("same_{name}"), &program, None);
        for (kind, from, to) in [
            ("scratch", "Wide::scratch", "Narrow::scratch"),
            ("store", "Wide::init([", "Narrow::init(["),
        ] {
            let code = program
                .replace(from, to)
                .replace("Wide::rebase(&mut store).unwrap();", "");
            package.check_source(
                &format!("mixed_{kind}_{name}"),
                &code,
                Some(("E0308", "mismatched types")),
            );
        }
        if segmented.contains(&name) {
            package.check_source(
                &format!("mixed_segment_{name}"),
                &program.replace("<Wide as", "<Narrow as"),
                Some(("E0308", "mismatched types")),
            );
        }
        let borrowed = program.replace("    drop(tx);", "").replace(
            "    Wide::rebase(&mut store).unwrap();",
            "    Wide::rebase(&mut store).unwrap(); drop(tx);",
        );
        package.check_source(
            &format!("borrowed_{name}"),
            &borrowed,
            Some(("E0502", "store")),
        );
    }
}
