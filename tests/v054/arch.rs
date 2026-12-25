use super::Repo;
use serde_json::Value;

const PROJECT: &str = "[project]\nname = 'rules'\n";

fn issues(repo: &Repo, args: &[&str]) -> Vec<Value> {
    let output = repo.repokit(&[&["arch-lint", "--format", "json"][..], args].concat());
    let report: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&output.stderr)));
    report["issues"].as_array().unwrap().clone()
}

#[test]
fn patterns_use_repo_scope_and_deduplicate_overlapping_code_roots() {
    let repo = Repo::new("v054-pattern-scope");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{PROJECT}
[codemap]
include_dirs = ["web", "web/src"]
exclude_patterns = [".test.ts", "release-notes.json"]
[[arch_lint.rules]]
name = "code"
from = ["**"]
forbid_pattern = "PROHIBITED"
[[arch_lint.rules]]
name = "repo"
scope = "repo"
from = ["**"]
forbid_pattern = "PROHIBITED"
allow_files = ["deploy/allowed.yaml", ".repokit.toml"]
"#
        ),
    );
    repo.file(".gitignore", "ignored/\n");
    for path in [
        "README.md",
        ".gitlab-ci.yml",
        "deploy/values.yaml",
        "deploy/allowed.yaml",
        "web/src/release-notes.json",
        "web/src/widget.test.ts",
        "web/src/widget.ts",
        "ignored/readme.md",
        "dist/generated.md",
    ] {
        repo.file(path, "// PROHIBITED\n");
    }
    repo.file("web/src/allowed.ts", "// PROHIBITED arch-ok\n");
    #[cfg(unix)]
    std::os::unix::fs::symlink(repo.0.join("README.md"), repo.0.join("alias.md")).unwrap();

    let results = issues(&repo, &[]);
    let files = |rule: &str| {
        results
            .iter()
            .filter(|item| item["rule"] == rule)
            .map(|item| item["file"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(files("code"), ["web/src/widget.ts"]);
    assert_eq!(
        files("repo"),
        [
            ".gitlab-ci.yml",
            "README.md",
            "deploy/values.yaml",
            "web/src/release-notes.json",
            "web/src/widget.test.ts",
            "web/src/widget.ts",
        ]
    );
}

#[test]
fn rules_only_scan_changed_files_against_git_base() {
    let repo = Repo::new("v054-rules-changed");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{PROJECT}
[codemap]
include_dirs = ["src"]
[[arch_lint.rules]]
name = "changed"
scope = "repo"
only_changed = true
from = ["**"]
forbid_pattern = "PROHIBITED"
forbid_imports = ["lodash"]
"#
        ),
    );
    let code = "import lib from 'lodash';\n// PROHIBITED\n";
    for path in [
        "src/changed.ts",
        "src/unchanged.ts",
        "tools/changed.js",
        "tools/unchanged.js",
    ] {
        repo.file(path, code);
    }
    let base = repo.commit();
    repo.file("src/changed.ts", &format!("{code}// committed change\n"));
    repo.commit();
    repo.file("tools/changed.js", &format!("{code}// unstaged change\n"));
    repo.file("tools/new.ts", code);

    let results = issues(&repo, &["--base", &base]);
    assert_eq!(results.len(), 6, "{results:?}");
    for file in ["src/changed.ts", "tools/changed.js", "tools/new.ts"] {
        let details: Vec<_> = results
            .iter()
            .filter(|item| item["file"] == file)
            .map(|item| item["detail"].as_str().unwrap())
            .collect();
        assert_eq!(
            details,
            [
                "forbidden import `lodash`",
                "forbidden pattern `PROHIBITED`"
            ]
        );
    }
    assert_eq!(issues(&repo, &[]).len(), 4);
}

