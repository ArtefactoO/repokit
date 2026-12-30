use super::Repo;
use serde_json::{json, Value};
use std::fs;
use std::process::Output;

const CONFIG: &str = r#"
[project]
name = "review"
[codemap]
include_dirs = ["src"]
"#;

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

fn json_output(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {} / {}", stdout(output), stderr(output)))
}

#[cfg(unix)]
#[test]
fn report_destination_rejects_symlink_and_directory() {
    let repo = Repo::new("review-report-symlink");
    repo.file(".repokit.toml", CONFIG);
    repo.file("existing", "PREVIOUS");
    std::os::unix::fs::symlink("existing", repo.0.join("report.json")).unwrap();
    let result = repo.repokit(&[
        "doc-lint",
        "--format",
        "gitlab",
        "--report-out",
        "report.json",
    ]);
    assert!(!result.status.success());
    assert!(stderr(&result).contains("regular file"));
    assert_eq!(
        fs::read_to_string(repo.0.join("existing")).unwrap(),
        "PREVIOUS"
    );
    assert!(repo.0.join("report.json").is_symlink());
    assert!(!repo
        .repokit(&["doc-lint", "--report-out", ".git"])
        .status
        .success());
}

#[test]
fn manifest_url_credentials_are_redacted_on_each_side_of_each_kind_of_diff() {
    let repo = Repo::new("review-url");
    repo.file(".repokit.toml", CONFIG);
    for stage in ["old", "new"] {
        let url = |kind: &str, op: &str| {
            format!("https://USER_{kind}_{op}:PASSWORD_{kind}_{op}(part)@example.invalid/{op}?token=TOKEN_{kind}_{op}&%61pi_key=KEY_{kind}_{op}&mode=keep")
        };
        let write = |path, text: String| repo.file(path, &text);
        write(
            "package.json",
            json!({"dependencies":{
                stage: format!("git+{}", url("NPM", stage)),
                "changed": format!("git+{}",url("NPM", &format!("c{stage}")))
            }})
            .to_string(),
        );
        write(
            "Cargo.toml",
            format!(
                "[dependencies]\n{stage} = {{ git = {:?} }}\nchanged = {{ git = {:?} }}\n",
                url("RS", stage),
                url("RS", &format!("c{stage}"))
            ),
        );
        write(
            "pyproject.toml",
            format!(
                "[project]\ndependencies = [{:?}, {:?}]\n",
                format!("{stage} @ {}", url("PY", stage)),
                format!("changed @ {}", url("PY", &format!("c{stage}")))
            ),
        );
        if stage == "old" {
            repo.commit();
        }
    }
    let result = repo.repokit(&["impact", "--brief"]);
    assert!(result.status.success(), "{}", stderr(&result));
    let out = stdout(&result);
    for kind in ["USER_", "PASSWORD_", "TOKEN_", "KEY_"] {
        assert!(!out.contains(kind), "{out}");
    }
    for file in ["package.json", "Cargo.toml", "pyproject.toml"] {
        for marker in ["+", "-", "~"] {
            assert!(out.contains(&format!("- {marker} {file}:")), "{out}");
        }
    }
    assert_eq!(
        out.matches("token=<redacted>&%61pi_key=<redacted>&mode=keep")
            .count(),
        12
    );
}

#[test]
fn a_user_pattern_cannot_report_the_secret_in_any_format_or_hook() {
    let repo = Repo::new("review-redact-pattern");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[arch_lint.security]
[[arch_lint.rules]]
name = "password-assignment"
from = ["src/**"]
forbid_pattern = 'password=.*'
"#
        ),
    );
    repo.commit();
    let token = format!("ghp_{}", "z".repeat(26));
    repo.file("src/main.ts", &format!("const password=\"{token}\";"));
    for format in ["text", "github", "gitlab", "json"] {
        for output in [None, Some("report.out")] {
            let mut args = vec!["arch-lint", "--format", format];
            if let Some(output) = output {
                args.extend(["--report-out", output]);
            }
            let result = repo.repokit(&args);
            assert!(!result.status.success());
            let mut full = format!("{}{}", stdout(&result), stderr(&result));
            if let Some(output) = output {
                full.push_str(&fs::read_to_string(repo.0.join(output)).unwrap());
            }
            assert!(full.contains("[REDACTED_SECRET]"), "{full}");
            assert!(!full.contains(&token));
        }
    }
    let hook = repo.repokit(&["hook-stop", "--format", "agy"]);
    assert!(
        stdout(&hook).contains("[REDACTED_SECRET]"),
        "{}",
        stdout(&hook)
    );
    assert!(!stdout(&hook).contains(&token) && !stderr(&hook).contains(&token));
}

