#!/usr/bin/env bash
# Regenerate .github/workflows/release.yml from dist-workspace.toml, then fix dist 0.34's custom-job
# reference (`uses: $/.github/...` -> `uses: ./.github/...`, which GitHub requires for a local reusable
# workflow). `allow-dirty = ["ci"]` in dist-workspace.toml keeps `dist plan`/`dist host` from rejecting the
# patched file, but also makes `dist generate` refuse, so it is commented out for the generate run.
# Usage: packaging/dist-generate.sh [--check]   (--check: fail if the committed release.yml is stale)
# Needs dist 0.34 (DIST=path/to/dist to override).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
WF=.github/workflows/release.yml CFG=dist-workspace.toml DIST=${DIST:-dist}
cfg_keep=$(mktemp); wf_keep=$(mktemp); cp "$CFG" "$cfg_keep"; cp "$WF" "$wf_keep" 2>/dev/null || : > "$wf_keep"
trap 'cp "$cfg_keep" "$CFG"; rm -f "$cfg_keep" "$wf_keep"' EXIT
sed 's/^allow-dirty = /# allow-dirty = /' "$cfg_keep" > "$CFG"
"$DIST" generate --mode=ci >/dev/null
sed 's#uses: \$/\.github/workflows/#uses: ./.github/workflows/#' "$WF" > "$WF.tmp" && mv "$WF.tmp" "$WF"
if grep -q 'uses: \$/' "$WF"; then echo "unpatched custom job reference left in $WF" >&2; exit 1; fi
if [[ "${1:-}" == "--check" ]]; then
  if diff -u "$wf_keep" "$WF"; then echo "release.yml is up to date"
  else cp "$wf_keep" "$WF"; echo "release.yml is stale: run packaging/dist-generate.sh" >&2; exit 1; fi
else
  echo "generated $WF"
fi
