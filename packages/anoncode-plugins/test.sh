#!/usr/bin/env bash
# Runs every AnonCode plugin's tests. The plugins are not workspace packages, so `effect` (which loop's state schema
# uses) is linked from the root install into a git-ignored node_modules here first.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
effect="$(ls -d "$root"/node_modules/.bun/effect@*/node_modules/effect 2>/dev/null | sort -V | tail -1)"
[ -n "$effect" ] || { echo "effect is not installed: run bun install at the repo root" >&2; exit 1; }
mkdir -p "$here/node_modules"
ln -sfn "$effect" "$here/node_modules/effect"
status=0
for dir in "$here"/*/; do
  name="$(basename "$dir")"
  [ "$name" = node_modules ] && continue
  ls "$dir"*.test.ts >/dev/null 2>&1 || continue
  echo "== $name"
  (cd "$dir" && bun test) || status=1
done
exit $status
