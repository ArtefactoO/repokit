# repokit

repokit maps code and checks documentation and architecture in polyglot repositories. It indexes Go, TypeScript, TSX, Python and Rust with tree-sitter and reads SQL migrations, OpenAPI JSON and ADRs.

The `scripts/repokit` wrapper downloads the pinned binary for your OS and architecture into a cache keyed by the release repository, version, OS and architecture under `~/.cache/repokit/` and verifies it against `SHA256SUMS.txt`. The wrapper runs without Rust, Python or Node.

## Set up a repository

```sh
mkdir -p scripts
curl -fsSL https://raw.githubusercontent.com/ArtefactoO/repokit/v0.5.8/wrapper/repokit -o scripts/repokit
chmod +x scripts/repokit
./scripts/repokit init
./scripts/repokit audit
./scripts/repokit sync
```

`init` detects the stack and generates `.repokit.toml`, agent instructions and hooks, and `docs/CODEMAP.md`. Review the generated configuration before committing it.

When `init` finds `dev-mock/` at the repository root or under `web/`, `ui/` or `frontend/`, it excludes mock sources from the code map and adds an architecture rule blocking application imports into those directories. The generated agent guide asks for mock updates and contract tests when the API changes.

When `init` finds literal tour selectors under an application source directory, it fills in and enables `[onboarding_tours]`. If it finds only target markers or onboarding files, it leaves the section disabled until you provide the tour configuration. Other projects get a commented example.

## Commands

| Command | What it does |
|---|---|
| `repokit codemap [--check]` | Generate or verify CODEMAP.md. |
| `repokit check [--fix] [--base <ref>]` | Verify CODEMAP.md and run doc-lint, arch-lint and configured release-note and onboarding checks. With `--fix`, regenerate the map as in `sync`. |
| `repokit sync [--base <ref>] [--ratchet]` | Regenerate CODEMAP.md and run the same checks as `check`. With `--ratchet`, tighten file-size allowances after writing the map. |
| `repokit install-hooks [--sync] [--force]` | Install a Git pre-commit hook that runs `check`, or runs `sync` and stages the map after success. |
| `repokit doc-lint` | Check documentation paths, anchors, line references and AGENTS.md budgets. |
| `repokit arch-lint [--base <ref>]` | Run the configured architectural checks. |
| `repokit ratchet [--check]` | Tighten file-size allowances. With `--check`, report possible reductions and exit nonzero without writing. |
| `repokit audit` | Report gaps in agent guides, hooks, CI and architectural coverage, and show the test pyramid. |
| `repokit impact --base origin/main [--brief]` | Show changed modules, transitive dependents, frontend API consumers and contract changes. Use `--brief` for a Markdown review brief with size-critical files and required reading. |
| `repokit impact [--base <ref>] --affected [--affected-format raw|go|vitest|pytest]` | Print sorted test target paths, one per line. |
| `repokit merge-codemap <base> <ours> <theirs> [output]` | Accept identical maps during a Git merge. With an explicit output path, regenerate a map from the current source tree. |
| `repokit symbols <query>` | Search symbols in the source index. |
| `repokit doctor` | Check configured developer tools. |

## Git pre-commit hook

Run `repokit install-hooks` to install `.githooks/pre-commit` and set `core.hooksPath = .githooks` in the shared Git configuration. Linked worktrees inherit this setting. Commit the generated hook so it is available in each worktree that checks out the file. The hook uses an executable `scripts/repokit` when present and falls back to `repokit` on PATH.

The default hook runs read-only `check` and blocks a commit if the map is stale or a lint check fails. Install with `--sync` to refresh the map and stage it after all checks pass. Sync generates the map from the working copy, so prefer the default check mode when staging partial changes. Use `--config` with `install-hooks` to select a configuration file inside the current worktree. The hook resolves project paths relative to that file’s directory. Rerunning the command updates a generated hook. Use `--force` to replace a handwritten hook or a custom `core.hooksPath`.

## Reports

