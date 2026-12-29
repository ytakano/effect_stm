#!/bin/sh
# Apply the research patches to a pristine tree. No files in the working copy are replaced.
set -eu
case "$1" in
    single)   phases="" ;;
    leading)  phases="leading" ;;
    counters) phases="leading hits" ;;
    compact)  phases="leading compact" ;;
    combine)  phases="leading compact combine" ;;
    early)    phases="leading compact combine early" ;;
    bound)    phases="leading compact combine early bound" ;;
    isolated) phases="leading compact combine early bound isolated" ;;
    *) echo 'expected single, leading, counters, compact, combine, early, bound or isolated' >&2; exit 2 ;;
esac
rev=fe755e9254117379533d88bfa51a15bb031aa9a5
root=$(git rev-parse --show-toplevel)
p="$root/bench/applications/first_read"
u="$root/bench/applications/reuse"
mkdir "$2"
dest=$(realpath "$2")
git -C "$root" archive "$rev" > "$dest/base.tar"
cd "$dest"
tar -xf base.tar
export GIT_CEILING_DIRECTORIES=$(dirname "$dest")
for patch in "$u/experiment.patch" "$u/phase.patch" "$root/bench/applications/selection/vacation.patch" \
             "$u/phase-screen.patch" "$u/first.patch" "$u/single.patch" "$p/trial.patch"
do
    git apply --no-index --exclude='bench/applications/reuse/*' --whitespace=error - < "$patch"
done
apply_first_read_patch() {
    git apply --no-index --whitespace=error - < "$p/$1.patch"
}
for phase in $phases; do
    apply_first_read_patch "$phase"
done
mkdir bench/applications/first_read
cp "$p"/*.py "$p"/protocol.md "$p"/build.sh "$p"/view.html.in bench/applications/first_read/
case "$1" in
    leading|combine|early|bound|isolated)
        cp "$p/series.rs" bench/applications/first_read/
        cp "$u/probe.rs" bench/applications/first_read/dependent.rs
        apply_first_read_patch dependent
        for phase in $phases; do
            case "$phase" in
                combine|early|bound|isolated) apply_first_read_patch "$phase-series" ;;
            esac
        done
        ;;
esac
