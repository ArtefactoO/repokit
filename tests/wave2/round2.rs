use super::Repo;
use serde_json::Value;
use std::fs;
use std::process::{Command, Output};

const CONFIG: &str = r#"
[project]
name = "round2"
[codemap]
include_dirs = ["src"]
"#;

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

fn issues(output: &Output) -> Vec<Value> {
    let report: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {} / {}", stdout(output), stderr(output)));
    report["issues"].as_array().unwrap().clone()
}

#[test]
fn partial_secret_matches_are_redacted_before_any_report_or_hook() {
    let repo = Repo::new("round2-secrets");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[arch_lint.security]
[[arch_lint.rules]]
name = "body-only"
from = ["src/**"]
forbid_pattern = "[A-Za-z0-9]{{32,}}"
"#
        ),
    );
    repo.commit();
    let token = "Z".repeat(36);
    let escaped_pem = "Y".repeat(42);
    let multiline_pem = "W".repeat(48);
    let header = format!("-----BEGIN {}-----", "PRIVATE KEY");
    let footer = format!("-----END {}-----", "PRIVATE KEY");
    repo.file("src/token.ts", &format!("const token = 'ghp_{token}';"));
    repo.file(
        "src/pem.ts",
        &format!("const key = '{header}\\n{escaped_pem}\\n{footer}';"),
    );
    repo.file(
        "src/pem.txt",
        &format!("{header}\r\n{multiline_pem}\r\n{footer}\r\n"),
    );
    let clean = |output: &str| {
        assert!(output.contains("[REDACTED_SECRET]"));
        for body in [&token, &escaped_pem, &multiline_pem] {
            assert!(
                !output.contains(body),
                "a secret body appeared in the diagnostic"
            );
        }
    };
    for command in ["check", "arch-lint", "sync"] {
        for format in ["text", "github", "gitlab", "json"] {
            let result = repo.repokit(&[command, "--format", format]);
            assert!(!result.status.success());
            clean(&format!("{}{}", stdout(&result), stderr(&result)));

            let result = repo.repokit(&[command, "--format", format, "--report-out", "report.out"]);
            assert!(!result.status.success());
            let artifact = fs::read_to_string(repo.0.join("report.out")).unwrap();
            clean(&format!("{}{}{artifact}", stdout(&result), stderr(&result)));
        }
    }
    for format in ["agy", "claude", "codex"] {
        let hook = repo.repokit(&["hook-stop", "--sync", "--format", format]);
        clean(&format!("{}{}", stdout(&hook), stderr(&hook)));
    }
}

#[test]
fn affected_includes_importers_of_the_exact_root_go_module() {
    let repo = Repo::new("round2-root-import");
    repo.file(".repokit.toml", &CONFIG.replace("\"src\"", "\".\""));
    repo.file("go.mod", "module example.com/demo\n");
    repo.file("demo.go", "package demo\nconst Name = \"test\"\n");
    repo.file(
        "service/s.go",
        "package service\nimport \"example.com/demo\"\nvar _ = demo.Name\n",
    );
    repo.file("server/main.go", "package server\nimport (\n \"example.com/demo\"\n \"example.com/demo/service\"\n)\nvar _, _ = demo.Name, service.Start\n");
    let base = repo.commit();
    repo.file("demo.go", "package demo\nconst Name = \"changed\"\n");
    let args = [
        "impact",
        "--base",
        &base,
        "--affected",
        "--affected-format",
        "go",
    ];
    let result = repo.repokit(&args);
    assert!(result.status.success(), "{}", stderr(&result));
    assert_eq!(stdout(&result), ".\n./server\n./service\n");
    fs::remove_file(repo.0.join("demo.go")).unwrap();
    let result = repo.repokit(&args);
    assert!(result.status.success(), "{}", stderr(&result));
    assert_eq!(stdout(&result), "./server\n./service\n");
}