The report formats and affected test targets require repokit v0.5.0 or later. Check the version used by your pinned wrapper.

`check`, `doc-lint`, `arch-lint` and `sync` accept `--format text|json|github|gitlab`. The default is the human-readable `text` output. JSON returns `ok`, the total `count`, `warnings` and `issues` with a `severity` on each issue. GitHub mode emits Actions error and warning annotations, and GitLab mode emits a Code Quality JSON array with stable fingerprints and `major` or `minor` severity. Errors cause a nonzero exit in every format. Warnings are advisory.

Use `--report-out <path>` to atomically replace a report file and print a short summary to standard output. Without that option, machine-readable reports go to standard output.

Reports written with `--report-out` can use an explicit absolute path and create missing parent directories. The report file and its parent directories must be free of symlinks. Automatic writes use targets inside the project.

## Check configuration

Unrecognized keys in `.repokit.toml`, including nested settings, are configuration errors.

**CODEMAP.md.** The map includes modules and symbols, imports, configured frontend routes and API consumers, OpenAPI or Go routes, SQL tables, environment variable names, package scripts and ADRs. `codemap.strip_dead_doc_refs` defaults to `true` and removes missing docs, contract and ADR references from extracted module summaries. `codemap.exclude_dirs` omits exact repository-relative directory trees. `codemap.exclude_patterns` matches path substrings. Explicit `codemap.module_notes` appear as written. If the destination contains a handwritten map, `sync` stops before writing the map or changing file-size allowances. Run `repokit codemap` to replace it explicitly.

**Documentation.** `doc-lint` checks links and backtick paths, verifies front-matter `anchors` against the source index and enforces `AGENTS.md` line budgets. Use `<!-- ref-line-ok -->` for an intentional file-and-line reference. Included file symlinks are checked once per canonical target. Directory symlinks are skipped. Set `doc_lint.exclude = ["docs/adr/**"]` to skip matching paths from `doc_lint.include`. Globs match repository-relative paths before file symlinks are grouped.

**Audit.** Set `audit.allow_orphan_modules = ["tools/importer"]` to omit selected directories from the orphan-module recommendation. Entries match exact normalized paths from the repository root and must omit parent traversal. Cycle and impact analysis still includes those modules.

**Architecture.** `[[arch_lint.rules]]` supports forbidden imports, regex patterns, per-rule `allow_files` and the `arch-ok` marker. Rules default to `severity = "error"`. Set `severity = "warn"` on a rule to report its findings without failing the check. With `arch_lint.forbid_cycles` enabled, use `allow_cycle_modules` to exempt modules or `allow_cycle_edges = ["web/src/api -> web/src/components"]` to exempt specific directed edges. Audit and arch-lint also exempt an edge when every import implementing it is covered by a matching rule's `allow_files`. Use `[arch_lint.env_sync]` to compare environment variables referenced by source code with an example env file.

Rules default to `scope = "code"`, which scans `codemap.include_dirs` and honors `codemap.exclude_dirs` and `codemap.exclude_patterns`. Use `scope = "repo"` to scan from the repository root, including docs, configuration and source files excluded from the code map. Both scopes respect Git ignores and skip symlinks. Use `from` and `allow_files` to select the paths checked by each rule.

`forbid_imports` matches globs against the resolved internal module, the normalized repository-relative path of a relative import, and the original specifier. For example, `["**/dist/**", "@pkg/core/**", "lodash"]` can match generated paths, asset imports, and external or workspace packages. Each import produces at most one finding per rule. The dependency graph still uses internal modules.

**Comments.** `[arch_lint.comments]` supports `max_block_lines`, `forbid_banners`, `check_doc_refs`, `require_inline_tags` and `forbid_commented_code`. Reference checks cover paths such as `docs/CODEMAP.md`, `contracts/device.yaml`, shorthand such as `docs/05 §11`, and `ADR-0005` when `codemap.adrs_dir` is set. Checks cover standalone line comments and C-style blocks in supported languages. Documentation blocks are exempt from inline tags and the commented-code heuristic. Use `comment-ok` or `arch-ok` to exempt a block.

