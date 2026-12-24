# repokit

repokit maps code and checks documentation and architecture in polyglot repositories. It indexes Go, TypeScript, TSX, Python and Rust with tree-sitter and reads SQL migrations, OpenAPI JSON and ADRs.

The `scripts/repokit` wrapper downloads the pinned binary for your OS and architecture into `~/.cache/repokit/<version>/` and verifies it against `SHA256SUMS.txt`. The wrapper runs without Rust, Python or Node.

## Set up a repository

```sh
mkdir -p scripts
curl -fsSL https://raw.githubusercontent.com/ArtefactoO/repokit/main/wrapper/repokit -o scripts/repokit
chmod +x scripts/repokit
./scripts/repokit init
./scripts/repokit audit
./scripts/repokit sync
```

`init` detects the stack and generates `.repokit.toml`, agent instructions and hooks, and `docs/CODEMAP.md`. Review the generated configuration before committing it.

## Commands

| Command | What it does |
|---|---|
| `repokit codemap [--check]` | Generate or verify CODEMAP.md. |
| `repokit check [--base <ref>]` | Verify CODEMAP.md and run doc-lint and arch-lint in read-only mode. |
| `repokit sync [--base <ref>] [--ratchet]` | Regenerate CODEMAP.md and run doc-lint and arch-lint. With `--ratchet`, tighten file-size allowances first. |
| `repokit doc-lint` | Check documentation paths, anchors, line references and AGENTS.md budgets. |
| `repokit arch-lint [--base <ref>]` | Run the configured architectural checks. |
| `repokit ratchet [--check]` | Tighten file-size allowances. With `--check`, report possible reductions and exit nonzero without writing. |
| `repokit audit` | Report gaps in agent guides, hooks, CI and architectural coverage. |
| `repokit impact --base origin/main [--brief]` | Show changed modules, transitive dependents, frontend API consumers and contract changes. Use `--brief` for a Markdown review brief with size-critical files and required reading. |
| `repokit merge-codemap <base> <ours> <theirs> [output]` | Accept identical maps during a Git merge. With an explicit output path, regenerate a map from the current source tree. |
| `repokit symbols <query>` | Search symbols in the source index. |
| `repokit doctor` | Check configured developer tools. |

## Check configuration

**CODEMAP.md.** The map includes modules and symbols, imports, configured frontend routes and API consumers, OpenAPI or Go routes, SQL tables, environment variable names, package scripts and ADRs. `codemap.strip_dead_doc_refs` defaults to `true` and removes missing docs, contract and ADR references from extracted module summaries. Explicit `codemap.module_notes` appear as written.

**Documentation.** `doc-lint` checks links and backtick paths, verifies front-matter `anchors` against the source index and enforces `AGENTS.md` line budgets. Use `<!-- ref-line-ok -->` for an intentional file-and-line reference. Included file symlinks are checked once per canonical target. Directory symlinks are skipped.

**Architecture.** `[[arch_lint.rules]]` supports forbidden imports, regex patterns, per-rule `allow_files` and the `arch-ok` marker. With `arch_lint.forbid_cycles` enabled, use `allow_cycle_modules` to exempt modules or `allow_cycle_edges = ["web/src/api -> web/src/components"]` to exempt specific directed edges. Audit and arch-lint also exempt an edge when every import implementing it is covered by a matching rule's `allow_files`. Use `[arch_lint.env_sync]` to compare environment variables referenced by source code with an example env file.

**Comments.** `[arch_lint.comments]` supports `max_block_lines`, `forbid_banners`, `check_doc_refs`, `require_inline_tags` and `forbid_commented_code`. Reference checks cover paths such as `docs/setup.md`, `contracts/device.yaml`, shorthand such as `docs/05 §11`, and `ADR-0005` when `codemap.adrs_dir` is set. Checks cover standalone line comments and C-style blocks in supported languages. Documentation blocks are exempt from inline tags and the commented-code heuristic. Use `comment-ok` or `arch-ok` to exempt a block.

**File sizes.** `[arch_lint.file_size.allow_max]` tracks per-file ceilings above `max_lines`. `strict_ratchet` defaults to `true` and reports obsolete allowances when files reach the common budget. An allowance that can shrink by 20 lines or more gets an informational message. `ratchet` removes allowances for deleted or under-budget files and tightens the remaining ceilings in that table, preserving TOML comments.

