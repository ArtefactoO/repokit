use super::Repo;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

const PROJECT: &str = "[project]\nname = 'audit regression'\n";
const GRAPH: &str = "[codemap]\ninclude_dirs = ['.']\n[[arch_lint.rules]]\nname = 'edges'\nfrom = ['**']\nforbid_imports = ['**']\n";

fn stdout(result: &Output) -> String {
    String::from_utf8_lossy(&result.stdout).into_owned()
}

fn stderr(result: &Output) -> String {
    String::from_utf8_lossy(&result.stderr).into_owned()
}

fn succeeded(result: &Output) {
    assert!(
        result.status.success(),
        "{}\n{}",
        stdout(result),
        stderr(result)
    );
}

fn report(result: &Output) -> Value {
    serde_json::from_slice(&result.stdout)
        .unwrap_or_else(|err| panic!("{err}: {}\n{}", stdout(result), stderr(result)))
}

#[test]
fn cyclic_package_bindings_terminate_with_unknown_types() {
    let repo = Repo::new("v052-go-binding-cycle");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[codemap]\ninclude_dirs = ['src']\n[arch_lint.security]\n"),
    );
    repo.file(
        "src/main.go",
        r#"package sample
import "fmt"
var a = b
var b = (a)
var self = self
func run() {
    db.Exec(a, "SELECT 1")
    db.Exec(self, "SELECT 1")
    db.Exec(fmt.Sprintf("SELECT * FROM %s", tbl))
}
"#,
    );
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    assert_eq!(report(&result)["count"], 1);
    assert!(stdout(&result).contains("sql-concat"));
}

