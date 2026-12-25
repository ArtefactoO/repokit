use super::{hook, report, stderr, stdout, succeeded, Repo, GRAPH, PROJECT};
use std::fs;

#[test]
fn url_credentials_are_masked_in_neighboring_rules_reports_hooks_and_codemap() {
    let repo = Repo::new("round2-url-credentials");
    let config = format!(
        "{PROJECT}{}",
        r#"
[codemap]
include_dirs = ["src"]
[arch_lint.security]
forbid_hardcoded_dsn = true
[arch_lint.query_keys]
scan_dirs = ["src"]
[arch_lint.comments]
forbid_commented_code = true
[[arch_lint.rules]]
name = "partial-uri"
from = ["src/*"]
forbid_pattern = 'SNPAS|QUERYVA'
"#
    );
    repo.file(".repokit.toml", &config);
    repo.file(
        "src/main.ts",
        r#"client.getQueryData(["postgres://DSNUSER:DSNPASS@db/app"]);
client.getQueryData(["https://api.example/path?sig=URLQUERYVALUE&other=OTHER_QUERY"]);
    // const x = "postgres://DSNUSER:DSNPASS@db/app";
"#,
    );
    repo.file("src/main.go", "// Package main documents postgres://DSNUSER:DSNPASS@db/app and https://api.example/list?q=URLQUERYVALUE.\npackage main\n");
    let clean = |text: &str| {
        for marker in [
            "DSNUSER",
            "DSNPASS",
            "URLQUERYVALUE",
            "OTHER_QUERY",
            "SNPAS",
            "QUERYVA",
        ] {
            assert!(
                !text.contains(marker),
                "credential fragment {marker} appeared in output"
            );
        }
    };

    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&arch);
    for rule in [
        "hardcoded-dsn",
        "query-key-orphan",
        "commented-code",
        "partial-uri",
    ] {
        assert!(
            json["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["rule"] == rule),
            "{json}"
        );
    }
    assert!(json["issues"]
        .as_array()
        .unwrap()
        .iter()
        .all(|issue| { issue["rule"] != "hardcoded-url" && issue["rule"] != "hardcoded-secret" }));
    for format in ["text", "json", "github", "gitlab"] {
        let arch = repo.repokit(&["arch-lint", "--format", format]);
        assert_eq!(arch.status.code(), Some(1));
        clean(&stdout(&arch));
        clean(&stderr(&arch));
        let written = repo.repokit(&[
            "arch-lint",
            "--format",
            format,
            "--report-out",
            "report.out",
        ]);
        assert_eq!(written.status.code(), Some(1));
        clean(&stdout(&written));
        clean(&stderr(&written));
        let stored = fs::read_to_string(repo.0.join("report.out")).unwrap();
        assert!(stored.contains("[REDACTED_SECRET]"));
        clean(&stored);
    }
    for format in ["agy", "claude", "codex"] {
        let out = hook(&repo, format, "{}");
        succeeded(&out);
        assert!(stdout(&out).contains("[REDACTED_SECRET]"));
        clean(&stdout(&out));
        clean(&stderr(&out));
    }
    let codemap = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
    assert!(codemap.contains("Package main documents") && codemap.contains("[REDACTED_SECRET]"));
    clean(&codemap);
}

