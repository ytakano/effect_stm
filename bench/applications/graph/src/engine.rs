//! Staged executors. Only the coordinator allocates sparse adjacency slots.
use crate::model::*;
use effect_stm::{
    __GroupedBackend as GroupedSsStm, containers::Report, prelude::*, spi::VersionGroups,
};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicU32, Ordering::SeqCst},
};

pub struct Outcome {
    pub code: Result<u32, Failure>,
    pub attempts: u32,
    pub conflicts: u32,
}
impl From<Report<u32>> for Outcome {
    fn from(r: Report<u32>) -> Self {
        Self {
            code: r.result,
            attempts: r.attempts,
            conflicts: r.conflicts,
        }
    }
}

pub type Worker<'a> = Box<dyn FnMut(Job) -> Outcome + 'a>;
pub trait Machine: Sync {
    fn worker(&self) -> Worker<'_>;
    fn metadata(&self, method: &str) -> Value;
    fn recover(self: Box<Self>, initial: &Graph) -> Result<Graph, &'static str>;
}

fn social_state(
    opinions: Vec<u32>,
    edges: Vec<Edge>,
    slots: impl Iterator<Item = Edge>,
) -> Result<Graph, &'static str> {
    let mut recovered = Vec::new();
    for [f, b] in slots {
        if [f, b] == [0, 0] {
            continue;
        }
        let [a, c] = [f >> 16, f & 65535];
        if a >= c || b != (c << 16) + a {
            return Err("asymmetric adjacency");
        }
        recovered.push([a, c]);
    }
    recovered.sort_unstable();
    let mut expected = edges.clone();
    expected.sort_unstable();
    if recovered != expected {
        return Err("edge and adjacency mismatch");
    }
    Ok(Graph::social(opinions, edges))
}

fn slots([a, b]: Edge) -> Edge {
    [(a << 16) + b, (b << 16) + a]
}

type AtomicRow<const W: usize> = [AtomicU32; W];
fn row<const W: usize>(a: &AtomicRow<W>) -> [u32; W] {
    std::array::from_fn(|i| a[i].load(SeqCst))
}
fn put<const W: usize>(a: &AtomicRow<W>, data: [u32; W]) {
    for (cell, v) in a.iter().zip(data) {
        cell.store(v, SeqCst)
    }
}

