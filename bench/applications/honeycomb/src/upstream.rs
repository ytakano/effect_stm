//! Adapted from Honeycomb applications/remesh/internals.rs at 8519ed2f.
//! Copyright (c) 2024 CEA. See LICENSE-HONEYCOMB.
use crate::{
    mesh::{Candidate, Dart, Mesh, Outcome, TOL},
    store::{Response, Store},
};
use honeycomb_core::{
    cmap::{CMap2, CMapBuilder},
    geometry::Vertex2,
    stm::{StmClosureResult, Transaction, abort, atomically_with_err, unwrap_or_retry},
};
use honeycomb_kernels::{
    remeshing::{EdgeSwapError, swap_edge},
    utils::{FaceAnchor, VertexAnchor},
};
use std::cell::Cell;

pub struct Upstream<'a> {
    pub map: CMap2<f64>,
    mesh: &'a Mesh,
    improve: bool,
}

impl<'a> Upstream<'a> {
    pub fn new(mesh: &'a Mesh, improve: bool) -> Self {
        let map: CMap2<f64> = CMapBuilder::<2>::from_n_darts(mesh.darts.len() - 1)
            .add_attribute::<VertexAnchor>()
            .add_attribute::<FaceAnchor>()
            .build()
            .unwrap();
        for (i, d) in mesh.darts.iter().enumerate().skip(1) {
            map.link::<1>(i as u32, d.next).unwrap();
            if i < d.twin as usize {
                map.link::<2>(i as u32, d.twin).unwrap();
            }
        }
        for id in map.iter_vertices() {
            let v = mesh.darts[id as usize].node;
            let [x, y] = mesh.nodes[v as usize];
            map.write_vertex(id, Vertex2(x, y));
            map.write_attribute(id, VertexAnchor::Node(v));
        }
        for id in map.iter_faces() {
            map.write_attribute(id, FaceAnchor::Surface(mesh.darts[id as usize].surface));
        }
        Self { map, mesh, improve }
    }
}

fn compute_diff_to_target(
    t: &mut Transaction,
    map: &CMap2<f64>,
    l: u32,
    r: u32,
) -> StmClosureResult<f64> {
    let (vid1, vid2) = (map.vertex_id_tx(t, l)?, map.vertex_id_tx(t, r)?);
    let (v1, v2) = (
        unwrap_or_retry(map.read_vertex_tx(t, vid1)?)?,
        unwrap_or_retry(map.read_vertex_tx(t, vid2)?)?,
    );
    Ok((v2 - v1).norm() - 1.)
}

fn check_tri_orientation(t: &mut Transaction, map: &CMap2<f64>, d: u32) -> StmClosureResult<bool> {
    let vid1 = map.vertex_id_tx(t, d)?;
    let b1 = map.beta_tx::<1>(t, d)?;
    let vid2 = map.vertex_id_tx(t, b1)?;
    let b1b1 = map.beta_tx::<1>(t, b1)?;
    let vid3 = map.vertex_id_tx(t, b1b1)?;
    let v1 = unwrap_or_retry(map.read_vertex_tx(t, vid1)?)?;
    let v2 = unwrap_or_retry(map.read_vertex_tx(t, vid2)?)?;
    let v3 = unwrap_or_retry(map.read_vertex_tx(t, vid3)?)?;
    Ok(Vertex2::cross_product_from_vertices(&v1, &v2, &v3) > 0.)
}

impl Store for Upstream<'_> {
    fn worker(&self) -> impl FnMut(Candidate, u32) -> Response + '_ {
        let map = &self.map;
        move |q, _| {
            let [l, r, ln, rn, lp, rp] = q.ids;
            let count = Cell::new(0);
            let out = atomically_with_err(|t| {
                count.set(count.get() + 1);
                let (b0l, b0r) = (map.beta_tx::<0>(t, l)?, map.beta_tx::<0>(t, r)?);
                if (b0l, b0r, map.beta_tx::<1>(t, l)?, map.beta_tx::<1>(t, r)?) != (lp, rp, ln, rn)
                {
                    return Ok(Outcome::Stale);
                }
                for (i, v) in [l, lp, r, rp].into_iter().zip(q.vertices) {
                    let id = map.vertex_id_tx(t, i)?;
                    if map.read_attribute_tx::<VertexAnchor>(t, id)? != Some(VertexAnchor::Node(v))
                    {
                        return Ok(Outcome::Stale);
                    }
                }
                if self.improve {
                    let diff = compute_diff_to_target(t, map, l, ln)?;
                    let new_diff = compute_diff_to_target(t, map, b0l, b0r)?;
                    if diff.abs() <= TOL || new_diff.abs() >= diff.abs() {
                        return Ok(Outcome::Geometry);
                    }
                } else if !q.valid {
                    return Ok(Outcome::Geometry);
                }

                swap_edge(t, map, l)?;
                if !check_tri_orientation(t, map, l)? || !check_tri_orientation(t, map, r)? {
                    return abort(EdgeSwapError::NotSwappable("swap inverts orientation"));
                }
                Ok(Outcome::Changed)
            });
            let result = match out {
                Ok(result) => result,
                Err(EdgeSwapError::NotSwappable("edge separates two distinct surfaces")) => {
                    Outcome::Surface
                }
                Err(EdgeSwapError::NotSwappable("swap inverts orientation")) => Outcome::Geometry,
                Err(e) => panic!("unexpected upstream rejection at {q:?}: {e:?}"),
            };
            Response::fast(result, count.get())
        }
    }

    fn snapshot(&self) -> Vec<Dart> {
        let map = &self.map;
        let mut darts = vec![Dart::default(); self.mesh.darts.len()];
        for (i, d) in darts.iter_mut().enumerate().skip(1) {
            let i = i as u32;
            let id = map.vertex_id(i);
            let Some(VertexAnchor::Node(node)) = map.read_attribute(id) else {
                panic!("missing node at dart {i}")
            };
            let [x, y] = self.mesh.nodes[node as usize];
            assert_eq!(map.read_vertex(id), Some(Vertex2(x, y)));
            let face = map.face_id(i);
            let Some(FaceAnchor::Surface(surface)) = map.read_attribute(face) else {
                panic!("missing surface at dart {i}")
            };
            *d = Dart {
                prev: map.beta::<0>(i),
                next: map.beta::<1>(i),
                twin: map.beta::<2>(i),
                node,
                face,
                surface,
            };
        }
        darts
    }
}
