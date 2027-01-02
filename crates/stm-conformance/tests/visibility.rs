#![forbid(unsafe_code)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::SystemTime;

#[path = "visibility/catalog.rs"]
mod catalog;

#[path = "visibility/layout.rs"]
mod layout;

#[path = "visibility/rebase.rs"]
mod rebase;

#[path = "visibility/samples.rs"]
mod samples;

#[path = "visibility/typed_arena.rs"]
mod typed_arena;

#[path = "visibility/typed_pool.rs"]
mod typed_pool;

#[test]
fn canonical_spelling_matches_rustc_in_the_host_compiler() {
    stm::stm_module! {
        pub mod canonical {
            pub struct Café { coût: u32 }
            pub transaction relay(x: Café) -> Café { x }
        }
    }
    let source = "pub mod canonical {
        pub struct Cafe\u{301} { cou\u{302}t: u32 }
        pub transaction relay(x: Cafe\u{301}) -> Café { x }
    }";
    let module = stm_compiler::compile(source.parse().unwrap()).unwrap();
    assert_eq!(
        module.transactions[0].program.program_hash(),
        canonical::relay::PROGRAM_HASH
    );
}

struct Package(PathBuf);

impl Package {
    fn claim(parent: &Path, stamp: u128) -> io::Result<Self> {
        // Several tests can see the same timestamp. Only a successful
        // atomic creation gives this guard the right to clean up a path.
        for suffix in 0..=u8::MAX {
            let root = parent.join(format!("stm-visibility-{}-{stamp}-{suffix}", process::id()));
            match fs::create_dir(&root) {
                Ok(()) => return Ok(Self(root)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn new() -> Self {
        Self::features(&["macros", "explicit-layout"])
    }

    fn features(features: &[&str]) -> Self {
        let stamp = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let package = Self::claim(Path::new(env!("CARGO_TARGET_TMPDIR")), stamp).unwrap();
        package.configure(features);
        fs::create_dir_all(package.0.join("src/bin")).unwrap();
        fs::write(
            package.0.join("src/counter.rs"),
            include_str!("counter/mod.rs"),
        )
        .unwrap();
        package
    }

    fn configure(&self, features: &[&str]) {
        let stm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../stm");
        let manifest = format!(
            r#"[workspace]
[package]
name = "stm-visibility"
version = "0.0.0"
edition = "2024"
[dependencies]
renamed = {{ package = "effect-stm-core", path = {stm:?}, features = {features:?} }}
"#
        );
        fs::write(self.0.join("Cargo.toml"), manifest).unwrap();
    }

    fn with_host() -> Self {
        let package = Self::new();
        let host = Path::new(env!("CARGO_MANIFEST_DIR")).join("../stm-host");
        let path = package.0.join("Cargo.toml");
        let mut manifest = fs::read_to_string(&path).unwrap();
        manifest.push_str(&format!(
            "stm-host = {{ package = \"effect-stm-host\", path = {host:?} }}\n"
        ));
        fs::write(path, manifest).unwrap();
        package
    }

    fn check(&self, case: &str, extra: &str, expected: Option<(&str, &str)>) {
        let source = format!(
            r#"use ::renamed::{{Backend, Error, Policy, stm_module}};
include!("../counter.rs");
use counter::{{Context, Stm, add}};

#[allow(non_camel_case_types)]
pub struct u32;
impl ::core::ops::Add for u32 {{
    type Output = Self;
    fn add(self, _: Self) -> Self {{ panic!() }}
}}
impl u32 {{
    pub fn checked_add(_: Self, _: Self) -> Option<Self> {{ panic!() }}
}}
pub mod renamed {{}}
pub mod stm {{}}
pub mod core {{}}
pub trait Attempt {{}}
pub fn read() {{ panic!() }}

pub fn example<B: Backend>() -> Result<(), Error> {{
    let db = Stm::<B>::with_layout(counter::Layout::fixed::<::core::primitive::u32, 1>([10]))?;
    let mut cx = Context::<B, 1, 1>::new();
    let call = add::bind(&db, db.values().at(0)?, 7)?;
    {extra}
    let report = call.run(&mut cx, Policy::max_attempts(3)?);
    assert_eq!(report.result?, 17);
    let _ = cx.take_counters();
    assert_eq!(db.into_values(), [17]);
    Ok(())
}}

fn main() {{}}
"#
        );
        self.check_source(case, &source, expected);
    }

    fn check_source(&self, case: &str, source: &str, expected: Option<(&str, &str)>) {
        self.check_diagnostics(case, source, expected.as_slice());
    }

    fn check_diagnostics(&self, case: &str, source: &str, expected: &[(&str, &str)]) {
        fs::write(self.0.join(format!("src/bin/{case}.rs")), source).unwrap();
        let output = Command::new(env!("CARGO"))
            .current_dir(&self.0)
            .args([
                "check",
                "--offline",
                "--target-dir",
                "target",
                "--color",
                "never",
                "--message-format",
                "short",
                "--bin",
                case,
            ])
            .output()
            .unwrap();
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        if !expected.is_empty() {
            assert!(!output.status.success(), "{case} unexpectedly compiled");
            let errors: Vec<_> = diagnostics
                .lines()
                .filter(|line| line.contains("error[") || line.contains(": error:"))
                .collect();
            assert!(
                errors.len() == expected.len()
                    && errors
                        .iter()
                        .zip(expected)
                        .all(|(error, &(code, name))| error.contains(code) && error.contains(name)),
                "{case}: expected {expected:?}\n{diagnostics}"
            );
            println!("rejected {case} {}", errors[0]);
        } else {
            assert!(output.status.success(), "{case}\n{diagnostics}");
        }
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn simultaneous_packages_with_one_timestamp_only_clean_up_their_own_directories() {
    let sandbox = Package::new();
    let parent = &sandbox.0;
    let stamp = 123;
    let existing = Package::claim(parent, stamp).unwrap();
    let marker = existing.0.join("keep");
    fs::write(&marker, "original").unwrap();

    // Keep every guard alive until all workers have acquired their paths.
    let packages = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| Package::claim(parent, stamp).unwrap()))
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    let paths: std::collections::HashSet<_> = packages.iter().map(|p| p.0.clone()).collect();
    assert_eq!(paths.len(), packages.len());
    assert!(!paths.contains(&existing.0));
    assert!(paths.iter().all(|p| p.is_dir()));
    drop(packages);
    assert!(paths.iter().all(|p| !p.try_exists().unwrap()));
    assert_eq!(fs::read_to_string(&marker).unwrap(), "original");
    assert!(matches!(
        Package::claim(&parent.join("missing"), stamp),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    ));
}

#[test]
fn public_call_compiles_but_internal_state_and_live_borrows_are_protected() {
    let package = Package::new();
    package.check("public_api", "", None);
    for (case, method) in [
        ("fixed_slot", "tvar"),
        ("fixed_array", "array"),
        ("fixed_arena", "arena"),
    ] {
        package.check(
            case,
            &format!("let _ = db.{method}(0);"),
            Some(("E0599", method)),
        );
    }
    package.check("store", "let _ = &db.store;", Some(("E0616", "`store`")));
    package.check(
        "scratch",
        "let _ = &cx.scratch;",
        Some(("E0616", "`scratch`")),
    );
    package.check(
        "raw",
        "let _ = db.begin(&mut cx);",
        Some(("E0599", "`begin`")),
    );
    package.check(
        "slot",
        "let mut var = db.values().at(0)?; var.slot = 1;",
        Some(("E0616", "`slot`")),
    );
    package.check(
        "input",
        "let mut call = call; call._arg1 = 1;",
        Some(("E0616", "`_arg1`")),
    );
    package.check(
        "callback",
        "let _ = call.run(&mut cx, Policy::max_attempts(1)?, || 0);",
        Some(("E0061", "argument")),
    );
    package.check(
        "operator",
        "let _ = add::bind(&db, db.values().at(0)?, u32);",
        Some(("E0308", "type")),
    );
    package.check(
        "retry_loop",
        "let _ = add::Call::<B, 1>::run_inner::<false, 1, 1>;",
        Some(("E0624", "`run_inner`")),
    );
    package.check(
        "body",
        "let _ = call.body::<false>(
            &mut B::begin(&B::init([10]), &mut B::scratch::<1, 1>()).unwrap(),
            &mut Policy::max_attempts(1)?.start(),
        );",
        Some(("E0624", "`body`")),
    );
    package.check(
        "borrow",
        "let db = Stm::<B>::with_layout(counter::Layout::fixed::<::core::primitive::u32, 1>(db.into_values()))?;",
        Some(("E0505", "`db`")),
    );

    // Exercise the deepest valid program, including shared branch ends.
    // Module names can also occupy the type namespace of a const argument.
    let nested = format!(
        r#"#![no_implicit_prelude]
#![allow(non_snake_case)]
::renamed::stm_module! {{
    pub mod root {{
        pub layout SinglePool {{ nodes: Pool<1,u32,FreeList> }}
        pub layout PairPool {{ nodes: Pool<2,u32,FreeList> }}
        pub layout OneNode {{ nodes: Arena<1,u32> }}
        fn helper(n:u32) -> u32 {{ check(n < 3); n + 1 }}
        pub transaction N() -> u32 {{ helper(0) }}
        pub transaction R() -> u32 {{ 1 }}
        pub transaction W() -> u32 {{ 2 }}
        pub transaction u32() -> u32 {{ 3 }}
        fn pick(a:Array<2,u32>, i:u32) -> u32 {{ read(a[i]) }}
        pub transaction lookup(a:Array<2,u32>, i:u32) -> u32 {{ pick(a,i) }}
        pub transaction arena_value(a:Arena<2,u32>) -> u32 {{
            let p = node(a,0);
            write(a.root,p);
            check(same_ref(read(a.root),p));
            read(a[p])
        }}
        pub transaction pool_node(p:Pool<1,u32>) -> u32 {{
            let q=alloc(p);
            write(p.tail,q);
            write(p[q],5);
            let n=read(p[q]);
            write(p.tail,null(p));
            free(p,q);
            n
        }}
        pub transaction operators(n: u32) -> u32 {{
            check(!(n < 1));
            !n * 2 / 3 % 4 << 5 >> 6 & 7 ^ 8 | 9
        }}
        pub transaction deep(n: u32) -> u32 {{
            let c = n < 2;
            {}retry(); {}
            0
        }}
    }}
}}
fn main() {{}}
"#,
        "if c { ".repeat(253),
        " }".repeat(253),
    );
    package.check_source("names_and_depth", &nested, None);
    let choice = r#"#![no_implicit_prelude]
::renamed::stm_module! {
    pub mod jobs {
        pub shared { x:u32 = 0 }
        pub transaction ordinary()->u32 { read(x) }
        pub transaction choose()->u32 { or_else({ check(read(x)!=0); read(x) }, { 1 }) }
    }
}
fn test<B: ::renamed::Backend>() {
    let db = jobs::Stm::<B>::new().unwrap();
    let mut cx = jobs::Context::<B>::new();
    let policy = ::renamed::Policy::max_attempts(1).unwrap();
    let call = jobs::ordinary::bind(&db).unwrap();
    let _ = call.run(&mut cx, policy);
    let _ = call.run_metered(&mut cx, policy);
    let choice = jobs::choose::bind(&db).unwrap();
    // RUN_CHOICE
}
fn main() {}"#;
    package.check_source("ordinary_with_choice", choice, None);
    package.check_source(
        "unsupported_choice",
        &choice.replace("// RUN_CHOICE", "let _ = choice.run(&mut cx, policy);"),
        Some(("E0277", "BranchWrites")),
    );
    let waiting = r#"#![no_implicit_prelude]
::renamed::stm_module! {
    pub mod direct {
        pub transaction take(x:Var<u32>)->u32 { check(read(x)!=0); read(x) }
    }
}
::renamed::stm_module! {
    pub mod shared {
        pub struct Q { value:u32 }
        pub shared { x:u32 = 0 }
        pub transaction take()->u32 { check(read(x)!=0); read(x) }
    }
}
fn test<B: ::renamed::Backend,P: ::renamed::spi::WaitPort<1>>(p:P, other:P)
where for<'t> B::Tx<'t,1,1,1>: ::renamed::AttemptLog {
    let policy=::renamed::Policy::max_attempts(1).unwrap();
    let wait=::renamed::WaitPolicy::max_resubmissions(2);
    let db=direct::Stm::<B>::with_layout(direct::Layout::fixed([0u32])).unwrap().with_waiters::<1,_>(p);
    let mut cx=direct::Context::<B,1,1>::new();
    let call=direct::take::bind_wait(&db,db.values().at(0).unwrap()).unwrap();
    let _=call.poll(&mut cx,policy,wait);
    let store=shared::Stm::<B>::new().unwrap();
    let _=shared::take::bind::<_>(&store).unwrap();
    let _=shared::take::bind::<::renamed::containers::Static<B,1,1,0,1>>(&store).unwrap();
    let store=store.with_waiters::<1,_>(other);
    let mut shared_cx=shared::Context::<B,1,1>::new();
    let _=shared::take::bind::<_>(&store).unwrap().poll(&mut shared_cx,policy,wait);
}
fn main() {}"#;
    package.check_source("waiting", waiting, None);
    package.check_source(
        "waiting_bypass",
        &waiting
            .replace(
                "let call=direct::take::bind_wait",
                "let call=direct::take::bind",
            )
            .replace("let _=call.poll(&mut cx,policy,wait);", ""),
        Some(("E0308", "mismatched types")),
    );
    package.check_source(
        "waiting_registry",
        &waiting.replace("let _=call.poll", "let _=&db.watch; let _=call.poll"),
        Some(("E0616", "`watch`")),
    );
    for (name, body, expected) in [
        (
            "pool_api",
            "let _=root::pool_node::bind(&db,db.nodes())?;",
            None,
        ),
        (
            "pool_base",
            "let _=db.nodes().slot;",
            Some(("E0616", "`slot`")),
        ),
        (
            "pool_worker",
            "let _=db.nodes().worker;",
            Some(("E0616", "`worker`")),
        ),
        (
            "pool_owner",
            "let _=db.nodes().owner;",
            Some(("E0616", "`owner`")),
        ),
        (
            "pool_reservation",
            "let _=db.layout;",
            Some(("E0616", "`layout`")),
        ),
        (
            "pool_length",
            "let db=root::Stm::<B>::with_layout(root::PairPool::empty())?; let _=root::pool_node::bind(&db,db.nodes());",
            Some(("E0308", "expected `1`, found `2`")),
        ),
        (
            "pool_policy",
            "struct Other; fn layout<B: ::renamed::Backend,D: root::Build<B>>(_:D) {} layout::<B,_>(Other);",
            Some(("E0277", "Build")),
        ),
        (
            "pool_plain",
            "let _=root::Stm::<B>::with_layout(root::Layout::fixed([0;12]))?.pool_for_worker(0);",
            Some(("E0599", "pool_for_worker")),
        ),
    ] {
        let source = format!(
            "{nested}\nfn attempt<B: ::renamed::Backend>()->::core::result::Result<(),::renamed::Error>{{ let db=root::Stm::<B>::with_layout(root::SinglePool::empty())?; {body} ::core::result::Result::Ok(()) }}"
        );
        package.check_source(name, &source, expected);
    }
    for (name, body, code, reason) in [
        (
            "arena_length",
            "let _:root::TArena<'_,B,2,2>=arena.nodes();",
            "E0308",
            "expected `2`, found `1`",
        ),
        ("arena_base", "let _=arena.nodes().slot;", "E0616", "`slot`"),
        (
            "arena_owner",
            "let _=arena.nodes().owner;",
            "E0616",
            "`owner`",
        ),
        (
            "array_length",
            "let _ = root::lookup::bind(db, db.values().slice::<1>(0)?, 0);",
            "E0308",
            "expected `2`, found `1`",
        ),
        (
            "array_base",
            "let _ = db.values().slice::<2>(0)?.slot;",
            "E0616",
            "`slot`",
        ),
        (
            "array_owner",
            "let _ = db.values().slice::<2>(0)?.owner;",
            "E0616",
            "`owner`",
        ),
    ] {
        let source = format!(
            "{nested}\nfn attempt<B: ::renamed::Backend>(db:&root::Stm<B,2>,arena:&root::OneNodeStore<B>)->::core::result::Result<(),::renamed::Error>{{ {body} ::core::result::Result::Ok(()) }}"
        );
        package.check_source(name, &source, Some((code, reason)));
    }
    package.check_source(
        "loop_helper_limit",
        r#"::renamed::stm_module! {
    pub mod bad {
        fn helper() -> u32 {
            for i in 0..32 {
                let x = i;
                let y = x;
            }
            0
        }
        pub transaction f() -> u32 { helper() }
    }
}
fn main() {}"#,
        Some((":6:17:", "too many registers (limit 64) in iteration 32")),
    );

    for (case, signature, body, location, message) in [
        (
            "pool_reserved",
            "TPool()",
            "0",
            ":3:25:",
            "duplicate or reserved definition name",
        ),
        (
            "pool_node_forbidden",
            "f(a:Pool<3,u32>)",
            "let p=node(a,0); 0",
            ":4:24:",
            "expected arena argument",
        ),
        (
            "pool_invalid_length",
            "f(a:Pool<2147483648,u32>)",
            "0",
            ":3:34:",
            "expected pool length",
        ),
        (
            "pool_foreign_ref",
            "f(a:Pool<3,u32>,b:Pool<3,u32>)",
            "free(a,alloc(b)); 0",
            ":4:13:",
            "TypeMismatch",
        ),
        (
            "pool_internal",
            "f(a:Pool<3,u32>)",
            "read(a.head)",
            ":4:20:",
            "expected root or tail",
        ),
        (
            "pool_registers",
            "f(a:Pool<3,u32>)",
            "for i in 0..17 {let r=alloc(a);} 0",
            ":4:35:",
            "too many registers (limit 64) in iteration 17 for FreeList",
        ),
        (
            "pool_instructions",
            "f(a:Pool<3,u32>)",
            "let q=null(a); for i in 0..32 { free(a,q); } 0",
            ":4:45:",
            "too many instructions (limit 256) in iteration 32 for FreeList",
        ),
        (
            "arena_reserved",
            "TArena()",
            "0",
            ":3:25:",
            "duplicate or reserved definition name",
        ),
        (
            "arena_shape_invalid",
            "f(a:Arena<3,bool>)",
            "0",
            ":3:29:",
            "expected u32, f32, f64 or a DSL struct or enum",
        ),
        (
            "float_overflow",
            "f()",
            "-1e500f64",
            ":4:14:",
            "expected a finite decimal literal with suffix f32 or f64",
        ),
        (
            "arena_foreign_ref",
            "f(a:Arena<3,u32>,b:Arena<3,u32>)",
            "write(a.root,null(b)); 0",
            ":4:13:",
            "TypeMismatch",
        ),
        (
            "arena_integer",
            "f(a:Arena<3,u32>)",
            "read(a[0])",
            ":4:19:",
            "TypeMismatch",
        ),
        (
            "arena_bad_link",
            "f(a:Arena<3,u32>)",
            "read(a[node(a,0)].next)",
            ":4:30:",
            "unexpected argument",
        ),
        (
            "loop_bound",
            "f()",
            "for i in 0..33 {} 0",
            ":4:25:",
            "expected loop bound in 1..=32",
        ),
        (
            "loop_nested",
            "f()",
            "for i in 0..1 { for j in 0..1 {} } 0",
            ":4:29:",
            "nested loops are not supported",
        ),
        (
            "retained_loop_bound",
            "f()",
            "let mut x=0; for i in 0..32769 {x=x+1;} x",
            ":4:38:",
            "expected loop bound in 1..=32768",
        ),
        (
            "retained_loop_dynamic_bound",
            "f(n:u32)",
            "let mut x=0; for i in 0..bounded(n,0) {x=x+1;} x",
            ":4:48:",
            "expected loop bound in 1..=32768",
        ),
        (
            "retained_loop_external_call",
            "f()",
            "let mut x=0; for i in 0..33 {x=external(x);} x",
            ":4:44:",
            "unknown DSL function",
        ),
        (
            "loop_instructions",
            "f(a:Var<u32>)",
            "for i in 0..32 { write(a,i);write(a,i);write(a,i);write(a,i);write(a,i);write(a,i);write(a,i);write(a,i);write(a,i); } 0",
            ":4:74:",
            "too many instructions (limit 256) in iteration 29",
        ),
        (
            "reserved_array",
            "TArray()",
            "0",
            ":3:25:",
            "duplicate or reserved definition name",
        ),
        (
            "array_zero",
            "f(a:Array<0,u32>)",
            "0",
            ":3:35:",
            "expected positive u32 array length",
        ),
        (
            "array_index",
            "f(a:Array<2,u32>)",
            "read(a[1 < 2])",
            ":4:19:",
            "TypeMismatch",
        ),
        (
            "array_escape",
            "f(a:Array<2,u32>)",
            "a[0]",
            ":4:13:",
            "cannot be used as a scalar",
        ),
    ] {
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod bad {{
        pub transaction {signature} -> u32 {{
            {body}
        }}
    }}
}}
fn main() {{}}
"#
        );
        package.check_source(case, &source, Some((location, message)));
    }

    package.check_source(
        "private_helper",
        &nested.replace("fn main() {}", "fn main() { let _ = root::helper(1); }"),
        Some(("E0425", "helper")),
    );

    let too_many_negations = "!".repeat(65) + "n";
    let loop_negations = format!("for i in 0..1 {{ return {too_many_negations}; }}");
    for (case, body, location, message) in [
        (
            "loop_unary_limit",
            loop_negations.as_str(),
            ":4:100:",
            "too many unary operators (limit 64) in iteration 1",
        ),
        ("unknown", "mystery", ":4:13:", "unknown DSL name"),
        (
            "type_mismatch",
            "if n { retry(); } 1",
            ":4:13:",
            "TypeMismatch",
        ),
        (
            "unary_limit",
            too_many_negations.as_str(),
            ":4:77:",
            "too many unary operators",
        ),
        ("chained", "n < 1 == 2", ":4:19:", "chained comparison"),
        ("bool_shift", "n << (n < 1)", ":4:15:", "TypeMismatch"),
        ("missing_exit", "let x = n;", ":5:9:", "MissingExit"),
        (
            "method",
            "n.clone()",
            ":4:14:",
            "expected end of transaction",
        ),
        ("macro", "println!()", ":4:13:", "unknown DSL name"),
        (
            "external",
            "std::process::id()",
            ":4:13:",
            "unknown DSL value type",
        ),
    ] {
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod bad {{
        pub transaction f(n: u32) -> u32 {{
            {body}
        }}
    }}
}}
fn main() {{}}
"#
        );
        package.check_source(case, &source, Some((location, message)));
    }
}