// Entries touched by two jobs in one stage are disjoint, including the
// two directions of every edge key. These are plain loads/stores, no CAS.
struct Direct {
    gate: Option<Mutex<()>>,
    opinions: Vec<AtomicU32>,
    edges: Vec<AtomicRow<2>>,
    adj: Vec<AtomicRow<2>>,
    roots: u32,
    nodes: Vec<AtomicRow<4>>,
}
impl Direct {
    fn new(g: &Graph, lock: bool) -> Self {
        let mut out = Self {
            gate: lock.then(|| Mutex::new(())),
            opinions: vec![],
            edges: vec![],
            adj: vec![],
            roots: 0,
            nodes: vec![],
        };
        match g {
            Graph::Social {
                opinions, edges, ..
            } => {
                out.opinions = opinions.iter().copied().map(AtomicU32::new).collect();
                out.edges = edges.iter().map(|e| e.map(AtomicU32::new)).collect();
                out.adj = edges
                    .iter()
                    .copied()
                    .map(slots)
                    .chain(std::iter::repeat_n([0; 2], 2 * g.size() - edges.len()))
                    .map(|s| s.map(AtomicU32::new))
                    .collect();
            }
            Graph::Forest { roots, nodes, .. } => {
                out.roots = *roots;
                out.nodes = nodes.iter().map(|n| n.map(AtomicU32::new)).collect();
            }
        }
        out
    }
    fn execute(&self, j: Job) -> u32 {
        let _guard = self.gate.as_ref().map(|g| g.lock().expect("worker failed"));
        let Draw { kind, x, y, z } = j.event.draw;
        let index = x as usize;
        let k = z as usize;
        if kind <= REWIRE {
            let edge = &self.edges[index];
            let old = pair(j.a, j.b);
            assert_eq!(row(edge), old);
            let a = &self.opinions[j.a as usize];
            let b = self.opinions[j.b as usize].load(SeqCst);
            if a.load(SeqCst) == b {
                return 6;
            }
            if kind == IMITATE {
                a.store(b, SeqCst);
                return 1 + b;
            }
            if j.a == z {
                return 7;
            }
            if a.load(SeqCst) != self.opinions[k].load(SeqCst) {
                return 8;
            }
            let prev = &self.adj[j.old as usize];
            let next = &self.adj[j.new as usize];
            assert_eq!(row(prev), slots(old));
            if row(next) != [0; 2] {
                return 9;
            }
            let target = pair(j.a, z);
            put(edge, target);
            put(prev, [0; 2]);
            put(next, slots(target));
            return 3;
        }
        let child = &self.nodes[k];
        let [p, s, l, r] = row(child);
        if kind == ATTACH {
            let parent = &self.nodes[index];
            if x >= self.roots && parent[0].load(SeqCst) == 0 {
                return 10;
            }
            let pos = &parent[2 + y as usize];
            if pos.load(SeqCst) != 0 {
                return 11;
            }
            if z < self.roots || p != 0 {
                return 12;
            }
            assert_eq!([l, r], [0, 0]);
            pos.store(z + 1, SeqCst);
            child[0].store(x + 1, SeqCst);
            child[1].store(y, SeqCst);
            4
        } else {
            assert_eq!([p, s], [j.a, j.b]);
            if z < self.roots {
                return 13;
            }
            if p == 0 {
                return 14;
            }
            if l != 0 || r != 0 {
                return 15;
            }
            let site = &self.nodes[p as usize - 1][s as usize + 2];
            assert_eq!(site.load(SeqCst), z + 1);
            site.store(0, SeqCst);
            child[0].store(0, SeqCst);
            child[1].store(0, SeqCst);
            5
        }
    }
}
impl Machine for Direct {
    fn worker(&self) -> Worker<'_> {
        Box::new(|j| Outcome {
            code: Ok(self.execute(j)),
            attempts: 1,
            conflicts: 0,
        })
    }
    fn metadata(&self, _: &str) -> Value {
        json!({"version_mode":"NA","groups":0,"group_words":0,"fallback":null,
            "store_bytes":size_of::<Self>()+4*(self.opinions.len()+self.edges.len()*2+self.adj.len()*2+self.nodes.len()*4),
            "context_bytes":0})
    }
    fn recover(self: Box<Self>, initial: &Graph) -> Result<Graph, &'static str> {
        match initial {
            Graph::Social { .. } => social_state(
                self.opinions
                    .into_iter()
                    .map(AtomicU32::into_inner)
                    .collect(),
                self.edges.iter().map(row).collect(),
                self.adj.iter().map(row),
            ),
            Graph::Forest { d, roots, .. } => Ok(Graph::Forest {
                d: *d,
                roots: *roots,
                nodes: self.nodes.iter().map(row).collect(),
            }),
        }
    }
}

struct Identity;
impl VersionGroups for Identity {}

fn groups<G: VersionGroups>(method: &str) -> Value {
    // No fixed-index writes or node declarations occur in these modules.
    assert!(G::FIXED.is_empty() && G::NODE_HEADS.is_empty());
    let count: usize = G::FAMILIES.iter().map(|f| f.rows).sum();
    let words: usize = G::FAMILIES.iter().map(|f| f.rows * f.columns.len()).sum();
    let auto = method == "ss-auto";
    let mode = match method {
        "ss-auto" if count > 0 => "auto",
        "ss-cell" | "ss-auto" | "ss-identity" => "cell",
        _ => "NA",
    };
    json!({"version_mode":mode,"groups":if auto {count} else {0},"group_words":if auto {words} else {0},
        "fallback":(auto&&count==0).then_some("no_shared_groups"),"identity":method=="ss-identity"})
}

