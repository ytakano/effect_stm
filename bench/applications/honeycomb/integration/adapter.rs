//! Exclusive conversion at the boundary of the upstream remeshing swap pass.
use crate::{
    effect::{medium, small},
    mesh::{Candidate, Dart, Mesh, Outcome},
    store::Store,
};
use effect_stm::backends::SsStm;
use honeycomb::{
    kernels::utils::{EdgeAnchor, FaceAnchor, VertexAnchor},
    prelude::{CMap2, CMapBuilder, CoordsFloat},
};
use rayon::prelude::*;
use std::{collections::HashMap, time::Instant};

fn run(
    mesh: &Mesh,
    store: &impl Store,
    read: impl Fn(u32) -> Dart + Sync,
    target: f64,
    threshold: f64,
) -> (Vec<Dart>, usize) {
    let diff = |[x, y]: [f64; 2], [u, v]: [f64; 2]| {
        ((((u - x) * (u - x) + (v - y) * (v - y)).sqrt() - target) / target).abs()
    };
    let oriented = |[x, y]: [f64; 2], [u, v]: [f64; 2], [s, t]: [f64; 2]| {
        (u - x) * (t - y) > (v - y) * (s - x)
    };
    // The set of edge IDs is stable throughout the pass. Fetch the current
    // neighborhood just like remesh, then recheck all mutable assumptions
    // in the one transaction that can publish a flip.
    let changed = (1..mesh.darts.len() as u32)
        .into_par_iter()
        .filter(|&l| l < mesh.darts[l as usize].twin)
        .map_init(
            || store.worker(),
            |worker, l| {
                let left = read(l);
                let r = left.twin;
                let right = read(r);
                let a = mesh.nodes[left.node as usize];
                let c = mesh.nodes[right.node as usize];
                let old = diff(a, c);
                if old <= threshold {
                    return 0;
                }
                let b_id = read(left.prev).node;
                let d_id = read(right.prev).node;
                let [b, d] = [b_id, d_id].map(|id| mesh.nodes[id as usize]);
                let q = Candidate {
                    ids: [l, r, left.next, right.next, left.prev, right.prev],
                    vertices: [left.node, b_id, right.node, d_id],
                    valid: diff(b, d) < old && oriented(b, d, c) && oriented(d, b, a),
                };
                match worker(q, 0).result {
                    Outcome::Changed => 1,
                    Outcome::Stale | Outcome::Geometry | Outcome::Surface => 0,
                    bad => panic!("abandon swap pass: {bad:?}"),
                }
            },
        )
        .sum();
    (store.snapshot(), changed)
}

macro_rules! execute {
    ($module:ident, $backend:ty, $mesh:expr, $target:expr, $threshold:expr) => {{
        let db = $module::create::<$backend>(&$mesh.darts);
        eprintln!("versions {}", db.details());
        let read = |i| {
            let policy = effect_stm::Policy::max_attempts(8).unwrap();
            let d = db.db.worker_with(policy).load(i).unwrap();
            Dart {
                prev: d.prev,
                next: d.next,
                node: d.node,
                twin: d.twin,
                face: d.face,
                surface: d.surface,
            }
        };
        run(&$mesh, &db, read, $target, $threshold)
    }};
}

