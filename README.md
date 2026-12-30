<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/banner-dark.svg">
  <img src="assets/readme/banner-light.svg" alt="repokit v0.5.8, a Rust CLI for code maps and repository checks. The check summary shows codemap, doc-lint, arch-lint and onboarding-tours passing." width="100%">
</picture>

[![GitHub Actions CI](https://github.com/ArtefactoO/repokit/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/ArtefactoO/repokit/actions/workflows/ci.yml)
[![Release v0.5.8](https://img.shields.io/badge/release-v0.5.8-247753)](https://github.com/ArtefactoO/repokit/releases/tag/v0.5.8)
[![Written in Rust](https://img.shields.io/badge/built_with-Rust-a23c20?logo=rust)](Cargo.toml)
[![MIT license](https://img.shields.io/badge/license-MIT-576574)](LICENSE)

# repokit

Give contributors and coding agents a map of your repository and a single command to check it. This Rust CLI indexes Go, TypeScript, TSX, Python and Rust and checks documentation links, architecture rules and configured onboarding tours.

From a small TypeScript project with the onboarding guard enabled:

```text
$ repokit check
codemap: docs/CODEMAP.md is up to date (256 bytes) ✓
doc-lint: 1 doc(s) ok (symbols indexed: 2) ✓
…
onboarding-tours: 1 target(s) ok ✓
```

## Quick start

From your Git repository, install the pinned wrapper and run the first check:

```sh
mkdir -p scripts
curl -fsSL https://raw.githubusercontent.com/ArtefactoO/repokit/v0.5.8/wrapper/repokit -o scripts/repokit
chmod +x scripts/repokit
./scripts/repokit init
./scripts/repokit check
```

On first use the wrapper downloads a prebuilt binary and verifies it against the release checksum. It runs without a Rust toolchain. Review the generated files before committing them.

<details>
<summary>Install a standalone binary or build with Cargo</summary>

Download the archive for your platform and verify it with `SHA256SUMS.txt`. Extract `repokit` to a directory on your PATH. [GitHub Releases](https://github.com/ArtefactoO/repokit/releases/tag/v0.5.8)

With a Rust toolchain, install from the tagged source:

```sh
cargo install --locked --git https://github.com/ArtefactoO/repokit.git --tag v0.5.8
repokit init
repokit check
```

Generated agent Stop hooks call the project wrapper at `scripts/repokit`. Keep that wrapper in the project when using those hooks.

</details>

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/workflow-dark.svg">
  <img src="assets/readme/workflow-light.svg" alt="repokit init generates a code map, agent guide and config. Run checks in Git pre-commit, agent Stop hooks or CI. CI can emit GitHub Annotations, GitLab Code Quality or JSON. Use ratchet and impact for maintenance and review." width="100%">
</picture>

`repokit init` generates `docs/CODEMAP.md`, `AGENTS.md` and `.repokit.toml`, and sets up agent Stop hooks. Run `repokit install-hooks` to add Git pre-commit. In CI, `repokit check --format github` emits GitHub Actions annotations. Choose `gitlab` for GitLab Code Quality or `json` for structured output. [Hook and CI examples](docs/reference.md#ci-integration)

## Commands and guards

| Command | Use it to |
| --- | --- |
| `repokit check` | Verify the code map and run the configured guards. |
| `repokit sync` | Refresh the code map and rerun the checks. |
| `repokit ratchet --check` | Find file-size allowances you can tighten. |
| `repokit impact --base origin/main --brief` | Review changed modules, dependents and contract changes. |
| `repokit audit` | Find gaps in hooks, CI and architecture coverage. |

| Guard | What it checks |
| --- | --- |
| `codemap` | Keeps the generated map of modules, symbols, dependencies and contracts current. |
| `doc-lint` | Checks local links, source references and agent guide line budgets. |
| `arch-lint` | Enforces configured import boundaries, file-size limits and other architecture rules. |
| `onboarding-tours` | Matches tour selectors to UI targets and checks configured message rules. |
| `release-notes` | Validates configured release notes and checks for missing entries on relevant changes. |

<details>
<summary>Onboarding helpers and dev-mock isolation</summary>

Enable `[onboarding_tours]` and register `[[onboarding_tours.helpers]]` to resolve IDs from standalone helper calls. This configuration matches `step("settings")` to a literal `data-tour="settings"` target, including a literal branch of a conditional JSX attribute.

```toml
[onboarding_tours]
enabled = true
config_paths = ["web/src/onboarding.ts"]
source_roots = ["web/src"]

[[onboarding_tours.helpers]]
name = "step"
```

When `init` detects a `dev-mock/` directory at the root or under `web/`, `ui/` or `frontend/`, it excludes that directory from the map and adds an architecture rule blocking application imports from it.

[Onboarding configuration](docs/reference.md#onboarding-tours) · [Architecture configuration](docs/reference.md#check-configuration)

</details>

## Documentation

[CLI and configuration reference](docs/reference.md) · [Example configurations](docs/reference.md#example-configurations) · [Repokit's own code map](docs/CODEMAP.md)
