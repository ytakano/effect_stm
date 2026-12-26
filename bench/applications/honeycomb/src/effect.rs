//! A closed shared layout with the same six darts for each attempted flip.
use effect_stm::prelude::*;
use effect_stm::spi::VersionGroups;

pub(crate) struct Identity;
impl VersionGroups for Identity {}

macro_rules! capacity {
    ($name:ident, $count:tt) => {
        pub mod $name {
            use super::*;

            stm_module! {
                pub mod tx {
                    pub struct Dart {
                        prev: u32, next: u32, twin: u32,
                        node: u32, face: u32, surface: u32
                    }

                    pub shared {
                        prev: [u32; $count], next: [u32; $count], nodes: [u32; $count],
                        face: [u32; $count], twin: [u32; $count], surface: [u32; $count]
                    }

                    pub transaction load(i: u32) -> Dart {
                        let f = read(face[i]);
                        Dart { prev: read(prev[i]), next: read(next[i]), twin: read(twin[i]),
                               node: read(nodes[i]), face: f, surface: read(surface[f]) }
                    }

                    // Coordinates and twin links never change. The two three-cycles
                    // are determined by their central dart and both of its links.
                    pub transaction flip(
                        l: u32, r: u32, ln: u32, rn: u32, lp: u32, rp: u32,
                        a: u32, b: u32, c: u32, d: u32, reject: bool, stop: u32
                    ) -> u32 {
                        if read(prev[l]) != lp { return 1; }
                        if read(next[l]) != ln { return 1; }
                        if read(prev[r]) != rp { return 1; }
                        if read(next[r]) != rn { return 1; }
                        if read(nodes[l]) != a { return 1; }
                        if read(nodes[lp]) != b { return 1; }
                        if read(nodes[r]) != c { return 1; }
                        if read(nodes[rp]) != d { return 1; }
                        if reject { return 2; }
                        let fl = read(face[l]);
                        let fr = read(face[r]);
                        let sl = read(surface[fl]);
                        let sr = read(surface[fr]);
                        write(surface[fl], 0); write(surface[fr], 0);
                        if stop == 1 { abort(11); }
                        if sl != sr { abort(3); }

                        write(prev[l], 0); write(next[l], 0);
                        write(prev[r], 0); write(next[r], 0);
                        if stop == 2 { abort(12); }

                        write(prev[l], ln); write(next[l], rp); write(nodes[l], b);
                        write(prev[rp], l); write(next[rp], ln); write(face[rp], fl);
                        write(prev[ln], rp); write(next[ln], l);
                        if stop == 3 { abort(13); }
                        write(prev[r], rn); write(next[r], lp); write(nodes[r], d);
                        write(prev[lp], r); write(next[lp], rn); write(face[lp], fr);
                        write(prev[rn], lp); write(next[rn], r);
                        write(surface[fl], sl); write(surface[fr], sr);
                        if stop == 4 { abort(14); }
                        0
                    }
                }
            }

            use crate::{mesh::{Candidate,Dart,Outcome},store::{Response,Store}};
            use serde_json::{Value,json};
            pub type Auto = effect_stm::__GroupedBackend<tx::__VersionGroups>;
            pub type Control = effect_stm::__GroupedBackend<Identity>;
            pub struct Fixed<B:Backend> {
                pub db:tx::Stm<B>,
                len:usize,
            }
            pub fn create<B:Backend>(darts:&[Dart]) -> Fixed<B> {
                assert!(darts.len()<=$count);
                let mut initial=tx::Initial {
                    prev:[0;$count], next:[0;$count], twin:[0;$count],
                    nodes:[0;$count], face:[0;$count], surface:[0;$count],
                };
                for (i,d) in darts.iter().enumerate() {
                    initial.prev[i]=d.prev;
                    initial.next[i]=d.next;
                    initial.twin[i]=d.twin;
                    initial.nodes[i]=d.node;
                    initial.face[i]=d.face;
                    initial.surface[d.face as usize]=d.surface;
                }
                Fixed { db:tx::Stm::with_initial(initial).unwrap(),len:darts.len() }
            }
            pub const POLICY: u32 = tx::flip::K;
            impl<B:Backend> Store for Fixed<B> {
                fn worker(&self) -> impl FnMut(Candidate,u32) -> Response + '_ {
                    let mut scratch = tx::Context::<B>::new();
                    let policy = Policy::max_attempts(8).unwrap().with_instruction_budget(POLICY);
                    move |q,stop| {
                        let [l,r,ln,rn,lp,rp]=q.ids;
                        let [a,b,c,d]=q.vertices;
                        let request=tx::flip::bind(&self.db,l,r,ln,rn,lp,rp,a,b,c,d,!q.valid,stop).unwrap();
                        let report=request.run(&mut scratch,policy);
                        let result = match report.result {
                            Ok(0)=>Outcome::Changed,
                            Ok(1)=>Outcome::Stale,
                            Ok(2)=>Outcome::Geometry,
                            Err(Failure::Stm(Fault::Aborted(3)))=>Outcome::Surface,
                            Err(Failure::Stm(Fault::Aborted(11..=14)))=>Outcome::Injected,
                            Err(Failure::RetryLimit{..})=>Outcome::Limit,
                            Err(Failure::Stm(Fault::ReadFull|Fault::WriteFull|Fault::Budget))=>Outcome::Capacity,
                            other=>panic!("unexpected transaction result {other:?}"),
                        };
                        Response { result,attempts:report.attempts,conflicts:report.conflicts }
                    }
                }

                fn snapshot(&self) -> Vec<Dart> {
                    let mut worker=self.db.worker();
                    let mut ids=vec![0;self.len];
                    (0..self.len as u32).map(|i|{
                        let x=worker.load(i).unwrap();
                        let face=i.min(x.prev).min(x.next);
                        let id=&mut ids[x.face as usize];
                        assert!(*id==0 || *id==face);
                        *id=face;
                        Dart { prev:x.prev,next:x.next,twin:x.twin,node:x.node,face,surface:x.surface }
                    }).collect()
                }

                fn details(&self) -> Value {
                    use std::any::TypeId;
                    let inferred = TypeId::of::<B>()==TypeId::of::<Auto>();
                    let bare = TypeId::of::<B>()==TypeId::of::<SsStm>();
                    let identity = TypeId::of::<B>()==TypeId::of::<Control>();
                    let families=tx::__VersionGroups::FAMILIES;
                    assert!(tx::__VersionGroups::FIXED.is_empty());
                    let groups:usize=families.iter().map(|f|f.rows).sum();
                    let words:usize=families.iter().map(|f|f.rows*f.columns.len()).sum();
                    let mode=if inferred && groups>0 { "auto" } else if inferred||bare||identity { "cell" } else { "NA" };
                    json!({
                        "backend":B::ID,"version_mode":mode,
                        "groups":if inferred {groups} else {0}, "group_words":if inferred {words} else {0},
                        "fallback":(inferred && groups==0).then_some("no inferred groups"),
                        "instruction_budget":POLICY,"read_cap":tx::READ_BOUND,"write_cap":tx::WRITE_BOUND,
                        "cells":tx::FIXED_CELLS,"store_bytes":size_of::<tx::Stm<B>>(),
                        "scratch_bytes":size_of::<tx::Context<B>>(),"version_bits":64,"attempt_limit":8,
                    })
                }
            }
        }
    }
}
capacity!(small, 8193);
capacity!(medium, 131073);
capacity!(large, 1572865);