#[test]
fn affected_reads_test_imports_excluded_from_the_codemap() {
    let repo = Repo::new("round2-affect-tests");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}exclude_patterns = ['_test.go', '.test.ts']\n"),
    );
    repo.file("go.mod", "module example.com/test\n");
    repo.file("src/model/m.go", "package model\nconst Example = 42\n");
    repo.file("src/svc/s.go", "package svc\nconst NoDependency = true\n");
    repo.file(
        "src/svc/s_test.go",
        "package svc\nimport \"example.com/test/src/model\"\nvar _ = model.Example\n",
    );
    repo.file("src/schema/a.ts", "export const x = 1;\n");
    repo.file("src/use/a.test.ts", "import { x } from '../schema/a';\n");
    let base = repo.commit();
    let go_args = [
        "impact",
        "--base",
        &base,
        "--affected",
        "--affected-format",
        "go",
    ];
    let vitest_args = [
        "impact",
        "--base",
        &base,
        "--affected",
        "--affected-format",
        "vitest",
    ];
    repo.file("src/model/m.go", "package model\nconst Example = 43\n");
    repo.file("src/schema/a.ts", "export const x = 2;\n");
    assert_eq!(stdout(&repo.repokit(&go_args)), "./src/model\n./src/svc\n");
    assert_eq!(stdout(&repo.repokit(&vitest_args)), "src/schema\nsrc/use\n");
    let result = repo.repokit(&["codemap"]);
    assert!(result.status.success());
    let codemap = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
    assert!(!codemap.contains("src/use"));
    assert!(!codemap.contains("src/svc → src/model"));
    fs::remove_file(repo.0.join("src/model/m.go")).unwrap();
    fs::remove_file(repo.0.join("src/schema/a.ts")).unwrap();
    let go = repo.repokit(&go_args);
    let vitest = repo.repokit(&vitest_args);
    assert!(
        go.status.success() && vitest.status.success(),
        "{} / {}",
        stderr(&go),
        stderr(&vitest)
    );
    assert_eq!(stdout(&go), "./src/svc\n");
    assert_eq!(stdout(&vitest), "src/use\n");
}

#[test]
fn affected_reads_history_only_for_in_scope_deletions_and_batches_blobs() {
    let repo = Repo::new("round2-batched-base");
    repo.file(
        ".repokit.toml",
        &CONFIG.replace("\"src\"", "\"./src/../src\""),
    );
    repo.file("src/pkg/base.ts", "export const name = 'before';\n");
    repo.file("outside/deleted.js", "export const outside = 0;\n");
    repo.file("src/node_modules/dep/skip.js", "export const vendor = 0;\n");
    for id in 0..100 {
        repo.file(
            &format!("src/users/f{id}.ts"),
            &format!("import {{ name }} from '../pkg/base'; export const x = name + {id};\n"),
        );
    }
    let base = repo.commit();
    let traced = || {
        let log = repo.0.join(".git/trace.json");
        if log.exists() {
            fs::remove_file(&log).unwrap();
        }
        let result = Command::new(env!("CARGO_BIN_EXE_repokit"))
            .args([
                "impact",
                "--base",
                &base,
                "--affected",
                "--affected-format",
                "vitest",
            ])
            .env("GIT_TRACE2_EVENT", &log)
            .current_dir(&repo.0)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", stderr(&result));
        let trace: Vec<Value> = fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (stdout(&result).to_owned(), trace)
    };
    fs::remove_file(repo.0.join("outside/deleted.js")).unwrap();
    fs::remove_file(repo.0.join("src/node_modules/dep/skip.js")).unwrap();
    let (out, trace) = traced();
    assert!(out.is_empty());
    assert!(!trace.iter().any(|event| matches!(
        event["name"].as_str(),
        Some("ls-tree" | "cat-file" | "show")
    )));

    fs::remove_file(repo.0.join("src/pkg/base.ts")).unwrap();
    let (out, trace) = traced();
    assert_eq!(out, "src/users\n");
    for (name, count) in [("ls-tree", 1), ("cat-file", 1), ("show", 0)] {
        assert_eq!(
            trace
                .iter()
                .filter(|event| event["event"] == "cmd_name" && event["name"] == name)
                .count(),
            count,
            "{name}"
        );
    }
    assert!(trace.iter().any(|event| event["argv"]
        .as_array()
        .is_some_and(|argv| argv.iter().any(|arg| arg == "--batch"))));
}

