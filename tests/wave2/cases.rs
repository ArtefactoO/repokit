use super::Repo;
use serde_json::Value;
use std::fs;
use std::process::Output;

const CONFIG: &str = r#"
[project]
name = "fixture"
[codemap]
include_dirs = ["src", "e2e", "tests"]
exclude_patterns = ["_test.go", ".test.ts", "test_"]
"#;

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{err}: {} / {}", stdout(output), stderr(output)))
}

fn issue_rules(report: &Value) -> Vec<&str> {
    report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["rule"].as_str().unwrap())
        .collect()
}

#[test]
fn report_aggregates_sources_preserves_exit_codes_and_replaces_report_file() {
    let repo = Repo::new("wave2-report");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[doc_lint]
include = ["README.md"]
[[arch_lint.rules]]
name = "example"
from = ["src/**"]
forbid_pattern = "unsafeCall"
reason = "Use a safe helper"
"#
        ),
    );
    repo.file("README.md", "# Demo\n[missing](other.md)\n");
    repo.file("src/main.ts", "unsafeCall();\n");
    repo.file("quality.json", "old report");
    let result = repo.repokit(&["check", "--format", "json"]);
    assert!(!result.status.success());
    let json = json(&result);
    assert_eq!(json["count"], 3);
    assert_eq!(json["issues"][0]["source"], "codemap");
    assert_eq!(json["issues"][1]["source"], "doc");
    assert_eq!(json["issues"][1]["line"], 2);
    assert_eq!(json["issues"][2]["source"], "arch");

    let result = repo.repokit(&["check", "--format", "github"]);
    assert!(!result.status.success());
    assert_eq!(stdout(&result).lines().count(), 3);
    assert!(stdout(&result).contains("::error file=README.md,line=2,title=doc%3Abroken_link::"));

    let previous = fs::File::open(repo.0.join("quality.json")).unwrap();
    let result = repo.repokit(&[
        "check",
        "--format",
        "gitlab",
        "--report-out",
        "quality.json",
    ]);
    assert!(!result.status.success());
    assert!(stdout(&result).starts_with("check: 3 issue(s);"));
    let written = fs::read_to_string(repo.0.join("quality.json")).unwrap();
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut old = String::new();
        (&previous).read_to_string(&mut old).unwrap();
        assert_eq!(old, "old report");
    }
    drop(previous);
    let result = repo.repokit(&["check", "--format", "gitlab"]);
    assert_eq!(stdout(&result), written);
    assert!(fs::read_dir(&repo.0).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".tmp")));

    let result = repo.repokit(&["check", "--report-out", "quality.txt"]);
    assert!(!result.status.success());
    let text = fs::read_to_string(repo.0.join("quality.txt")).unwrap();
    assert!(text.contains("  [broken_link] README.md: line 2:"));
    assert!(text.contains("  [arch:example] src/main.ts:1:"));
    let result = repo.repokit(&["check"]);
    assert!(!result.status.success());
    assert!(stderr(&result).contains("check failed: codemap, doc-lint, arch-lint"));

    repo.file("README.md", "# Demo\n");
    repo.file("src/main.ts", "safeCall();\n");
    let result = repo.repokit(&["sync", "--ratchet", "--format", "gitlab"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert_eq!(stdout(&result), "[]\n");
    assert!(repo.0.join("docs/CODEMAP.md").is_file());
    assert!(repo
        .repokit(&["doc-lint", "--format", "json"])
        .status
        .success());
}

#[test]
fn affected_modes_list_changed_modules_and_dependents() {
    let repo = Repo::new("wave2-affected");
    repo.file(".repokit.toml", CONFIG);
    repo.file("go.mod", "module example.com/fixture\n");
    repo.file(
        "src/models/types.go",
        "package models\ntype Item struct{}\n",
    );
    repo.file(
        "src/server/main.go",
        "package server\nimport \"example.com/fixture/src/models\"\nvar _ models.Item\n",
    );
    repo.file("src/web/main.js", "export const start = () => {};\n");
    repo.file("src/py/main.py", "def start(): pass\n");
    let base = repo.commit();
    for file in ["src/models/types.go", "src/web/main.js", "src/py/main.py"] {
        let path = repo.0.join(file);
        fs::write(&path, fs::read_to_string(&path).unwrap() + "\n").unwrap();
    }
    for (format, expected) in [
        ("raw", "src/models\nsrc/py\nsrc/server\nsrc/web\n"),
        ("go", "./src/models\n./src/server\n"),
        ("vitest", "src/web\n"),
        ("pytest", "src/py\n"),
    ] {
        let result = repo.repokit(&[
            "impact",
            "--base",
            &base,
            "--affected",
            "--affected-format",
            format,
        ]);
        assert!(result.status.success(), "{}", stderr(&result));
        assert_eq!(stdout(&result), expected, "{format}");
    }
    repo.commit();
    let result = repo.repokit(&["impact", "--affected"]);
    assert!(result.status.success());
    assert!(stdout(&result).is_empty());
}

#[test]
fn brief_tracks_manifest_changes_and_signals_contract_without_tests() {
    let repo = Repo::new("wave2-brief");
    repo.file("app/.repokit.toml", &format!("{CONFIG}openapi = './openapi.json'\npackage_json = './web/package.json'\n[impact]\nsecurity_paths = ['policy/*.toml']\n"));
    let config = ["--config", "app/.repokit.toml"];
    let put = |path, text| repo.file(&format!("app/{path}"), text);
    put("openapi.json", "{}");
    put(
        "go.mod",
        "module test\nrequire (\n old.mod v1.0.0\n untouched.mod v2.0.0 // indirect\n)\n",
    );
    put(
        "web/package.json",
        r#"{"dependencies":{"dep":"1"},"devDependencies":{"gone":"1"}}"#,
    );
    put(
        "lib/Cargo.toml",
        "[dependencies]\nserde = '1'\n[dev-dependencies]\nhelper = '1'\n",
    );
    put(
        "pyproject.toml",
        "[project]\ndependencies = ['My_Pkg>=1']\n",
    );
    let base = repo.commit();
    put("openapi.json", r#"{"paths":{"/items":{"post":{}}}}"#);
    put(
        "go.mod",
        "module test\nrequire new.mod v2.0.0\nrequire untouched.mod v3.0.0 // indirect\n",
    );
    put("web/package.json", r#"{"dependencies":{"dep":"2"}}"#);
    put("lib/Cargo.toml", "[dependencies]\nserde = '1'\n[build-dependencies]\ncc = { version = '2', features = ['parallel'] }\n");
    put(
        "pyproject.toml",
        "[project]\ndependencies = ['my-pkg>=2']\n",
    );
    let args = [config[0], config[1], "impact", "--base", &base, "--brief"];
    let result = repo.repokit(&args);
    assert!(result.status.success(), "{}", stderr(&result));
    let brief = stdout(&result);
    for expected in [
        "### Dependencies",
        "+ go.mod: new.mod v2.0.0",
        "- go.mod: old.mod v1.0.0",
        "~ web/package.json: dependencies/dep 1 -> 2",
        "- web/package.json: devDependencies/gone 1",
        "+ lib/Cargo.toml: build-dependencies/cc",
        "- lib/Cargo.toml: dev-dependencies/helper 1",
        "~ pyproject.toml: my-pkg >=1 -> >=2",
        "+ POST /items",
        "### Test Coverage Signal",
    ] {
        assert!(brief.contains(expected), "{expected}: {brief}");
    }
    for unchanged in ["untouched.mod", "dependencies/serde"] {
        assert!(!brief.contains(unchanged));
    }
    put("tests/contract.py", "def test_items(): pass\n");
    assert!(!stdout(&repo.repokit(&args)).contains("### Test Coverage Signal"));
    let current = repo.commit();
    put("policy/network.toml", "verify_tls = true");
    let result = repo.repokit(&[
        config[0], config[1], "impact", "--base", &current, "--brief",
    ]);
    assert!(stdout(&result).contains("### Test Coverage Signal"));
}

#[test]
fn hygiene_scans_excluded_test_files_ignoring_zero_comments_strings_and_exceptions() {
    let repo = Repo::new("wave2-hygiene");
    repo.file(".repokit.toml", &format!("{CONFIG}\n[arch_lint.test_hygiene]\nonly_changed = true\nallow_files = ['src/legacy_test.go']"));
    repo.file(
        "src/old_test.go",
        "package test\nfunc test() { time.Sleep(time.Second) }\n",
    );
    let base = repo.commit();
    repo.file(
        "src/delay_test.go",
        r#"package test
func test() {
   // time.Sleep(2)
   _ = "time.Sleep(2)"
   time.Sleep(0)
   time.Sleep(time.Second) // test-ok
   time.Sleep(time.Millisecond)
}
"#,
    );
    repo.file(
        "src/legacy_test.go",
        "package test\nfunc test() { time.Sleep(time.Second) }\n",
    );
    repo.file(
        "e2e/timing.spec.ts",
        r#"import { test } from 'playwright';
await page.waitForTimeout(20);
setTimeout(() => nested(fn(0, 3)), 0);
await new Promise(r => setTimeout(r, 10));
setTimeout(fn, 30); // arch-ok
/* page.waitForTimeout(9); */
const ignored = 'page.waitForTimeout(9)';
"#,
    );
    repo.file(
        "src/test_timing.py",
        r#"import time
time.sleep(0)
await asyncio.sleep(0.0)
await asyncio.sleep(1)
# time.sleep(123)
time.sleep(5) # test-ok
"#,
    );
    repo.file(
        "tests/timing.rs",
        r#"fn timing() {
    thread::sleep(Duration::ZERO);
    thread::sleep(std::time::Duration::from_secs(0));
    tokio::time::sleep(Duration::from_millis(0));
    thread::sleep(Duration::from_millis(1));
}
"#,
    );
    repo.file(
        "src/vendor/vendor_test.go",
        "package test\nfunc test() { time.Sleep(time.Second) }\n",
    );
    let result = repo.repokit(&["arch-lint", "--base", &base, "--format", "json"]);
    let report = json(&result);
    assert_eq!(
        issue_rules(&report),
        vec!["fixed-test-sleep"; 5],
        "{report}"
    );
    assert!(report["issues"].to_string().contains("src/delay_test.go"));
    assert!(!report["issues"].to_string().contains("old_test.go"));
    assert!(stdout(&repo.repokit(&["audit"]))
        .contains("[INFO] Test pyramid: 5 unit test file(s), 1 integration/E2E test file(s)"));
}

#[test]
fn security_scopes_to_changed_files_and_redacts_values() {
    let repo = Repo::new("wave2-security");
    repo.file(
        ".repokit.toml",
        &format!(
            "{CONFIG}\n[arch_lint.security]\nonly_changed = true\nallow_files = ['src/legacy.go']"
        ),
    );
    repo.file(
        "src/old.go",
        "package test\nfunc leak() { http.Get(url) }\n",
    );
    let base = repo.commit();
    repo.file(
        "src/legacy.go",
        "package test\nfunc leak() { http.Get(url) }\n",
    );
    repo.file(
        "src/skip_test.go",
        "package test\nfunc leak() { http.Get(url) }\n",
    );
    let token = format!("ghp_{}", "z".repeat(25));
    repo.file(
        "src/new.go",
        &format!(
            r#"package test
const token = "{token}"
func setup() {{
    _ = tls.Config{{InsecureSkipVerify: true}}
    _, _ = http.Get(url)
    db.Query(fmt.Sprintf("SELECT * FROM %s", table))
    http.Post(url) // sec-ok
    // Do not call http.Head(url)
    _ = "http.DefaultClient"
}}
"#
        ),
    );
    repo.file(
        "src/web.tsx",
        r#"const widget = <div dangerouslySetInnerHTML={data} />;
const config = { rejectUnauthorized: false };
target.innerHTML = raw;
eval(raw); // sec-ok
// new Function('bad example')
target.innerHTML === raw;
"#,
    );
    repo.file(
        "src/main.py",
        r#"requests.get(url, verify=False)
other(verify=False)
client.execute(f"SELECT * FROM {table}")
client.execute("SELECT * FROM example WHERE id = %s", (key,))
shell(command, shell=True)
pickle.loads(payload)
yaml.load(payload, Loader=yaml.SafeLoader)
yaml.load(payload)
# httpx.get(url, verify=False)
"#,
    );
    repo.file(
        "src/main.rs",
        r#"fn run() {
    let _ = Client::builder().danger_accept_invalid_certs(true);
    // Client::builder().danger_accept_invalid_certs(true);
    let _ = Client::builder().danger_accept_invalid_certs(false);
}"#,
    );
    let result = repo.repokit(&["arch-lint", "--base", &base, "--format", "json"]);
    let report = json(&result);
    let rules = issue_rules(&report);
    for (rule, count) in [
        ("hardcoded-secret", 1),
        ("insecure-tls", 4),
        ("default-http-client", 1),
        ("unsafe-dom", 2),
        ("unsafe-python", 3),
        ("sql-concat", 2),
    ] {
        assert_eq!(
            rules.iter().filter(|name| **name == rule).count(),
            count,
            "{report}"
        );
    }
    assert!(!stdout(&result).contains(&token));
    assert!(!report["issues"].to_string().contains("old.go"));
    assert!(!report["issues"].to_string().contains("legacy.go"));
    assert!(!report["issues"].to_string().contains("skip_test.go"));
}

#[test]
fn literal_query_filters_do_not_define_keys() {
    let repo = Repo::new("wave2-query");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[frontend]
api_scan_dirs = ["src"]
[arch_lint.query_keys]
allow_keys = ["other-client"]
allow_files = ["src/legacy.ts"]
"#
        ),
    );
    repo.file(
        "src/definitions.ts",
        r#"queryOptions({ queryKey:
  ['client-subscriptions', id] });
