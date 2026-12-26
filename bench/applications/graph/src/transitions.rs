//! Compare all draws with an independently constructed set of eligible
//! transitions. Keep integer rate numerators until the final JSON encoding.
use crate::model::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Rates = BTreeMap<(u32, String), u32>;

fn add(rates: &mut Rates, code: u32, state: &Graph, weight: u32) {
    state.observe().unwrap();
    if weight > 0 {
        *rates.entry((code, state.hash())).or_default() += weight;
    }
}

fn direct(g: &Graph, p: u32, lambda: u32) -> Rates {
    let mut rates = Rates::new();
    let n = g.size() as u32;
    match g {
        Graph::Social {
            opinions, edges, ..
        } => {
            for (id, &[u, v]) in edges.iter().enumerate() {
                for (a, b) in [(u, v), (v, u)] {
                    let actor = opinions[a as usize];
                    let other = opinions[b as usize];
                    if actor == other {
                        continue;
                    }
                    let mut changed = opinions.clone();
                    changed[a as usize] = other;
                    add(
                        &mut rates,
                        1 + other,
                        &Graph::social(changed, edges.clone()),
                        lambda * (2 - p) * n,
                    );
                    for c in 0..n {
                        let mut target = [a, c];
                        target.sort();
                        if c != a && opinions[c as usize] == actor && !edges.contains(&target) {
                            let mut updated = edges.clone();
                            updated[id] = target;
                            add(
                                &mut rates,
                                3,
                                &Graph::social(opinions.clone(), updated),
                                lambda * p,
                            );
                        }
                    }
                }
            }
        }
        Graph::Forest { nodes, d, roots } => {
            // Determine membership by traversing child links from roots.
            // This avoids the candidate implementation's local parent test.
            let mut attached = vec![false; nodes.len()];
            let mut stack: Vec<_> = (0..*roots as usize).collect();
            let mut empty = vec![];
            while let Some(i) = stack.pop() {
                attached[i] = true;
                for slot in 0..*d as usize {
                    let child = nodes[i][slot + 2];
                    if child == 0 {
                        empty.push((i, slot));
                    } else {
                        let j = (child - 1) as usize;
                        if nodes[j][2..] == [0, 0] {
                            let mut next = nodes.clone();
                            next[i][slot + 2] = 0;
                            next[j] = [0; 4];
                            add(
                                &mut rates,
                                5,
                                &Graph::Forest {
                                    d: *d,
                                    roots: *roots,
                                    nodes: next,
                                },
                                n,
                            );
                        }
                        stack.push(j);
                    }
                }
            }
            for (parent, site) in empty {
                for (i, &used) in attached.iter().enumerate() {
                    if used {
                        continue;
                    }
                    let mut next = nodes.clone();
                    next[parent][site + 2] = i as u32 + 1;
                    next[i][..2].copy_from_slice(&[parent as u32 + 1, site as u32]);
                    add(
                        &mut rates,
                        4,
                        &Graph::Forest {
                            d: *d,
                            roots: *roots,
                            nodes: next,
                        },
                        1,
                    );
                }
            }
        }
    }
    rates
}