macro_rules! engine {
    ($mod:ident,$n:tt,$two:tt) => {
        mod $mod {
            use super::*;

            stm_module! {
                pub mod social {
                    pub shared {
                        opinion:[u32;$n], low:[u32;$n], high:[u32;$n],
                        forward:[u32;$two], reverse:[u32;$two],
                    }
                    fn lower(a:u32,b:u32)->u32 {if a<b {return a;} b}
                    fn upper(a:u32,b:u32)->u32 {if a>b {return a;} b}
                    pub transaction step(e:u32,a:u32,b:u32,c:u32,rewire:bool,old:u32,new:u32)->u32 {
                        let lo=read(low[e]);
                        let hi=read(high[e]);
                        if a<b {
                            if lo!=a {abort(1);}
                            if hi!=b {abort(1);}
                        } if a>=b {
                            if hi!=a {abort(1);}
                            if lo!=b {abort(1);}
                        }
                        let x=read(opinion[a]);
                        let y=read(opinion[b]);
                        if x==y {return 6;}
                        if !rewire {write(opinion[a],y);return 1+y;}
                        if a==c {return 7;}
                        if x!=read(opinion[c]) {return 8;}
                        if read(forward[old])!=lo*65536+hi {abort(2);}
                        if read(reverse[old])!=hi*65536+lo {abort(2);}
                        let u=lower(a,c);
                        let v=upper(a,c);
                        let f=read(forward[new]);
                        let r=read(reverse[new]);
                        if f!=0 {
                            if f!=u*65536+v {abort(3);}
                            if r!=v*65536+u {abort(3);}
                            return 9;
                        }
                        if r!=0 {abort(3);}
                        write(low[e],u);
                        write(high[e],v);
                        write(forward[old],0);
                        write(reverse[old],0);
                        write(forward[new],u*65536+v);
                        write(reverse[new],v*65536+u);
                        3
                    }
                }
            }
            stm_module! {
                pub mod forest {
                    pub shared { parent:[u32;$n],site:[u32;$n],left:[u32;$n],right:[u32;$n] }
                    pub transaction step(roots:u32,p:u32,s:u32,c:u32,attach:bool)->u32 {
                        let old=read(parent[c]);
                        if attach {
                            if p>=roots {if read(parent[p])==0 {return 10;}}
                            if s==0 {
                                if read(left[p])!=0 {return 11;}
                            } if s!=0 {
                                if read(right[p])!=0 {return 11;}
                            }
                            if c<roots {return 12;}
                            if old!=0 {return 12;}
                            if read(left[c])!=0 {abort(1);}
                            if read(right[c])!=0 {abort(1);}
                            if s==0 {write(left[p],c+1);}
                            if s!=0 {write(right[p],c+1);}
                            write(parent[c],p+1);
                            write(site[c],s);
                            return 4;
                        }
                        if old!=p {abort(2);}
                        if read(site[c])!=s {abort(2);}
                        if c<roots {return 13;}
                        if old==0 {return 14;}
                        if read(left[c])!=0 {return 15;}
                        if read(right[c])!=0 {return 15;}
                        if s==0 {
                            if read(left[p-1])!=c+1 {abort(3);}
                            write(left[p-1],0);
                        } if s!=0 {
                            if read(right[p-1])!=c+1 {abort(3);}
                            write(right[p-1],0);
                        }
                        write(parent[c],0);
                        write(site[c],0);
                        5
                    }
                }
            }

            struct Social<B: Backend>(social::Stm<B>);
            impl<B: Backend> Machine for Social<B> {
                fn worker(&self) -> Worker<'_> {
                    let mut context = social::Context::<B>::new();
                    let policy = Policy::max_attempts(8)
                        .unwrap()
                        .with_instruction_budget(social::step::K);
                    Box::new(move |j| {
                        let d = j.event.draw;
                        social::step::bind(
                            &self.0,
                            d.x,
                            j.a,
                            j.b,
                            d.z,
                            d.kind == REWIRE,
                            j.old,
                            j.new,
                        )
                        .unwrap()
                        .run(&mut context, policy)
                        .into()
                    })
                }
                fn metadata(&self, method: &str) -> Value {
                    metadata!(social, B, method)
                }
                fn recover(self: Box<Self>, initial: &Graph) -> Result<Graph, &'static str> {
                    let Graph::Social { edges, .. } = initial else {
                        unreachable!()
                    };
                    let v = self.0.into_values();
                    social_state(
                        v.opinion[..initial.size()].to_vec(),
                        (0..edges.len()).map(|i| [v.low[i], v.high[i]]).collect(),
                        (0..$two).map(|i| [v.forward[i], v.reverse[i]]),
                    )
                }
            }

            struct Forest<B: Backend>(forest::Stm<B>, u32, u32);
            impl<B: Backend> Machine for Forest<B> {
                fn worker(&self) -> Worker<'_> {
                    let mut context = forest::Context::<B>::new();
                    let policy = Policy::max_attempts(8)
                        .unwrap()
                        .with_instruction_budget(forest::step::K);
                    Box::new(move |j| {
                        let d = j.event.draw;
                        let (p, s) = if d.kind == ATTACH {
                            (d.x, d.y)
                        } else {
                            (j.a, j.b)
                        };
                        forest::step::bind(&self.0, self.1, p, s, d.z, d.kind == ATTACH)
                            .unwrap()
                            .run(&mut context, policy)
                            .into()
                    })
                }
                fn metadata(&self, method: &str) -> Value {
                    metadata!(forest, B, method)
                }
                fn recover(self: Box<Self>, initial: &Graph) -> Result<Graph, &'static str> {
                    let v = self.0.into_values();
                    Ok(Graph::Forest {
                        roots: self.1,
                        d: self.2,
                        nodes: (0..initial.size())
                            .map(|i| [v.parent[i], v.site[i], v.left[i], v.right[i]])
                            .collect(),
                    })
                }
            }
            pub fn create(g: &Graph, method: &str) -> Box<dyn Machine> {
                match g {
                    Graph::Social {
                        opinions, edges, ..
                    } => {
                        let mut initial = social::Initial {
                            opinion: [0; $n],
                            low: [0; $n],
                            high: [0; $n],
                            forward: [0; $two],
                            reverse: [0; $two],
                        };
                        initial.opinion[..opinions.len()].copy_from_slice(opinions);
                        for (i, &e) in edges.iter().enumerate() {
                            [initial.low[i], initial.high[i]] = e;
                            [initial.forward[i], initial.reverse[i]] = slots(e);
                        }
                        construct!(method, social, initial, Social)
                    }
                    Graph::Forest { roots, d, nodes } => {
                        let initial = forest::Initial {
                            parent: std::array::from_fn(|i| nodes.get(i).map_or(0, |r| r[0])),
                            site: std::array::from_fn(|i| nodes.get(i).map_or(0, |r| r[1])),
                            left: std::array::from_fn(|i| nodes.get(i).map_or(0, |r| r[2])),
                            right: std::array::from_fn(|i| nodes.get(i).map_or(0, |r| r[3])),
                        };
                        construct!(method, forest, initial, Forest, *roots, *d)
                    }
                }
            }
        }
    };
}

