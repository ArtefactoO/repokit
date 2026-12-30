use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Repo(PathBuf);

impl Repo {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("repokit-cli-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let repo = Self(path);
        repo.git(&["init", "-q"]);
        repo
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.0)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    fn git_output(&self, args: &[&str]) -> Output {
        self.command("git")
            .args([
                "-c",
                "user.name=Repokit Tests",
                "-c",
                "user.email=repokit@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.git_output(args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn file(&self, path: &str, body: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn commit(&self) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "fixture"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn repokit(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_repokit"))
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn impact_brief_reports_contracts_sizes_reading_and_dependents() {
    let repo = Repo::new("brief");
    repo.file(
        ".repokit.toml",
        r#"
[project]
name = "test"
[codemap]
include_dirs = ["src"]
openapi = "openapi.json"
migrations_dir = "migrations"
env_file = ".env.example"
[arch_lint.file_size]
max_lines = 4
[[impact.doc_owners]]
paths = ["openapi.json"]
docs = ["docs/api.md"]
"#,
    );
    repo.file("src/api/AGENTS.md", "# API");
    repo.file("docs/adr/0086-api.md", "# ADR-0086");
    repo.file("docs/api.md", "See ADR-0086.");
    repo.file("src/api/handler.ts", "export const handler = 1;\n");
    repo.file(
        "src/web/client.ts",
        "import { handler } from '../api/handler';\n",
    );
    repo.file("openapi.json", r#"{"paths":{"/old":{"delete":{}}}}"#);
    repo.file(".env.example", "SECRET_OLD=hidden-value\n");
    let base = repo.commit();
    repo.file("openapi.json", r#"{"paths":{"/new":{"post":{}}}}"#);
    repo.file(
        "src/api/handler.ts",
        "// Record ADR-0086.\nexport const handler = 2;\n\n// End.\n",
    );
    repo.file("migrations/01.sql", "CREATE TABLE items (id int);");
    repo.file(".env.example", "PUBLIC_NEW=another-hidden-value\n");
    let output = repo.repokit(&["impact", "--base", &base, "--brief"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let brief = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "# Impact brief",
        "## Contract Changes",
        "- DELETE /old [BREAKING]",
        "+ POST /new",
        "CREATE TABLE items",
        "SECRET_OLD",
        "PUBLIC_NEW",
        "src/api/handler.ts (4/4 lines)",
        "src/web",
        "### Required Reading",
        "src/api/AGENTS.md",
        "docs/api.md",
        "docs/adr/0086-api.md",
    ] {
        assert!(
            brief.contains(expected),
            "{expected} missing from:\n{brief}"
        );
    }
    assert!(!brief.contains("hidden-value"));
    let plain = repo.repokit(&["impact", "--base", &base]);
    assert!(plain.status.success());
    assert!(String::from_utf8_lossy(&plain.stdout).contains("Contract changes:"));
}

#[test]
fn comment_diff_combines_base_staged_unstaged_and_untracked_in_final_coordinates() {
    let repo = Repo::new("comment-diff");
    repo.file(
        ".repokit.toml",
        r#"
[project]
name = "test"
[codemap]
include_dirs = ["src"]
migrations_dir = "migrations"
[arch_lint.comments]
forbid_commented_code = true
only_changed = true
[arch_lint.sql_safety]
only_changed = true
"#,
    );
    repo.file(
        "src/main file.ts",
        "// const legacy = 1;\n\nexport const x = 1;\n",
    );
    repo.file("migrations/01.sql", "DROP TABLE legacy;");
    let base = repo.commit();
    assert!(repo.repokit(&["arch-lint"]).status.success());
    repo.file(
        "src/main file.ts",
        "// const legacy = 1;\n\n/* const committed = 2; */\nexport const x = 1;\n",
    );
    repo.commit();
    repo.file("src/main file.ts", "// const legacy = 1;\n\nexport const pre = 1;\n\n/* const committed = 2; */\nexport const x = 1;\n\n// const staged = 3;\n");
    repo.git(&["add", "src/main file.ts"]);
    repo.file("src/main file.ts", "// const legacy = 1;\n\nexport const pre = 1;\n\n/* const committed = 2; */\nexport const x = 1;\n\n// const staged = 3;\nexport const y = 2;\n\n// const unstaged = 4;\n");
    repo.file(
        "src/новый.ts",
        "// const untracked = 5;\nexport const y = 2;",
    );
    repo.file("migrations/02.sql", "DROP TABLE updated;");
    let result = repo.repokit(&["arch-lint", "--changed-base", &base]);
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(!result.status.success());
    for name in ["committed", "staged", "unstaged", "untracked", "02.sql"] {
        assert!(stderr.contains(name), "{stderr}");
    }
    for line in [5, 8, 11] {
        assert!(
            stderr.contains(&format!("src/main file.ts:{line}:")),
            "{stderr}"
        );
    }
    assert!(!stderr.contains("legacy"));
    let result = repo.repokit(&["arch-lint"]);
    assert!(!String::from_utf8_lossy(&result.stderr).contains("committed"));
}

#[test]
fn merge_codemap_writes_requested_output_and_preserves_input_on_conflict() {
    let repo = Repo::new("merge");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'merge test'\n[codemap]\ninclude_dirs = ['src']\n",
    );
    repo.file(
        "src/mod/mod.rs",
        "//! Module summary (docs/05 §6, ADR-0002).\npub fn live() {}\n",
    );
    for name in ["base", "ours", "theirs"] {
        repo.file(name, "placeholder");
    }
    let output = repo.repokit(&["merge-codemap", "base", "ours", "theirs", "out"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let generated = fs::read_to_string(repo.0.join("out")).unwrap();
    assert!(generated.contains("Module summary."));
    assert!(generated.contains("live"));
    assert!(!generated.contains("ADR-0002"));
    assert_eq!(
        fs::read_to_string(repo.0.join("ours")).unwrap(),
        "placeholder"
    );
    assert!(repo
        .repokit(&["merge-codemap", "base", "ours", "theirs"])
        .status
        .success());
    assert_eq!(
        fs::read_to_string(repo.0.join("ours")).unwrap(),
        "placeholder"
    );
    for conflict in [
        "<<<<<<< ours\npub fn ours() {}\n=======\npub fn theirs() {}\n>>>>>>> branch\n",
        "<<<<<<<\npub fn ours() {}\n=======\npub fn theirs() {}\n>>>>>>>\n",
        "<<<<<<<<<< ours\npub fn ours() {}\n==========\npub fn theirs() {}\n>>>>>>>>>>\n",
        "pub fn hello() {}\n=======\n",
    ] {
        repo.file("src/mod/mod.rs", conflict);
        assert!(!repo
            .repokit(&["merge-codemap", "base", "ours", "theirs", "out"])
            .status
            .success());
        assert_eq!(fs::read_to_string(repo.0.join("out")).unwrap(), generated);
    }
    repo.file(
        "src/mod/mod.rs",
        "const MESSAGE: &str = r\x22\n=======\n\x22;\n",
    );
    assert!(repo
        .repokit(&["merge-codemap", "base", "ours", "theirs", "out"])
        .status
        .success());
}

#[test]
fn sync_ratchet_updates_config_before_linting() {
    let repo = Repo::new("ratchet");
    repo.file(
        ".repokit.toml",
        r#"
[project]
name = "ratchet"
[codemap]
include_dirs = ["src"]
[arch_lint.file_size]
max_lines = 2
[arch_lint.file_size.allow_max]
"src/small.rs" = 8 # preserve
"src/large.rs" = 8 # tighten
"src/gone.rs" = 8
"#,
    );
    repo.file("src/small.rs", "pub fn small() {}\n");
    repo.file("src/large.rs", "pub fn large() {\n    let _ = 1;\n}\n");
    let before = repo.repokit(&["arch-lint"]);
    assert!(String::from_utf8_lossy(&before.stderr).contains("file is now 1 lines"));
    assert!(!repo.repokit(&["ratchet", "--check"]).status.success());
    let synced = repo.repokit(&["sync", "--ratchet"]);
    assert!(
        synced.status.success(),
        "{}",
        String::from_utf8_lossy(&synced.stderr)
    );
    let config = fs::read_to_string(repo.0.join(".repokit.toml")).unwrap();
    assert!(config.contains("# preserve\n"));
    assert!(config.contains("\"src/large.rs\" = 3 # tighten"));
    assert!(!config.contains("src/gone.rs"));
    assert!(repo.repokit(&["ratchet", "--check"]).status.success());
}

#[test]
fn git_merge_leaves_distinct_maps_unmerged_until_sync() {
    let repo = Repo::new("real-merge");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'merge'\n[codemap]\ninclude_dirs = ['src']\n",
    );
    repo.file(".gitattributes", "docs/CODEMAP.md merge=repokit-codemap\n");
    let driver = format!(
        "'{}' merge-codemap %O %A %B",
        env!("CARGO_BIN_EXE_repokit").replace('\'', "'\\''")
    );
    repo.git(&["config", "merge.repokit-codemap.driver", &driver]);
    repo.file("src/mod/a.rs", "pub fn base() {}\n");
    assert!(repo.repokit(&["sync"]).status.success());
    repo.commit();
    repo.git(&["branch", "side"]);
    let branch = repo.git(&["branch", "--show-current"]);
    repo.file("src/mod/a.rs", "pub fn ours() {}\n");
    assert!(repo.repokit(&["sync"]).status.success());
    repo.commit();
    let ours = fs::read(repo.0.join("docs/CODEMAP.md")).unwrap();
    repo.git(&["checkout", "side"]);
    repo.file("src/mod/b.rs", "pub fn incoming() {}\n");
    assert!(repo.repokit(&["sync"]).status.success());
    repo.commit();
    repo.git(&["checkout", &branch]);
    let result = repo.git_output(&["merge", "--no-commit", "side"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("run repokit sync"));
    assert!(repo
        .git(&["status", "--porcelain"])
        .contains("UU docs/CODEMAP.md"));
    assert_eq!(fs::read(repo.0.join("docs/CODEMAP.md")).unwrap(), ours);
    assert!(repo.repokit(&["sync"]).status.success());
    let merged = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
    assert!(merged.contains("ours") && merged.contains("incoming"));
    repo.git(&["add", "docs/CODEMAP.md"]);
    assert!(repo.repokit(&["check"]).status.success());
}

#[test]
fn impact_never_discloses_multiline_env_values_in_either_mode() {
    let repo = Repo::new("env-privacy");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'env'\n[codemap]\nenv_file = './.env.example'\n",
    );
    let base = repo.commit();
    repo.file(".env.example", "MULTI=\"hello\\\"\nSYNTHETIC_VALUE==\nlast\"\nexport SINGLE='first\nPRIVATE_VALUE=x\nlast'\nTRAILING=part\\\nCONTINUATION=fake\nCOMBINED=\"first\nCONCAT_FRAGMENT=secret\nlast\"suffix\\\nAFTER_CLOSING_QUOTE=secret\nINVALID KEY=bad\nNEXT=ok\n");
    for extra in [vec![], vec!["--brief"]] {
        let mut args = vec!["impact", "--base", &base];
        args.extend(extra);
        let output = repo.repokit(&args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success());
        for actual in ["+ MULTI", "+ SINGLE", "+ TRAILING", "+ COMBINED", "+ NEXT"] {
            assert!(stdout.contains(actual), "{stdout}");
        }
        for hidden in [
            "SYNTHETIC_VALUE",
            "PRIVATE_VALUE",
            "CONTINUATION",
            "CONCAT_FRAGMENT",
            "AFTER_CLOSING_QUOTE",
            "INVALID KEY",
        ] {
            assert!(!stdout.contains(hidden), "{stdout}");
        }
    }
    let base = repo.commit();
    fs::remove_file(repo.0.join(".env.example")).unwrap();
    for extra in [vec![], vec!["--brief"]] {
        let mut args = vec!["impact", "--base", &base];
        args.extend(extra);
        let output = repo.repokit(&args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success());
        assert!(
            stdout.contains("- MULTI") && stdout.contains("- SINGLE"),
            "{stdout}"
        );
        assert!(
            !stdout.contains("SYNTHETIC_VALUE") && !stdout.contains("PRIVATE_VALUE"),
            "{stdout}"
        );
    }
}

#[test]
fn multiline_typescript_imports_enforce_boundary_and_cycle_rules() {
    let repo = Repo::new("ts-edges");
    repo.file(
        ".repokit.toml",
        r#"
[project]
name = "dependencies"
[codemap]
include_dirs = ["src"]
[arch_lint]
forbid_cycles = true
[[arch_lint.rules]]
name = "api-boundary"
from = ["src/a/**"]
forbid_imports = ["src/b"]
allow_files = ["src/a/ws.ts"]
"#,
    );
    repo.file(
        "src/a/ws.ts",
        "import { b } from '../b/x';\nexport const a = b;\n",
    );
    repo.file(
        "src/b/x.ts",
        "import { a } from '../a/ws';\nexport const b = a;\n",
    );
    assert!(repo.repokit(&["arch-lint"]).status.success());
    repo.file(
        "src/a/other.tsx",
        r#"
import {
    b
} from "../b/x";
export {
    b
} from "../b/x";
export async function lazy() {
    return import(
        "../b/x"
    );
}
const test = "import {a} from '../b/ignored'";
"#,
    );
    let output = repo.repokit(&["arch-lint"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    for line in [2, 5, 9] {
        assert!(
            stderr.contains(&format!("src/a/other.tsx:{line}: forbidden import")),
            "{stderr}"
        );
    }
    assert_eq!(stderr.matches("forbidden import").count(), 3);
    assert!(stderr.contains("module-cycle"), "{stderr}");
    let audit = repo.repokit(&["audit"]);
    assert!(String::from_utf8_lossy(&audit.stdout).contains("src/a -> src/b -> src/a"));
}

#[test]
fn normalized_sql_paths_are_checked_and_missing_directories_error() {
    let repo = Repo::new("sql-paths");
    let config = "[project]\nname = 'sql'\n[codemap]\nmigrations_dir = './migrations'\n[arch_lint.sql_safety]\nmigrations_dir = '././migrations'\nonly_changed = true\n";
    repo.file(".repokit.toml", config);
    let base = repo.commit();
    let result = repo.repokit(&["arch-lint"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("migrations directory does not exist"));
    repo.file("migrations/a.SQL", "DROP TABLE live;");
    let result = repo.repokit(&["arch-lint"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("sql-drop-table"));
    let result = repo.repokit(&["impact", "--base", &base, "--brief"]);
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("DROP TABLE live"));
}

#[test]
fn impact_uses_merge_base_for_every_renamed_or_deleted_contract() {
    let repo = Repo::new("merge-base");
    repo.file(".repokit.toml", "[project]\nname = 'merge-base'\n[codemap]\nopenapi = './openapi.json'\nenv_file = './.env.example'\nmigrations_dir = 'migrations'\n");
    repo.file("openapi.json", r#"{"paths":{"/common":{"get":{}}}}"#);
    repo.file(".env.example", "COMMON=fake\n");
    repo.file("migrations/common.sql", "CREATE TABLE common (id int);");
    let base = repo.commit();
    let branch = repo.git(&["branch", "--show-current"]);
    repo.git(&["checkout", "-b", "upstream"]);
    repo.file("openapi.json", r#"{"paths":{"/upstream":{"get":{}}}}"#);
    repo.file(".env.example", "UPSTREAM=fake\n");
    repo.file("migrations/common.sql", "CREATE TABLE upstream (id int);");
    repo.commit();
    repo.git(&["checkout", &branch]);
    repo.file("openapi.json", r#"{"paths":{"/feature":{"get":{}}}}"#);
    repo.file(".env.example", "FEATURE=fake\n");
    fs::remove_file(repo.0.join("migrations/common.sql")).unwrap();
    repo.commit();
    for base in ["upstream", &base] {
        let output = repo.repokit(&["impact", "--base", base, "--brief"]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for expected in [
            "- GET /common [BREAKING]",
            "+ GET /feature",
            "- COMMON",
            "+ FEATURE",
            "- CREATE TABLE common (id int)",
        ] {
            assert!(stdout.contains(expected), "{stdout}");
        }
        assert!(!stdout.contains("upstream"));
    }
}

#[cfg(unix)]
#[test]
fn changed_comment_after_typechange_keeps_correct_file_and_line() {
    let repo = Repo::new("typechange");
    repo.file(".repokit.toml", "[project]\nname = 'typechange'\n[codemap]\ninclude_dirs = ['src']\n[arch_lint.comments]\nforbid_commented_code = true\nonly_changed = true\n");
    repo.file("src/a.ts", "export const a = 1;\n");
    repo.file("src/b.ts", "export const b = 2;\n");
    repo.commit();
    fs::remove_file(repo.0.join("src/a.ts")).unwrap();
    std::os::unix::fs::symlink("b.ts", repo.0.join("src/a.ts")).unwrap();
    repo.file("src/b.ts", "export const b = 2;\n// const bad = true;\n");
    let output = repo.repokit(&["arch-lint"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("[arch:commented-code] src/b.ts:2:"),
        "{stderr}"
    );
}

#[test]
fn overlapping_include_dirs_do_not_duplicate_functions() {
    let repo = Repo::new("overlap-dup");
    repo.file(".repokit.toml", "[project]\nname = 'duplicates'\n[codemap]\ninclude_dirs = ['src', 'src/sub']\n[arch_lint.duplicates]\nmin_lines = 2\nsimilarity = 0.85\n");
    repo.file(
        "src/sub/only.ts",
        "export function only() {\n    return 'value';\n}\n",
    );
    let output = repo.repokit(&["arch-lint"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn reverse_symlinks_apply_root_and_domain_agents_budgets_once_per_file() {
    let repo = Repo::new("reverse-links");
    repo.file(".repokit.toml", "[project]\nname = 'docs'\n[doc_lint]\ninclude = ['**/*.md']\nmax_agents_lines = 1\nmax_domain_agents_lines = 1\n");
    for domain in ["", "src/"] {
        repo.file(&format!("{domain}CLAUDE.md"), "one\ntwo\n");
        std::os::unix::fs::symlink("CLAUDE.md", repo.0.join(format!("{domain}AGENTS.md"))).unwrap();
    }
    let output = repo.repokit(&["doc-lint"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    for name in [" AGENTS.md:", " src/AGENTS.md:"] {
        assert!(stderr.contains(name), "{stderr}");
    }
    assert_eq!(stderr.matches("agents_bloat").count(), 2);
}

#[test]
fn nested_impact_reads_the_nested_blob_and_scopes_size_critical_files() {
    let repo = Repo::new("nested-impact");
    repo.file("openapi.json", r#"{"paths":{"/wrong":{"get":{}}}}"#);
    repo.file("nested/.repokit.toml", "[project]\nname = 'nested'\n[codemap]\ninclude_dirs = ['./src']\nopenapi = './openapi.json'\n[arch_lint.file_size]\nmax_lines = 20\n[arch_lint.file_size.allow_max]\n'external/allowed.ts' = 50\n");
    repo.file(
        "nested/openapi.json",
        r#"{"paths":{"/correct":{"get":{}}}}"#,
    );
    let base = repo.commit();
    repo.file("nested/openapi.json", r#"{"paths":{"/latest":{"get":{}}}}"#);
    for path in [
        "src/critical.ts",
        "external/ignored.ts",
        "external/allowed.ts",
    ] {
        repo.file(&format!("nested/{path}"), &"// line\n".repeat(17));
    }
    let output = repo.repokit(&[
        "--config",
        "nested/.repokit.toml",
        "impact",
        "--base",
        &base,
        "--brief",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("- GET /correct [BREAKING]"), "{stdout}");
    assert!(!stdout.contains("/wrong"));
    assert!(stdout.contains("src/critical.ts (17/20 lines)"));
    assert!(stdout.contains("external/allowed.ts (17/50 lines)"));
    assert!(!stdout.contains("external/ignored.ts (17/20 lines)"));
}

#[test]
fn agy_hooks_return_json_for_linter_execution_errors() {
    let repo = Repo::new("hook-errors");
    repo.file(
        ".repokit.toml",
        r#"
[project]
name = "hook"
[codemap]
include_dirs = ["src"]
[doc_lint]
include = ["["]
[arch_lint.comments]
only_changed = true
only_changed_base = "origin/absent"
"#,
    );
    repo.commit();
    repo.file("src/app.ts", "export const live = true;\n");
    let output = repo.repokit(&["hook-stop", "--sync", "--format", "agy"]);
    assert!(output.status.success());
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["decision"], "continue");
    let reason = payload["reason"].as_str().unwrap();
    assert!(
        reason.contains("[doc-lint]") && reason.contains("origin/absent"),
        "{reason}"
    );
}

#[test]
fn env_apostrophe_keeps_the_exact_keys_in_codemap_and_impact() {
    let repo = Repo::new("env-apostrophe");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'env'\n[codemap]\nenv_file = '.env.example'\n",
    );
    let empty = repo.commit();
    repo.file(
        ".env.example",
        "AUTHOR=O'Reilly\nMULTI='first\nSYNTHETIC_VALUE==\nlast'\nNEXT=2\n",
    );

    let verify = |base: &str, sign: char| {
        let output = repo.repokit(&["codemap"]);
        assert!(output.status.success());
        let map = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
        let fields = map
            .lines()
            .find(|line| line.starts_with("- **Env ("))
            .map(|line| line.split_once(":** ").unwrap().1)
            .map(|line| {
                line.split(", ")
                    .map(|name| name.trim_matches('\x60'))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        assert_eq!(
            fields,
            if sign == '+' {
                vec!["AUTHOR", "MULTI", "NEXT"]
            } else {
                Vec::new()
            }
        );
        assert!(!map.contains("SYNTHETIC_VALUE"));

        for brief in [false, true] {
            let mut args = vec!["impact", "--base", base];
            if brief {
                args.push("--brief");
            }
            let output = repo.repokit(&args);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            let section = if brief {
                "### Env vars\n"
            } else {
                "  Env vars:\n"
            };
            let (_, env) = stdout.split_once(section).unwrap();
            let names: Vec<_> = env
                .lines()
                .skip_while(|line| line.trim().is_empty())
                .take_while(|line| !line.trim().is_empty())
                .filter_map(|line| {
                    let prefix = if brief { "- " } else { "    " };
                    line.strip_prefix(prefix)?
                        .strip_prefix(sign)?
                        .strip_prefix(' ')
                })
                .collect();
            assert_eq!(names, ["AUTHOR", "MULTI", "NEXT"], "{stdout}");
            assert!(!stdout.contains("SYNTHETIC_VALUE"), "{stdout}");
        }
    };
    verify(&empty, '+');
    let with_env = repo.commit();
    fs::remove_file(repo.0.join(".env.example")).unwrap();
    verify(&with_env, '-');
}

#[test]
fn multiline_typescript_require_imports_enforce_boundary_and_cycle_rules() {
    let repo = Repo::new("ts-require");
    repo.file(
        ".repokit.toml",
        r#"
[project]
name = "dependencies"
[codemap]
include_dirs = ["src"]
[arch_lint]
forbid_cycles = true
[[arch_lint.rules]]
name = "api-boundary"
from = ["src/a/**"]
forbid_imports = ["src/b"]
allow_files = ["src/a/ws.ts"]
"#,
    );
    repo.file(
        "src/a/ws.ts",
        "import { b } from '../b/x';\nexport const a = b;\n",
    );
    repo.file(
        "src/b/x.ts",
        "import { a } from '../a/ws';\nexport const b = a;\n",
    );
    assert!(repo.repokit(&["arch-lint"]).status.success());
    for path in ["src/a/other.ts", "src/a/other.tsx"] {
        repo.file(
            path,
            "import other = require(\n    '../b/x'\n);\nexport const result = other;\n",
        );
    }
    let output = repo.repokit(&["arch-lint"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    for path in ["src/a/other.ts:1:", "src/a/other.tsx:1:"] {
        assert!(
            stderr.contains(&format!("{path} forbidden import")),
            "{stderr}"
        );
    }
    assert!(stderr.contains("module-cycle"), "{stderr}");
    let audit = repo.repokit(&["audit"]);
    assert!(String::from_utf8_lossy(&audit.stdout).contains("src/a -> src/b -> src/a"));
}

#[test]
fn short_marker_like_lines_inside_raw_literals_do_not_block_codemap() {
    let repo = Repo::new("short-markers");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'merge'\n[codemap]\ninclude_dirs = ['src']\n",
    );
    repo.file(
        "src/mod/lib.rs",
        "pub const EXAMPLE: &str = r\x22< alpha\n=\n> beta\x22;\n",
    );
    repo.file(
        "src/mod/example.ts",
        "export const example = \x60< alpha\n=\n> beta\x60;\n",
    );
    let output = repo.repokit(&["merge-codemap", "base", "ours", "theirs", "out"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let map = fs::read_to_string(repo.0.join("out")).unwrap();
    assert!(map.contains("example"));
}

fn agy_reason(repo: &Repo, extra: &[&str]) -> String {
    let mut args = extra.to_vec();
    args.extend(["hook-stop", "--sync", "--format", "agy"]);
    let result = repo.repokit(&args);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let payload: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(payload["decision"], "continue", "{payload}");
    payload["reason"].as_str().unwrap().to_owned()
}

#[test]
fn agy_reports_config_openapi_and_output_read_errors_as_json() {
    let repo = Repo::new("hook-preflight-errors");
    let normal = "[project]\nname = 'hooks'\n[codemap]\nopenapi = 'openapi.json'\n";
    assert!(agy_reason(&repo, &["--config", "missing.toml"]).contains("missing.toml"));
    repo.file(".repokit.toml", "invalid TOML");
    assert!(agy_reason(&repo, &[]).contains("failed to parse"));
    repo.file(".repokit.toml", normal);
    repo.file("openapi.json", "not a JSON file");
    assert!(agy_reason(&repo, &[]).contains("openapi.json"));
    assert!(!repo
        .repokit(&["hook-stop", "--sync", "--format", "codex"])
        .status
        .success());
    repo.file("openapi.json", "{}");
    fs::create_dir_all(repo.0.join("docs/CODEMAP.md")).unwrap();
    assert!(agy_reason(&repo, &[]).contains("failed to read"));
}

#[cfg(unix)]
#[test]
fn agy_reports_atomic_write_errors_as_json() {
    let repo = Repo::new("hook-write-error");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'hooks'\n[codemap]\noutput = 'output.md'\n",
    );
    let target = repo.0.join("output.md");
    std::os::unix::fs::symlink("missing.md", &target).unwrap();
    assert!(agy_reason(&repo, &[]).contains("failed to write"));
    assert_eq!(fs::read_link(target).unwrap(), PathBuf::from("missing.md"));
}

#[test]
fn impact_shows_openapi_truncation_in_both_output_modes() {
    let repo = Repo::new("impact-truncation");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'impact'\n[codemap]\nopenapi = 'openapi.json'\n",
    );
    repo.file("openapi.json", "{}");
    let base = repo.commit();
    let paths: serde_json::Map<String, serde_json::Value> = (0..220)
        .map(|i| (format!("/{i:03}"), serde_json::json!({"get":{}})))
        .collect();
    repo.file(
        "openapi.json",
        &serde_json::json!({"paths": paths}).to_string(),
    );
    for brief in [false, true] {
        let mut args = vec!["impact", "--base", &base];
        if brief {
            args.push("--brief");
        }
        let output = repo.repokit(&args);
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("... truncated"), "{stdout}");
    }
}

#[test]
fn gitignore_skips_untracked_ignored_files_across_check_and_codemap() {
    let repo = Repo::new("gitignore-check");
    repo.file(
        ".gitignore",
        "e2e/tests/flows/\ndocs/scratch.md\nmigrations/*_wip.sql\ngenerated/*\n!generated/keep.ts\n*.local.ts\n",
    );
    repo.file(
        ".repokit.toml",
        r#"[project]
name = "gitignore-demo"

[codemap]
output = "docs/CODEMAP.md"
include_dirs = ["src", "e2e", "generated"]
adrs_dir = "docs/adr"
migrations_dir = "migrations"

[doc_lint]
include = ["docs/**/*.md"]

[arch_lint.file_size]
max_lines = 10

[arch_lint.comments]
max_block_lines = 3
check_doc_refs = true

[arch_lint.test_hygiene]
forbid_fixed_sleep = true

[arch_lint.security]
forbid_secrets = true

[arch_lint.sql_safety]
forbid_drop_table = true
forbid_drop_column = true
"#,
    );
    repo.file("docs/adr/0001-init.md", "# ADR-0001\n");
    repo.file("migrations/0001_init.sql", "CREATE TABLE items (id INT);\n");
    repo.file(
        "src/app.ts",
        "export function run(): number {\n  return 1;\n}\n",
    );
    repo.file("src/tracked.local.ts", "export const trackedFlag = true;\n");
    repo.git(&[
        "add",
        "-f",
        ".gitignore",
        ".repokit.toml",
        "docs/adr/0001-init.md",
        "migrations/0001_init.sql",
        "src/app.ts",
        "src/tracked.local.ts",
    ]);
    repo.git(&["commit", "-qm", "initial"]);

    // Ignored untracked files containing violations for every linter.
    repo.file(
        "e2e/tests/flows/old.spec.ts",
        "// ADR-0099\n// line 2\n// line 3\n// line 4\nexport async function stale(page: any) {\n  const token = 'ghp_123456789012345678901234567890123456';\n  await page.waitForTimeout(500);\n  return token;\n}\n// pad1\n// pad2\n// pad3\n",
    );
    repo.file("docs/scratch.md", "[broken](missing-file.md)\n");
    repo.file("migrations/0099_wip.sql", "DROP TABLE items;\n");
    repo.file(
        "generated/skip.ts",
        "export const skipped = 'ghp_123456789012345678901234567890123456';\n",
    );
    repo.file("generated/keep.ts", "export const kept = 42;\n");

    let sync = repo.repokit(&["sync"]);
    assert!(
        sync.status.success(),
        "sync failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&sync.stdout),
        String::from_utf8_lossy(&sync.stderr)
    );
    let codemap = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
    assert!(!codemap.contains("e2e/tests/flows"), "{codemap}");
    assert!(!codemap.contains("skipped"), "{codemap}");
    assert!(codemap.contains("kept"), "{codemap}");
    assert!(codemap.contains("trackedFlag"), "{codemap}");

    let check = repo.repokit(&["check"]);
    assert!(
        check.status.success(),
        "check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );

    // Negated file is NOT ignored, so a violation inside it must still fail check.
    repo.file(
        "generated/keep.ts",
        "// ADR-0099\nexport const kept = 42;\n",
    );
    let failed = repo.repokit(&["check"]);
    assert!(!failed.status.success(), "negated file must be checked");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("generated/keep.ts"), "{stderr}");

    // Tracked file matching *.local.ts in .gitignore must still be checked.
    repo.file("generated/keep.ts", "export const kept = 42;\n");
    repo.file(
        "src/tracked.local.ts",
        "// ADR-0099\nexport const trackedFlag = true;\n",
    );
    let tracked_failed = repo.repokit(&["check"]);
    assert!(
        !tracked_failed.status.success(),
        "tracked file matching .gitignore must still be checked"
    );
    let tracked_stderr = String::from_utf8_lossy(&tracked_failed.stderr);
    assert!(
        tracked_stderr.contains("src/tracked.local.ts"),
        "{tracked_stderr}"
    );
}

#[test]
fn gitignore_works_with_nested_config_in_git_repo() {
    let repo = Repo::new("gitignore-nested");
    repo.file(".gitignore", "packages/app/tmp_ignored/\n");
    repo.file(
        "packages/app/.repokit.toml",
        "[project]\nname = 'nested'\n[codemap]\noutput = 'CODEMAP.md'\ninclude_dirs = ['src', 'tmp_ignored']\n[arch_lint.comments]\nmax_block_lines = 2\n",
    );
    repo.file("packages/app/src/index.ts", "export const ok = 1;\n");
    repo.commit();

    repo.file(
        "packages/app/tmp_ignored/bad.ts",
        "// one\n// two\n// three\nexport const bad = 1;\n",
    );

    let sync = repo.repokit(&["--config", "packages/app/.repokit.toml", "sync"]);
    assert!(
        sync.status.success(),
        "nested sync failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&sync.stdout),
        String::from_utf8_lossy(&sync.stderr)
    );
    let codemap = fs::read_to_string(repo.0.join("packages/app/CODEMAP.md")).unwrap();
    assert!(!codemap.contains("tmp_ignored"), "{codemap}");
    assert!(codemap.contains("ok"), "{codemap}");
}

#[test]
fn audit_treats_e2e_and_tests_as_entrypoints() {
    let repo = Repo::new("audit-e2e-entrypoints");
    repo.file(
        ".repokit.toml",
        "[project]\nname = 'audit-demo'\n[codemap]\ninclude_dirs = ['src', 'e2e', 'tests', 'internal']\n",
    );
    repo.file("src/main.ts", "export const main = 1;\n");
    repo.file("e2e/runner.ts", "export const runner = 1;\n");
    repo.file("e2e/agent/client.ts", "export const agent = 1;\n");
    repo.file("e2e/tests/smoke.spec.ts", "export const smoke = 1;\n");
    repo.file("tests/integration/api.ts", "export const api = 1;\n");
    repo.file("internal/unused/orphan.ts", "export const orphan = 1;\n");

    let output = repo.repokit(&["audit"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("internal/unused"), "{stdout}");
    assert!(!stdout.contains("e2e"), "{stdout}");
    assert!(!stdout.contains("tests/integration"), "{stdout}");
}

#[path = "wave2/cases.rs"]
mod wave2;

#[path = "wave2/review.rs"]
mod wave2_review;

#[path = "wave2/round2.rs"]
mod wave2_round2;

#[path = "audit_v052/cases.rs"]
mod audit_v052;

#[path = "v054/arch.rs"]
mod v054_arch;

#[path = "v054/hooks.rs"]
mod v054_hooks;

#[path = "v055/reports.rs"]
mod v055_reports;

#[path = "v057/onboarding.rs"]
mod v057_onboarding;

#[path = "v058/onboarding.rs"]
mod v058_onboarding;