**File sizes.** `[arch_lint.file_size.allow_max]` tracks per-file ceilings above `max_lines`. `strict_ratchet` defaults to `true` and reports obsolete allowances when files reach the common budget. An allowance that can shrink by 20 lines or more gets an informational message. `ratchet` removes allowances for deleted or under-budget files and tightens the remaining ceilings in that table, preserving TOML comments.

**Duplicate functions.** `[arch_lint.duplicates]` uses `min_lines = 18` and `similarity = 1.0` by default. Set `normalize_literals = true` to normalize string and number values. Use a similarity threshold from `0.5` through `1.0`. Values below `1.0` compare sets of five consecutive AST tokens with Jaccard similarity.

**SQL migrations.** Enable `[arch_lint.sql_safety]` to check PostgreSQL migrations through the Goose Up section. `migrations_dir` falls back to `codemap.migrations_dir`. The table enables all five rules by default. Toggle rules with `forbid_not_null_without_default`, `forbid_drop_table`, `forbid_drop_column`, `forbid_index_without_concurrently` and `forbid_alter_column_type`. A regular index is permitted after its table has been created in the same migration. Use `allow_files` for legacy migration globs or `-- sql-ok` on a statement's line or immediately above it for a specific exception.

**Test speed.** Enable `[arch_lint.test_hygiene]` to flag fixed waits in Go, JavaScript/TypeScript, Python and Rust test files under `codemap.include_dirs`. Test files are scanned even when excluded from the codemap. Zero-duration yields are allowed. Set `forbid_fixed_sleep = false` to disable the rule, or use `allow_files` globs and `test-ok` or `arch-ok` comments to exempt intentional waits. Audit counts unit and integration/E2E files using their paths and markers such as `playwright` or `TEST_DATABASE_URL`.

**Security.** Enable `[arch_lint.security]` to check non-test source files. Its six rules default to enabled and can be toggled with `forbid_secrets`, `forbid_insecure_tls`, `forbid_default_http_client`, `forbid_unsafe_dom`, `forbid_unsafe_python` and `forbid_sql_concat`. Diagnostics omit matched secret values. Use `allow_files` globs or `sec-ok` and `arch-ok` comments for reviewed exceptions.

For infrastructure literals, `forbid_hardcoded_dsn` flags connection strings and `forbid_hardcoded_hosts` flags loopback and private IPv4 addresses. `forbid_hardcoded_urls` adds HTTP and HTTPS origins and skips standard namespace hosts. `allow_hosts` applies to the host and URL checks. `init` enables the DSN and host checks and adds `forbid_sql_without_ctx` for Go projects. These rules default to disabled in existing configurations.

**React Query.** `[arch_lint.query_keys]` matches literal root keys used by cache operations against literal `queryKey` definitions in TypeScript. `scan_dirs` defaults to `frontend.api_scan_dirs` when omitted or empty. Use `allow_keys` for keys defined outside the scanned sources, `allow_files` for path globs, or a `query-ok` or `arch-ok` comment for a local exception.

**Enum and dictionary sync.** For each `[[arch_lint.enum_sync]]` rule, give it a `name` and choose either `source_files` globs with a `source_pattern` regex, or `source_openapi_enum = "SchemaName.propertyName"` from `codemap.openapi`. Set `target_file` and `target_pattern`. Both regexes use group 1 for the key. `source_openapi_enum` uses the final dot to separate the schema name from one direct property. Both schema and property can resolve local JSON Pointer references such as `#/components/schemas/ActionKind`. Resolution is limited to 64 references and detects cycles. By default, the check reports source keys missing from the target. Set `bidirectional = true` to also report target keys missing from the source at their first occurrence. Use `ignore` to exempt keys in either direction and `reason` to explain the rule in diagnostics.

