#!/usr/bin/env bash
# Build the page (crates/emptyhand-web, Dioxus) and put it where emptyhand-server embeds it from (dist/).
# Then build emptyhand as usual: `cargo build -p emptyhand-cli` carries the page inside the binary.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
target="${CARGO_TARGET_DIR:-$here/target}/web"
cd "$here/crates/emptyhand-web"
rm -rf "$target/dx/emptyhand-web/release/web"
CARGO_TARGET_DIR="$target" dx build --release --platform web
out="$target/dx/emptyhand-web/release/web/public"
rm -rf dist
cp -r "$out" dist
echo "page built: $(du -sh dist | cut -f1) in crates/emptyhand-web/dist"