**Duplicate functions.** `[arch_lint.duplicates]` uses `min_lines = 18` and `similarity = 1.0` by default. Set `normalize_literals = true` to normalize string and number values. Use a similarity threshold from `0.5` through `1.0`. Values below `1.0` compare sets of five consecutive AST tokens with Jaccard similarity.

**SQL migrations.** Enable `[arch_lint.sql_safety]` to check PostgreSQL migrations through the Goose Up section. `migrations_dir` falls back to `codemap.migrations_dir`. The table enables all five rules by default. Toggle rules with `forbid_not_null_without_default`, `forbid_drop_table`, `forbid_drop_column`, `forbid_index_without_concurrently` and `forbid_alter_column_type`. A regular index is permitted after its table has been created in the same migration. Use `allow_files` for legacy migration globs or `-- sql-ok` on a statement's line or immediately above it for a specific exception.

For comments and SQL, `only_changed = true` restricts the check to current Git changes. Comments are checked on added or edited lines. SQL checks run on the full Up section of each changed migration. `arch-lint`, `check` and `sync` accept `--base <ref>` (alias `--changed-base`) to include committed changes since the merge base. Staged, unstaged and untracked changes are included. Without a base, the checks use worktree changes against HEAD. A comment-specific default can be set with `arch_lint.comments.only_changed_base`.

## CODEMAP.md merge driver

Put this in `.gitattributes` and configure the driver in each clone:

```gitattributes
docs/CODEMAP.md merge=repokit-codemap
```

```sh
git config merge.repokit-codemap.driver './scripts/repokit merge-codemap %O %A %B'
```

The three-argument Git driver accepts identical input maps. When the maps differ it leaves the current-side file intact and returns a conflict. After resolving the source changes, run `repokit sync` and stage `docs/CODEMAP.md`. The explicit four-argument form runs standalone generation against the current source tree and aborts when it detects source conflict markers.

## Review a change

```sh
./scripts/repokit impact --base origin/main --brief
```

The brief shows changed files and modules, transitive dependents, OpenAPI endpoint and schema changes, migration DDL, added or removed environment variable names, files at 85% of their line budget within the configured source directories or with an explicit allowance, affected frontend consumers, and relevant guides and ADRs. OpenAPI endpoint removals, removed schema fields, narrowed enums and newly required request fields carry a `BREAKING` marker. Newly required response-only fields are marked `[response]`. OpenAPI output is capped at 200 findings. A truncated section ends with `... truncated`. Required reading uses `[[impact.doc_owners]]`, nearby `AGENTS.md` files and ADR references found in changed files and their guides.

## CI integration

### GitHub Actions

```yaml
jobs:
  repokit:
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@v5
      - run: ./scripts/repokit check
```

### GitLab CI

```yaml
repokit:
  image: alpine:3.21
  script:
    - apk add --no-cache curl tar
    - ./scripts/repokit check
```

For a base-scoped check in CI, fetch the base ref and enough history to compute its merge base with HEAD.

## Agent integration

`repokit init` installs Stop hooks for Antigravity (`.agents/hooks.json`), Claude Code (`.claude/settings.json`) and Codex (`.codex/hooks.json`). They call `repokit hook-stop --format agy|claude|codex --sync` to refresh CODEMAP.md and run doc-lint and arch-lint when the worktree has changed.

Add these pointers to your repository's `AGENTS.md`:

```markdown
- Start with [docs/CODEMAP.md](docs/CODEMAP.md) for modules, imports, routes, tokens, API endpoints and database tables.
- Run `./scripts/repokit sync` before committing to refresh the map and run doc-lint and arch-lint.
```

## Example configurations

- [Go, React/Vite and PostgreSQL](examples/go-ts.toml)
- [FastAPI and React/Expo](examples/python-tsx.toml)
- [Rust workspace, TypeScript clients and PostgreSQL](examples/rust-ts.toml)

## Upgrade or build from source

Update `REPOKIT_VERSION` in your repository's `scripts/repokit` to select a release. To build from source:

```sh
cargo fmt --check
cargo check --locked
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release --locked
```