#[test]
fn go_handler_bindings_do_not_reuse_shadowed_receivers() {
    let repo = Repo::new("round2-go-shadow");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[[arch_lint.route_guards]]
name = "mutations"
files = ["src/*.go"]
route_pattern = '''huma\.Put\([^,]+,\s*"([^"]+)"'''
require_any = ["requireFresh"]
"#
        ),
    );
    repo.file(
        "src/routes.go",
        r#"package test
func (a *A) update() { requireFresh() }
func (b B) update() {}
func wire(api API, a *A, v any) {
    for _, a := range []B{{}} {
        huma.Put(api, "/range", a.update)
    }
    switch a := v.(type) {
    case B:
        huma.Put(api, "/type-switch", a.update)
    case *A:
        huma.Put(api, "/known-case", a.update)
    default:
        huma.Put(api, "/unknown-case", a.update)
    }
    _ = func() (a B) {
        huma.Put(api, "/result", a.update)
        return
    }
    huma.Put(api, "/outer", a.update)
}
"#,
    );
    let report = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    let failures: Vec<_> = report
        .iter()
        .map(|issue| issue["detail"].as_str().unwrap())
        .collect();
    assert_eq!(failures.len(), 4, "{failures:?}");
    for route in ["/range", "/type-switch", "/unknown-case", "/result"] {
        assert!(
            failures.iter().any(|reason| reason.contains(route)),
            "{failures:?}"
        );
    }
}

#[test]
fn go_sql_checks_typed_context_and_honors_all_three_escape_positions() {
    let repo = Repo::new("round2-sql");
    repo.file(".repokit.toml", &format!("{CONFIG}\n[arch_lint.security]"));
    repo.file(
        "src/queries.go",
        r#"package test
import "context"
func query(c context.Context, conn Conn, name string) {
    conn.Query(
        c,
        fmt.Sprintf("SELECT * FROM %s", name),
    )
    conn.ExecContext(c, fmt.Sprintf("DELETE FROM %s", name))
    conn.QueryRowContext(c, "SELECT $1", fmt.Sprintf("%s", name))
    conn.Query(c, "SELECT $1", fmt.Sprintf("%s", name))
    conn.Query("SELECT $1", fmt.Sprintf("%s", name))
    conn.Query( // sec-ok
        c,
        fmt.Sprintf("SELECT * FROM %s", name),
    )
    conn.Query(
        c,
        fmt.Sprintf("SELECT * FROM %s", name), // sec-ok
    )
    conn.Query(
        c,
        fmt.Sprintf("SELECT * FROM %s", name),
    ) // sec-ok
    var traced context.Context = c
    conn.Exec(traced, fmt.Sprintf("DELETE FROM %s", name))
    {
        ctx := "SELECT $1"
        conn.Query(ctx, fmt.Sprintf("%s", name))
    }
}
"#,
    );
    let findings = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert!(findings
        .iter()
        .all(|finding| finding["rule"] == "sql-concat"));
    let lines: Vec<_> = findings
        .iter()
        .map(|finding| finding["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [6, 8, 25], "{findings:?}");
}

#[test]
fn destructured_parameters_and_variables_shadow_query_key_constants() {
    let repo = Repo::new("round2-query-destructuring");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}\n[arch_lint.query_keys]\nscan_dirs=['src']"),
    );
    repo.file(
        "src/query.tsx",
        r#"const objectParameter = ['object-parameter'];
const aliasParameter = ['alias-parameter'];
const arrayParameter = ['array-parameter'];
const objectConst = ['object-const'];
const aliasLet = ['alias-let'];
const arrayConst = ['array-const'];
const sourceProperty = ['source-property'];
function a({objectParameter}: Props) { useQuery({ queryKey: objectParameter }); }
function b({sourceProperty: aliasParameter}: Props) {
    useQuery({queryKey:aliasParameter});
    useQuery({queryKey:sourceProperty});
}
function c([arrayParameter]: Props) { useQuery({ queryKey: arrayParameter }); }
function d() {
    const {objectConst} = source;
    let {key: aliasLet} = source;
    const [arrayConst] = source;
    useQuery({queryKey:objectConst});
    useQuery({queryKey:aliasLet});
    useQuery({queryKey:arrayConst});
}
const run = ({ key = objectConst }: Props) => useQuery({queryKey:key});
forQuery.invalidateQueries(['object-parameter']);
forQuery.invalidateQueries(['alias-parameter']);
forQuery.invalidateQueries(['array-parameter']);
forQuery.invalidateQueries(['object-const']);
forQuery.invalidateQueries(['alias-let']);
forQuery.invalidateQueries(['array-const']);
forQuery.invalidateQueries(['source-property']);
"#,
    );
    let output = repo.repokit(&["arch-lint", "--format", "json"]);
    let found = issues(&output);
    assert_eq!(found.len(), 6, "{found:?}");
    assert!(found.iter().all(|issue| issue["rule"] == "query-key-orphan"
        && !issue["detail"]
            .as_str()
            .unwrap()
            .contains("source-property")));
}

