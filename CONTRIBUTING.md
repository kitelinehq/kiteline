# Contributing to Kiteline

Thanks for helping. Kiteline is a small Rust workspace (`kl` / `kiteline` binaries) plus a phone web app
(`web/`, plain HTML/CSS/JS embedded into the binary). This page covers how to build, test and send a change.

## Ground rules

- Be kind; see the [Code of Conduct](CODE_OF_CONDUCT.md). Report conduct problems to conduct@kiteline.dev.
- **Security issues: do not open a public issue.** Report them privately as described in
  [SECURITY.md](SECURITY.md) (GitHub private vulnerability reporting or security@kiteline.dev).
- Open an issue before a large change (new adapter, new command, protocol change) so we can agree on the
  shape first. Small fixes can go straight to a pull request.
- By contributing you agree your work is licensed under Apache-2.0 (see `LICENSE`).

## Build and test

Needs Rust (see `rust-version` in `Cargo.toml`), Node.js (for the phone UI test) and tmux (for the e2e scripts).

```sh
cargo build -p kiteline                      # target/debug/kl and target/debug/kiteline
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                       # unit + API tests
tests/smoke.sh                               # the real binary over HTTP
(cd web/test && npm install && node ui.test.js)   # phone UI end to end (jsdom)
tests/e2e/fake-send.sh                       # e2e scripts: fake agents in tmux, no real model
```

Every model-free e2e script is listed in `tests/e2e/MODEL_FREE` and runs in CI. Tests never call a real
model or a paid API: use the fake agent (`tests/fake-agent`), fake CLIs and local mock servers. Use a
throwaway `KITELINE_HOME` under `/tmp` and local ports; never `kl install` from a test on your own machine.

## Pull requests

- One topic per pull request, with tests that fail without the change.
- Update the docs you touch: `README.md` (command table) and `docs/<feature>.md`.
- CI must pass: Ubuntu on every pull request; macOS and the release-binary checks run on tags and nightly.
- No personal data in code, tests, fixtures or commit messages: use `$HOME`, `example.com`, `alice`.

## Adapters (new coding agents)

An adapter teaches Kiteline to watch and answer one coding agent. Open an issue with the "Adapter request"
template first: we need the agent's version, where it keeps its transcripts, how it asks for approval and
whether it has a local server or only a terminal UI.

## Releases

Maintainers cut releases with a version tag; see [docs/release.md](docs/release.md).