fn row(shape: &str, g: Graph, p: u32) -> Value {
    let n = g.size() as u32;
    let mut observed = Rates::new();
    let mut draws = 0;
    let mut unchanged = 0;
    let mut targets = BTreeMap::new();
    let mut run = |draw, weight| {
        let mut graph = g.clone();
        let (_, code) = graph.step(Event { draw, time: 0.0 });
        draws += 1;
        if code > 5 {
            assert_eq!(graph, g);
            unchanged += weight;
        } else {
            add(&mut observed, code, &graph, weight);
            targets.insert(graph.hash(), encode(&graph));
        }
    };
    let (denominator, total, lambda) = match &g {
        Graph::Social { edges, .. } => {
            let m = edges.len() as u32;
            let lambda = if shape == "hand" { 1 } else { n };
            for x in 0..m {
                for y in 0..2 {
                    for kind in [IMITATE, REWIRE] {
                        for z in 0..n {
                            run(
                                Draw { x, y, z, kind },
                                lambda * if kind == IMITATE { 2 - p } else { p },
                            );
                        }
                    }
                }
            }
            ((4 * m * n).max(1), if m == 0 { 0 } else { lambda }, lambda)
        }
        Graph::Forest { d, .. } => {
            for z in 0..n {
                run(
                    Draw {
                        kind: DETACH,
                        z,
                        x: 0,
                        y: 0,
                    },
                    n,
                );
                for x in 0..n {
                    for y in 0..*d {
                        run(
                            Draw {
                                kind: ATTACH,
                                z,
                                x,
                                y,
                            },
                            1,
                        );
                    }
                }
            }
            (n, (d + 1) * n, 0)
        }
    };
    assert_eq!(direct(&g, p, lambda), observed);
    let changed = observed.values().sum::<u32>();
    assert_eq!(changed + unchanged, denominator * total);
    let positive = observed
        .iter()
        .filter(|((code, _), _)| matches!(code, 3 | 4))
        .map(|(_, v)| *v)
        .sum::<u32>();
    let a = f64::from(changed) / f64::from(denominator);
    let transitions:Vec<Value>=observed.into_iter().map(|((code,key),num)|json!({
        "outcome":REASONS[code as usize],"state_hash":key,"state":targets[&key],"numerator":num,
    })).collect();
    json!({
        "shape":shape,"n":n,"prob":p,"state":encode(&g),"input_hash":g.hash(),
        "candidate_rate":total,"denominator":denominator,"unchanged_numerator":unchanged,
        "change_numerator":changed,"rewire_or_attach_numerator":positive,
        "eligible_matches":true,"draws":draws,"absorbing":changed==0,"no_arrivals":total==0,
        "rate":a,"mean_wait":(changed>0).then(||1.0/a),"survival_at_1":(-a).exp(),
        "first_rewire_or_attach":(changed>0).then(||f64::from(positive)/f64::from(changed)),
        "transitions":transitions,
    })
}

fn encode(g: &Graph) -> Value {
    match g {
        Graph::Social {
            opinions, edges, ..
        } => json!({"opinions":opinions,"edges":edges}),
        Graph::Forest { d, roots, nodes } => json!({"d":d,"roots":roots,"nodes":nodes}),
    }
}

pub fn tables() -> Value {
    let mut data = vec![];
    for (case, expected) in [
        ("social", [12, 5, 7, 1]),
        ("chain", [4, 26, 6, 2]),
        ("branch", [4, 38, 10, 6]),
    ] {
        let r = row("hand", Graph::hand(case), u32::from(case == "social"));
        for (name, value) in [
            "denominator",
            "unchanged_numerator",
            "change_numerator",
            "rewire_or_attach_numerator",
        ]
        .into_iter()
        .zip(expected)
        {
            assert_eq!(r[name], value, "{case} {name}");
        }
        data.push(r);
    }
    for n in 4u32..=6 {
        for name in ["path", "cycle", "star", "consensus", "empty"] {
            let opinions = (0..n)
                .map(|i| if name == "consensus" { 1 } else { i % 2 })
                .collect::<Vec<_>>();
            let mut edges = (1..n).map(|i| [i - 1, i]).collect::<Vec<_>>();
            match name {
                "cycle" => edges.push([0, n - 1]),
                "star" => edges = (1..n).map(|i| [0, i]).collect(),
                "empty" => edges.clear(),
                _ => {}
            }
            for p in 0..=2 {
                data.push(row(name, Graph::social(opinions.clone(), edges.clone()), p));
            }
        }
        for d in 1..=2 {
            for roots in 1..=2 {
                let empty = Graph::Forest {
                    d,
                    roots,
                    nodes: vec![[0; 4]; n as usize],
                };
                for (name, slots) in [
                    ("empty", &[][..]),
                    ("left", &[0]),
                    ("right", &[1]),
                    ("both", &[0, 1]),
                ] {
                    if d == 1 && slots.contains(&1) {
                        continue;
                    }
                    let mut graph = empty.clone();
                    if let Graph::Forest { nodes, .. } = &mut graph {
                        for (i, &slot) in slots.iter().enumerate() {
                            let child = roots as usize + i;
                            nodes[0][slot + 2] = child as u32 + 1;
                            nodes[child] = [1, slot as u32, 0, 0];
                        }
                    }
                    data.push(row(name, graph, 0));
                }
                let mut chain = empty;
                if let Graph::Forest { nodes, .. } = &mut chain {
                    for child in roots..n {
                        let parent = child - roots;
                        nodes[parent as usize][2] = child + 1;
                        nodes[child as usize][0] = parent + 1;
                    }
                }
                data.push(row("full", chain, 0));
            }
        }
    }
    json!({"states":data.len(),"rows":data})
}