#[test]
fn imports_prefer_internal_and_normalized_targets_then_match_raw_specifiers() {
    let repo = Repo::new("v054-import-targets");
    repo.file(".repokit.toml", &format!(r#"{PROJECT}
[codemap]
include_dirs = ["packages"]
exclude_patterns = [".test.ts", "_test.go"]
[arch_lint]
forbid_cycles = true
[[arch_lint.rules]]
name = "dist"
from = ["packages/**"]
forbid_imports = ["**/dist/**"]
[[arch_lint.rules]]
name = "repo"
scope = "repo"
from = ["**"]
forbid_imports = ["**/dist/**", "@pkg/core/**", "lodash", "./routes/page", "packages/ui/src/routes", "net/http", "urllib.parse", "std::io::*"]
allow_files = ["tools/allowed.ts"]
[[arch_lint.rules]]
name = "workspace"
from = ["**"]
forbid_imports = ["@pkg/core/**"]
[[arch_lint.rules]]
name = "safe-relative"
from = ["**"]
forbid_imports = ["packages/core/escape"]
"#));
    repo.file("packages/ui/src/routes/page.ts", "import '../App';\n");
    repo.file(
        "packages/ui/src/App.tsx",
        r#"import "../../core/dist/tokens";
import "../../core/dist/tokens.css";
import "@pkg/core/dist/index";
import data from "lodash";
import "./routes/page";
import "../../../../packages/core/escape";
import "https://example.invalid/library";
// import "@pkg/core/dist/fake";
"#,
    );
    repo.file(
        "packages/go/handler.go",
        "package handler\nimport \"net/http\"\n",
    );
    repo.file(
        "packages/go/handler_test.go",
        "package handler\nimport \"net/http\"\n",
    );
    repo.file("tools/external.py", "import urllib.parse as parse\n");
    repo.file("tools/external.rs", "use std::io::{self, Read};\n");
    repo.file(".gitignore", "tools/ignored.ts\n");
    for file in [
        "packages/ui/src/one.test.ts",
        "packages/ui/src/two.test.tsx",
    ] {
        repo.file(file, "import '../../core/dist/tokens.css';\n");
    }
    for file in [
        "tools/outside.ts",
        "tools/allowed.ts",
        "tools/ignored.ts",
        "dist/ignored.ts",
    ] {
        repo.file(file, "import '@pkg/core/dist/index';\n");
    }
    let results = issues(&repo, &[]);
    let got = |rule: &str, file: &str| {
        results
            .iter()
            .filter(|item| item["rule"] == rule && item["file"] == file)
            .map(|item| item["detail"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    let ui = "packages/ui/src/App.tsx";
    assert_eq!(
        got("dist", ui),
        [
            "forbidden import `packages/core/dist/tokens`",
            "forbidden import `packages/core/dist/tokens.css`",
            "forbidden import `@pkg/core/dist/index`",
        ]
    );
    assert_eq!(
        got("workspace", ui),
        ["forbidden import `@pkg/core/dist/index`"]
    );
    assert_eq!(
        got("repo", ui),
        [
            "forbidden import `packages/core/dist/tokens`",
            "forbidden import `packages/core/dist/tokens.css`",
            "forbidden import `@pkg/core/dist/index`",
            "forbidden import `lodash`",
            "forbidden import `packages/ui/src/routes`",
        ]
    );
    for (file, spec) in [
        (
            "packages/ui/src/one.test.ts",
            "packages/core/dist/tokens.css",
        ),
        (
            "packages/ui/src/two.test.tsx",
            "packages/core/dist/tokens.css",
        ),
        ("tools/outside.ts", "@pkg/core/dist/index"),
        ("packages/go/handler.go", "net/http"),
        ("packages/go/handler_test.go", "net/http"),
        ("tools/external.py", "urllib.parse"),
        ("tools/external.rs", "std::io::Read"),
    ] {
        assert_eq!(
            got("repo", file),
            [format!("forbidden import `{spec}`")],
            "{file}"
        );
    }
    assert_eq!(
        results
            .iter()
            .filter(|item| item["rule"] == "module-cycle")
            .count(),
        1
    );
    assert_eq!(results.len(), 17, "{results:?}");
}

#[test]
fn raw_imports_are_redacted_before_reporting() {
    let repo = Repo::new("v054-import-redaction");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{PROJECT}
[codemap]
include_dirs = ["src"]
[[arch_lint.rules]]
name = "raw"
from = ["**"]
forbid_imports = ["https://**"]
"#
        ),
    );
    let payload = "SynthMarker0123456789".repeat(2);
    repo.file(
        "src/external.ts",
        &format!("import 'https://example.invalid/a?token={payload}';\n"),
    );
    let results = issues(&repo, &[]);
    assert_eq!(results.len(), 1);
    let detail = results[0]["detail"].as_str().unwrap();
    assert!(detail.contains("[REDACTED_SECRET]") && !detail.contains(&payload));
}

#[test]
fn enum_sync_can_check_both_directions_for_dictionaries_and_openapi() {
    let repo = Repo::new("v054-enum-sync");
    let payload = "SynthMarker0123456789".repeat(2);
    repo.file("src/ru.ts", "shared: 'a',\nmissing: 'b',\nignored: 'c',\n");
    repo.file("src/en.ts", &format!(
        "shared: 'x',\n\nextra: 'y',\nextra: 'repeat',\ntargetIgnored: 'z',\n'ghp_{payload}': 'synthetic',\n"
    ));
    repo.file("openapi.json", r#"{"components":{"schemas":{"Label":{"properties":{"key":{"enum":["shared","missing","ignored"]}}}}}}"#);

    for source in [
        "source_files = ['src/ru.ts']\nsource_pattern = '([A-Za-z0-9_]+):'",
        "source_openapi_enum = 'Label.key'",
    ] {
        for (setting, expected) in [
            ("", 1),
            ("bidirectional = false", 1),
            ("bidirectional = true", 3),
        ] {
            repo.file(
                ".repokit.toml",
                &format!(
                    r#"{PROJECT}
[codemap]
include_dirs = ["src"]
openapi = "openapi.json"
[[arch_lint.enum_sync]]
name = "labels"
{source}
{setting}
target_file = "src/en.ts"
target_pattern = "(?:ghp_)?([A-Za-z0-9_]+)'?:"
ignore = ["ignored", "targetIgnored"]
reason = "Keep the labels aligned"
"#
                ),
            );
            let results = issues(&repo, &[]);
            assert_eq!(results.len(), expected, "{results:?}");
            let actual: Vec<_> = results
                .iter()
                .map(|item| {
                    (
                        item["line"].as_u64().unwrap(),
                        item["detail"].as_str().unwrap(),
                    )
                })
                .collect();
            assert!(actual.contains(&(1, "missing key `missing` required by labels")));
            if expected > 1 {
                assert!(actual.contains(&(3, "extra key `extra` not present in labels source")));
                assert!(actual.contains(&(
                    6,
                    "extra key `[REDACTED_SECRET]` not present in labels source"
                )));
                assert!(!format!("{results:?}").contains(&payload));
            }
            assert!(results.iter().all(|item| item["file"] == "src/en.ts"
                && item["rule"] == "enum-sync:labels"
                && item["reason"] == "Keep the labels aligned"));
        }
    }
}

#[test]
fn config_rejects_unknown_arch_rule_scope() {
    let repo = Repo::new("v054-invalid-scope");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}[[arch_lint.rules]]\nname = 'bad'\nfrom = ['**']\nscope = 'workspace'\n"
        ),
    );
    let output = repo.repokit(&["arch-lint"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("expected `code` or `repo`"));
}

#[test]
fn typescript_literal_require_is_linted_without_adding_graph_edges() {
    let repo = Repo::new("v054-ts-require");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{PROJECT}
[codemap]
include_dirs = ["src"]
[arch_lint]
forbid_cycles = true
[[arch_lint.rules]]
name = "code"
from = ["src/app/**"]
forbid_imports = ["lodash", "@pkg/core/**", "**/dist/**", "src/core"]
[[arch_lint.rules]]
name = "repo"
scope = "repo"
from = ["src/app/**"]
forbid_imports = ["lodash", "@pkg/core/**", "**/dist/**", "src/core"]
"#
        ),
    );
    let code = r#"const lib = require("lodash");
const pkg = require("@pkg/core/dist/index");
const theme = require(`../core/dist/theme.css`);
const core = require("../core/module");
const dynamic = require(`@pkg/core/dist/${name}`);
const member = window.require("lodash");
"#;
    for ext in ["ts", "tsx", "mts"] {
        repo.file(&format!("src/app/client.{ext}"), code);
    }
    repo.file("src/core/module.ts", "import '../app/client';\n");
    let results = issues(&repo, &[]);
    assert_eq!(results.len(), 24, "{results:?}");
    for ext in ["ts", "tsx", "mts"] {
        let path = format!("src/app/client.{ext}");
        for rule in ["code", "repo"] {
            let findings: Vec<_> = results
                .iter()
                .filter(|item| item["file"] == path && item["rule"] == rule)
                .map(|item| {
                    (
                        item["line"].as_u64().unwrap(),
                        item["detail"].as_str().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                findings,
                [
                    (1, "forbidden import `lodash`"),
                    (2, "forbidden import `@pkg/core/dist/index`"),
                    (3, "forbidden import `src/core/dist/theme.css`"),
                    (4, "forbidden import `src/core`"),
                ]
            );
        }
    }

    repo.file(
        "src/app/client.ts",
        &format!("{code}import core = require('../core/module');\n"),
    );
    let results = issues(&repo, &[]);
    assert_eq!(results.len(), 27, "{results:?}");
    assert_eq!(
        results
            .iter()
            .filter(|item| item["rule"] == "module-cycle")
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|item| item["line"] == 7 && item["detail"] == "forbidden import `src/core`")
            .count(),
        2
    );
}
