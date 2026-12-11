#!/usr/bin/env bash
# Check the 2DO store for problems, without launching the app.
# Run this after hand-editing tasks.json or state.json, before relaunching.
#
# Thin wrapper: the checks themselves live in Rust (src-tauri/src/lib.rs), so
# the validator and the loader can never disagree about what "valid" means.
# The store folder is resolved from config.json by the binary — never assumed.
#
# Usage: ./scripts/validate.sh
# Exit:  0 clean · 1 problems found · 2 store not found · 3 no binary
set -euo pipefail
cd "$(dirname "$0")/.."

for candidate in \
  "/Applications/2DO.app/Contents/MacOS/2DO" \
  "src-tauri/target/release/bundle/macos/2DO.app/Contents/MacOS/2DO" \
  "src-tauri/target/release/twodo" \
  "src-tauri/target/debug/twodo"
do
  if [ -x "$candidate" ]; then
    exec "$candidate" --validate
  fi
done

cat >&2 <<'MSG'
2DO: no built binary found to run the check with.

Build one first:
    ./scripts/build.sh     # release .app + .dmg
or  ./scripts/dev.sh       # leaves a debug binary in src-tauri/target/debug/
MSG
exit 3