#[test]
fn deleting_or_moving_a_module_keeps_transitive_affected_targets() {
    let repo = Repo::new("review-affected-deleted");
    repo.file(".repokit.toml", CONFIG);
    repo.file("go.mod", "module example.test/affected\n");
    repo.file("src/model/m.go", "package model\nconst X = 1\n");
    repo.file(
        "src/service/s.go",
        "package service\nimport \"example.test/affected/src/model\"\nconst X = model.X\n",
    );
    repo.file(
        "src/server/m.go",
        "package server\nimport \"example.test/affected/src/service\"\nconst X = service.X\n",
    );
    repo.file("src/schema/a.ts", "export const x = 1;\n");
    repo.file("src/view/b.ts", "export {x} from '../schema/a';\n");
    repo.file("src/ui/b.ts", "export {x} from '../view/b';\n");
    let base = repo.commit();
    fs::remove_file(repo.0.join("src/model/m.go")).unwrap();
    fs::remove_file(repo.0.join("src/schema/a.ts")).unwrap();
    repo.commit();
    for (mode, expected) in [
        ("go", "./src/server\n./src/service\n"),
        ("vitest", "src/ui\nsrc/view\n"),
    ] {
        let result = repo.repokit(&[
            "impact",
            "--base",
            &base,
            "--affected",
            "--affected-format",
            mode,
        ]);
        assert!(result.status.success(), "{}", stderr(&result));
        assert_eq!(stdout(&result), expected);
    }
}

#[test]
fn affected_includes_js_jsx_and_ts_importers() {
    let repo = Repo::new("review-js");
    repo.file(".repokit.toml", CONFIG);
    repo.file("src/lib/foo.js", "export const start = () => {};\n");
    repo.file(
        "src/client/show.jsx",
        "import { start } from '../lib/foo.js'; export const node = <div onClick={start}/>;\n",
    );
    repo.file(
        "src/view/main.ts",
        "import { node } from '../client/show.jsx';\n",
    );
    repo.file(
        "src/app/main.cjs",
        "const { node } = require('../view/main.ts');\n",
    );
    repo.commit();
    repo.file("src/lib/foo.js", "export const start = () => 1;\n");
    let result = repo.repokit(&["impact", "--affected", "--affected-format", "vitest"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert_eq!(stdout(&result), "src/app\nsrc/client\nsrc/lib\nsrc/view\n");
}

#[test]
fn gitlab_fingerprints_are_stable_unique_and_scope_to_git_paths() {
    let repo = Repo::new("review-fingerprints");
    for package in ["api", "ui"] {
        repo.file(
            &format!("{package}/.repokit.toml"),
            &format!("{CONFIG}output='./docs/MAP.md'\n[arch_lint.security]"),
        );
        repo.file(
            &format!("{package}/src/x.ts"),
            "eval(data); new Function(data);\n",
        );
    }
    let report = |package| {
        let config = format!("{package}/.repokit.toml");
        json_output(&repo.repokit(&["--config", &config, "check", "--format", "gitlab"]))
    };
    let api = report("api");
    assert_eq!(api, report("api"));
    assert_eq!(api[0]["location"]["path"], "api/docs/MAP.md");
    assert_eq!(api[1]["location"]["path"], "api/src/x.ts");
    assert_ne!(api[1]["fingerprint"], api[2]["fingerprint"]);
    assert_ne!(api[1]["fingerprint"], report("ui")[1]["fingerprint"]);
    repo.file("api/src/x.ts", "new Function(data);\n");
    assert_eq!(api[1]["fingerprint"], report("api")[1]["fingerprint"]);

    let github = repo.repokit(&[
        "--config",
        "api/.repokit.toml",
        "check",
        "--format",
        "github",
    ]);
    assert!(stdout(&github).contains("file=api/docs/MAP.md"));
    assert!(stdout(&github).contains("file=api/src/x.ts"));

    repo.file(
        "api/.repokit.toml",
        &format!("{CONFIG}\n[arch_lint]\nforbid_cycles=true"),
    );
    repo.file("api/src/a/x.ts", "\nimport '../b/y';\n");
    repo.file("api/src/b/y.ts", "import '../a/x';\n");
    let cycle = repo.repokit(&[
        "--config",
        "api/.repokit.toml",
        "arch-lint",
        "--format",
        "gitlab",
    ]);
    assert_eq!(
        json_output(&cycle)[0]["location"],
        json!({"path":"api/src/a/x.ts","lines":{"begin":2}})
    );
}

#[test]
fn test_wait_checks_numeric_nodes_and_full_rust_durations() {
    let repo = Repo::new("review-numeric");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}\n[arch_lint.test_hygiene]"),
    );
    repo.file("src/run.test.ts", "setTimeout(fn, 1_000);\nsetTimeout(fn, 0x20);\nsetTimeout(fn, 0b10);\nsetTimeout(fn, 0o10);\nsetTimeout(fn, 0x00);\nsetTimeout(fn, 0 + delay);\nsetTimeout(fn, 50); // test-okay\nsetTimeout(fn,\n 50\n); // test-ok\n");
    repo.file("src/run_test.rs", "fn run() {\nthread::sleep(Duration::from_millis(0u64));\nthread::sleep(Duration::from_millis(0_u64));\nthread::sleep(Duration::from_secs(2) + Duration::ZERO);\n}\n");
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let report = json_output(&result);
    let lines: Vec<_> = report["issues"]
        .as_array()
        .unwrap()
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
            ("src/run.test.ts", 1),
            ("src/run.test.ts", 2),
            ("src/run.test.ts", 3),
            ("src/run.test.ts", 4),
            ("src/run.test.ts", 7),
            ("src/run_test.rs", 4)
        ],
        "{report}"
    );
}

