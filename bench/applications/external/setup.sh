#!/bin/sh
set -eu
# Install only into the workspace, using upstream Linux x86-64 binaries.
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../../.." && pwd)
mkdir -p "$root/target/g3"
cd "$root/target/g3"
export HOME=$PWD MAMBA_ROOT_PREFIX=$PWD/mamba
fetch() {
    if ! test -f "$2"; then
        curl --fail --show-error --location --retry 3 "$1" --output "$2.part"
        mv "$2.part" "$2"
    fi
    printf '%s  %s\n' "$3" "$2" | sha256sum --check
}
fetch https://github.com/Kappa-Dev/KappaTools/releases/download/v5.0/Kappapp.linux.tar.gz Kappapp.linux.tar.gz 1a1d93e9987b7f1d126fbf3ad68f71ed7af23ae3ec9be7e0ace1e1c22cad17f8
tar xzf Kappapp.linux.tar.gz Kappapp/resources/bin/KaSim
fetch https://micro.mamba.pm/api/micromamba/linux-64/2.10.0 micromamba.tar.bz2 ac4e93e4e20c41525042e7c789efc6a3a615a954dfed52afebe83ddafe4199ad
tar xjf micromamba.tar.bz2 bin/micromamba
lock="$root/bench/applications/external/linux-64.lock"
if ! test -d mod-env; then
    bin/micromamba create --no-rc -y -p "$PWD/mod-env" -f "$lock"
fi
bin/micromamba list --no-rc -p "$PWD/mod-env" --explicit --sha256 > env.lock
{ echo '@EXPLICIT'; grep '^https://' env.lock; } | diff -u "$lock" -
Kappapp/resources/bin/KaSim --version
mod-env/bin/python -c 'import mod, scipy; print(mod.version(), scipy.__version__)'
