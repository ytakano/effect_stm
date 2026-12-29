#!/bin/sh
# Expand the updates trial or its interleaving tests without replacing an existing tree.
set -eu

usage() {
    echo "usage: sh $0 trial|model NEW_DIRECTORY" >&2
    exit 2
}

[ "$#" -eq 2 ] && [ -n "$2" ] || usage
case "$1" in
    trial|model) ;;
    *) usage ;;
esac
case "$2" in
    /*) dest=$2 ;;
    *) dest=$PWD/$2 ;;
esac
if [ -e "$dest" ] || [ -L "$dest" ]; then
    echo "destination already exists: $dest" >&2
    exit 1
fi

root=$(git rev-parse --show-toplevel)
first="$root/bench/applications/first_read"
updates="$root/bench/applications/matched_ro"
mkdir -p "$(dirname "$dest")"
# The base script creates the final directory with an exclusive mkdir.
sh "$first/prepare.sh" isolated "$dest"
cd -P "$dest"
export GIT_CEILING_DIRECTORIES=$(dirname "$(pwd -P)")

apply_patch_file() {
    git apply --no-index --whitespace=error - < "$1.patch"
}

apply_patch_file "$first/short_mutex"
apply_patch_file "$updates/pair"
apply_patch_file "$updates/arms"
case "$1" in
    trial)
        cp "$updates/robust.py" bench/applications/first_read/
        mkdir bench/applications/matched_ro
        cp "$updates/__init__.py" "$updates/alias.py" "$updates/alias.rs" bench/applications/matched_ro/
        apply_patch_file "$updates/mixed"
        mv bench/applications/matched_ro bench/applications/matched_mixed
        for name in screen stamp short audit; do
            apply_patch_file "$updates/$name"
        done
        ;;
    model)
        for name in interleavings combine-races early-races bound-races isolated-races; do
            apply_patch_file "$first/$name"
        done
        apply_patch_file "$updates/pair-races"
        ;;
esac
