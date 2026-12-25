# Repokit

Repokit is a Rust CLI that maps polyglot repositories and checks documentation and architecture.

- Start with [docs/CODEMAP.md](docs/CODEMAP.md) for the source map and [README.md](README.md) for CLI usage and configuration.
- Reuse existing parsers, rules and output formats. Add a regression test for behavior changes.
- Keep generated maps current by running sync after source changes.

Run from the repository root:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo run --locked -- sync
cargo run --locked -- check
```