#[test]
fn interpolated_urls_and_dsns_use_only_static_hosts_after_userinfo() {
    let repo = Repo::new("round2-template-origins");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[codemap]
include_dirs = ["src"]
[arch_lint.security]
forbid_hardcoded_urls = true
forbid_hardcoded_dsn = true
forbid_hardcoded_hosts = true
allow_hosts = ["ALLOWED.example"]
[[arch_lint.rules]]
name = "template-fragment"
from = ["src/*"]
forbid_pattern = 'TS_USERINFO|PY_USERINFO'
"#
        ),
    );
    repo.file(
        "src/example.ts",
        r#"const url = `https://TS_USERINFO:${secret("value")}@api.example/list?sig=TS_QUERY`;
const prefix = `https://${host}/api`;
const allow = `https://HIDDEN:${token}@allowed.example/list`;
const dsn = `postgresql://${user}:${password}@localhost/db`;
"#,
    );
    repo.file(
        "src/example.py",
        r#"link = f"https://PY_USERINFO:{password}@api.example/list?sig=PY_QUERY"
prefix = f"https://{host}/api"
allowed = f"https://HIDDEN:{password}@allowed.example/list"
dsn = f"postgresql://{user}:{password}@db.example/db"
"#,
    );
    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&arch);
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 7, "{json}");
    assert_eq!(
        issues
            .iter()
            .filter(|issue| issue["detail"] == "hardcoded URL origin https://api.example")
            .count(),
        2
    );
    assert_eq!(
        issues
            .iter()
            .filter(|issue| issue["rule"] == "hardcoded-dsn")
            .count(),
        2
    );
    assert_eq!(
        issues
            .iter()
            .filter(|issue| issue["detail"] == "hardcoded host localhost")
            .count(),
        1
    );
    let clean = |output: &str| {
        for marker in [
            "TS_USERINFO",
            "PY_USERINFO",
            "TS_QUERY",
            "PY_QUERY",
            "HIDDEN",
            "allowed.example",
        ] {
            assert!(!output.contains(marker));
        }
    };
    for format in ["text", "json", "github", "gitlab"] {
        let result = repo.repokit(&["arch-lint", "--format", format]);
        clean(&stdout(&result));
        clean(&stderr(&result));
        let stored = repo.repokit(&[
            "arch-lint",
            "--format",
            format,
            "--report-out",
            "templates.out",
        ]);
        assert_eq!(stored.status.code(), Some(1));
        clean(&fs::read_to_string(repo.0.join("templates.out")).unwrap());
    }
    for format in ["agy", "claude", "codex"] {
        let result = hook(&repo, format, "{}");
        succeeded(&result);
        assert!(stdout(&result).contains("https://api.example"));
        clean(&stdout(&result));
        clean(&stderr(&result));
    }
}

#[test]
fn multi_host_dsns_scan_all_addresses_and_honor_allowlist_per_host() {
    let repo = Repo::new("round2-dsn-lists");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            r#"
[codemap]
include_dirs = ["src"]
[arch_lint.security]
forbid_hardcoded_dsn = true
forbid_hardcoded_hosts = true
allow_hosts = ["10.0.0.1"]
"#
        ),
    );
    repo.file(
        "src/source.go",
        r#"package source
const p0 = "postgresql://actor:SYNTH_PASS@10.0.0.1,10.0.0.2/data"
const p1 = "postgres://actor:SYNTH_PASS@10.0.0.1:5432,192.168.9.4:5433/data"
const m0 = "mongodb://db-a,db-b/app?replicaSet=SYNTH_QUERY"
const m1 = "mongodb://db-a:27017,172.16.0.5:27018/app"
const bare = "postgres://"
"#,
    );
    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    let json = report(&arch);
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 7, "{json}");
    assert_eq!(
        issues
            .iter()
            .filter(|issue| issue["rule"] == "hardcoded-dsn")
            .count(),
        4
    );
    for ip in ["10.0.0.2", "192.168.9.4", "172.16.0.5"] {
        assert!(issues
            .iter()
            .any(|issue| issue["detail"] == format!("hardcoded host {ip}")));
    }
    for marker in ["SYNTH_PASS", "SYNTH_QUERY", "10.0.0.1"] {
        assert!(!stdout(&arch).contains(marker));
    }
}

