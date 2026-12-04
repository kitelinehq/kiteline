#!/usr/bin/env bash
# Release pipeline config, checked locally without GitHub:
#  - `dist plan` (cargo-dist 0.34) plans exactly the 4 targets, and every archive name it plans is the one
#    install/install.sh asks for on that OS/CPU (taken from the installer through a fake uname/curl), with
#    kl, kiteline, LICENSE and NOTICE inside, plus the unified sha256.sum the installer verifies against;
#  - .github/workflows/release.yml is what `dist generate` makes (packaging/dist-generate.sh --check);
#  - every workflow and packaging YAML parses; the reusable release-packages workflow exists;
#  - packaging/build-packages.sh on fake release archives with a fake nfpm: install.sh pointed at the repo,
#    a Homebrew formula with the right checksums that passes `ruby -c`, deb+rpm for amd64 and arm64.
# Skips the dist steps without `dist`, the Ruby checks without `ruby`. Run: tests/e2e/release-config.sh
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd); cd "$ROOT"
. "$ROOT/tests/e2e/release-lib.sh"
W=$(mktemp -d "${TMPDIR:-/tmp}/kl-e2e-relcfg.XXXXXX")
PASS=0; FAIL=0
ok(){ echo "PASS  $1"; PASS=$((PASS+1)); }
bad(){ echo "FAIL  $1"; FAIL=$((FAIL+1)); }
trap 'rm -rf "$W"' EXIT
TARGETS="aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl"
DIST=${DIST:-$(command -v dist || echo "$HOME/.cargo/bin/dist")}

# The archive name install.sh downloads for an OS/CPU, and the checksum file it fetches.
mkdir -p "$W/fake"
printf '#!/bin/sh\ncase "$1" in -s) echo "$FAKE_OS" ;; *) echo "$FAKE_ARCH" ;; esac\n' > "$W/fake/uname"
printf '#!/bin/sh\nfor a; do last=$a; done; echo "$last" >> "$FAKE_LOG"; exit 22\n' > "$W/fake/curl"
printf '#!/bin/sh\necho 0\n' > "$W/fake/sysctl"; chmod +x "$W/fake/"*
want() { : > "$W/urls"
  env -i PATH="$W/fake:/usr/bin:/bin" HOME="$W" FAKE_OS="$1" FAKE_ARCH="$2" FAKE_LOG="$W/urls" KITELINE_INSTALL_DIR="$W/x" sh install/install.sh >/dev/null 2>&1
  sed -n '1s#.*/##p' "$W/urls"; }
INSTALLER_NAMES="$(want Darwin arm64) $(want Darwin x86_64) $(want Linux aarch64) $(want Linux x86_64)"
grep -q 'fetch "$base/sha256.sum"' install/install.sh && ok "installer verifies against sha256.sum" || bad "installer checksum file name changed"

if [ -x "$DIST" ]; then
  "$DIST" plan --output-format=json --no-local-paths > "$W/plan.json" 2>"$W/plan.err" && ok "dist plan succeeds ($("$DIST" --version))" || bad "dist plan: $(tail -5 "$W/plan.err")"
  python3 - "$W/plan.json" "$TARGETS" "$INSTALLER_NAMES" <<'EOF' > "$W/plan-check.txt" 2>&1
import json, sys
plan = json.load(open(sys.argv[1])); targets = sys.argv[2].split(); installer = sorted(sys.argv[3].split())
arts = plan["artifacts"]; bad = []
zips = {k: a for k, a in arts.items() if a.get("kind") == "executable-zip"}
planned = sorted(t for a in zips.values() for t in a["target_triples"])
if planned != sorted(targets): bad.append(f"targets {planned}")
if sorted(zips) != installer: bad.append(f"archive names {sorted(zips)} != installer {installer}")
for name, a in zips.items():
    inside = {x["name"] for x in a.get("assets", [])}
    missing = {"kl", "kiteline", "LICENSE", "NOTICE"} - inside
    if missing: bad.append(f"{name} lacks {sorted(missing)}")
if not any(k == "sha256.sum" and a.get("kind") == "unified-checksum" for k, a in arts.items()): bad.append("no unified sha256.sum")
apps = [r["app_name"] for r in plan["releases"]]
if apps != ["kiteline"]: bad.append(f"releases {apps}")
print("\n".join(bad) or "ok")
EOF
  [ "$(cat "$W/plan-check.txt")" = ok ] && ok "plan: 4 targets, archive names = installer's ($INSTALLER_NAMES), kl+kiteline+LICENSE+NOTICE inside, sha256.sum" \
    || bad "plan vs installer: $(cat "$W/plan-check.txt")"
  DIST="$DIST" packaging/dist-generate.sh --check >"$W/gen.log" 2>&1 && ok "release.yml matches dist generate" || bad "release.yml stale: $(tail -5 "$W/gen.log")"
  git diff --quiet -- .github/workflows/release.yml dist-workspace.toml && ok "dist-generate --check left the tree clean" || bad "dist-generate --check changed files"
else
  echo "SKIP  dist plan / generate (no dist; cargo install cargo-dist --version 0.34.0)"
fi

grep -q 'uses: ./.github/workflows/release-packages.yml' .github/workflows/release.yml && [ -f .github/workflows/release-packages.yml ] \
  && ok "release.yml calls the local release-packages workflow" || bad "custom job reference"