#[test]
fn first_pool_limit_is_reported_during_lowering() {
    let package = Package::new();
    for (name, body, offender, diagnostic) in [
        (
            "pool_mixed_registers",
            "for i in 0..32 { let q=alloc(p); let a=i; let b=i; } 0",
            "let a=",
            "too many registers (limit 64) in iteration 11 for FreeList",
        ),
        (
            "pool_alloc_registers",
            "for i in 0..32 {let a=alloc(p);let b=alloc(p);let c=alloc(p);} 0",
            "alloc(p);let c=",
            "too many registers (limit 64) in iteration 6 for FreeList",
        ),
        (
            "pool_early_branch",
            "if 1==1 { for i in 0..32 { let q=alloc(p); let a=i; let b=i; } } 0",
            "alloc(p)",
            "too many registers (limit 64) in iteration 11 for FreeList",
        ),
        (
            "pool_early_instructions",
            "let q=null(p); for i in 0..32 { free(p,q); write(x,1); write(x,2); write(x,3); write(x,4); write(x,5); write(x,6); write(x,7); write(x,8); } 0",
            "write(x,8)",
            "too many instructions (limit 256) in iteration 16 for FreeList",
        ),
        (
            "pool_inlined_slots",
            "for i in 0..32 { helper(p); } 0",
            "helper(p)",
            "too many registers (limit 64) in iteration 7 for FreeList",
        ),
    ] {
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod bad {{
        fn helper(p:Pool<32,u32>) -> u32 {{
            let q=alloc(p); let a=read(p[q]); write(p.root,q); 0
        }}
        pub transaction f(p:Pool<32,u32>,x:Var<u32>) -> u32 {{
            {body}
        }}
    }}
}}
fn main() {{}}"#
        );
        let location = format!(":7:{}:", 13 + body.find(offender).unwrap());
        package.check_source(name, &source, Some((&location, diagnostic)));
    }
    package.check_source(
        "pool_entry_plus_loop",
        r#"::renamed::stm_module! {
    pub mod bad {
        fn helper(p:Pool<32,u32>) -> u32 {
            for i in 0..16 {
                let x=alloc(p);
            }
            0
        }
        pub transaction f(p:Pool<32,u32>) -> u32 { helper(p) }
    }
}
fn main() {}"#,
        Some((
            ":5:23:",
            "too many registers (limit 64) in iteration 16 for FreeList",
        )),
    );
}

