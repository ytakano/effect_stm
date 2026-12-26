#!/usr/bin/env bash
set -euo pipefail
base=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "${1:?path to upstream Honeycomb checkout}" && pwd)
rev=8519ed2f5b587bf2a7a628eaba730001ef4e2089
cd "$base"
# Materialize the exact upstream files in a generated directory. Do not alter
# the caller's checkout or compile unrelated render / CUDA / partitioning apps.
mkdir -p target/remesh
git -C "$repo" archive "$rev" honeycomb/src applications/lib.rs applications/remesh applications/shape.vtk LICENSE-MIT |
  tar -x -C target/remesh
cp integration/Cargo.toml integration/Cargo.lock target/remesh/
cp integration/facade.toml target/remesh/honeycomb/Cargo.toml
cp src/{effect,mesh,store}.rs integration/adapter.rs target/remesh/applications/remesh/
patch --batch -d target/remesh -p1 < integration/remesh.patch
cargo +stable build --release --locked --manifest-path target/remesh/Cargo.toml --target-dir target --bin remesh
