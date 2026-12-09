#!/usr/bin/env bash
# Regenerate .github/workflows/release.yml from dist-workspace.toml, then patch it:
#  1. dist 0.34's custom-job reference (`uses: $/.github/...` -> `uses: ./.github/...`, which GitHub requires
#     for a local reusable workflow);
#  2. drop `secrets: inherit` from that call (the packages job needs no secrets);
#  3. create the GitHub Release as a draft, upload every asset, then publish it, so `releases/latest` never
#     points at a release whose archives or sha256.sum are still uploading;
#  4. a dry run by hand: `workflow_dispatch` (or `workflow_call` from ci.yml) builds everything and runs the
#     package install tests like a tag does, but never publishes (only a tag push publishes; input
#     draft_release adds a throwaway DRAFT pre-release, deleted again, which creates no tag; skip_macos /
#     arm64_optional relax the Homebrew tests by hand; a tag run leaves out macos-15 unless REQUIRE_ARM64). Only a newer pull request run cancels the older
#     one; dry runs and tag runs never;
#  5. the packages job (and its install tests) also waits for the global build, so it sees sha256.sum;
#  6. least privilege: `contents: read` + `actions: read` (the install tests can fetch the artifacts of an
#     earlier run); `contents: write` only on host, announce and the packages call (dry-run draft release);
#  7. timeout-minutes on every job;
#  8. `rustup toolchain install` (rust-toolchain.toml) before dist/cargo in plan, builds and host;
#  9. dist from its checksummed release tarball (packaging/install-dist.sh) instead of `curl | sh`; every
#     action pinned to a commit (dist-workspace.toml [dist.github-action-commits]).
# `allow-dirty = ["ci"]` in dist-workspace.toml keeps `dist plan`/`dist host` from rejecting the patched
# file, but also makes `dist generate` refuse, so it is commented out for the generate run.
# Usage: packaging/dist-generate.sh [--check]   (--check: fail if the committed release.yml is stale)
# Needs dist 0.34 (DIST=path/to/dist to override).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd); cd "$ROOT"
WF=.github/workflows/release.yml CFG=dist-workspace.toml DIST=${DIST:-dist}
cfg_keep=$(mktemp); wf_keep=$(mktemp); cp "$CFG" "$cfg_keep"; cp "$WF" "$wf_keep" 2>/dev/null || : > "$wf_keep"
trap 'cp "$cfg_keep" "$CFG"; rm -f "$cfg_keep" "$wf_keep"' EXIT
sed 's/^allow-dirty = /# allow-dirty = /' "$cfg_keep" > "$CFG"
"$DIST" generate --mode=ci >/dev/null
die() { echo "$*" >&2; exit 1; }
sed 's#uses: \$/\.github/workflows/#uses: ./.github/workflows/#' "$WF" > "$WF.tmp" && mv "$WF.tmp" "$WF"
perl -0pi -e 's#(uses: \./\.github/workflows/release-packages\.yml\n(?: {4,}.*\n)*?)    secrets: inherit\n#$1#' "$WF"
perl -pi -e 's#^(\s*)gh release create (.*) artifacts/\*$#$1gh release create $2 --draft artifacts/*\n$1gh release edit "\$\{\{ needs.plan.outputs.tag \}\}" --draft=false#' "$WF"
# 4. Only a tag push publishes: `!github.event.pull_request` (also true for a dispatch) -> "the event is a push".
n=$(grep -c '!github\.event\.pull_request' "$WF" || true); [ "$n" = 4 ] || die "expected 4 pull_request tests in $WF, found $n"
perl -pi -e "s#!github\.event\.pull_request#github.event_name == 'push'#g" "$WF"
perl -0pi -e 's#\non:\n  pull_request:\n#\non:\n  pull_request:\n  \# Dry run by hand (packaging/dist-generate.sh): builds and tests everything, never publishes.\n  workflow_dispatch:\n    inputs:\n      draft_release:\n        description: "Also upload the assets to a DRAFT pre-release, check it and delete it (creates no tag)"\n        type: boolean\n        default: false\n      skip_macos:\n        description: "Skip the Homebrew install tests (both macOS runners)"\n        type: boolean\n        default: false\n      arm64_optional:\n        description: "Leave out the Apple silicon Homebrew test (macos-15; no arm64 runner is assigned)"\n        type: boolean\n        default: false\n  \# The same dry run from ci.yml: Run workflow > release_dry_run (same input names).\n  workflow_call:\n#' "$WF"
# 6. Least privilege: read by default (actions: read lets the install tests fetch an earlier run's
#    artifacts); contents: write only where a release is written: host, announce, and the packages call
#    (its only writing job is the dry-run draft release, see release-packages.yml).
perl -0pi -e 's#\npermissions:\n  "contents": "write"\n#\npermissions:\n  "contents": "read"\n  "actions": "read"\n\n\# Only a newer pull request run cancels an older one; every dry run and tag run is its own group: never cancelled, never queued.\nconcurrency:\n  group: release-\$\{\{ github.event_name == \x27pull_request\x27 && github.ref || github.run_id \}\}\n  cancel-in-progress: \$\{\{ github.event_name == \x27pull_request\x27 \}\}\n#' "$WF"
for j in host announce; do
  perl -0pi -e "s#\n  $j:\n#\n  $j:\n    permissions:\n      \"contents\": \"write\"\n#" "$WF"