#[test]
fn isolated_pool_policies_and_diagnostic_locations() {
    let package = Package::new();
    let path = package.0.join("Cargo.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    let source = r#"#![no_implicit_prelude]
::renamed::stm_module! {
    pub mod m {
        pub layout Data { nodes: Pool<33,u32,POLICY> }
        pub transaction tx(p:Pool<33,u32>) -> u32 {
            let q=alloc(p);
            free(p,q);
            1
        }
    }
}
fn run<B: ::renamed::Backend>() -> ::core::result::Result<(),::renamed::Error> {
    let db=m::Stm::<B>::with_layout(m::Data::empty())?;
    let call=m::tx::bind(&db,db.nodes())?;
    let policy=::renamed::Policy::max_attempts(1)?.with_instruction_budget(m::tx::K);
    call.run(&mut m::Context::<B,16,16>::new(),policy).result?;
    ::core::result::Result::Ok(())
}
fn main() {}"#;
    let large = r#"::renamed::stm_module! {
    pub mod m {
        pub transaction large(p:Pool<2147483647,u32>) -> u32 {
            let q=alloc(p);
            0
        }
    }
}
fn main() {}"#;
    let unused = r#"::renamed::stm_module! {
    pub mod m {
        fn unused(p:Pool<2147483647,u32>) -> u32 {
            let q=alloc(p);
            0
        }
        pub transaction f(x:Var<u32>) -> u32 { read(x) }
    }
}
fn main() {}"#;
    let limit = (":4:19:", "too many instructions (limit 256) for Bitmap");
    let many_lists = large.replace("pub mod m", "#[worker_lists(2147483647)] pub mod m");
    let scan_limit = (
        ":4:19:",
        "too many instructions (limit 256) for WorkerFreeList(2147483647)",
    );
    for (feature, selected, disabled) in [
        ("free-list", "FreeList", "Bitmap"),
        ("hierarchical-bitmap", "HierarchicalBitmap", "FreeList"),
        ("bitmap", "Bitmap", "WorkerFreeList<4>"),
        (
            "worker-free-list",
            "WorkerFreeList<4>",
            "HierarchicalBitmap",
        ),
    ] {
        package.configure(&["macros", "explicit-layout", feature]);
        package.check_source("selected", &source.replace("POLICY", selected), None);
        package.check_source(
            "disabled",
            &source.replace("POLICY", disabled),
            Some(("E0599", "run")),
        );
        let expected = (feature == "bitmap").then_some(limit);
        package.check_source("large", large, expected);
        package.check_source("unused", unused, expected);
        package.check_source(
            "many_lists",
            &many_lists,
            if feature == "worker-free-list" {
                Some(scan_limit)
            } else {
                expected
            },
        );
        if feature == "worker-free-list" {
            let fixed = source.replace("pub mod m", "#[worker_lists(3)] pub mod m");
            package.check_source(
                "three_lists",
                &fixed.replace("POLICY", "WorkerFreeList<3>"),
                None,
            );
            package.check_source(
                "wrong_split",
                &fixed.replace("POLICY", selected),
                Some((":4:", "worker list count must match")),
            );
        }
    }
    fs::write(&path, &manifest).unwrap();
    package.check_source("unused_all", unused, Some(limit));
    for (count, location, message) in [
        (0, ":2:20:", "expected worker list count in 1..=2147483647"),
        (65, ":3:21:", "expected 1..=64 lists for WorkerFreeList(65)"),
        (
            61,
            ":4:19:",
            "too many registers (limit 64) for WorkerFreeList(61)",
        ),
    ] {
        let fixture = unused
            .replace("pub mod m", &format!("#[worker_lists({count})] pub mod m"))
            .replace("2147483647", "64");
        package.check_source("worker_unused", &fixture, Some((location, message)));
    }
    // With multiple specializations there is no unqualified bound.
    package.check_source(
        "ambiguous",
        &source.replace("POLICY", "Bitmap"),
        Some(("E0425", "K")),
    );
}