**Route guards.** Each `[[arch_lint.route_guards]]` rule provides a `name`, `files` globs, a `route_pattern` regex with the route in group 1, and `require_any` patterns. The check looks for at least one guard within the registration or handler, including a named handler in the same file when it can resolve it. Use optional capture group 2 in `route_pattern` to identify a handler argument explicitly when registration takes trailing options. Set `window_lines` to change the default 50-line limit. Use `allow_routes` globs or a `guard-ok` or `arch-ok` comment on the registration to exempt a route. See the [Go](examples/go-ts.toml) and [FastAPI](examples/python-tsx.toml) examples.

For architecture rules, comments, SQL, test hygiene and security, `only_changed = true` restricts the check to current Git changes. Comments are checked on added or edited lines. Architecture rules, SQL, test hygiene and security scan the relevant contents of each changed file. `arch-lint`, `check` and `sync` accept `--base <ref>` (alias `--changed-base`) to include committed changes since the merge base. Staged, unstaged and untracked changes are included. Without a base, the checks use worktree changes against HEAD. A comment-specific default can be set with `arch_lint.comments.only_changed_base`.

## Release notes

Add `[release_notes]` to validate release notes during `check`, `sync` and the Git pre-commit and agent Stop hooks. Omit the section or set `enabled = false` to disable the check.

```toml
[release_notes]
path = "src/release-notes.json"
locales = ["ru", "en"]
require_on_change = true
ignore_paths = ["docs/**"]
missing_behavior = "warn"
severity = "error"
```

The example shows the defaults except for `ignore_paths`, which defaults to an empty list. The file is a JSON array with a unique kebab-case `id`, a calendar `date` in YYYY-MM-DD format and an optional `version` in each entry. Configure at least one locale and provide nonempty text for each one. Within an entry, use either a string for every locale or arrays of the same length for every locale, and provide different text for each locale.

When significant files change, add an entry with both a new ID and new localized text. The check compares notes with HEAD for worktree changes or the given ref when using `--base`. It ignores the notes file, the generated code map and paths matching `ignore_paths` when deciding whether changes require an entry. Set `require_on_change = false` to validate the file alone. Use `severity = "warn"` for advisory schema and entry findings, or `missing_behavior = "error"` to require the file.

## Onboarding tours

The onboarding guard is available in repokit v0.5.7 and later. Enable `[onboarding_tours]` to check selectors and messages during `check`, `sync` and the Git pre-commit and agent Stop hooks. The guard defaults to disabled.

```toml
[onboarding_tours]
enabled = true
config_paths = ["web/src/onboarding.ts"]
source_roots = ["web/src"]
prop_names = ["tour"]
allow_unused = ["e2e-settings"]
allow_missing = ["shared-help"]
message_paths = ["web/src/i18n/onboarding/*.json"]
forbid_terms = ["legacy dashboard"]
check_yo = false
severity = "error"
```

Selectors such as `[data-tour="settings"]` must match a literal `data-tour` attribute in the UI or a literal value on a prop listed in `prop_names`. Quoted attributes and JSX string expressions both work. In v0.5.8 and later, ternaries such as `data-tour={smallScreen ? undefined : "search"}` and logical AND expressions such as `tour={enabled && "panel"}` contribute their literal result branches. For a template expression such as ``data-tour={`row-${id}`}``, selectors starting with `row-` count as matched. Every static target must be used by a tour or listed in `allow_unused`. Use `allow_missing` for known target IDs provided outside the scanned sources, such as a shared library component or a helper step with a separate CSS selector.

Configure helpers in v0.5.8 and later to infer target IDs from standalone function calls in JavaScript and TypeScript tour configuration files.

```toml
[[onboarding_tours.helpers]]
name = "step"

[[onboarding_tours.helpers]]
name = "destination"
arg = 0
suffix = "-heading"

[[onboarding_tours.helpers]]
name = "tabStep"
prefix = "tab-"

[[onboarding_tours.helpers]]
name = "tour"
variadic_from = 2
```

Argument indices start at zero. `arg` defaults to zero. Set `variadic_from` to take every nonempty string literal argument starting at that index. Optional `prefix` and `suffix` default to empty strings. When the call supplies an explicit `[data-tour="..."]` selector, the guard uses that selector by default. Set `skip_when_explicit_selector = false` to keep inferred IDs as well.

