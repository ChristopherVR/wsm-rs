#!/usr/bin/env bash
# Exercise the guest helpers without starting a VM or running any setup steps.
set -eu
cd "$(dirname "$0")/macos27"
for script in *.sh; do bash -n "$script"; done
source <(sed -n '/^old() {$/,/^}$/p' orchard27-first-login.sh)
for t in "" invalid 03:59 00:03:59; do
    if old "$t"; then echo "unexpected timeout at $t"; exit 1; fi
done
for t in 04:00 04:12 09:59 10:00 00:04:00 01:00:00 1-00:00:01; do
    old "$t" || { echo "missed timeout at $t"; exit 1; }
done

source <(sed -n '/^background() {$/,/^}$/p' orchard27-build.sh)
S=$(mktemp -d)
trap 'rm -f "$S"/probe.*; rmdir "$S"' EXIT
STEP=probe
say() { echo "$*"; }
fail_step() { set -e; exit 4; }
# Match the build driver's shell options. Only individual steps set errexit.
( set +e; background fail_step )
for i in {1..100}; do
    [ ! -s "$S/probe.exit" ] || break
    sleep 0.05
done
[ "$(cat "$S/probe.exit")" = 4 ]
echo "macOS 27 helper checks passed"
