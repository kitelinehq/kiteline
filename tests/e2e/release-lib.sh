# Shared helpers for the release e2e scripts (install.sh, upgrade.sh). Source it; needs bash, python3, tar.
# Fake releases use the same layout as cargo-dist: kiteline-<target>.tar.gz holding
# kiteline-<target>/{kl,kiteline,README.md,LICENSE,NOTICE},
# plus sha256.sum with "<sha256> *<file>" lines.

# The release target the installer picks on this machine.
host_target() {
  local os arch
  case "$(uname -s)" in Darwin) os=apple-darwin ;; Linux) os=unknown-linux-musl ;; *) os=unknown ;; esac
  arch=$(uname -m)
  if [ "$(uname -s)" = Darwin ] && [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then arch=arm64; fi
  case "$arch" in x86_64 | amd64) arch=x86_64 ;; arm64 | aarch64) arch=aarch64 ;; esac
  echo "$arch-$os"
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d ' ' -f 1; else shasum -a 256 "$1" | cut -d ' ' -f 1; fi
}

# make_release DIR KL_BIN [TARGET]: a release folder for TARGET (default: this machine) with one archive
# (kl and kiteline are the same multi-call binary) and sha256.sum.
make_release() {
  local dir=$1 bin=$2 target=${3:-$(host_target)} stage
  stage=$(mktemp -d "${TMPDIR:-/tmp}/kl-rel.XXXXXX")
  mkdir -p "$dir" "$stage/kiteline-$target"
  cp "$bin" "$stage/kiteline-$target/kl"
  ln "$stage/kiteline-$target/kl" "$stage/kiteline-$target/kiteline"   # tar stores it once: a smaller, faster fixture
  for f in README.md LICENSE NOTICE; do echo "release fixture" > "$stage/kiteline-$target/$f"; done   # as dist packs them
  tar -czf "$dir/kiteline-$target.tar.gz" -C "$stage" "kiteline-$target"
  rm -rf "$stage"
  (cd "$dir" && for f in kiteline-*.tar.gz; do printf '%s *%s\n' "$(sha256_of "$f")" "$f"; done > sha256.sum)
}

# make_old_binary SRC DST: a copy of SRC that reports an older version (its kl_core version record
# `KITELINE_VERSION=<v>;` patched in place with a same-length older version; re-signed ad hoc on macOS, which Apple silicon requires). Prints the old version.
make_old_binary() {
  local src=$1 dst=$2 cur old
  cur=$("$src" --version | awk '{print $2}')
  old=$(python3 -c '
import sys
v = sys.argv[1]
old = "0.0.0" + ("-" + "o" * (len(v) - 6) if len(v) > 6 else "")
assert len(old) == len(v) and old != v, (v, old)
print(old)' "$cur")
  python3 -c '
import sys
src, dst, cur, old = sys.argv[1:]
rec = lambda v: f"KITELINE_VERSION={v};".encode()   # kl_core::VERSION_RECORD; VERSION is a slice of it
b = open(src, "rb").read()
n = b.count(rec(cur))
assert n > 0, "version record not found"
b = b.replace(rec(cur), rec(old))
assert b.count(rec(old)) == n
open(dst, "wb").write(b)' "$src" "$dst" "$cur" "$old"
  chmod 755 "$dst"
  if [ "$(uname -s)" = Darwin ]; then codesign -f -s - "$dst" >/dev/null 2>&1 || true; fi
  echo "$old"
}

# A static file server like `python3 -m http.server`, plus redirects: a request for PATH answers
# 302 -> (content of DIR/PATH.redirect) when that file exists (GitHub's releases/latest -> releases/tag/<tag>).
SERVE_PY='
import functools, http.server, os, sys
class H(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        r = self.translate_path(self.path.split("?")[0]) + ".redirect"
        if os.path.isfile(r):
            self.send_response(302); self.send_header("Location", open(r).read().strip()); self.end_headers(); return
        super().do_GET()
http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[2])), functools.partial(H, directory=sys.argv[1])).serve_forever()
'

# serve DIR: static HTTP server on 127.0.0.1 with .redirect support (above). Sets SERVE_PID and SERVE_URL.
serve() {
  local dir=$1 port i
  for _ in 1 2 3 4 5; do
    port=$((30000 + RANDOM % 20000))
    python3 -I -c "$SERVE_PY" "$dir" "$port" >/dev/null 2>&1 &
    SERVE_PID=$!
    SERVE_URL="http://127.0.0.1:$port"
    for i in $(seq 1 50); do
      curl -fs -o /dev/null "$SERVE_URL/" 2>/dev/null && return 0
      kill -0 "$SERVE_PID" 2>/dev/null || break
      sleep 0.1
    done
    kill "$SERVE_PID" 2>/dev/null
  done
  echo "could not start a local HTTP server" >&2
  return 1
}