#[test]
fn rust_test_items_and_external_test_module_do_not_mask_adjacent_production() {
    let repo = Repo::new("round2-rust-test-regions");
    repo.file(
        "Cargo.toml",
        "[package]\nname = 'fixture'\nversion = '0.1.0'\n",
    );
    repo.file(
        "src/lib.rs",
        r#"#[cfg( test )]
mod tests;

#[cfg(test)]
mod inline_only {
    #[test]
    fn inline() {
        let _ = "postgres://localhost:5432/test";
    }
    fn helper() {
        let _ = "postgres://localhost:5432/test";
    }
}
#[test]
fn standalone() {
    let _ = "postgres://localhost:5432/test";
}
"#,
    );
    repo.file(
        "src/tests.rs",
        r#"fn helper() {
    let _ = "postgres://localhost:5432/test";
}
#[test]
fn smoke() { helper(); }
"#,
    );
    succeeded(&repo.repokit(&["init"]));
    let cfg_path = repo.0.join(".repokit.toml");
    let cfg_text = fs::read_to_string(&cfg_path).unwrap();
    assert!(!cfg_text.contains("forbid_hardcoded_hosts = true"));
    fs::write(
        &cfg_path,
        cfg_text.replace(
            "forbid_hardcoded_dsn = true\n",
            "forbid_hardcoded_dsn = true\nforbid_hardcoded_hosts = true\n",
        ),
    )
    .unwrap();
    succeeded(&repo.repokit(&["check"]));

    let lib = repo.0.join("src/lib.rs");
    let source = fs::read_to_string(&lib).unwrap();
    repo.file(
        "src/lib.rs",
        &format!(
            "{source}\npub fn production() {{ let _ = \"postgres://localhost:5432/app\"; }}\n"
        ),
    );
    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    let output = report(&arch);
    assert_eq!(output["count"], 2, "{output}");
    assert!(output["issues"]
        .as_array()
        .unwrap()
        .iter()
        .all(|issue| issue["file"] == "src/lib.rs"));
    repo.file("src/lib.rs", "mod tests;\n");
    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    let output = report(&arch);
    assert_eq!(output["count"], 2, "{output}");
    assert!(output["issues"]
        .as_array()
        .unwrap()
        .iter()
        .all(|issue| issue["file"] == "src/tests.rs"));
}

const ROUTE: &str = r#"
[[arch_lint.route_guards]]
name = 'auth'
files = ['**/*.go']
route_pattern = 'api.Post\("([^"]+)"'
require_any = ['requireFresh\(']
"#;

#[test]
fn route_guard_sees_explicit_build_root_once() {
    let repo = Repo::new("round2-route-build");
    let code = r#"package sample
func routes() {
    save := func() { update() }
    api.Post("/unguarded", save)
}
"#;
    repo.file("src/routes.go", code);
    repo.file("build/gen/routes.go", code);
    for (include, expected) in [
        ("'.'", vec!["src/routes.go"]),
        ("'src'", vec!["src/routes.go"]),
        (
            "'build/gen', '.'",
            vec!["build/gen/routes.go", "src/routes.go"],
        ),
    ] {
        repo.file(
            ".repokit.toml",
            &format!("{PROJECT}[codemap]\ninclude_dirs=[{include}]\n{ROUTE}"),
        );
        let arch = repo.repokit(&["arch-lint", "--format", "json"]);
        let output = report(&arch);
        let files = output["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|issue| issue["file"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(files, expected);
    }
}

#[test]
fn route_guard_does_not_use_handler_replaced_by_range_select_call_or_grouped_var() {
    let repo = Repo::new("round2-route-write");
    repo.file(".repokit.toml", &format!("{PROJECT}{ROUTE}"));
    repo.file(
        "src/routes.go",
        r#"package routing
func routes(ch <-chan func()) {
    save := func() { requireFresh() }
    for _, save = range []func(){func() { update() }} {
        api.Post("/range", save)
    }
    save = func() { requireFresh() }
    select {
    case save = <-ch:
        api.Post("/receive", save)
    }
    save = func() { requireFresh() }
    func() { save = func() { update() } }()
    api.Post("/iife", save)
    save = func() { requireFresh() }
    rewrite := func() { save = func() { update() } }
    rewrite()
    api.Post("/called", save)
    {
        save := func() { requireFresh() }
        func() {
            save := func() { update() }
            save = func() { update() }
            save()
        }()
        api.Post("/safe", save)
    }
}
func group() {
    var (
        save = func() { requireFresh() }
        changed = func() bool { save = func() { update() }; return true }()
        route = api.Post("/group", save)
    )
    _, _ = changed, route
}
"#,
    );
    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    let output = report(&arch);
    assert_eq!(output["count"], 5, "{output}");
    let rendered = stdout(&arch);
    for path in ["/range", "/receive", "/iife", "/called", "/group"] {
        assert!(rendered.contains(path), "missing {path}: {output}");
    }
    assert!(!rendered.contains("/safe"), "{output}");
}

#[test]
fn namespace_package_importers_survive_child_module_deletion() {
    let repo = Repo::new("round2-python-namespace");
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}{}",
            GRAPH.replace("forbid_imports = ['**']", "forbid_imports = ['pkg/mod']")
        ),
    );
    repo.file("pkg/mod/__init__.py", "value = 1\n");
    repo.file("view/app.py", "from pkg import mod as feature\n");
    repo.file("pkg/other/view.py", "from .. import mod\n");
    repo.file("plain/check.py", "from pkg import absent\n");
    repo.commit();
    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    let output = report(&arch);
    assert_eq!(output["count"], 2, "{output}");
    assert!(stdout(&arch).contains("view/app.py") && stdout(&arch).contains("pkg/other/view.py"));
    let args = [
        "impact",
        "--base",
        "HEAD",
        "--affected",
        "--affected-format",
        "pytest",
    ];
    repo.file("pkg/mod/__init__.py", "value = 2\n");
    assert_eq!(stdout(&repo.repokit(&args)), "pkg/mod\npkg/other\nview\n");
    fs::remove_file(repo.0.join("pkg/mod/__init__.py")).unwrap();
    assert_eq!(stdout(&repo.repokit(&args)), "pkg/other\nview\n");
    assert!(
        stdout(&repo.repokit(&["impact", "--base", "HEAD", "--brief"]))
            .contains("1 changed module(s), 2 downstream module(s)")
    );
}