Use repository-relative files or globs in `config_paths` and `message_paths`, and directories in `source_roots`. The guard scans JavaScript, TypeScript, JSX and HTML sources for targets and skips test files. It reads string literals in JavaScript, TypeScript and JSON for selectors and wording. JavaScript, TypeScript and JSON string escapes are decoded before checking their text. Target discovery skips comments, the contents of HTML script, style, textarea and title elements, and CDATA in SVG and MathML. `forbid_terms` matches whole words or phrases case-insensitively. `check_yo` flags `ё` and `Ё` in strings from both path lists. Use `severity = "warn"` for advisory findings. Successful text runs print one onboarding summary with the count of distinct selector targets.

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

The brief shows changed files and modules, transitive dependents, OpenAPI endpoint and schema changes, migration DDL, added or removed environment variable names, dependency changes from Go, npm, Cargo and Python manifests, files at 85% of their line budget within the configured source directories or with an explicit allowance, affected frontend consumers, and relevant guides and ADRs. OpenAPI endpoint removals, removed schema fields, narrowed enums and newly required request fields carry a `BREAKING` marker. Newly required response-only fields are marked `[response]`. OpenAPI output is capped at 200 findings. A truncated section ends with `... truncated`. Required reading uses `[[impact.doc_owners]]`, nearby `AGENTS.md` files and ADR references found in changed files and their guides.

The brief adds an informational coverage signal when OpenAPI, migrations or security-sensitive paths change and the diff contains no test files. Use `impact.security_paths` to add repository-specific security globs.

Use `--affected` to get only changed modules and their transitive dependents. The default `raw` format prints all affected module paths. `go` prints Go package paths prefixed with `./` (or `.` for the root), `vitest` selects JavaScript/TypeScript paths and `pytest` selects Python paths. The command succeeds with empty output if there are no matching targets.

```sh
targets=$(./scripts/repokit impact --base origin/main --affected --affected-format go)
if [ -n "$targets" ]; then
  printf '%s\n' "$targets" | while IFS= read -r target; do
    go test "$target" || exit
  done
fi
```

## CI integration

### GitHub Actions

```yaml
on: pull_request

jobs:
  repokit:
    runs-on: ubuntu-24.04
    timeout-minutes: 5
    steps:
      - uses: actions/checkout@v5
        with:
          fetch-depth: 0
      - run: ./scripts/repokit check --base "$BASE_SHA" --format github
        env:
          BASE_SHA: ${{ github.event.pull_request.base.sha }}
```

### GitLab CI

```yaml
repokit:
  image: alpine:3.21
  rules:
    - if: '$CI_PIPELINE_SOURCE == "merge_request_event"'
  variables:
    GIT_DEPTH: "0"
  script:
    - apk add --no-cache curl git tar
    - ./scripts/repokit check --base "$CI_MERGE_REQUEST_DIFF_BASE_SHA" --format gitlab --report-out gl-code-quality-report.json
  artifacts:
    when: always
    reports:
      codequality: gl-code-quality-report.json
```

The examples include committed changes for rules using `only_changed = true`. For a full scan, set `only_changed = false` on those rules.

## Agent integration

`repokit init` installs Stop hooks for Antigravity (`.agents/hooks.json`), Claude Code (`.claude/settings.json`) and Codex (`.codex/hooks.json`). They call `repokit hook-stop --format agy|claude|codex --sync` to refresh generated CODEMAP.md and run the configured checks when the worktree has changed. A handwritten map is preserved and reported as a conflict. For policy violations, Claude and Codex receive `{"decision":"block","reason":"…"}` on stdout with exit code 0. Antigravity receives `{"decision":"continue","reason":"…"}`. Preflight errors use a nonzero exit code for Claude and Codex and a continuation response for Antigravity. Audit lists missing Stop hooks and checks that any referenced repository wrapper is present and executable on Unix.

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
