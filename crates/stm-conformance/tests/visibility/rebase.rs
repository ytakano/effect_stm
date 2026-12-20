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