done
perl -0pi -e 's#\n  custom-release-packages:\n#\n  custom-release-packages:\n    permissions:\n      "contents": "write"   \# only for the dry-run draft release job\n      "actions": "read"\n#' "$WF"
perl -pi -e 's#^(    if: .*pr_run_mode == \x27upload\x27)\) \}\}$#$1 || github.event_name == \x27workflow_dispatch\x27) }}#' "$WF"
# 5. The packages job also needs the global artifacts (sha256.sum).
perl -0pi -e 's#(  custom-release-packages:\n(?:    .*\n|      .*\n)*?    needs:\n      - plan\n      - build-local-artifacts\n)#$1      - build-global-artifacts\n#' "$WF"
# 7. Time limits: a stuck job fails instead of holding the release for GitHub's 6 hours.
perl -0pi -e 's#(\n  plan:\n    runs-on: .*\n)#$1    timeout-minutes: 15\n#; s#(\n    runs-on: \$\{\{ matrix\.runner \}\}\n)#$1    timeout-minutes: 60\n#; s#(\n  build-global-artifacts:\n(?:    .*\n|      .*\n)*?    runs-on: .*\n)#$1    timeout-minutes: 20\n#; s#(\n  host:\n(?:    .*\n|      .*\n)*?    runs-on: .*\n)#$1    timeout-minutes: 20\n#; s#(\n  announce:\n(?:    .*\n|      .*\n)*?    runs-on: .*\n)#$1    timeout-minutes: 10\n#' "$WF"
# 8. The pinned Rust toolchain (rust-toolchain.toml) right after checkout in every job that runs dist or
#    cargo: rustup >= 1.28 does not install it by itself.
perl -0pi -e 's#(\n  (plan|build-local-artifacts|build-global-artifacts|host):\n(?:    .*\n|      .*\n|        .*\n|          .*\n|\s*\#.*\n)*?      - uses: actions/checkout\@[0-9a-f]{40}\n        with:\n          persist-credentials: false\n          submodules: recursive\n)#$1      - name: Install the pinned Rust toolchain (rust-toolchain.toml)\n        run: rustup toolchain install\n#g' "$WF"
[ "$(grep -c '^        run: rustup toolchain install$' "$WF")" = 4 ] || die "toolchain patch failed in $WF"
# 9. dist itself from its release tarball, sha256 checked (packaging/install-dist.sh), not `curl | sh`.
n=$(grep -c '^        run: "curl --proto .*cargo-dist-installer.sh | sh"$' "$WF" || true); [ "$n" = 1 ] || die "expected 1 dist installer in the plan job, found $n"
n=$(grep -c '^        run: \${{ matrix.install_dist.run }}$' "$WF" || true); [ "$n" = 1 ] || die "expected 1 matrix dist installer, found $n"
perl -pi -e 's#^        run: "curl --proto .*cargo-dist-installer\.sh \| sh"$#        run: packaging/install-dist.sh#; s#^        run: \$\{\{ matrix\.install_dist\.run \}\}$#        run: packaging/install-dist.sh#' "$WF"
if grep -q 'cargo-dist-installer.sh\|install_dist.run' "$WF"; then die "dist installer left in $WF"; fi
# Actions are pinned by dist-workspace.toml [dist.github-action-commits]; fail if one is not.
if grep -E '^\s*(- )?uses: ' "$WF" | grep -v 'uses: \./' | grep -vqE '@[0-9a-f]{40}$'; then die "unpinned action in $WF"; fi
if grep -q 'uses: \$/' "$WF"; then die "unpatched custom job reference left in $WF"; fi
if grep -q 'secrets: inherit' "$WF"; then die "secrets: inherit left in $WF"; fi
grep -q -- '--draft artifacts/\*$' "$WF" && grep -q 'gh release edit .* --draft=false$' "$WF" || die "draft release patch failed in $WF"
grep -q '^  workflow_dispatch:$' "$WF" && grep -q '^  workflow_call:$' "$WF" && grep -q '^      arm64_optional:$' "$WF" || die "workflow_dispatch/workflow_call patch failed in $WF"
grep -q '^  "contents": "read"$' "$WF" && grep -q '^  "actions": "read"$' "$WF" && grep -q '^concurrency:$' "$WF" || die "permissions/concurrency patch failed in $WF"
[ "$(grep -c '^      "contents": "write"' "$WF")" = 3 ] || die "job permissions patch failed in $WF"
[ "$(grep -c '^    timeout-minutes: ' "$WF")" = 5 ] || die "timeout patch failed in $WF"
grep -q "pr_run_mode == 'upload' || github.event_name == 'workflow_dispatch') }}\$" "$WF" || die "build-local dispatch patch failed in $WF"
grep -A8 '^  custom-release-packages:$' "$WF" | grep -q -- '- build-global-artifacts$' || die "packages needs patch failed in $WF"
if [[ "${1:-}" == "--check" ]]; then
  if diff -u "$wf_keep" "$WF"; then echo "release.yml is up to date"
  else cp "$wf_keep" "$WF"; echo "release.yml is stale: run packaging/dist-generate.sh" >&2; exit 1; fi
else
  echo "generated $WF"
fi