// const fake = { queryKey: ['subscriptions'] };
const text = "queryKey: ['subscriptions']";
"#,
    );
    repo.file(
        "src/consumer.ts",
        r#"cache.invalidateQueries({ queryKey: ['subscriptions'] });
cache.refetchQueries({ queryKey: ['client-subscriptions'] });
cache.getQueryData(['client-subscriptions', id]);
cache.cancelQueries(['other-client']);
cache.setQueryData(['exception'], 1); // arch-ok
cache.removeQueries({ queryKey: ['exception'] }); // query-ok
// cache.resetQueries(['ignored']);
"#,
    );
    repo.file(
        "src/legacy.ts",
        "cache.invalidateQueries({ queryKey: ['legacy'] });",
    );
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let report = json(&result);
    assert_eq!(issue_rules(&report), ["query-key-orphan"], "{report}");
    assert_eq!(report["issues"][0]["line"], 1);
    assert!(report["issues"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("`subscriptions`"));
}

#[test]
fn enum_rules_support_regex_and_openapi_sources_and_validate_config() {
    let repo = Repo::new("wave2-enum");
    let source = r#"
openapi = "./api.json"
[[arch_lint.enum_sync]]
name = "audit"
source_files = ["src/*.go"]
source_pattern = '''db\.Audit\([^,]+,\s*"([^"]+)"'''
target_file = "./src/labels.ts"
target_pattern = '''"([^"]+)":'''
ignore = ["skip"]
[[arch_lint.enum_sync]]
name = "actions"
source_openapi_enum = "ActionInput.kind"
target_file = "src/labels.ts"
target_pattern = '''"([^"]+)":'''
"#;
    repo.file(".repokit.toml", &format!("{CONFIG}{source}"));
    repo.file(
        "src/audit.go",
        r#"package test
func export() { db.Audit(ctx, "backup.export", details); db.Audit(ctx, "skip", details) }
"#,
    );
    repo.file("api.json", r#"{"components":{"schemas":{"ActionInput":{"properties":{"kind":{"enum":["retry","delete"]}}}}}}"#);
    repo.file(
        "src/labels.ts",
        r#"export const labels = {"retry": "Retry"};"#,
    );
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let report = json(&result);
    assert_eq!(
        issue_rules(&report),
        ["enum-sync:audit", "enum-sync:actions"],
        "{report}"
    );
    assert_eq!(
        report["issues"][0]["detail"],
        "missing key `backup.export` required by audit"
    );
    assert_eq!(
        report["issues"][1]["detail"],
        "missing key `delete` required by actions"
    );
    fs::remove_file(repo.0.join("src/labels.ts")).unwrap();
    let result = repo.repokit(&["arch-lint"]);
    assert!(stderr(&result).contains("cannot read src/labels.ts"));
    repo.file(
        ".repokit.toml",
        &format!(
            "{CONFIG}{}",
            source.replace(
                "name = \"audit\"",
                "name = \"audit\"\nsource_openapi_enum = \"ActionInput.kind\""
            )
        ),
    );
    assert!(stderr(&repo.repokit(&["arch-lint"])).contains("set exactly one source"));
}

#[test]
fn route_guards_bound_scans_and_resolve_inline_named_and_python_handlers() {
    let repo = Repo::new("wave2-guards");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
[[arch_lint.route_guards]]
name = "writes"
files = ["src/*.go"]
route_pattern = '''huma\.(?:Put|Post)\([^,]+,\s*"([^"]+)"'''
require_any = ['''\brequireFresh\s*\(''']
allow_routes = ["/api/auth/*"]
[[arch_lint.route_guards]]
name = "admin"
files = ["src/*.py"]
route_pattern = '''@router\.post\(\s*"([^"]+)"'''
require_any = ['''Depends\(\s*require_admin\b''']
"#
        ),
    );
    repo.file(
        "src/routes.go",
        r#"package test
func routes(api API, s Server) {
    huma.Put(api, "/api/notifications", func(ctx Ctx) { noop() })
    huma.Put(api, "/api/inline", func(ctx Ctx) { requireFresh(ctx) })
    huma.Put(api, "/api/named", s.handleUpdate)
    huma.Post(api, "/api/auth/login", s.login)
    huma.Put(api, "/api/override", s.override) // guard-ok
    // huma.Put(api, "/api/example", s.example)
}
func (s Server) handleUpdate(ctx Ctx) { requireFresh(ctx) }
"#,
    );
    repo.file(
        "src/routes.py",
        r#"
@router.post("/items")
def post_item(identity = Depends(require_admin)):
    return "created"

@router.post("/other")
def post_other():
    # Depends(require_admin)
    return "created"

@router.post("/decorated", dependencies=[Depends(require_admin)])
def post_decorated():
    return "created"
"#,
    );
    let result = repo.repokit(&["arch-lint", "--format", "json"]);
    let report = json(&result);
    assert_eq!(
        issue_rules(&report),
        ["route-guard:writes", "route-guard:admin"],
        "{report}"
    );
    assert!(report["issues"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("/api/notifications"));
    assert!(report["issues"][1]["detail"]
        .as_str()
        .unwrap()
        .contains("/other"));
}