#[test]
fn security_checks_query_operands_tls_shapes_and_exact_escape_tokens() {
    let repo = Repo::new("review-security");
    repo.file(".repokit.toml", &format!("{CONFIG}\n[arch_lint.security]"));
    repo.file(
        "src/a.go",
        r#"package p
func run() {
  db.Query("SELECT $1",fmt.Sprintf("%s", name))
  db.QueryRowContext(ctx,"SELECT $1",fmt.Sprintf("%d", id))
  db.Query(ctx,"SELECT $1",fmt.Sprintf("%d", id))
  db.ExecContext(ctx,fmt.Sprintf("SELECT * FROM %s", name))
  db.Query(ctx, fmt.Sprintf("SELECT * FROM %s", name))
  http.Get(url) // no-sec-ok
  http.Get(
    url,
  ) // sec-ok
}"#,
    );
    repo.file(
        "src/b.py",
        r#"db.execute(f"SELECT id FROM a WHERE id = %s", (uid,))
db.execute(f"SELECT id FROM {table}")
requests.Session().get(url, verify=False)
requests.Session().get(url, verify=True)
yaml.load(
  body
) # sec-ok
yaml.load(body) # sec-okay
"#,
    );
    repo.file(
        "src/c.ts",
        r#"const tls = {"rejectUnauthorized": false};
const fine = {'rejectUnauthorized': true};
const text = '"rejectUnauthorized": false';
eval(data); // sec_ok
"#,
    );
    let report = json_output(&repo.repokit(&["arch-lint", "--format", "json"]));
    let issues = report["issues"].as_array().unwrap();
    for (rule, count) in [
        ("sql-concat", 3),
        ("insecure-tls", 2),
        ("unsafe-python", 1),
        ("default-http-client", 1),
        ("unsafe-dom", 1),
    ] {
        assert_eq!(
            issues.iter().filter(|issue| issue["rule"] == rule).count(),
            count,
            "{report}"
        );
    }
    assert_eq!(issues.len(), 8, "{report}");
}

#[test]
fn query_ast_resolves_only_used_bindings_and_whole_literals() {
    let repo = Repo::new("review-query");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}\n[arch_lint.query_keys]\nscan_dirs=['src']"),
    );
    repo.file(
        "src/query.tsx",
        r#"const sessionKey = ['session'] as const;
const unused = ['unused'];
const key = ['client-subscriptions'];
useQuery({queryKey: sessionKey});
function show() {
  useQuery({queryKey: key});
}
function other(key: string[]) {
  useQuery({queryKey: key});
}
cache.invalidateQueries({queryKey:['session']});
cache.invalidateQueries({queryKey:['client-subscriptions']});
cache.invalidateQueries({queryKey:['prefix-' + id]});
cache.invalidateQueries({queryKey:['unused']}); // not-query-ok
cache.getQueryData<User>(['oops']);
cache.setQueryData<User>(
  ['oops2'], u
);
cache.setQueryData<User>(
  ['ignored'], u
); // query-ok
"#,
    );
    let report = json_output(&repo.repokit(&["arch-lint", "--format", "json"]));
    let issues = report["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 3, "{report}");
    for (i, (key, line)) in [("unused", 14), ("oops", 15), ("oops2", 17)]
        .into_iter()
        .enumerate()
    {
        assert!(issues[i]["detail"]
            .as_str()
            .unwrap()
            .contains(&format!("`{key}`")));
        assert_eq!(issues[i]["line"], line);
    }
}