#[test]
fn worker_only_build_runs_an_explicit_non_power_of_two_split() {
    let package = Package::features(&["macros", "explicit-layout", "worker-free-list"]);
    let path = package.0.join("Cargo.toml");
    let spi = Path::new(env!("CARGO_MANIFEST_DIR")).join("../stm-spi");
    let mut manifest = fs::read_to_string(&path).unwrap();
    manifest.push_str(&format!(
        "stm-spi = {{ package = \"effect-stm-spi\", path = {spi:?} }}\n"
    ));
    fs::write(&path, manifest).unwrap();

    fs::write(package.0.join("src/probe.rs"), include_str!("probe/mod.rs")).unwrap();
    // Exercise the shared transactions under a different specialization.
    let mut source = include_str!("../../stm-workloads/src/words.rs").replacen(
        "stm::stm_module! {",
        "renamed::stm_module! { #[worker_lists(3)]",
        1,
    );
    let dsl = syn::parse_str::<syn::Macro>(&source).unwrap();
    let module =
        stm_compiler::compile_for(dsl.tokens, stm_ir::PoolPolicy::WorkerFreeList(3)).unwrap();
    let hash = module.transactions[0].program.program_hash();
    source.push_str(&format!("const HASH: u64 = {hash};\n"));
    source.push_str(
        r#"
#[path = "../probe.rs"]
mod probe;
fn main() {
    use renamed::{Policy, WorkerFreeList};
    use probe::{Probe, Event, TRACE};
    use words::{Stm, Context, change31};
    type M = WorkerFreeList<3>;
    assert_eq!(change31::Bounds::<M>::PROGRAM_HASH, HASH);
    let db = Stm::<Probe>::with_layout(words::Pool31Workers::empty()).unwrap();
    let mut cx = Context::<Probe,32,16>::new();
    TRACE.set(Some(Vec::new()));
    let mut change = |worker, insert| {
        let p = db.pool_for_worker(worker);
        let call = change31::bind(&db,p,insert).unwrap();
        assert_eq!(call.run(&mut cx,Policy::max_attempts(1).unwrap()).result,Ok(insert));
    };
    // Worker 2^32 prefers list 1, despite its zero low word. usize::MAX
    // prefers list 0 on both 32-bit and 64-bit targets.
    change(1usize.checked_shl(32).unwrap_or(1), 1);
    change(usize::MAX, 1);
    // Consume nodes 3,6,...,30, wrap and take 4 from list 0. Return 4
    // and 30 from workers that do not prefer the nodes' original lists.
    for _ in 0..11 { change(2, 1); }
    change(1,0);
    change(0,0);
    // Every request commits in one attempt. Replay the trusted backend's
    // writes for the touched nodes and all three free-list heads.
    let mut cells = [0; 98];
    let events = TRACE.take().unwrap();
    assert_eq!(events.iter().filter(|e| **e == Event::Commit).count(), 15);
    assert!(!events.contains(&Event::Abort));
    for event in events {
        if let Event::Write(i, value) = event { cells[i] = value; }
    }
    assert_eq!(cells[0], 32+27);
    assert_eq!(&cells[95..], &[4,5,30]);
    let node = |n: usize| &cells[2+(n-1)*3..2+n*3];
    assert_eq!(node(1), &[3,0,32+2]);
    assert_eq!(node(2), &[3,0,0]);
    assert_eq!(node(4), &[2,0,7]);
    assert_eq!(node(30), &[2,0,0]);
}
"#,
    );
    fs::write(package.0.join("src/bin/three.rs"), source).unwrap();
    let out = Command::new(env!("CARGO"))
        .current_dir(&package.0)
        .args([
            "run",
            "--offline",
            "--target-dir",
            "target",
            "--bin",
            "three",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn typed_values_are_nominal_and_independent_of_the_callers_prelude() {
    let package = Package::new();
    let source = r#"#![no_implicit_prelude]
pub struct Packet;
pub struct bool;
pub struct u32;
pub struct Copy;
pub struct Clone;
pub mod core {}
::renamed::stm_module! {
    pub mod m {
        pub transaction echo(p: Packet) -> Packet {
            Packet { flag: !p.flag, n: p.n + 1 }
        }
        pub struct Packet { n: u32, flag: bool }
        pub struct Twin { n: u32, flag: bool }
    }
}
fn run<B: ::renamed::Backend>() -> ::core::result::Result<(), ::renamed::Error> {
    let db = m::Stm::<B>::with_layout(m::Layout::fixed::<::core::primitive::u32,1>([0]))?;
    let p = m::Packet { n: 1, flag: true };
    let bound = m::echo::bind(&db, p)?;
    let _: ::renamed::Report<m::Packet> = bound.run(&mut m::Context::<B,0,0>::new(), ::renamed::Policy::max_attempts(1)?);
    let _ = m::echo::bind(&db, p)?;
    ::core::result::Result::Ok(())
}
fn main() {}"#;
    package.check_source("typed_public", source, None);
    package.check_source(
        "dollar_crate_field",
        r#"macro_rules! make {
    () => {
        ::renamed::stm_module! {
            pub mod m {
                pub struct X { $crate: u32 }
                pub transaction t(x: u32) -> u32 { x }
            }
        }
    }
}
make!();
fn main() {}"#,
        Some((":5:", "unsupported identifier")),
    );
    package.check_source(
        "wrong_declaration",
        &source.replace(
            "let bound = m::echo::bind(&db, p)",
            "let bound = m::echo::bind(&db, m::Twin { n: 1, flag: true })",
        ),
        Some(("E0308", "Packet")),
    );
}

#[test]
fn typed_limits_apply_to_expanded_copies_and_helper_results() {
    let package = Package::new();
    let names = |prefix: &str, ty: &str, n: usize| {
        (0..n)
            .map(|i| format!("{prefix}{i}:{ty},"))
            .collect::<String>()
    };
    // Three copies, then an inline call, its return, and the outer return.
    // The call reserves the full width even though the helper returns its input.
    for (case, width, handles, extra, writes, expected) in [
        ("below", 15, 31, 3, 204, None),
        ("equal", 16, 32, 0, 205, None),
        ("width", 17, 32, 0, 0, Some((":3:", "width exceeds 16"))),
        (
            "handles",
            16,
            33,
            0,
            0,
            Some((":5:", "too many cell arguments")),
        ),
        (
            "registers",
            16,
            32,
            1,
            0,
            Some((":9:", "too many registers")),
        ),
        (
            "instructions",
            16,
            32,
            0,
            206,
            Some((":9:", "too many instructions")),
        ),
    ] {
        let fields = names("f", "u32", width);
        let vars = names("v", "Var<u32>", handles);
        let locals = (0..extra)
            .map(|i| format!("let t{i} = false;"))
            .collect::<String>();
        let body = "write(v0,c.f0);".repeat(writes);
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod m {{
        pub struct Packet {{ {fields} }}
        fn pass(p: Packet) -> Packet {{ p }}
        pub transaction tx(x: Packet, {vars}) -> Packet {{
            let a = x; let b = a; let c = b;
            {locals}
            {body}
            pass(c)
        }}
    }}
}}"#
        );
        if expected.is_none() {
            let dsl = syn::parse_str::<syn::Macro>(&source).unwrap();
            let m = stm_compiler::compile(dsl.tokens).unwrap();
            let p = &m.transactions[0].program;
            assert_eq!(p.registers().len(), width * 4 + extra);
            assert_eq!(p.expanded_len(), width * 3 + extra + writes + 3);
            assert_eq!(p.longest_path(), p.expanded_len());
            assert_eq!(p.effects().write_bound(), 1);
        }
        package.check_source(case, &(source + "\nfn main() {}"), expected);
    }
}