if command -v ruby >/dev/null 2>&1; then
  for y in .github/workflows/*.yml packaging/nfpm.yaml; do
    ruby -ryaml -e 'd = YAML.load_file(ARGV[0]); exit(d.is_a?(Hash) ? 0 : 1)' "$y" 2>"$W/y.err" && ok "YAML parses: $y" || bad "YAML $y: $(cat "$W/y.err")"
  done
  for y in .github/workflows/*.yml; do
    ruby -ryaml -e 'd = YAML.load_file(ARGV[0]); exit((d.key?("on") || d.key?(true)) && d["jobs"].is_a?(Hash) && d["jobs"].all? { |_, j| j["runs-on"] || j["uses"] } ? 0 : 1)' "$y" \
      && ok "workflow shape (on, jobs, runs-on/uses): $y" || bad "workflow shape: $y"
  done
  ruby -ryaml -e '
    d = YAML.load_file(".github/workflows/ci.yml"); j = d["jobs"]
    mac = j["macos"]; gate = mac["if"].to_s
    ok = mac["strategy"]["matrix"]["os"].sort == %w[macos-13 macos-14] &&
      %w[workflow_dispatch schedule refs/tags/].all? { |w| gate.include?(w) } && !gate.include?("pull_request") &&
      j["linux"]["if"].nil? && j["linux-release-binary"]["steps"].any? { |s| s["run"].to_s.include?("tests/linux/systemd.sh") } &&
      j["linux-release-binary"]["steps"].any? { |s| s["run"].to_s.include?("tests/e2e/install.sh") }
    exit(ok ? 0 : 1)' && ok "ci.yml: Ubuntu always; macos-14 + macos-13 only on dispatch/schedule/tags; release binary: install + systemd" || bad "ci.yml job layout"
else
  echo "SKIP  YAML checks (no ruby)"
fi

grep -q '^\[profile.dist\]' Cargo.toml && ok "Cargo.toml has the dist profile (dist builds with --profile dist)" || bad "no [profile.dist] in Cargo.toml"
n=0; while read -r t; do [[ -z "$t" || "$t" == \#* ]] && continue; [ -x "tests/e2e/$t.sh" ] || { bad "MODEL_FREE lists $t but tests/e2e/$t.sh is not executable"; n=1; }; done < tests/e2e/MODEL_FREE
[ $n = 0 ] && ok "every tests/e2e/MODEL_FREE entry is an executable script"

# build-packages.sh on fake archives with a fake nfpm that checks its inputs.
for t in $TARGETS; do make_release "$W/rel" "$W/fake/sysctl" "$t"; done
cat > "$W/nfpm" <<'EOF'
#!/bin/sh
# fake nfpm: package --config nfpm.yaml --packager P --target DIR
[ "$1" = package ] && [ "$3" = nfpm.yaml ] && [ -f nfpm.yaml ] || { echo "bad args $*"; exit 1; }
for f in kl kiteline LICENSE NOTICE; do [ -f "stage/$f" ] || { echo "no stage/$f"; exit 1; }; done
[ -x stage/kl ] && [ -n "$VERSION" ] && [ -n "$ARCH" ] || { echo "env/mode"; exit 1; }
echo "$5 $ARCH $VERSION" >> "$NFPM_LOG"
case "$5" in deb) n="kiteline_${VERSION}_$ARCH.deb" ;; rpm) n="kiteline-$VERSION-1.$ARCH.rpm" ;; esac
echo fake > "$7/$n"
EOF
chmod +x "$W/nfpm"
NFPM="$W/nfpm" NFPM_LOG="$W/nfpm.log" packaging/build-packages.sh "$W/rel" "$W/out" 9.8.7 example/kiteline-fork >"$W/bp.log" 2>&1 \
  && ok "build-packages.sh runs" || bad "build-packages: $(cat "$W/bp.log")"
[ "$(sort "$W/nfpm.log" 2>/dev/null | tr '\n' ,)" = "deb amd64 9.8.7,deb arm64 9.8.7,rpm amd64 9.8.7,rpm arm64 9.8.7," ] \
  && ok "nfpm: deb + rpm for amd64 and arm64" || bad "nfpm calls: $(cat "$W/nfpm.log" 2>/dev/null)"
grep -q '^REPO="example/kiteline-fork"$' "$W/out/install.sh" && sh -n "$W/out/install.sh" && ok "release install.sh points at the building repo" || bad "install.sh REPO"
diff <(grep -v '^REPO=' install/install.sh) <(grep -v '^REPO=' "$W/out/install.sh") >/dev/null && ok "release install.sh otherwise identical" || bad "install.sh changed beyond REPO"
f="$W/out/kiteline.rb"; n=0
for t in $TARGETS; do grep -qF "sha256 \"$(sha256_of "$W/rel/kiteline-$t.tar.gz")\"" "$f" && grep -qF "releases/download/v9.8.7/kiteline-$t.tar.gz\"" "$f" && n=$((n+1)); done
[ $n = 4 ] && grep -q 'version "9.8.7"' "$f" && ok "formula: version, 4 URLs and checksums" || bad "formula ($n/4): $(cat "$f")"
if command -v ruby >/dev/null 2>&1; then ruby -c "$f" >/dev/null && ok "formula: ruby -c" || bad "formula syntax"; fi
[ -f "$W/out/kiteline.rb.sha256" ] && [ -f "$W/out/kiteline_9.8.7_amd64.deb.sha256" ] && ok "a .sha256 next to every package" || bad "package checksums: $(ls "$W/out")"
rm "$W/rel/kiteline-x86_64-apple-darwin.tar.gz"
if ! packaging/homebrew/gen-formula.sh 1.0.0 https://example.com "$W/rel" >/dev/null 2>"$W/gf.err" && grep -q missing "$W/gf.err"; then
  ok "formula generator refuses a missing archive"; else bad "formula without an archive: $(cat "$W/gf.err")"; fi

echo; echo "$PASS passed, $FAIL failed"
[ "$FAIL" = 0 ]
