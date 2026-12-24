use stm_compiler::{compile, generated_source};

fn expand(source: &str) -> String {
    let module = compile(format!("pub mod m {{ {source} }}").parse().unwrap()).unwrap();
    generated_source(&module).to_string().replace(' ', "")
}

#[test]
fn mixed_signatures_use_the_largest_eligible_read_and_write_bounds() {
    let rust = expand(
        "pub struct Pair { left:u64, right:u32 }
         pub transaction get(a:Array<4,Pair>, i:u32)->Pair { read(a[i]) }
         pub transaction arena(a:Arena<4,u32>)->u32 { read(a[node(a,0)]) }
         pub transaction set(x:Var<u64>, n:u64)->bool { write(x,n); true }",
    );
    assert!(rust.contains("typeContext=super::Context<B,3usize,2usize>"));
    assert!(rust.contains("fnkey_count(&self)->primitive::usize{N}"));
    assert!(rust.contains("T0(super::get::Packet"));
    assert!(rust.contains("T2(super::set::Packet"));
    assert!(rust.contains("T0(super::Pair),T2(primitive::bool)"));
    assert_eq!(rust.matches("dispatch::BoundCall").count(), 2);
    assert_eq!(rust.matches("dispatch::AsyncCall").count(), 2);
    assert!(rust.contains("T0(super::get::OwnedPacket)"));
    assert!(rust.contains("T2(super::set::OwnedPacket)"));
    assert!(!rust.contains("super::arena::OwnedPacket"));
    assert!(!rust.contains("super::arena::Packet"));
    let pool = expand("pub transaction allocate(p:Pool<8,u32>)->u32 { let q=alloc(p); 1 }");
    assert!(!pool.contains("dispatch::"));
}

#[test]
fn read_only_modules_reserve_only_the_minimum_lane_count() {
    let rust = expand("pub transaction get(a:Array<32768,u32>,i:u32)->u32 { read(a[i]) }");
    assert!(rust.contains("fnkey_count(&self)->primitive::usize{1}"));
    assert!(rust.contains("WRITE_BOUND,&[]"));
}

#[test]
fn key_candidates_include_retained_writes_and_allow_for_aliases() {
    let rust = expand(
        "pub transaction update(a:Var<u32>,b:Var<u32>,c:Var<u32>,d:Var<u32>,xs:Array<8,u32>)->u32 {
             write(a,0);
             let mut n=0;
             for i in 0..33 {
                 write(b,i);
                 write(c,n);
                 n=n+1;
             }
             write(d,n);
             write(b,n);
             write(xs[0],n);
             n
         }
         pub transaction indirect(xs:Array<8,u32>,i:u32)->u32 { write(xs[i],i); i }
         pub transaction lookup(a:Var<u32>)->u32 { read(a) }",
    );
    assert!(rust.contains("WRITE_BOUND,&[self._arg1,self._arg3,self._arg2,self._arg0]"));
    assert_eq!(rust.matches("WRITE_BOUND,&[]").count(), 1);
    assert!(rust.contains("WRITE_BOUND,&[self._arg0]"));
}

#[test]
fn encoded_values_contribute_the_base_slot_of_vars_only() {
    let rust = expand(
        "pub struct Pair { left:u64, right:u32 }
         pub transaction set(a:Var<Pair>, xs:Array<4,Pair>, b:Var<bool>, n:Pair, i:u32)->Pair {
             write(a,n);
             write(xs[i],n);
             write(b,true);
             n
         }",
    );
    assert!(rust.contains("WRITE_BOUND,&[self._arg2,self._arg0]"));
}

#[test]
fn array_only_writes_use_base_slots_even_in_nested_loops() {
    let rust = expand(
        "pub transaction update(a:Array<8,u32>,b:Array<8,u32>,c:Array<8,u64>,i:u32)->u32 {
             write(c[i],1u64);
             let mut n=0;
             for j in 0..33 {
                 let mut m=n;
                 for k in 0..33 {
                     write(a[k%8],read(b[i]));
                     m=m+1;
                 }
                 n=m;
             }
             n
         }",
    );
    assert!(rust.contains("WRITE_BOUND,&[self._arg0,self._arg2]"));
}