macro_rules! metadata {
    ($module:ident,$backend:ident,$method:expr) => {{
        let mut data = groups::<$module::__VersionGroups>($method);
        data["store_bytes"] = json!(size_of::<Self>());
        data["context_bytes"] = json!(size_of::<$module::Context<$backend>>());
        data["k"] = json!($module::step::K);
        data["read_bound"] = json!($module::READ_BOUND);
        data["write_bound"] = json!($module::WRITE_BOUND);
        data["backend_id"] = json!($backend::ID);
        data
    }};
}

macro_rules! construct {
    ($method:expr,$mod:ident,$initial:ident,$name:ident $(,$arg:expr)*)=>{
        match $method {
            "ss-auto"=>Box::new($name($mod::with_initial($initial).unwrap() $(,$arg)*)),
            "ss-cell"=>Box::new($name($mod::with_initial_ungrouped($initial).unwrap() $(,$arg)*)),
            "ss-identity"=>Box::new($name($mod::Stm::<GroupedSsStm<Identity>>::with_initial($initial).unwrap() $(,$arg)*)),
            "tl2"=>Box::new($name($mod::Stm::<Tl2>::with_initial($initial).unwrap() $(,$arg)*)),
            "norec"=>Box::new($name($mod::Stm::<Norec>::with_initial($initial).unwrap() $(,$arg)*)),
            _=>unreachable!()
        }
    }
}

engine!(small, 64, 128);
engine!(medium, 1024, 2048);
engine!(large, 16384, 32768);

pub fn create(g: &Graph, method: &str) -> Box<dyn Machine> {
    if matches!(method, "mutex" | "direct" | "staged") {
        return Box::new(Direct::new(g, method == "mutex"));
    }
    match g.size() {
        3 | 4 | 64 => small::create(g, method),
        1024 => medium::create(g, method),
        16384 => large::create(g, method),
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod failures;