#[test]
fn route_guards_resolve_go_receiver_types_and_trailing_arguments() {
    let repo = Repo::new("review-route-receiver");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[[arch_lint.route_guards]]
name = "writes"
files = ["src/*.go"]
route_pattern = '''huma\.Put\([^,]+,\s*"([^"]+)"'''
require_any = ['''\brequireFresh\s*\(''']
[[arch_lint.route_guards]]
name = "with-options"
files = ["src/*.go"]
route_pattern = '''routes\.Put\([^,]+,\s*"([^"]+)"\s*,\s*(\w+\.update)'''
require_any = ['''\brequireFresh\s*\(''']
"#
        ),
    );
    repo.file(
        "src/routes.go",
        r#"package p
func register(api API, a *A, b B) {
    huma.Put(api, "/unguarded", b.update)
    huma.Put(api, "/a", a.update)
    var local *A
    huma.Put(api, "/local",
        local.update,
    )
    inferred := &A{}
    huma.Put(api, "/inferred", inferred.update)
    huma.Put(api, "/unknown", unknown.update) // not-guard-ok
    {
        a := foreign()
        huma.Put(api, "/shadow", a.update)
    }
    huma.Put(api, "/escaped",
        b.update,
    ) // guard-ok
    routes.Put(api, "/with-options", a.update, options)
}
func (a *A) register(api API) {
    huma.Put(api, "/receiver", a.update)
}
func (a *A) update(ctx Ctx) { requireFresh(ctx) }
func (b B) update(ctx Ctx) { noop() }
"#,
    );
    let report = json_output(&repo.repokit(&["arch-lint", "--format", "json"]));
    let issues = report["issues"].as_array().unwrap();
    let details: Vec<_> = issues
        .iter()
        .map(|issue| issue["detail"].as_str().unwrap())
        .collect();
    assert_eq!(details.len(), 3, "{report}");
    for target in ["/unguarded", "/unknown", "/shadow"] {
        assert!(
            details.iter().any(|detail| detail.contains(target)),
            "{report}"
        );
    }

    repo.file(
        "src/routes.go",
        r#"package p
func register(api API, b B) { huma.Put(api, "/unguarded", b.update) }
func (a A) update(ctx Ctx) { requireFresh(ctx) }
"#,
    );
    repo.file(
        "src/elsewhere.go",
        "package p\nfunc (b B) update(ctx Ctx) { noop() }\n",
    );
    let report = json_output(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert_eq!(report["count"], 1, "{report}");
}