#[test]
fn enum_names_and_result_paths_are_hygienic() {
    let package = Package::new();
    let source = r#"#![no_implicit_prelude]
pub struct Result;
pub struct Ok;
pub struct Err;
pub struct u32;
pub struct bool;
pub mod core {}
::renamed::stm_module! {
    pub mod m {
        pub enum Result { Ok { value: u32 }, Err }
        pub enum Twin { Ok { value: u32 }, Err }
        fn exit(x: Result) -> Result {
            match x {
                Result::Err => { return Result::Err; },
                Result::Ok { value: n } => { return Result::Ok { value: n }; },
            }
        }
        pub transaction echo(p: Result) -> Result { exit(p) }
        pub transaction replace(a: Arena<1, Result>, v: Result) -> Result {
            let first = node(a, 0);
            write(a[first], v);
            read(a[first])
        }
    }
}
::renamed::stm_module! {
    pub mod inbox {
        pub enum Message { Empty, Count { n: u64 } }
        pub store { queue: List<Message>, pool: Pool<2, ContainerNode> }
        pub transaction take() -> u64 {
            match queue.pop_front() {
                Message::Empty => { 0u64 }
                Message::Count { n } => { n }
            }
        }
    }
}
fn run<B: ::renamed::Backend>() -> ::core::result::Result<(), ::renamed::Error> {
    let db = m::Stm::<B>::with_layout(m::Layout::fixed::<::core::primitive::u32,1>([0]))?;
    let p = m::Result::Ok { value: 1 };
    let bound = m::echo::bind(&db, p)?;
    let _: ::renamed::Report<m::Result> = bound.run(
        &mut m::Context::<B,0,0>::new(), ::renamed::Policy::max_attempts(1)?
    );
    let _ = m::echo::bind(&db, p)?;
    ::core::result::Result::Ok(())
}
fn main() {}"#;
    package.check_source("enum_public", source, None);
    package.check_source(
        "enum_nominal",
        &source.replace(
            "let bound = m::echo::bind(&db, p)",
            "let bound = m::echo::bind(&db, m::Twin::Err)",
        ),
        Some(("E0308", "Result")),
    );
    for (case, arms, location, reason) in [
        (
            "enum_missing",
            "Choice::Empty => { 0 },",
            ":7:",
            "non-exhaustive match",
        ),
        (
            "enum_duplicate",
            "Choice::Empty => { 0 }, Choice::Empty => { 1 },",
            ":6:",
            "duplicate match arm",
        ),
        (
            "enum_missing_field",
            "Choice::Empty => { 0 }, Choice::Data {} => { 1 },",
            ":6:",
            "missing pattern field",
        ),
        (
            "enum_mismatch",
            "Choice::Empty => { 0 }, Choice::Data { n } => { true },",
            ":6:",
            "match arm type mismatch",
        ),
        (
            "enum_ref_escape",
            "Choice::Empty => { null(a) }, Choice::Data { n } => { node(a,n) },",
            ":5:",
            "TypeMismatch",
        ),
    ] {
        let input = format!(
            r#"::renamed::stm_module! {{
    pub mod bad {{
        pub enum Choice {{ Empty, Data {{ n: u32 }} }}
        pub transaction invalid(x: Choice, a: Arena<1,u32>) -> u32 {{
            match x {{
                {arms}
            }}
        }}
    }}
}}
fn main() {{}}"#
        );
        package.check_source(case, &input, Some((location, reason)));
    }
}