#[test]
fn query_key_shorthand_works_for_definitions_and_does_not_define_filters() {
    let repo = Repo::new("round2-query-shorthand");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}\n[arch_lint.query_keys]\nscan_dirs=['src']"),
    );
    repo.file(
        "src/query.tsx",
        r#"const queryKey = ['project'] as const;
useQuery({ queryKey, queryFn });
cache.getQueryData<User>(['project']);
function invalidate() {
    const queryKey = ['orphan'] as const;
    cache.invalidateQueries({ queryKey });
}
"#,
    );
    let found = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["line"], 6);
    assert!(found[0]["detail"].as_str().unwrap().contains("`orphan`"));
}

#[test]
fn rust_route_wrappers_ignore_comments_around_the_handler() {
    let repo = Repo::new("round2-rust-route-comment");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[[arch_lint.route_guards]]
name = "route"
files = ["src/*.rs"]
route_pattern = '''\.route\(\s*"([^"]+)"'''
require_any = ["require_admin"]
"#
        ),
    );
    repo.file(
        "src/router.rs",
        r#"fn router() {
    router.route("/leading", post(/* before */ save));
    router.route("/trailing", post(save /* after */));
    router.route("/line-comment", post(// before
        save
    ));
    router.route("/unsafe", post(/* before */ other /* after */));
}
async fn save() { require_admin(); }
async fn other() { noop(); }
"#,
    );
    let report = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert_eq!(report.len(), 1, "{report:?}");
    assert!(report[0]["detail"].as_str().unwrap().contains("/unsafe"));
}

#[test]
fn test_waits_ignore_zero_rust_values_but_detect_wrapped_js_and_rust_pauses() {
    let repo = Repo::new("round2-hygiene");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}\n[arch_lint.test_hygiene]"),
    );
    repo.file("src/test.ts", "setTimeout(fn, (100));");
    repo.file(
        "src/main.test.ts",
        "setTimeout(fn, (1_000));\nsetTimeout(fn, ((0x0)));\nsetTimeout(fn, +(0b10));",
    );
    repo.file(
        "src/wait_test.rs",
        r#"fn test() {
    thread::sleep(Duration::from_secs(/* yield */ 0 /* end */));
    thread::sleep(Duration::from_secs(0 // yield
    ));
    thread::sleep((Duration::ZERO));
    thread::sleep(((Duration::from_secs((0_u64)))));
    thread::sleep(Duration::from_secs(0x0));
    thread::sleep(Duration::from_millis(0b_0));
    thread::sleep(Duration::from_secs(0o0_u64));
    thread::sleep((Duration::from_secs(2) + Duration::ZERO));
}
"#,
    );
    let found = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    let lines: Vec<_> = found
        .iter()
        .map(|issue| {
            (
                issue["file"].as_str().unwrap(),
                issue["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        [
            ("src/main.test.ts", 1),
            ("src/main.test.ts", 3),
            ("src/wait_test.rs", 10)
        ],
        "{found:?}"
    );
}

#[test]
fn round3_escaped_newline_token_is_detected_and_redacted() {
    let repo = Repo::new("round3-escaped-secret");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[arch_lint.security]
[[arch_lint.rules]]
name = "custom-match"
from = ["src/**"]
forbid_pattern = "token=.*"
"#
        ),
    );
    let body = "Z".repeat(36);
    repo.file(
        "src/app.ts",
        &format!("const token=\"first\\nghp_{body}\";\nconst second=\"a\\tghp_{body}\";\n"),
    );
    for fmt in ["text", "json", "github", "gitlab"] {
        let out = repo.repokit(&["arch-lint", "--format", fmt]);
        assert!(!out.status.success());
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !combined.contains(&body),
            "secret leaked in {fmt}: {combined}"
        );
    }
    let found = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert!(
        found.iter().any(|i| i["rule"] == "hardcoded-secret"),
        "{found:?}"
    );
}