#[test]
fn audit_requires_all_stop_hooks_and_an_executable_wrapper() {
    let repo = Repo::new("wave2-hooks");
    repo.file(".repokit.toml", CONFIG);
    let audit = || stdout(&repo.repokit(&["audit"])).to_owned();
    assert!(audit().contains("missing: .agents, .claude, .codex"));
    repo.file(
        ".agents/hooks.json",
        r#"{"repokit":{"Stop":[{"command":"../scripts/repokit hook-stop"}]}}"#,
    );
    repo.file(
        ".claude/settings.json",
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"command":"repokit hook-stop"}]}]}}"#,
    );
    assert!(audit().contains("missing: .claude, .codex"));
    assert!(audit().contains("[TODO] Agent Stop hooks reference scripts/repokit"));
    let hooks = r#"{"hooks":{"Stop":[{"hooks":[{"command":"./scripts/repokit hook-stop"}]}]}}"#;
    repo.file(".claude/settings.json", hooks);
    repo.file(".codex/hooks.json", hooks);
    assert!(audit().contains("[OK]   All 3 agent Stop hooks wired"));
    repo.file("scripts/repokit", "#!/bin/sh\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(audit().contains("[TODO] Agent Stop hooks reference scripts/repokit"));
        fs::set_permissions(
            repo.0.join("scripts/repokit"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    assert!(!audit().contains("[TODO] Agent Stop hooks reference scripts/repokit"));
}