#[test]
fn enum_limits_include_arm_bodies_and_the_entire_join_result() {
    let package = Package::new();
    for (case, variants, width, extra, writes, error) in [
        ("enum_below", 15, 15, 3, 232, None),
        ("enum_equal", 16, 16, 0, 235, None),
        ("enum_variants", 17, 16, 0, 0, Some((":3:", "16"))),
        ("enum_payload", 16, 17, 0, 0, Some((":3:", "16"))),
        (
            "enum_registers",
            16,
            16,
            1,
            0,
            Some((":7:", "too many registers")),
        ),
        (
            "enum_instructions",
            16,
            16,
            0,
            236,
            Some((":7:", "too many instructions")),
        ),
    ] {
        let fields = (0..width - 1)
            .map(|i| format!("f{i}:u32,"))
            .collect::<String>();
        let bindings = (0..width - 1).map(|i| format!("f{i},")).collect::<String>();
        let tags = (1..variants).map(|i| format!("V{i},")).collect::<String>();
        let arms = (1..variants)
            .map(|i| format!("Choice::V{i} => {{ a }},"))
            .collect::<String>();
        let locals = (0..extra)
            .map(|i| format!("let t{i} = false;"))
            .collect::<String>();
        let updates = "write(dst,f0);".repeat(writes);
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod m {{
        pub enum Choice {{ Data {{ {fields} }}, {tags} }}
        pub transaction choose(x: Choice, dst: Var<u32>) -> Choice {{
            let a = x; let b = a; let c = b;
            {locals}
            match c {{ Choice::Data {{ {bindings} }} => {{ {updates} x }}, {arms} }}
        }}
    }}
}}"#
        );
        if error.is_none() {
            let dsl = syn::parse_str::<syn::Macro>(&source).unwrap();
            let module = stm_compiler::compile(dsl.tokens).unwrap();
            let p = &module.transactions[0].program;
            // Three copies, a match, one yield per arm, and a return.
            assert_eq!(p.expanded_len(), 5 + extra + writes + variants);
            assert_eq!(p.longest_path(), 6 + extra + writes);
            assert_eq!(p.registers().len(), 4 * width + extra);
            assert_eq!(
                (p.effects().read_bound(), p.effects().write_bound()),
                (0, 1)
            );
        }
        package.check_source(case, &(source + "\nfn main() {}"), error);
    }
}

