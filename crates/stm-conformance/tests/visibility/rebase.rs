use super::*;

#[test]
fn rebase_requires_exclusive_ownership_and_an_opted_in_backend() {
    let package = Package::new();
    let path = package.0.join("Cargo.toml");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let backends = crates.join("stm-backends");
    let spi = crates.join("stm-spi");
    let mut manifest = fs::read_to_string(&path).unwrap();
    manifest.push_str(&format!(
        "stm-backends = {{ path = {backends:?}, features = [\"tl2-bounded\", \"global-try\"] }}\nstm-spi = {{ path = {spi:?} }}\n"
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
use renamed::{Attempt, Backend, FreeList, Policy, Rebase};
use stm_backends::{GlobalLock, Tl2};
renamed::stm_module! {
    pub mod m {
        pub struct Rebase { n: u32 }
        pub struct RebaseError { n: u32 }
        pub transaction rebase(x: Var) -> u32 {
            let next = read(x) + 1;
            write(x, next);
            next
        }
        pub transaction insert(p: Pool<1,1>) -> u32 {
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
            "let mut db = m::Stm::<Tl2,1>::new([1]);
             let var = db.tvar(0).unwrap();",
            "let _ = m::rebase::bind(&db, var).unwrap();",
            "db.rebase().unwrap();",
            "`db`",
        ),
        (
            "pool",
            "let mut db = m::Stm::<Tl2,16>::with_pool::<1,1,FreeList>(0).unwrap();
             let p = db.pool_for_worker(0).unwrap();",
            "let _ = m::insert::bind(&db, p).unwrap();",
            "db.rebase().unwrap();",
            "`db`",
        ),
        (
            "call",
            "let mut db = m::Stm::<Tl2,1>::new([1]);
             let call = m::rebase::bind(&db, db.tvar(0).unwrap()).unwrap();",
            "let _ = call.run(&mut m::Context::<Tl2,1,1>::new(), Policy::max_attempts(1).unwrap());",
            "let _: Result<(), renamed::RebaseError> = db.rebase();",
            "`db`",
        ),
    ] {
        package.check_source(
            &format!("finished_{case}"),
            &source.replace("BODY", &format!("{acquire} {finish} {maintain}")),
            None,
        );
        package.check_source(
            &format!("live_{case}"),
            &source.replace("BODY", &format!("{acquire} {maintain} {finish}")),
            Some(("E0502", name)),
        );
    }
    for (case, backend) in [("global", "GlobalLock"), ("external", "probe::Probe<0>")] {
        let body = format!(
            "let mut db = m::Stm::<{backend},1>::new([1]);
             let call = m::rebase::bind(&db, db.tvar(0).unwrap()).unwrap();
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
fn segmented_rebase_requires_the_entire_owner_and_return_of_growth_rights() {
    let package = Package::new();
    let path = package.0.join("Cargo.toml");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let backends = crates.join("stm-backends");
    let host = crates.join("stm-host");
    let mut manifest = fs::read_to_string(&path).unwrap();
    manifest.push_str(&format!(
        "stm-backends = {{ path = {backends:?}, features = [\"tl2-bounded\", \"norec-bounded\", \"global-try\"] }}\nstm-host = {{ path = {host:?} }}\n"
    ));
    fs::write(&path, manifest).unwrap();
    let source = r#"
use renamed::{Attempt, Backend, PoolOwner, Policy, SegmentedError, spi::SegmentedStore};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_host::{Manager, PoolStore, Resumed};
renamed::stm_module! {
    pub mod m {
        pub transaction push(p: SegmentedPool<2,1,1>) -> u32 {
            let x = alloc(p);
            write(p.root, x);
            1
        }
    }
}
fn exercise(mut db: PoolStore<Norec,14,2,1,1>, shortage: SegmentedError) {
    let policy = Policy::max_attempts(1).unwrap();
    let mut manager = Manager::<Norec>::new(policy).unwrap();
    BODY
}
fn main() {}
"#;
    for (case, acquire, finish) in [
        (
            "guard",
            "let mut cx = Norec::scratch::<1,1>(); let tx = db.begin(&mut cx).unwrap();",
            "tx.abort();",
        ),
        (
            "handle",
            "let pool = db.pool();",
            "let _ = m::push::bind(&db, pool);",
        ),
        (
            "bound",
            "let call = m::push::bind(&db, db.pool()).unwrap();",
            "let _ = call.run(&mut m::Context::<Norec,8,8>::new(), policy);",
        ),
        (
            "reservation",
            "let right = db.reserve(shortage, &mut manager).result.unwrap().unwrap();",
            "right.park().unwrap();",
        ),
        (
            "prepared",
            "let right = db.reserve(shortage, &mut manager).result.unwrap().unwrap().prepare(&mut manager).unwrap();",
            "right.park().unwrap();",
        ),
        (
            "cancellation",
            "let right = db.reserve(shortage, &mut manager).result.unwrap().unwrap().cancel(&mut manager).result.unwrap_err().pending;",
            "assert!(right.park().is_ok());",
        ),
    ] {
        let maintain = "db.rebase().unwrap();";
        package.check_source(
            &format!("finished_{case}"),
            &source.replace("BODY", &format!("{acquire} {finish} {maintain}")),
            None,
        );
        package.check_source(
            &format!("live_{case}"),
            &source.replace("BODY", &format!("{acquire} {maintain} {finish}")),
            Some(("E0502", "`db`")),
        );
    }
    for (case, body, error, name) in [
        (
            "private_prefix",
            "let _ = &mut db.store;",
            "E0616",
            "`store`",
        ),
        (
            "owner_only",
            "let mut raw = stm_host::Store::<Tl2,1,1>::try_new([0],1,&[]).unwrap(); raw.rebase().unwrap();",
            "E0599",
            "`rebase`",
        ),
        (
            "unsupported",
            "let mut global = PoolStore::<GlobalLock,14,2,1,1>::try_new([0;14],1,4096).unwrap(); global.rebase().unwrap();",
            "E0599",
            "`rebase`",
        ),
        (
            "twice",
            "let right = db.reserve(shortage, &mut manager).result.unwrap().unwrap(); right.park().unwrap(); right.park().unwrap();",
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

#[cfg(feature = "version64")]
#[test]
fn version_width_is_part_of_the_store_scratch_and_cell_types() {
    let package = Package::new();
    let manifest = package.0.join("Cargo.toml");
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let backends = crates.join("stm-backends");
    let spi = crates.join("stm-spi");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str(&format!(
        "stm-backends = {{ path = {backends:?}, features = [\"all-backends\", \"version64\"] }}\nstm-spi = {{ path = {spi:?} }}\n"
    ));
    fs::write(manifest, text).unwrap();
    let source = r#"
use stm_backends::*;
use stm_spi::{Backend, Rebase, SegmentedBackend};
fn main() {
    type Narrow = NAME;
    type Wide = NAMEWide;
    let mut store = Wide::init([1]);
    let mut scratch = Wide::scratch::<1, 1>();
    let cell = Wide::init_cell(1);
    let _: &<Wide as SegmentedBackend>::Cell = &cell;
    let tx = Wide::begin(&store, &mut scratch).unwrap();
    drop(tx);
    Wide::rebase(&mut store).unwrap();
}
"#;
    for name in ["Norec", "Tl2", "Dctl", "Dcotl", "TwoPlsf", "Multiverse"] {
        let program = source.replace("NAME", name);
        package.check_source(&format!("same_{name}"), &program, None);
        for (kind, from, to) in [
            ("scratch", "Wide::scratch", "Narrow::scratch"),
            ("segment", "<Wide as", "<Narrow as"),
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
