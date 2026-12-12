#!/usr/bin/env bash
# Publish Emptyhand's crates to crates.io, in dependency order. `tools/publish.sh --dry-run` packages and builds
# every crate as crates.io would see it, publishing nothing.
#
# The server crate carries the built page (crates/emptyhand-server/web, not in git): build it first with
# tools/build-web.sh, or this script does.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f crates/emptyhand-web/dist/index.html ] || bash tools/build-web.sh
rm -rf crates/emptyhand-server/web
cp -r crates/emptyhand-web/dist crates/emptyhand-server/web
ORDER="alloc api providers core session store eval control tui server runtime cli"
if [ "${1:-}" = "--dry-run" ]; then
    cargo publish --workspace --dry-run --allow-dirty -j 2 \
        --exclude emptyhand-fuzz --exclude emptyhand-testkit
    exit
fi
# crates.io lets a new account publish about five new crates at once, then one every ten minutes: wait and retry.
# The server crate's web/ is the built page, untracked on purpose, hence --allow-dirty for it alone.
for c in $ORDER; do
    flag=""; [ "$c" = server ] && flag=--allow-dirty
    for try in $(seq 1 12); do
        if out=$(cargo publish -p "emptyhand-$c" -j 2 $flag 2>&1); then echo "$out" | tail -1; break; fi
        if echo "$out" | grep -q "429"; then echo "rate-limited on $c, waiting 5 min"; sleep 300; continue; fi
        echo "$out" | tail -8; exit 1
    done
done