#[test]
fn graph_resolves_rust_python_and_nested_go_imports_from_syntax() {
    let repo = Repo::new("v052-polyglot-graph");
    repo.file(".repokit.toml", &format!("{PROJECT}{GRAPH}"));
    repo.file(
        "src/a/mod.rs",
        r#"use crate::b::{Foo, FOO};
use super::c::Bar;
use crate::flat::Flat;
const TEXT: &str = r"
use crate::phantom::Ghost;
";
// use crate::phantom::Ghost;
"#,
    );
    repo.file("src/b/mod.rs", "pub struct Foo;\npub const FOO: u32 = 1;");
    repo.file("src/c/mod.rs", "pub struct Bar;");
    repo.file("src/flat.rs", "pub struct Flat;");
    repo.file("src/phantom/mod.rs", "pub struct Ghost;");
    repo.file(
        "src/view/views.py",
        r#""""Ignore:
import app.phantom
from app.phantom import ghost
"""
import app.tools as tools, app.support
from app.extra import something
from ..app.more import data
"#,
    );
    for name in ["tools", "support", "extra", "more", "phantom"] {
        repo.file(&format!("src/app/{name}.py"), "data = 1\n");
    }
    repo.file("go.mod", "module example.com/root\n");
    repo.file("sub/go.mod", "module example.com/sub // test\n");
    repo.file("sub/a/a.go", "package a\nimport \"example.com/sub/b\"\n");
    repo.file("sub/b/b.go", "package b\n");
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&result);
    let issues = json["issues"].as_array().unwrap();
    let got: Vec<_> = issues
        .iter()
        .map(|issue| {
            (
                issue["file"].as_str().unwrap(),
                issue["line"].as_u64().unwrap(),
                issue["detail"].as_str().unwrap(),
            )
        })
        .collect();
    for item in [
        ("src/a/mod.rs", 1, "forbidden import `src/b`"),
        ("src/a/mod.rs", 2, "forbidden import `src/c`"),
        ("src/a/mod.rs", 3, "forbidden import `src/flat.rs`"),
        ("src/view/views.py", 5, "forbidden import `src/app`"),
        ("src/view/views.py", 6, "forbidden import `src/app`"),
        ("src/view/views.py", 7, "forbidden import `src/app`"),
        ("sub/a/a.go", 2, "forbidden import `sub/b`"),
    ] {
        assert!(got.contains(&item), "expected {item:?}, got {got:?}");
    }
    assert!(
        got.iter().all(|(file, line, _)| {
            !(*file == "src/a/mod.rs" && *line >= 4 || *file == "src/view/views.py" && *line < 5)
        }),
        "{got:?}"
    );
}

#[test]
fn config_rejects_unknown_fields_invalid_globs_and_empty_route_regex() {
    let repo = Repo::new("v052-strict-config");
    for (fields, diagnostic) in [
        ("[arch_lint.securty]\nforbid_secrets = true\n", "securty"),
        ("[arch_lint.security]\nforbid_secerts = true\n", "forbid_secerts"),
        ("[arch_lint.test_hygiene]\nunknown = true\n", "unknown"),
        ("[arch_lint.query_keys]\nunknown = true\n", "unknown"),
        ("[[impact.doc_owners]]\npaths = ['[']\ndocs = []\n", "impact.doc_owners"),
        ("[[arch_lint.route_guards]]\nname='post'\nfiles=['*']\nroute_pattern='(...)'\nrequire_any=['[']\n", "require_any"),
        ("[[arch_lint.route_guards]]\nname='post'\nfiles=['*']\nroute_pattern='(...)'\nrequire_any=['check|']\n", "matches the empty string"),
    ] {
        repo.file(".repokit.toml", &format!("{PROJECT}{fields}"));
        let result = repo.repokit(&["symbols", "example"]);
        assert!(!result.status.success());
        assert!(stderr(&result).contains(diagnostic), "{}", stderr(&result));
    }
    for example in ["go-ts.toml", "python-tsx.toml", "rust-ts.toml"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join(example);
        let result = repo.repokit(&["--config", path.to_str().unwrap(), "symbols", "example"]);
        succeeded(&result);
    }
}

#[test]
fn config_paths_and_ratchet_use_normalized_keys_and_preserve_toml_spelling() {
    let repo = Repo::new("v052-normal-config");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[codemap]
include_dirs = ["src"]
output = '.\docs\map.md'
adrs_dir = '.\docs\adr'
[frontend]
routes_file = '.\web\routes.tsx'
[arch_lint.env_sync]
env_file = '.\config\sample.env'
[arch_lint.file_size]
max_lines = 2
[arch_lint.file_size.allow_max]
'.\src\main.go' = 12 # preserve this
"#
        ),
    );
    repo.file("src/main.go", "package main\n\nfunc main() {}\n");
    repo.file("web/routes.tsx", "export const app = <div />;\n");
    repo.file("config/sample.env", "MODE=dev\n");
    repo.file("docs/adr/0001-sample.md", "# ADR-0001: Sample\n");
    succeeded(&repo.repokit(&["sync", "--ratchet"]));
    assert!(repo.0.join("docs/map.md").is_file());
    let updated = fs::read_to_string(repo.0.join(".repokit.toml")).unwrap();
    assert!(
        updated.contains(r"'.\src\main.go' = 3 # preserve this"),
        "{updated}"
    );
    succeeded(&repo.repokit(&["check"]));
}

fn hook(repo: &Repo, format: &str, input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_repokit"))
        .args(["hook-stop", "--sync", "--format", format])
        .current_dir(&repo.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn stop_hook_skips_before_config_and_emits_protocol_decisions() {
    let repo = Repo::new("v052-stop-protocol");
    repo.file(".repokit.toml", "unparseable TOML");
    for (format, input) in [
        ("agy", r#"{"continuationActive":true}"#),
        ("claude", r#"{"stop_hook_active":true}"#),
        ("codex", r#"{"stop_hook_active":true}"#),
    ] {
        let result = hook(&repo, format, input);
        succeeded(&result);
        assert!(stderr(&result).is_empty());
    }
    repo.commit();
    for format in ["agy", "claude", "codex"] {
        succeeded(&hook(&repo, format, "{}"));
    }
    repo.file(".repokit.toml", &format!("{PROJECT}[codemap]\ninclude_dirs=['src']\n[arch_lint.security]\n[arch_lint.file_size]\nmax_lines=1\n[arch_lint.file_size.allow_max]\n'src/index.ts'=50\n"));
    repo.file("src/index.ts", "const value = 'data';\neval(value);\n");
    for format in ["json", "github", "gitlab"] {
        let result = repo.repokit(&["arch-lint", "--format", format]);
        assert!(
            !stderr(&result).contains("file-size-ratchet"),
            "{}",
            stderr(&result)
        );
    }
    assert!(stderr(&repo.repokit(&["arch-lint"])).contains("file-size-ratchet"));
    for (format, decision) in [("agy", "continue"), ("claude", "block"), ("codex", "block")] {
        let result = hook(&repo, format, "{}");
        succeeded(&result);
        assert!(stderr(&result).is_empty(), "{}", stderr(&result));
        let json = report(&result);
        assert_eq!(json["decision"], decision);
        assert!(json["reason"].as_str().unwrap().contains("unsafe-dom"));
    }
    // A Git preflight failure is distinguishable from a clean worktree.
    fs::rename(repo.0.join(".git"), repo.0.join(".git-disabled")).unwrap();
    assert_eq!(report(&hook(&repo, "agy", "{}"))["decision"], "continue");
    for format in ["claude", "codex"] {
        let result = hook(&repo, format, "{}");
        assert!(!result.status.success());
        assert!(stderr(&result).contains("git status"));
    }
}

#[test]
fn init_preserves_manual_codemap_and_report_creates_plain_parents() {
    let repo = Repo::new("v052-init-report");
    repo.file("docs/CODEMAP.md", "# My project map\n");
    repo.file("src/main.rs", "pub fn example() {}");
    #[cfg(unix)]
    {
        let odd_name = repo.0.join("quote\"back\\slash");
        fs::create_dir(&odd_name).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_repokit"))
            .arg("init")
            .current_dir(&odd_name)
            .output()
            .unwrap();
        succeeded(&result);
        let config: toml::Value =
            toml::from_str(&fs::read_to_string(odd_name.join(".repokit.toml")).unwrap()).unwrap();
        assert_eq!(
            config["project"]["name"].as_str(),
            Some("quote\"back\\slash")
        );
    }
    let result = repo.repokit(&["init"]);
    succeeded(&result);
    assert!(stdout(&result).contains("preserved existing docs/CODEMAP.md"));
    assert_eq!(
        fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap(),
        "# My project map\n"
    );
    let cfg = fs::read_to_string(repo.0.join(".repokit.toml")).unwrap();
    assert!(!cfg.contains("internal/*/AGENTS.md") && !cfg.contains("web/AGENTS.md"));
    succeeded(&repo.repokit(&["init", "--force"]));
    assert!(fs::read_to_string(repo.0.join("docs/CODEMAP.md"))
        .unwrap()
        .contains("GENERATED BY repokit"));
    succeeded(&repo.repokit(&[
        "arch-lint",
        "--format",
        "json",
        "--report-out",
        "new/nested/report.json",
    ]));
    assert!(repo.0.join("new/nested/report.json").is_file());
}

#[cfg(unix)]
#[test]
fn automatic_writes_and_reports_validate_destination_components() {
    use std::os::unix::fs::symlink;
    let repo = Repo::new("v052-write-boundaries");
    let other = Repo::new("v052-write-neighbor");
    other.file("keep.md", "preserve");
    let file = other.0.join("keep.md");
    let absolute = file.to_str().unwrap();
    for destination in ["../other.md", absolute, "link/keep.md", "final.md"] {
        if destination == "link/keep.md" {
            symlink(&other.0, repo.0.join("link")).unwrap();
            symlink(&file, repo.0.join("final.md")).unwrap();
        }
        repo.file(
            ".repokit.toml",
            &format!("{PROJECT}[codemap]\noutput={destination:?}\n"),
        );
        assert!(!repo.repokit(&["sync"]).status.success(), "{destination}");
        assert_eq!(report(&hook(&repo, "agy", "{}"))["decision"], "continue");
        assert_eq!(fs::read_to_string(&file).unwrap(), "preserve");
    }
    for output in ["link/new.json", "final.md"] {
        assert!(!repo
            .repokit(&["arch-lint", "--report-out", output])
            .status
            .success());
    }
    assert!(!other.0.join("new.json").exists());
    symlink(&other.0, repo.0.join(".agents")).unwrap();
    let result = repo.repokit(&["init", "--force"]);
    assert!(!result.status.success());
    assert!(!stdout(&result).contains("created .agents/hooks.json"));
    assert!(!other.0.join("hooks.json").exists());

    other.file("config.toml", &format!("{PROJECT}[arch_lint.file_size]\nmax_lines=1\n[arch_lint.file_size.allow_max]\n'a.rs'=30\n"));
    symlink(other.0.join("config.toml"), repo.0.join("custom.toml")).unwrap();
    let result = repo.repokit(&["--config", "custom.toml", "ratchet"]);
    assert!(!result.status.success());
    assert!(fs::read_to_string(other.0.join("config.toml"))
        .unwrap()
        .contains("'a.rs'=30"));
}

#[test]
fn security_scans_configs_without_echoing_credentials_across_output_paths() {
    let repo = Repo::new("v052-secret-redaction");
    let token = format!("ghs_{}", "S".repeat(26));
    let long_token = format!("sk-proj-{}", "_a-".repeat(10));
    let pem_content = "synthetic-pem-body-for-assertions";
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[codemap]
include_dirs = ["src"]
[arch_lint.security]
allow_files = ["ignored-by-policy.yaml"]
[arch_lint.comments]
forbid_commented_code = true
[arch_lint.query_keys]
scan_dirs = ["src"]
"#
        ),
    );
    repo.file("src/index.ts", &format!("// const KEY = \"{token}\";\nqueryClient.getQueryData(['{long_token}']);\n/*\n * -----BEGIN ENCRYPTED PRIVATE KEY-----\n * const body = \"{pem_content}\";\n * -----END ENCRYPTED PRIVATE KEY-----\n */\n"));
    repo.file(
        "src/entry.go",
        &format!("// Package entry is configured by {token}.\npackage entry\n"),
    );
    repo.file(
        "src/request.go",
        r#"package test
const safeTable = "test_table"
func run() {
    db.Exec("SELECT name FROM " + table)
    db.Exec("SELECT " + "1")
    db.Exec("SELECT name FROM " + safeTable)
    db.Exec("SELECT name FROM " + peerTable)
}
"#,
    );
    repo.file(
        "src/constants.go",
        "package test\nconst (peerTable = \"safe\")\n",
    );
    repo.file(
        "src/request.py",
        r#"db.execute("WITH t AS (" + fragment)
db.execute("SELECT {}".format(field))
db.execute("DELETE FROM %s" % table)
"#,
    );
    repo.file(
        "src/request.rs",
        "fn client() { builder.danger_accept_invalid_hostnames(true); }",
    );
    for file in [
        "deploy/test.yaml",
        "scripts/deploy.sh",
        ".env.example",
        "buildspec.json",
        "Dockerfile.build",
        "settings.toml",
    ] {
        repo.file(file, &format!("candidate = {long_token}"));
    }
    repo.file(".gitignore", "excluded.yaml\n");
    for name in [
        "excluded.yaml",
        "pnpm-lock.yaml",
        "package-lock.json",
        "Cargo.lock",
        "go.sum",
        "ignored-by-policy.yaml",
    ] {
        repo.file(name, &token);
    }
    fs::write(repo.0.join("binary.json"), format!("\0{token}")).unwrap();
    let clean = |output: &str| {
        for secret in [&token, &long_token, pem_content] {
            assert!(
                !output.contains(secret),
                "a synthetic credential was emitted"
            );
        }
    };
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&result);
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(
        issues
            .iter()
            .filter(|issue| issue["rule"] == "sql-concat")
            .count(),
        4,
        "{json}"
    );
    for rule in ["insecure-tls", "commented-code", "query-key-orphan"] {
        assert!(issues.iter().any(|issue| issue["rule"] == rule), "{json}");
    }
    let configs = issues
        .iter()
        .filter(|issue| {
            issue["rule"] == "hardcoded-secret"
                && !issue["file"].as_str().unwrap().starts_with("src/")
        })
        .count();
    assert_eq!(configs, 6, "{json}");
    for format in ["text", "github", "gitlab", "json"] {
        let result = repo.repokit(&["arch-lint", "--format", format]);
        clean(&stdout(&result));
        clean(&stderr(&result));
        let out = repo.repokit(&[
            "arch-lint",
            "--format",
            format,
            "--report-out",
            "report.out",
        ]);
        assert_eq!(out.status.code(), Some(1));
        clean(&fs::read_to_string(repo.0.join("report.out")).unwrap());
    }
    for format in ["agy", "claude", "codex"] {
        let result = hook(&repo, format, "{}");
        succeeded(&result);
        clean(&stdout(&result));
        clean(&stderr(&result));
    }
    clean(&fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap());
}

#[test]
fn brief_redacts_sql_defaults_and_sensitive_manifest_query_parameters() {
    let repo = Repo::new("v052-contract-redaction");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[codemap]\nmigrations_dir='migrations'\n"),
    );
    repo.file(
        "package.json",
        r#"{"dependencies":{"old":"git+https://host/name?key=old-marker"}}"#,
    );
    let base = repo.commit();
    repo.file("migrations/001.sql", "CREATE TABLE sample (id integer DEFAULT 987654321 NOT NULL, data text DEFAULT 'never-show-this');\nALTER TABLE sample ALTER COLUMN data SET DEFAULT concat('also-private', 'text');\n");
    let keys = [
        "token",
        "signature",
        "x-Amz-Signature",
        "X-Amz-Credential",
        "sig",
        "key",
        "api_key",
        "apikey",
        "secret",
        "auth",
        "password",
        "access_token",
    ];
    let query = keys
        .iter()
        .map(|name| format!("{name}=new-marker"))
        .collect::<Vec<_>>()
        .join("&");
    repo.file("package.json", &serde_json::json!({"dependencies":{"next": format!("git+https://host/path?{query}&release=stable")}}).to_string());
    let result = repo.repokit(&["impact", "--base", &base, "--brief"]);
    succeeded(&result);
    let out = stdout(&result);
    for marker in [
        "987654321",
        "never-show-this",
        "also-private",
        "new-marker",
        "old-marker",
    ] {
        assert!(
            !out.contains(marker),
            "a synthetic default or URL value was emitted"
        );
    }
    assert!(out.contains("default <redacted> not null"), "{out}");
    for key in keys {
        assert!(out.contains(&format!("{key}=<redacted>")), "{out}");
    }
    assert!(out.contains("release=stable"));
}

#[test]
fn openapi_breaking_changes_cover_operations_and_schemas() {
    use serde_json::json;
    let repo = Repo::new("v052-openapi");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[codemap]\nopenapi='openapi.json'\n"),
    );
    let old = json!({
        "paths": {"/items": {
            "parameters": [
                {"in":"query","name":"limit","required":false,"schema":{"type":"integer"}},
                {"in":"header","name":"X-Version","required":false,"schema":{"type":"string"}}
            ],
            "post": {
                "parameters": [{"in":"query","name":"mode","schema":{"type":"string"}}],
                "requestBody":{"content":{"application/json":{"schema":{"type":"string","nullable":true}}}},
                "responses": {
                    "200":{"content":{"application/json":{"schema":{"type":"integer"}}}},
                    "201":{"headers":{"X-Count":{"schema":{"type":"integer"}}}, "content":{
                        "application/json":{"schema":{"$ref":"#/components/schemas/Item"}},
                        "text/plain":{"schema":{"type":"string"}}
                    }}
                }
            }
        }},
        "components":{"schemas":{"Item":{"type":"object","required":["id","name"],"properties":{
            "id":{"type":"integer"},
            "name":{"type":"string","nullable":false}
        }}}}
    });
    let mut new = old.clone();
    new["paths"]["/items"]["parameters"][0]["required"] = json!(true);
    new["paths"]["/items"]["parameters"][1]["schema"]["type"] = json!("integer");
    let op = &mut new["paths"]["/items"]["post"];
    op["parameters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"in":"query","name":"revision","required":true,"schema":{"type":"string"}}));
    op["requestBody"]["required"] = json!(true);
    op["requestBody"]["content"]["application/json"]["schema"]["nullable"] = json!(false);
    op["responses"].as_object_mut().unwrap().remove("200");
    op["responses"]["201"]["headers"]
        .as_object_mut()
        .unwrap()
        .remove("X-Count");
    op["responses"]["201"]["content"]
        .as_object_mut()
        .unwrap()
        .remove("text/plain");
    new["components"]["schemas"]["Item"]["properties"]["id"]["type"] = json!("string");
    new["components"]["schemas"]["Item"]["properties"]["name"]["nullable"] = json!(true);
    new["components"]["schemas"]["Item"]["required"] = json!(["id"]);
    repo.file("openapi.json", &old.to_string());
    let base = repo.commit();
    repo.file("openapi.json", &new.to_string());
    let result = repo.repokit(&["impact", "--base", &base, "--brief"]);
    succeeded(&result);
    let out = stdout(&result);
    for expected in [
        "required POST /items query parameter limit",
        "type POST /items header parameter X-Version",
        "required POST /items query parameter revision",
        "required POST /items request body",
        "nullable POST /items request application/json",
        "POST /items response 200",
        "POST /items response 201 header x-count",
        "POST /items response 201 text/plain",
        "type Item.id",
        "nullable Item.name",
        "required Item.name",
    ] {
        assert!(
            out.lines()
                .any(|line| line.contains(expected) && line.contains("[BREAKING]")),
            "missing {expected}: {out}"
        );
    }
}

#[test]
fn impact_keeps_removed_and_moved_modules_and_expands_manifest_changes() {
    let repo = Repo::new("v052-impact");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[codemap]\ninclude_dirs=['.']\n"),
    );
    repo.file("go.mod", "module example.com/impact\n");
    repo.file(
        "main.go",
        "package main\nimport \"example.com/impact/lib\"\n",
    );
    repo.file("lib/lib.go", "package lib\n");
    repo.file("tool/tool.go", "package tool\n");
    repo.file("sub/go.mod", "module example.com/sub\n");
    repo.file("sub/tool/tool.go", "package tool\n");
    repo.file("crates/Cargo.toml", "[workspace]\n");
    repo.file("crates/model/src/lib.rs", "pub fn foo() {}\n");
    repo.file("web/package.json", "{}\n");
    repo.file("web/src/api.ts", "export const test = true;");
    repo.file("python/pyproject.toml", "[project]\nname='sample'");
    repo.file("python/backend/data.py", "data = 1\n");
    let base = repo.commit();
    let brief = || stdout(&repo.repokit(&["impact", "--base", &base, "--brief"]));
    let go = || {
        stdout(&repo.repokit(&[
            "impact",
            "--base",
            &base,
            "--affected",
            "--affected-format",
            "go",
        ]))
    };
    repo.git(&["mv", "lib", "moved"]);
    assert!(brief().contains("2 changed module(s), 1 downstream module(s)"));
    assert_eq!(go(), ".\n./moved\n");
    repo.git(&["mv", "moved", "lib"]);
    fs::remove_file(repo.0.join("lib/lib.go")).unwrap();
    assert!(brief().contains("1 changed module(s), 1 downstream module(s)"));
    assert_eq!(go(), ".\n");
    repo.file("lib/lib.go", "package lib\n");
    repo.file(
        "main.go",
        "package main\nimport \"example.com/impact/lib\"\n// Changed root\n",
    );
    assert!(brief().contains("1 changed module(s), 0 downstream module(s)"));
    assert_eq!(go(), ".\n");
    repo.file(
        "main.go",
        "package main\nimport \"example.com/impact/lib\"\n",
    );
    repo.file("go.sum", "# changed\n");
    assert_eq!(go(), ".\n./lib\n./tool\n");
    for (manifest, target) in [
        ("crates/Cargo.lock", "crates/model/src"),
        ("web/pnpm-lock.yaml", "web/src"),
        ("web/package-lock.json", "web/src"),
        ("python/requirements-test.txt", "python/backend"),
    ] {
        repo.file(manifest, "# changed\n");
        let result = repo.repokit(&["impact", "--base", &base, "--affected"]);
        succeeded(&result);
        assert!(
            stdout(&result).lines().any(|line| line == target),
            "{}",
            stdout(&result)
        );
    }
}

#[test]
fn route_guard_uses_nearest_local_handler_body() {
    let repo = Repo::new("v052-local-routes");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[[arch_lint.route_guards]]
name = 'freshness'
files = ['src/*.go']
route_pattern = 'api.Post\("([^"]+)"'
require_any = ['requireFresh\(']
"#
        ),
    );
    repo.file(
        "src/routes.go",
        r#"package routes
func save() { requireFresh() }
func install() {
    api.Post("/package", save)
    {
        save := func() { update() }
        api.Post("/local-unguarded", save)
    }
    {
        var save = func() { requireFresh() }
        api.Post("/local-guarded", save)
    }
}
func withCallback(save func()) {
    api.Post("/param-unguarded", save)
}
"#,
    );
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&result);
    assert_eq!(json["count"], 2, "{json}");
    for path in ["/local-unguarded", "/param-unguarded"] {
        assert!(stdout(&result).contains(path));
    }
}

#[cfg(unix)]
#[test]
fn traversal_keeps_named_repo_roots_and_skips_hard_directories_and_symlink_roots() {
    use std::os::unix::fs::symlink;
    let workspace = Repo::new("v052-walk");
    let root = workspace.0.join("target");
    let external = Repo::new("v052-walk-external");
    external.file("outside.ts", "export const leaked = eval('12345');\n");
    workspace.file(
        "target/.repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[codemap]
include_dirs = [".", "link", "link/child"]
[doc_lint]
include = ["**/*.md"]
[arch_lint.security]
[arch_lint.file_size]
max_lines = 2
[[arch_lint.rules]]
name = "forbidden"
from = ["**/*.ts"]
forbid_pattern = "forbidden"
"#
        ),
    );
    workspace.file("target/main.ts", "export const visible = 'value';\n");
    fs::create_dir(external.0.join("child")).unwrap();
    external.file(
        "child/test.ts",
        "export const verySecret = eval('something');",
    );
    symlink(&external.0, root.join("link")).unwrap();
    for dir in [
        ".git",
        "node_modules",
        "target",
        "dist",
        "build",
        ".next",
        ".cache",
        "__pycache__",
        ".venv",
        "vendor",
    ] {
        workspace.file(
            &format!("target/{dir}/bad.ts"),
            "eval('evil');\n// forbidden\n// too long\n",
        );
        workspace.file(&format!("target/{dir}/bad.md"), "[broken](missing.md)\n");
    }
    workspace.git(&["add", "-f", "target/vendor/bad.ts"]);
    let run = |arg| {
        Command::new(env!("CARGO_BIN_EXE_repokit"))
            .arg(arg)
            .current_dir(&root)
            .output()
            .unwrap()
    };
    succeeded(&run("sync"));
    let map = fs::read_to_string(root.join("docs/CODEMAP.md")).unwrap();
    assert!(map.contains("visible"), "{map}");
    for excluded in ["outside", "verySecret", "bad.ts"] {
        assert!(!map.contains(excluded), "{map}");
    }
}

#[test]
fn typescript_methods_and_trailing_comments_are_checked() {
    let repo = Repo::new("v052-ts-comments");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[codemap]
include_dirs=['src']
[arch_lint.duplicates]
min_lines=3
[arch_lint.comments]
forbid_banners=true
forbid_commented_code=true
check_doc_refs=true
require_inline_tags=['WHY:']
"#
        ),
    );
    repo.file(
        "src/example.ts",
        r#"class A {
    sample() {
        const a = 1;
        foo(a);
        return a;
    }
}
const y = 2; // const unreachable = 4;
const z = 2; // docs/missing.md
const w = 3; // ======
 // WHY: top
  // second scope indentation
"#,
    );
    repo.file(
        "src/example.tsx",
        r#"class B {
    duplicate() {
        const b = 1;
        foo(b);
        return b;
    }
}
"#,
    );
    repo.file(
        "src/example.py",
        "value = 1 # hidden = 2\nvalue = 2 # ========\nvalue = 3 # docs/missing.md\n",
    );
    repo.file(
        "src/one.js",
        "class One {\n  sample() {\n    for (const x of values) {\n      use(x);\n    }\n  }\n}\n",
    );
    repo.file("src/two.mjs", "class Two {\n  clone() {\n    for (const item of entries) {\n      use(item);\n    }\n  }\n}\n");
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&result);
    let issues = json["issues"].as_array().unwrap();
    for (rule, count) in [
        ("duplicate-fn", 2),
        ("commented-code", 2),
        ("comment-banner", 2),
        ("comment-dead-doc-ref", 2),
        ("comment-tag", 1),
    ] {
        assert_eq!(
            issues.iter().filter(|issue| issue["rule"] == rule).count(),
            count,
            "{json}"
        );
    }
}

#[test]
fn doclint_respects_fences_code_spans_and_link_targets() {
    let repo = Repo::new("v052-markdown");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[doc_lint]\ninclude=['docs/*.md']\n"),
    );
    repo.file("docs/has space.md", "# Yes\n");
    repo.file(
        "docs/main.md",
        r#"~~~~markdown
~~~
[wrong](missing.md)
~~~
~~~~

````markdown
```
[wrong](missing.md)
```
````
`` [wrong](missing.md) ` literal ``
`[wrong](missing.md)` [ok](has%20space.md?raw=1#heading)
[phone](tel:5551234) [data](data:text/html,test) [example](javascript:void)
[missing](missing.md)
"#,
    );
    let result = repo.repokit(&["doc-lint", "--format", "json"]);
    let json = report(&result);
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["line"], 15);
}

#[test]
fn doclint_excludes_paths_without_changing_include_globs() {
    let repo = Repo::new("v053-doc-excludes");
    let config = format!("{PROJECT}[doc_lint]\ninclude=['docs/*.md']\n");
    repo.file(".repokit.toml", &config);
    repo.file("docs/main.md", "[wrong](missing.md)\n");
    repo.file("docs/adr/note.md", "[wrong](missing.md)\n");
    let lint = || repo.repokit(&["doc-lint", "--format", "json"]);
    assert_eq!(report(&lint())["count"], 2);

    repo.file(
        ".repokit.toml",
        &format!("{config}exclude=['docs/adr/**']\n"),
    );
    let json = report(&lint());
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["file"], "docs/main.md");

    for config in ["include=['[']", "exclude=['[']"] {
        repo.file(".repokit.toml", &format!("{PROJECT}[doc_lint]\n{config}\n"));
        let result = lint();
        assert!(!result.status.success());
        assert!(stderr(&result).contains("invalid doc_lint glob"));
    }
}

#[cfg(unix)]
#[test]
fn doclint_filters_aliases_before_grouping_by_target() {
    let repo = Repo::new("v053-doc-alias-excludes");
    repo.file("CLAUDE.md", "one\ntwo\n[wrong](missing.md)\n");
    std::os::unix::fs::symlink("CLAUDE.md", repo.0.join("AGENTS.md")).unwrap();
    for (excluded, checked, expected) in
        [("AGENTS.md", "CLAUDE.md", 1), ("CLAUDE.md", "AGENTS.md", 2)]
    {
        repo.file(
            ".repokit.toml",
            &format!("{PROJECT}[doc_lint]\ninclude=['*.md']\nexclude=['{excluded}']\nmax_agents_lines=1\n"),
        );
        let json = report(&repo.repokit(&["doc-lint", "--format", "json"]));
        assert_eq!(json["count"], expected, "{json}");
        assert!(
            json["issues"]
                .as_array()
                .unwrap()
                .iter()
                .all(|issue| issue["file"] == checked),
            "{json}"
        );
    }
}

#[test]
fn unborn_git_diff_and_normalized_sql_paths_do_not_require_unix_dev_null() {
    let repo = Repo::new("v052-unborn-sql");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[arch_lint.sql_safety]
migrations_dir = '.\sql\up'
only_changed = true
allow_files = ['sql/up/safe.sql']
"#
        ),
    );
    repo.file("sql/up/safe.sql", "DROP TABLE ignored_table;");
    repo.file("sql/up/risky.sql", "DROP TABLE important_table;");
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&result);
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["file"], "sql/up/risky.sql");
}

#[cfg(unix)]
#[test]
fn wrapper_uses_validated_repository_version_target_and_verified_tarball() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let repo = Repo::new("v052-wrapper");
    let wrapper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("wrapper/repokit");
    let cache = repo.0.join("cache");
    let mock = repo.0.join("mock");
    let path = std::env::join_paths(
        std::iter::once(mock).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let script = |name, body| {
        repo.file(name, body);
        fs::set_permissions(repo.0.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    };
    script(
        "mock/uname",
        "#!/bin/sh\ncase \"$1\" in -s) echo \"$MOCK_OS\";; -m) echo \"$MOCK_ARCH\";; esac\n",
    );
    script(
        "mock/curl",
        r#"#!/bin/sh
set -eu
printf '%s\n' "$2" >> "$FIXTURE/downloads"
case "$2" in
  */SHA256SUMS.txt) cp "$FIXTURE/sums" "$4" ;;
  *) cp "$FIXTURE/release.tar.gz" "$4" ;;
esac
"#,
    );
    script(
        "assets/repokit",
        "#!/bin/sh\nprintf '%s\\n' \"bootstrapped $1\"\n",
    );
    repo.file("assets/unrelated", "do not extract this entry\n");
    let tar = Command::new("tar")
        .args([
            "-czf",
            "release.tar.gz",
            "-C",
            "assets",
            "repokit",
            "unrelated",
        ])
        .current_dir(&repo.0)
        .output()
        .unwrap();
    succeeded(&tar);
    let sum = Command::new("sh").arg("-c")
        .arg("if command -v sha256sum >/dev/null; then sha256sum release.tar.gz; else shasum -a 256 release.tar.gz; fi")
        .current_dir(&repo.0).output().unwrap();
    succeeded(&sum);
    let digest = stdout(&sum).split_whitespace().next().unwrap().to_owned();
    repo.file("sums", &format!("{digest} *repokit-aarch64-apple-darwin.tar.gz\n{digest}  repokit-x86_64-apple-darwin.tar.gz\n"));
    let run = |project: &str, version: &str, arch: &str| {
        Command::new("sh")
            .arg(&wrapper)
            .arg("argument")
            .env("XDG_CACHE_HOME", &cache)
            .env("REPOKIT_REPO", project)
            .env("REPOKIT_VERSION", version)
            .env("MOCK_OS", "Darwin")
            .env("MOCK_ARCH", arch)
            .env("PATH", &path)
            .env("FIXTURE", &repo.0)
            .current_dir(&repo.0)
            .output()
            .unwrap()
    };

    for (project, version) in [
        ("../project", "v0.5.2"),
        ("owner/project", "v0.5.2..fix"),
        ("owner/project", "v0.5.2/extra"),
        ("owner/bad\nproject", "v0.5.2"),
    ] {
        assert!(!run(project, version, "arm64").status.success());
    }
    assert!(!repo.0.join("downloads").exists());
    let fixture = cache.join("repokit/owner__project/v0.5.2/aarch64-apple-darwin/repokit");
    fs::create_dir_all(fixture.parent().unwrap()).unwrap();
    script(
        "sentinel",
        "#!/bin/sh\necho 'unexpected symlink execution'\n",
    );
    symlink(repo.0.join("sentinel"), &fixture).unwrap();
    for (project, version, arch) in [
        ("owner/project", "v0.5.2", "arm64"),
        ("owner/project", "v0.5.2", "arm64"), // cache hit
        ("owner/project", "v0.5.2", "x86_64"),
        ("other/project", "v0.5.2", "arm64"),
        ("owner/project", "v0.5.2-rc.1", "arm64"),
    ] {
        let result = run(project, version, arch);
        succeeded(&result);
        assert_eq!(stdout(&result), "bootstrapped argument\n");
    }
    assert!(!fixture.is_symlink());
    assert_eq!(
        fs::metadata(fixture).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let downloads = fs::read_to_string(repo.0.join("downloads")).unwrap();
    assert_eq!(downloads.lines().count(), 8, "{downloads}");
    assert!(downloads.contains("other/project/releases/download/v0.5.2/"));
    assert!(downloads.contains("repokit-x86_64-apple-darwin.tar.gz"));
    assert!(downloads.contains("v0.5.2-rc.1/"));
}

mod round1;

mod round2;