#[test]
fn wide_integers_use_primitive_types_and_checked_conversions() {
    let package = Package::new();
    let source = r#"#![no_implicit_prelude]
pub struct u32;
pub struct i32;
pub struct i64;
pub struct u64;
pub struct Arithmetic;
pub trait TryFrom<T> {}
pub mod core {}
::renamed::stm_module! {
    pub mod wide {
        fn cast(a: i32) -> i64 { cast::<i64>(a) }
        pub transaction calculate(a: i32, b: u64) -> i64 {
            if a == -2147483648i32 { return -9223372036854775808i64; }
            cast(a) + cast::<i64>(b >> 1)
        }
    }
}
fn run<B: ::renamed::Backend>() -> ::core::result::Result<(), ::renamed::Error> {
    let db = wide::Stm::<B>::with_layout(wide::Layout::fixed::<::core::primitive::u32,1>([0]))?;
    let bound = wide::calculate::bind(&db, -1i32, 0xffff_ffff_ffff_ffffu64)?;
    let _: ::renamed::Report<::core::primitive::i64> =
        bound.run(&mut wide::Context::<B,0,0>::new(), ::renamed::Policy::max_attempts(1)?);
    ::core::result::Result::Ok(())
}
fn main() {}"#;
    package.check_source("wide_public", source, None);
    package.check_source(
        "unsigned_input",
        &source.replace("-1i32,", "1u32,"),
        Some(("E0308", "i32")),
    );
    for (case, expr, diagnostic) in [
        (
            "signed_below_min",
            "-9223372036854775809i64",
            "signed integer literal",
        ),
        (
            "positive_min_magnitude",
            "9223372036854775808i64",
            "integer literal",
        ),
        (
            "unsigned_too_large",
            "18446744073709551616u64",
            "integer literal",
        ),
        ("unsigned_negation", "-b", "signed integer operand"),
        ("wide_shift", "cast::<i64>(b >> 63u64)", "TypeMismatch"),
        ("signed_shift", "cast::<i64>(b << 1i32)", "TypeMismatch"),
        ("implicit_cast", "cast(a) + 1", "TypeMismatch"),
        ("bool_operand", "cast::<i64>(false)", "integer cast operand"),
        ("bool_target", "cast::<bool>(a)", "integer cast target"),
    ] {
        let input = source.replace("-9223372036854775808i64", expr);
        package.check_source(case, &input, Some((":13:", diagnostic)));
    }
}