#[test]
fn round3_dynamic_port_keeps_static_host_and_dsn_checks() {
    let repo = Repo::new("v052-r3-dynamic-port");
    repo.file(
        ".repokit.toml",
        r#"[project]
name = "dynport"
[codemap]
include_dirs = ["src"]
[arch_lint.security]
forbid_hardcoded_dsn = true
forbid_hardcoded_hosts = true
forbid_hardcoded_urls = true
"#,
    );
    repo.file(
        "src/db.go",
        "package db\nimport \"fmt\"\nfunc DSN(port int) string { return fmt.Sprintf(\"postgres://10.0.0.1:%d/db\", port) }\n",
    );
    repo.file(
        "src/client.py",
        "def dsn(port):\n    return f\"postgresql://localhost:{port}/db\"\n",
    );
    repo.file(
        "src/api.ts",
        "export const endpoint = (port: number) => `https://api.example:${port}/data`;\nexport const dynamic = (host: string, port: number) => `https://${host}:${port}/data`;\n",
    );
    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    assert!(!arch.status.success());
    let output = report(&arch);
    let issues = output["issues"].as_array().unwrap();
    assert!(
        issues
            .iter()
            .any(|i| i["file"] == "src/db.go" && i["rule"] == "hardcoded-dsn"),
        "{output}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i["file"] == "src/db.go" && i["rule"] == "hardcoded-host"),
        "{output}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i["file"] == "src/client.py" && i["rule"] == "hardcoded-dsn"),
        "{output}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i["file"] == "src/client.py" && i["rule"] == "hardcoded-host"),
        "{output}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i["file"] == "src/api.ts" && i["rule"] == "hardcoded-url"),
        "{output}"
    );
    assert!(
        !issues
            .iter()
            .any(|i| i["file"] == "src/api.ts" && i["line"] == 2),
        "{output}"
    );
}

#[test]
fn round3_regular_python_package_wins_over_nested_namespace_dir() {
    let repo = Repo::new("v052-r3-py-regular-pkg");
    repo.file(
        ".repokit.toml",
        r#"[project]
name = "pyreg"
[codemap]
include_dirs = ["pkg", "view"]
[[arch_lint.rules]]
name = "no-pkg"
from = ["view/**"]
forbid_imports = ["pkg"]
reason = "view must not import root pkg"
"#,
    );
    repo.file("pkg/__init__.py", "value = 1234\n");
    repo.file("view/__init__.py", "");
    repo.file("view/app.py", "import pkg\nprint(pkg.value)\n");
    repo.file("view/pkg/aux/example.py", "other = 1\n");
    repo.commit();

    let arch = repo.repokit(&["arch-lint", "--format", "json"]);
    assert!(!arch.status.success());
    assert_eq!(report(&arch)["count"], 1);

    let args = [
        "impact",
        "--base",
        "HEAD",
        "--affected",
        "--affected-format",
        "pytest",
    ];
    repo.file("pkg/__init__.py", "value = 777\n");
    assert_eq!(stdout(&repo.repokit(&args)), "pkg\nview\n");
    fs::remove_file(repo.0.join("pkg/__init__.py")).unwrap();
    assert_eq!(stdout(&repo.repokit(&args)), "view\n");
}