#[test]
fn round3_go_module_comment_and_import_forms_keep_affected_targets() {
    let repo = Repo::new("round3-go-module");
    repo.file(
        ".repokit.toml",
        "[project]\nname='demo'\n[codemap]\ninclude_dirs=['.']\n",
    );
    repo.file("go.mod", "module\texample.com/demo // project\n");
    repo.file("demo.go", "package demo\nfunc Root() {}\n");
    repo.file(
        "service/u.go",
        "package service\nimport (\"example.com/demo\")\nfunc Use() { demo.Root() }\n",
    );
    repo.file(
        "server/s.go",
        "package server\nimport `example.com/demo/service`\nfunc Serve() { service.Use() }\n",
    );
    repo.git(&["init", "-b", "main"]);
    repo.git(&["config", "user.email", "test@example.com"]);
    repo.git(&["config", "user.name", "Test"]);
    repo.git(&["add", "."]);
    repo.git(&["commit", "-m", "base"]);
    std::fs::remove_file(repo.0.join("demo.go")).unwrap();
    let out = repo.repokit(&["impact", "--affected", "--affected-format", "go"]);
    assert!(out.status.success(), "{:?}", out);
    let targets: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(targets, ["./server", "./service"]);
}

#[test]
fn round3_go_switch_and_select_shadow_outer_route_receiver() {
    let repo = Repo::new("round3-switch-select");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[[arch_lint.route_guards]]
name = "fresh"
files = ["src/*.go"]
route_pattern = 'huma\.Put\([^,]+,\s*"([^"]+)"'
require_any = ['\brequireFresh\s*\(']
"#
        ),
    );
    repo.file(
        "src/wire.go",
        r#"package wire
type A struct{}
type B struct{}
func (a *A) update() { requireFresh() }
func (b B) update() {}
func wire(api API, a *A, i int, stream <-chan B) {
    switch i {
    case 1:
        a := B{}
        huma.Put(api, "/case", a.update)
    }
    select {
    case a := <-stream:
        huma.Put(api, "/receive", a.update)
    }
    huma.Put(api, "/outer", a.update)
}
"#,
    );
    let report = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    let details: Vec<_> = report
        .iter()
        .map(|i| i["detail"].as_str().unwrap())
        .collect();
    assert_eq!(details.len(), 2, "{details:?}");
    assert!(details.iter().any(|d| d.contains("/case")));
    assert!(details.iter().any(|d| d.contains("/receive")));
}

#[test]
fn round3_go_sql_detects_local_context_constructors_and_js_tls_outer_escape() {
    let repo = Repo::new("round3-sql-and-tls");
    repo.file(".repokit.toml", &format!("{CONFIG}\n[arch_lint.security]"));
    repo.file(
        "src/queries.go",
        r#"package test
import "context"
func read(c context.Context, conn Conn, name string) {
    ctx, cancel := context.WithTimeout(context.Background(), time.Second)
    defer cancel()
    conn.Query(ctx, fmt.Sprintf("SELECT * FROM %s", name))
    bg := context.Background()
    conn.Exec(bg, fmt.Sprintf("DELETE FROM %s", name))
    alias := c
    conn.QueryRow(alias, fmt.Sprintf("SELECT * FROM %s", name))
    {
        ctx := "SELECT $1"
        conn.Query(ctx, fmt.Sprintf("%s", name))
    }
}
"#,
    );
    repo.file(
        "src/tls.ts",
        r#"https.request(
    { "rejectUnauthorized": false },
    listener,
) // sec-ok
https.request( // sec-ok
    { rejectUnauthorized: false },
    listener,
)
https.request(
    { "rejectUnauthorized": false },
    listener,
)
"#,
    );
    let found = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    let items: Vec<_> = found
        .iter()
        .map(|i| {
            (
                i["file"].as_str().unwrap(),
                i["rule"].as_str().unwrap(),
                i["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        items,
        [
            ("src/queries.go", "sql-concat", 6),
            ("src/queries.go", "sql-concat", 8),
            ("src/queries.go", "sql-concat", 10),
            ("src/tls.ts", "insecure-tls", 10),
        ],
        "{found:?}"
    );
}

#[test]
fn round3_for_of_destructuring_shadows_outer_query_key() {
    let repo = Repo::new("round3-for-of-query");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}\n[arch_lint.query_keys]\nscan_dirs=['src']"),
    );
    repo.file(
        "src/query.ts",
        r#"const queryKey = ['project'] as const;
for (const { queryKey } of options) {
    queryOptions({ queryKey });
}
for (let [queryKey] of list) {
    useQuery({ queryKey: queryKey });
}
const kept = ['kept'] as const;
for (const { kept: alias } of options) {
    useQuery({ queryKey: kept });
    void alias;
}
cache.invalidateQueries({ queryKey: ['project'] });
cache.invalidateQueries({ queryKey: ['kept'] });
"#,
    );
    let found = issues(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0]["detail"].as_str().unwrap().contains("`project`"));
}