// Use the three anchors created by the upstream capture pipeline. Node numbers
// are stable across the pass even when the minimum dart of an orbit changes.
pub fn swap_pass<T: CoordsFloat>(map: &mut CMap2<T>, target: f64, threshold: f64, mode: &str) {
    assert!(target.is_finite() && target > 0. && threshold >= 0.);
    assert_eq!(size_of::<T>(), 8, "the adapter supports f64 only");
    let clock = Instant::now();
    let mut native = vec![0];
    let mut dense = vec![0; map.n_darts()];
    for i in 1..map.n_darts() as u32 {
        if !map.is_unused(i) {
            dense[i as usize] = native.len() as u32;
            native.push(i);
        }
    }
    assert!(native.len() <= 131073, "adapter capacity exceeded");
    let mut vertex_id = vec![0; map.n_darts()];
    let mut embedding = vec![];
    let mut nodes = vec![[0., 0.]];
    for v in map.iter_vertices() {
        vertex_id[v as usize] = nodes.len() as u32;
        let p = map.read_vertex(v).unwrap();
        nodes.push([p.0.to_f64().unwrap(), p.1.to_f64().unwrap()]);
        embedding.push((p, map.read_attribute::<VertexAnchor>(v).unwrap()));
    }
    let mut anchors = HashMap::new();
    let mut values = Vec::new();
    let mut darts = vec![Dart::default()];
    for &d in &native[1..] {
        let f = map.face_id(d);
        let a = map.read_attribute::<FaceAnchor>(f).unwrap();
        let surface = *anchors.entry(a).or_insert_with(|| {
            values.push(a);
            values.len() as u32
        });
        darts.push(Dart {
            prev: dense[map.beta::<0>(d) as usize],
            next: dense[map.beta::<1>(d) as usize],
            twin: dense[map.beta::<2>(d) as usize],
            node: vertex_id[map.vertex_id(d) as usize],
            face: dense[f as usize],
            surface,
        });
    }
    let mesh = Mesh { nodes, darts };
    assert!(mesh.verify(&mesh), "invalid input to remesh swap");
    let encode = clock.elapsed();
    let (rows, changed) = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn_scoped(scope, || match (mesh.darts.len() <= 8193, mode) {
                (true, "ss-auto") => execute!(small, small::Auto, mesh, target, threshold),
                (true, "ss-cell") => execute!(small, SsStm, mesh, target, threshold),
                (false, "ss-auto") => execute!(medium, medium::Auto, mesh, target, threshold),
                (false, "ss-cell") => execute!(medium, SsStm, mesh, target, threshold),
                _ => panic!("unsupported HONEYCOMB_SWAP={mode}"),
            })
            .unwrap()
            .join()
            .unwrap()
    });
    let updated = clock.elapsed();
    let output = Mesh {
        nodes: mesh.nodes.clone(),
        darts: rows,
    };
    assert!(output.verify(&mesh));
    // Preserve native dart numbering (including unused slots), all edge anchors
    // and every immutable embedding. Publish only the complete replacement.
    let replacement: CMap2<T> = CMapBuilder::<2>::from_n_darts(map.n_darts() - 1)
        .add_attribute::<VertexAnchor>()
        .add_attribute::<EdgeAnchor>()
        .add_attribute::<FaceAnchor>()
        .build()
        .unwrap();
    for (i, &id) in dense.iter().enumerate().skip(1) {
        let d = i as u32;
        if id == 0 {
            replacement.release_dart(d).unwrap();
            continue;
        }
        let row = output.darts[id as usize];
        replacement.link::<1>(d, native[row.next as usize]).unwrap();
        if id < row.twin {
            replacement.link::<2>(d, native[row.twin as usize]).unwrap();
        }
    }
    for e in map.iter_edges() {
        replacement.write_attribute(e, map.read_attribute::<EdgeAnchor>(e).unwrap());
    }
    for v in replacement.iter_vertices() {
        let id = output.darts[dense[v as usize] as usize].node;
        let (p, anchor) = embedding[id as usize - 1];
        replacement.write_vertex(v, p);
        replacement.write_attribute(v, anchor);
    }
    for f in replacement.iter_faces() {
        let id = output.darts[dense[f as usize] as usize].surface;
        replacement.write_attribute(f, values[id as usize - 1]);
    }
    for (i, &d) in native.iter().enumerate().skip(1) {
        let q = output.darts[i];
        assert_eq!(replacement.beta::<0>(d), native[q.prev as usize]);
        assert_eq!(replacement.beta::<1>(d), native[q.next as usize]);
        assert_eq!(replacement.beta::<2>(d), native[q.twin as usize]);
        let (p, a) = embedding[q.node as usize - 1];
        let v = replacement.vertex_id(d);
        assert_eq!(replacement.read_vertex(v), Some(p));
        assert_eq!(replacement.read_attribute::<VertexAnchor>(v), Some(a));
        assert_eq!(
            replacement.read_attribute::<FaceAnchor>(replacement.face_id(d)),
            Some(values[q.surface as usize - 1])
        );
    }
    *map = replacement;
    eprintln!(
        "swap method={mode} flips={changed} encode_ns={} update_ns={} decode_ns={} digest={}",
        encode.as_nanos(),
        (updated - encode).as_nanos(),
        (clock.elapsed() - updated).as_nanos(),
        output.hash(&[])
    );
}

// The upstream CMAP serializer omits attributes. Dump them only for the
// optional single-worker oracle, after the last pass and before serialization.
pub fn dump_anchors<T: CoordsFloat>(map: &CMap2<T>, path: &std::path::Path) {
    use std::io::{BufWriter, Write};
    let mut sink = BufWriter::new(std::fs::File::create(path).unwrap());
    for v in map.iter_vertices() {
        let value = map
            .read_attribute::<VertexAnchor>(v)
            .expect("unclassified vertex");
        writeln!(sink, "vertex {v} {value:?}").unwrap();
    }
    for e in map.iter_edges() {
        let value = map
            .read_attribute::<EdgeAnchor>(e)
            .expect("unclassified edge");
        writeln!(sink, "edge {e} {value:?}").unwrap();
    }
    for f in map.iter_faces() {
        let value = map
            .read_attribute::<FaceAnchor>(f)
            .expect("unclassified face");
        writeln!(sink, "face {f} {value:?}").unwrap();
    }
    sink.flush().unwrap();
}