#[test]
fn rust_route_wrappers_resolve_named_functions() {
    let repo = Repo::new("review-rust-route");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[[arch_lint.route_guards]]
name = "rust-admin"
files = ["src/*.rs"]
route_pattern = '''\.route\(\s*"([^"]+)"'''
require_any = ['''require_admin\(\)''']
"#
        ),
    );
    repo.file(
        "src/router.rs",
        r#"fn router() {
    router.route("/wrapped", post(save));
    router.route("/direct", save);
    router.route("/unsafe", post(other));
}
async fn save() { require_admin(); }
async fn other() { noop(); }
"#,
    );
    let report = json_output(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert_eq!(report["count"], 1, "{report}");
    assert!(report["issues"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("/unsafe"));
}

#[test]
fn enum_json_pointer_chains_resolve_schema_and_property_and_reject_cycles() {
    let repo = Repo::new("review-enum-ref");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
openapi = './api.json'
[[arch_lint.enum_sync]]
name = "action"
source_openapi_enum = "Schema.Action.kind"
target_file = "src/labels.ts"
target_pattern = '''(?m)^\s*"([^"]+)":'''
"#
        ),
    );
    repo.file(
        "api.json",
        &json!({"components":{"schemas":{
            "Schema.Action":{"$ref":"#/components/schemas/Alias"},
            "Alias":{"properties":{"kind":{"$ref":"#/components/schemas/Kind~1Action"}}},
            "Kind/Action":{"enum":["retry","delete"]}
        }}})
        .to_string(),
    );
    repo.file(
        "src/labels.ts",
        "export const labels = {\n  \"retry\": 'Retry'\n};",
    );
    let report = json_output(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert_eq!(report["count"], 1);
    assert_eq!(
        report["issues"][0]["detail"],
        "missing key `delete` required by action"
    );
    repo.file("api.json", r##"{"components":{"schemas":{"Schema.Action":{"$ref":"#/components/schemas/Schema.Action"}}}}"##);
    let result = repo.repokit(&["arch-lint"]);
    assert!(!result.status.success());
    assert!(stderr(&result).contains("cyclic local OpenAPI ref"));
}

#[test]
fn audit_only_accepts_real_stop_commands_and_checks_local_wrappers() {
    let repo = Repo::new("review-audit");
    repo.file(".repokit.toml", CONFIG);
    let install = |command| {
        let entry = json!({"type":"command","command":command});
        repo.file(
            ".agents/hooks.json",
            &json!({"repokit":{"Stop":[entry]}}).to_string(),
        );
        for path in [".claude/settings.json", ".codex/hooks.json"] {
            repo.file(
                path,
                &json!({"hooks":{"Stop":[{"hooks":[entry]}]}}).to_string(),
            );
        }
    };
    for fake in ["echo repokit", "false # repokit", "echo 'x && repokit'"] {
        install(fake);
        assert!(stdout(&repo.repokit(&["audit"])).contains("missing: .agents, .claude, .codex"));
    }
    install("FLAG=1 exec '/opt/other/scripts/repokit' hook-stop");
    let absolute = repo.repokit(&["audit"]);
    assert!(stdout(&absolute).contains("All 3 agent Stop hooks wired"));
    assert!(!stdout(&absolute).contains("Agent Stop hooks reference scripts/repokit"));
    repo.file(
        ".agents/hooks.json",
        r#"{"repokit":{"Stop":[{"command":"'../scripts/repokit' hook-stop"}]}}"#,
    );
    assert!(
        stdout(&repo.repokit(&["audit"])).contains("Agent Stop hooks reference scripts/repokit")
    );
    repo.file(
        ".codex/hooks.json",
        r#"{"metadata":{"Stop":{"command":"repokit"}}}"#,
    );
    assert!(stdout(&repo.repokit(&["audit"])).contains("missing: .codex"));
}

#[test]
fn explicit_roots_are_scanned_and_hard_skips_below_them_are_excluded() {
    let repo = Repo::new("review-include-roots");
    repo.file(
        ".repokit.toml",
        r#"
[project]
name = "fixture"
[codemap]
include_dirs = ["src/./node_modules/package", "src/target/debug", "src/allowed"]
[arch_lint.test_hygiene]
"#,
    );
    for dir in [
        "node_modules/package",
        "target/debug",
        "allowed",
        "allowed/target",
    ] {
        repo.file(&format!("src/{dir}/delay.test.ts"), "setTimeout(fn, 30);");
    }
    let report = json_output(&repo.repokit(&["arch-lint", "--format", "json"]));
    assert_eq!(report["count"], 3, "{report}");
    assert!(report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .all(|issue| { issue["file"] != "src/allowed/target/delay.test.ts" }));
}

#[test]
fn documented_ci_examples_supply_a_base_and_enable_full_scans_explicitly() {
    let docs = concat!(
        include_str!("../../README.md"),
        "\n",
        include_str!("../../docs/reference.md"),
    );
    assert!(docs.contains("fetch-depth: 0") && docs.contains("pull_request.base.sha"));
    assert!(docs.contains("GIT_DEPTH: \"0\"") && docs.contains("CI_MERGE_REQUEST_DIFF_BASE_SHA"));
    assert!(docs.contains("apk add --no-cache curl git tar"));
    assert!(docs.contains("check --base \"$BASE_SHA\" --format github"));
    assert!(docs.contains("check --base \"$CI_MERGE_REQUEST_DIFF_BASE_SHA\" --format gitlab"));
    for example in [
        include_str!("../../examples/go-ts.toml"),
        include_str!("../../examples/python-tsx.toml"),
        include_str!("../../examples/rust-ts.toml"),
    ] {
        assert!(example.contains("v0.5.0 or later"));
        let config: toml::Value = toml::from_str(example).unwrap();
        for section in ["test_hygiene", "security"] {
            assert_eq!(
                config["arch_lint"][section]["only_changed"].as_bool(),
                Some(false)
            );
        }
    }
}

#[test]
fn documented_enum_patterns_match_multiline_labels() {
    for example in [
        include_str!("../../examples/go-ts.toml"),
        include_str!("../../examples/rust-ts.toml"),
    ] {
        let pattern = example
            .lines()
            .find_map(|line| line.strip_prefix("# target_pattern = '''"))
            .and_then(|line| line.strip_suffix("'''"))
            .unwrap();
        let regex = regex::Regex::new(pattern).unwrap();
        let found: Vec<_> = regex
            .captures_iter("const labels = {\n  \"retry\": \"Retry\",\n  'delete': \"Delete\",\n};")
            .map(|hit| hit.get(1).unwrap().as_str())
            .collect();
        assert_eq!(found, ["retry", "delete"]);
    }
}