#[test]
fn a_64_bit_integer_uses_one_value_slot_and_one_register_per_cast() {
    let package = Package::new();
    for (case, count, casts, writes, expected) in [
        ("wide_below", 15, 63, 191, None),
        ("wide_equal", 16, 64, 191, None),
        (
            "wide_args",
            17,
            64,
            191,
            Some((":3:", "too many scalar arguments")),
        ),
        (
            "wide_regs",
            16,
            65,
            191,
            Some((":5:", "too many registers")),
        ),
        (
            "wide_code",
            16,
            64,
            192,
            Some((":5:", "too many instructions")),
        ),
    ] {
        let args = (0..count)
            .map(|i| format!("a{i}: u64,"))
            .collect::<String>();
        let changes = "write(dst, 0);".repeat(writes);
        let nested = "cast::<u64>(".repeat(casts) + "a0" + &")".repeat(casts);
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod wide {{
        pub transaction echo(dst: Var<u32>, {args}) -> u64 {{
            {changes}
            {nested}
        }}
    }}
}}"#
        );
        if expected.is_none() {
            let dsl = syn::parse_str::<syn::Macro>(&source).unwrap();
            let m = stm_compiler::compile(dsl.tokens).unwrap();
            let p = &m.transactions[0].program;
            assert_eq!(p.registers().len(), casts);
            assert_eq!(p.expanded_len(), writes + casts + 1);
            assert_eq!(p.longest_path(), p.expanded_len());
        }
        package.check_source(case, &(source + "\nfn main() {}"), expected);
    }
}

#[test]
fn a_downstream_crate_must_opt_into_physical_declarations() {
    const SHARED: &str = r#"
        ::renamed::stm_module! {
            pub mod bank {
                pub shared { accounts:[u32;2]=[10,20] }
                pub transaction deposit(i:u32)->u32 {
                    write(accounts[i],read(accounts[i])+1);
                    read(accounts[i])
                }
            }
        }
        fn example<B: ::renamed::Backend>() {
            let db=bank::Stm::<B>::new().unwrap();
            let mut cx=bank::Context::<B>::new();
            let call=bank::deposit::bind(&db,0).unwrap();
            let _report=call.run(&mut cx,::renamed::Policy::max_attempts(1).unwrap());
            let _values=db.into_values().accounts;
        }
    "#;
    let both = Package::new();
    let old = [
        "pub layout Typed { rows: Fixed<2,u32> } pub transaction get(i:u32)->u32 { i }",
        "pub store { value:Var<u32> } pub transaction get()->u32 { read(value) }",
        "pub transaction get(x:Var<u32>)->u32 { read(x) }",
    ];
    for features in [&["macros"][..], &["macros", "free-list", "indexed"][..]] {
        let standard = Package::features(features);
        standard.check_source(
            "default_api",
            &format!("#![no_implicit_prelude] {SHARED} fn main(){{}}"),
            None,
        );
        standard.check_source(
            "unconditional_exit",
            r#"
            #![deny(warnings)]
            ::renamed::stm_module! {
                pub mod guard {
                    pub shared { flag:u32=0 }
                    fn fail()->u32 { abort(4); }
                    fn wait()->u32 { retry(); }
                    pub transaction update()->u32 { write(flag,fail()); read(flag) }
                    pub transaction poll()->u32 { wait() }
                }
            }
            fn main() {}
        "#,
            None,
        );
        for (i, decl) in old.iter().enumerate() {
            let source = format!("::renamed::stm_module!{{pub mod low {{ {decl} }} }}");
            standard.check_source(
                &format!("old{i}"),
                &format!("{source} fn main(){{}}"),
                Some(("pub shared", "explicit-layout")),
            );
            both.check_source(
                &format!("both{i}"),
                &format!("{source} {SHARED} fn main(){{}}"),
                None,
            );
        }
        for (i, (extra, code, item)) in [
            ("let _=bank::Layout::fixed([1,2]);", "E0433", "Layout"),
            (
                "let _=bank::Stm::<B>::with_layout(());",
                "E0599",
                "with_layout",
            ),
            ("let _=db.accounts();", "E0599", "accounts"),
            ("let _=&db.0;", "E0616", "private"),
            ("let _=db.begin();", "E0599", "begin"),
        ]
        .iter()
        .enumerate()
        {
            let probe = SHARED.replace("let mut cx=", &format!("{extra} let mut cx="));
            standard.check_source(
                &format!("raw{i}"),
                &format!("{probe} fn main(){{}}"),
                Some((code, item)),
            );
        }
        standard.check_source(
            "no_pool_alias",
            "use renamed::SegmentedPool; fn main() {}",
            Some(("E0432", "SegmentedPool")),
        );
        let required = SHARED.replace("=[10,20]", "");
        standard.check_source(
            "incomplete",
            &format!("{required} fn main(){{}}"),
            Some(("E0599", "new")),
        );
        standard.check_source(
            "missing_default",
            &format!(
                "{} fn main(){{}}",
                required.replace(
                    "bank::Stm::<B>::new()",
                    "bank::Stm::<B>::with_initial(bank::Initial::default())"
                )
            ),
            Some(("E0599", "default")),
        );
    }
}
