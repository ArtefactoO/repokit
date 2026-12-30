use super::Repo;
use serde_json::Value;
use std::fs;
use std::process::Output;

const CONFIG: &str = r#"
[project]
name = "tours"
[codemap]
include_dirs = ["web/src"]
[onboarding_tours]
enabled = true
config_paths = ["web/tours/**/*.ts"]
source_roots = ["web/src"]
prop_names = ["tour"]
allow_unused = ["e2e"]
"#;

fn run(repo: &Repo, args: &[&str], code: i32) -> Output {
    let output = repo.repokit(args);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn enabled_guard_matches_only_real_targets_and_prints_one_status_line() {
    let repo = Repo::new("onboarding-targets");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tours/guide.ts",
        r#"// '[data-tour="ignored-comment"]'
export const steps = [
  '[data-tour="welcome"]',
  "[data-tour='controls']",
  `[data-tour="entry-42"]`,
  "[data-tour=\"intro\"]",
  '[data-tour="summary"]',
];
"#,
    );
    repo.file(
        "web/src/Page.tsx",
        r#"// <main data-tour="comment" />
const example = '<aside data-tour="string" />';
export const Page = () => <>
    <main data-tour="welcome" />
    <aside data-tour={'controls'} />
    <aside data-tour={`entry-${42}`} />
    <PageHeading tour={"intro"} />
    <aside data-tour={"summary"} />
    <aside data-tour="e2e" />
</>;
"#,
    );
    run(&repo, &["sync"], 0);
    let output = run(&repo, &["check"], 0);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.starts_with("onboarding-tours:"))
            .collect::<Vec<_>>(),
        ["onboarding-tours: 5 target(s) ok ✓"]
    );

    repo.file(
        "web/src/Page.tsx",
        r#"// <main data-tour="welcome" />
const example = '<aside data-tour="controls" />';
export const Page = () => <>
    <aside data-tour={`${42}`} />
    <PageHeading tour="old" />
</>;
"#,
    );
    let error = run(&repo, &["sync", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&error.stdout).unwrap();
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 6, "{json}");
    for (rule, file, line) in [
        ("missing-target", "web/tours/guide.ts", 3),
        ("missing-target", "web/tours/guide.ts", 4),
        ("missing-target", "web/tours/guide.ts", 5),
        ("missing-target", "web/tours/guide.ts", 6),
        ("missing-target", "web/tours/guide.ts", 7),
        ("unused-target", "web/src/Page.tsx", 5),
    ] {
        assert!(
            issues
                .iter()
                .any(|issue| issue["source"] == "onboarding-tours"
                    && issue["rule"] == rule
                    && issue["file"] == file
                    && issue["line"] == line),
            "{json}"
        );
    }
    run(&repo, &["hook-pre-commit"], 1);
    let stop = run(&repo, &["hook-stop", "--format", "codex"], 0);
    assert!(String::from_utf8(stop.stdout)
        .unwrap()
        .contains("\"decision\":\"block\""));
}

#[test]
fn wording_rules_report_precise_lines_and_respect_severity() {
    let repo = Repo::new("onboarding-wording");
    let config = format!(
        "{CONFIG}message_paths = ['web/messages/*.json', 'web/messages/*.ts']\nforbid_terms = ['legacy', 'панель']\ncheck_yo = true\n"
    );
    repo.file(".repokit.toml", &format!("{config}severity = 'warn'\n"));
    repo.file(
        "web/src/Page.tsx",
        "export const Page = <main data-tour=\"intro\" />;",
    );
    repo.file(
        "web/tours/guide.ts",
        r#"// LEGACY, Ё
export const steps = [{
  target: '[data-tour="intro"]',
  title: "LEGACY",
}];
"#,
    );
    repo.file("web/messages/ru.json", "{\n  \"title\": \"Новая ПАНЕЛЬ\",\n  \"body\": \"Ещё\",\n  \"footer\": \"Панелька / legacyMode\"\n}\n");
    repo.file(
        "web/messages/en.ts",
        "const label = `Modern UI\nOld legacy flow ${name}\n`;\n",
    );
    run(&repo, &["sync"], 0);
    let output = run(&repo, &["check", "--format", "json"], 0);
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["warnings"], 4, "{json}");
    for (rule, file, line) in [
        ("forbidden-term", "web/messages/en.ts", 2),
        ("forbidden-term", "web/messages/ru.json", 2),
        ("forbidden-yo", "web/messages/ru.json", 3),
        ("forbidden-term", "web/tours/guide.ts", 4),
    ] {
        assert!(
            issues.iter().any(|issue| issue["rule"] == rule
                && issue["file"] == file
                && issue["line"] == line),
            "{json}"
        );
    }
    let github = run(&repo, &["check", "--format", "github"], 0);
    assert!(String::from_utf8(github.stdout).unwrap().contains(
        "::warning file=web/messages/ru.json,line=3,title=onboarding-tours%3Aforbidden-yo::"
    ));
    let gitlab = run(&repo, &["check", "--format", "gitlab"], 0);
    let gitlab: Value = serde_json::from_slice(&gitlab.stdout).unwrap();
    assert_eq!(gitlab[0]["severity"], "minor");
    let hook = run(&repo, &["hook-pre-commit"], 0);
    assert!(String::from_utf8(hook.stderr)
        .unwrap()
        .contains("[warn][onboarding-tours:forbidden-yo]"));

    repo.file(".repokit.toml", &config);
    run(&repo, &["check"], 1);
    repo.file(
        ".repokit.toml",
        &config.replace("enabled = true", "enabled = false"),
    );
    run(&repo, &["check"], 0);
}

#[test]
fn paths_respect_unicode_and_native_case_without_double_reporting() {
    let repo = Repo::new("onboarding-paths");
    let actual = "web/Туры/Guide.ts";
    repo.file(actual, "export const step = '[data-tour=\"unknown\"]';");
    repo.file("web/src/Page.tsx", "export const Page = <main />;");
    let alias = "web/туры/guide.ts";
    let paths = if repo.0.join(alias).is_file() {
        format!("['{alias}', 'web/туры/*.ts', '{actual}']")
    } else {
        format!("['{actual}', 'web/Туры/*.ts']")
    };
    repo.file(
        ".repokit.toml",
        &CONFIG.replace("[\"web/tours/**/*.ts\"]", &paths),
    );
    let output = run(&repo, &["sync", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["file"], actual);
    for path in [
        "../outside.ts",
        "web/Туры/missing.ts",
        "web/Туры/absent-*.ts",
    ] {
        repo.file(".repokit.toml", &CONFIG.replace("web/tours/**/*.ts", path));
        let output = run(&repo, &["check"], 1);
        assert!(String::from_utf8(output.stderr).unwrap().contains(path));
    }
}

#[test]
fn init_detects_onboarding_and_keeps_mock_imports_one_way() {
    for parent in ["", "web/", "ui/", "frontend/"] {
        let repo = Repo::new(&format!("onboarding-init-{}", parent.trim_end_matches('/')));
        let write = |path, text| repo.file(&format!("{parent}{path}"), text);
        write(
            "src/Page.tsx",
            "export const Page = <main data-tour=\"intro\" />;",
        );
        write(
            "src/onboarding.ts",
            "export const tour = ['[data-tour=\"intro\"]'];",
        );
        write(
            "src/api/types.ts",
            "export type Reply = { ready: boolean };",
        );
        write(
            "dev-mock/server.ts",
            "import type { Reply } from '../src/api/types';\nexport const reply: Reply = { ready: true };\n",
        );
        run(&repo, &["init"], 0);
        let agents = fs::read_to_string(repo.0.join("AGENTS.md")).unwrap();
        assert!(agents.contains("update dev-mock/ and run the contract tests"));
        assert!(agents.contains("update onboarding targets and messages"));
        assert!(agents.lines().count() < 80);
        let map = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
        assert!(!map.contains("dev-mock"), "{map}");
        let check = run(&repo, &["check"], 0);
        assert!(String::from_utf8(check.stdout)
            .unwrap()
            .contains("onboarding-tours: 1 target(s) ok ✓"));

        write(
            "src/foo.ts",
            "import { reply } from '../dev-mock/server';\nexport { reply };\n",
        );
        let bad = run(&repo, &["sync", "--format", "json"], 1);
        let json: Value = serde_json::from_slice(&bad.stdout).unwrap();
        assert_eq!(json["count"], 1, "{json}");
        assert_eq!(json["issues"][0]["rule"], "no-dev-mock-imports");
        assert_eq!(json["issues"][0]["file"], format!("{parent}src/foo.ts"));
        assert_eq!(json["issues"][0]["line"], 1);
        let map = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
        assert!(!map.contains("dev-mock"), "{map}");
    }
}

#[test]
fn init_leaves_tours_opt_in_until_it_finds_selectors() {
    let repo = Repo::new("onboarding-init-template");
    repo.file("web/src/Page.tsx", "export const Page = <main />;");
    run(&repo, &["init"], 0);
    let config = repo.0.join(".repokit.toml");
    assert!(fs::read_to_string(&config)
        .unwrap()
        .contains("# [onboarding_tours]"));

    repo.file(
        "web/src/Page.tsx",
        "export const Page = <main data-tour=\"intro\" />;",
    );
    run(&repo, &["init", "--force"], 0);
    assert!(fs::read_to_string(config)
        .unwrap()
        .contains("[onboarding_tours]\nenabled = false"));
    let check = run(&repo, &["check"], 0);
    assert!(!String::from_utf8(check.stdout)
        .unwrap()
        .contains("onboarding-tours"));
}

#[test]
fn multiline_html_comments_do_not_declare_targets() {
    let repo = Repo::new("onboarding-html-comments");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    repo.file(
        "web/src/Page.html",
        "<!DOCTYPE html>\n<html><body>\n<!--\n<div data-tour='one'></div>\n-->\n</body></html>\n",
    );
    let missing = run(&repo, &["sync", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["rule"], "missing-target");
}

#[test]
fn inline_html_comments_do_not_hide_adjacent_targets() {
    let repo = Repo::new("onboarding-html-inline-comments");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    repo.file(
        "web/src/Page.html",
        "<html><!-- <div data-tour='fake'></div> --><div data-tour='one'></div></html>",
    );
    let output = run(&repo, &["sync", "--format", "json"], 0);
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["count"], 0, "{json}");
}

#[test]
fn test_sources_neither_satisfy_nor_create_targets() {
    let repo = Repo::new("onboarding-test-targets");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    repo.file("web/src/Page.tsx", "export const Page = <main />;");
    for path in [
        "Page.test.tsx",
        "Page.spec.tsx",
        "__tests__/Page.tsx",
        "tests/Page.tsx",
    ] {
        repo.file(
            &format!("web/src/{path}"),
            r#"export const Example = <main data-tour="one"><aside data-tour="test-only" /></main>;"#,
        );
    }
    let missing = run(&repo, &["sync", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["rule"], "missing-target");
}

#[test]
fn init_escapes_literal_glob_characters_in_tour_paths() {
    let repo = Repo::new("onboarding-literal-path");
    repo.file(
        "src/app/[id]/onboarding.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    repo.file(
        "src/App.tsx",
        r#"export const App = <main data-tour="one" />;"#,
    );
    run(&repo, &["init"], 0);
    repo.file(
        "src/app/i/onboarding.ts",
        r#"export const other = '[data-tour="other"]';"#,
    );
    run(&repo, &["sync"], 0);
    let config_file = repo.0.join(".repokit.toml");
    let config = fs::read_to_string(&config_file).unwrap();
    repo.file(
        ".repokit.toml",
        &config
            .lines()
            .map(|line| {
                if line.starts_with("config_paths =") {
                    "config_paths = ['src/app/*/onboarding.ts']"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let output = run(&repo, &["check", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["file"], "src/app/i/onboarding.ts");
}

#[test]
fn dev_mock_excludes_only_its_directory_and_resolves_native_case() {
    let repo = Repo::new("dev-mock-exact-dir");
    repo.file("web/dev-mock/server.ts", "export const server = 1;");
    repo.file(
        "web/src/my-dev-mock/a.ts",
        "export { server } from '../../dev-mock/server';",
    );
    run(&repo, &["init"], 0);
    let bad = run(&repo, &["check", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["rule"], "no-dev-mock-imports");
    assert_eq!(json["issues"][0]["file"], "web/src/my-dev-mock/a.ts");
    let map = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
    assert!(map.contains("web/src/my-dev-mock"), "{map}");

    if repo.0.join("web/DEV-MOCK").is_dir() {
        let intermediate = repo.0.join("web/mock-renamed");
        fs::rename(repo.0.join("web/dev-mock"), &intermediate).unwrap();
        fs::rename(intermediate, repo.0.join("web/Dev-Mock")).unwrap();
        run(&repo, &["init", "--force"], 0);
        let config = fs::read_to_string(repo.0.join(".repokit.toml")).unwrap();
        assert!(config.contains("web/Dev-Mock"));
        for import in [
            "../../Dev-Mock/server",
            "../../DEV-MOCK/server",
            "../../DEV-MOCK/server.ts",
        ] {
            repo.file(
                "web/src/my-dev-mock/a.ts",
                &format!("export {{ server }} from '{import}';"),
            );
            let bad = run(&repo, &["sync", "--format", "json"], 1);
            let json: Value = serde_json::from_slice(&bad.stdout).unwrap();
            assert_eq!(json["count"], 1, "{json}");
            assert_eq!(json["issues"][0]["rule"], "no-dev-mock-imports");
        }
    } else {
        repo.file("web/DEV-MOCK/server.ts", "export const server = 2;");
        repo.file(
            "web/src/my-dev-mock/a.ts",
            "export { server } from '../../DEV-MOCK/server';",
        );
        run(&repo, &["sync"], 0);
    }
}

#[test]
fn escaped_json_messages_use_decoded_words_and_physical_lines() {
    let repo = Repo::new("onboarding-json-escapes");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}message_paths = ['web/messages.json']\ncheck_yo = true\nforbid_terms = ['панель', 'legacy']\n"),
    );
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    repo.file(
        "web/src/Page.tsx",
        r#"export const Page = <main data-tour="one" />;"#,
    );
    repo.file(
        "web/messages.json",
        r#"{
      "title": "\u0401 \u0451 \u043f\u0430\u043d\u0435\u043b\u044c",
      "body": "\nLegacy\nLegacyMode"
    }"#,
    );
    let output = run(&repo, &["sync", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 4, "{json}");
    assert!(issues
        .iter()
        .all(|issue| issue["file"] == "web/messages.json"));
    for (rule, line, expected) in [
        ("forbidden-yo", 2, 2),
        ("forbidden-term", 2, 1),
        ("forbidden-term", 3, 1),
    ] {
        assert_eq!(
            issues
                .iter()
                .filter(|issue| issue["rule"] == rule && issue["line"] == line)
                .count(),
            expected,
            "{json}"
        );
    }
}

#[test]
fn init_ignores_comment_only_tour_markers_but_recognizes_named_files() {
    let repo = Repo::new("onboarding-init-comments");
    repo.file(
        "src/App.tsx",
        "// <main data-tour=\"fake\" />\nexport const App = <main />;",
    );
    repo.file(
        "src/page.html",
        "<html><!-- <div data-tour='fake'></div> --></html>",
    );
    run(&repo, &["init"], 0);
    let config = repo.0.join(".repokit.toml");
    assert!(fs::read_to_string(&config)
        .unwrap()
        .contains("# [onboarding_tours]"));
    assert!(!fs::read_to_string(repo.0.join("AGENTS.md"))
        .unwrap()
        .contains("update onboarding targets"));

    repo.file("src/onboarding.ts", "export const steps = [];");
    run(&repo, &["init", "--force"], 0);
    assert!(fs::read_to_string(&config)
        .unwrap()
        .contains("[onboarding_tours]\nenabled = false"));
}

#[test]
fn raw_text_and_rcdata_do_not_declare_targets() {
    let repo = Repo::new("onboarding-html-raw-text");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    for html in [
        r#"<html><body><script>const text = '<div data-tour="one"></div>';</script></body></html>"#,
        r#"<html><body><textarea><div data-tour="one"></div></textarea></body></html>"#,
        "<html><body><script>'<div data-tour=one>'</script></body></html>",
        "<html><body><textarea><div data-tour=one></textarea></body></html>",
        "<html><body><style>.example::before { content: '<div data-tour=one>'; }</style></body></html>",
        "<html><head><title><div data-tour=one></div></title></head></html>",
    ] {
        repo.file("web/src/Page.html", html);
        let missing = run(&repo, &["sync", "--format", "json"], 1);
        let json: Value = serde_json::from_slice(&missing.stdout).unwrap();
        assert_eq!(json["count"], 1, "{html}: {json}");
        let issue = &json["issues"][0];
        assert_eq!(issue["rule"], "missing-target", "{html}: {json}");
        assert_eq!(issue["file"], "web/tours/guide.ts");
        assert_eq!(issue["line"], 1);
    }
}

#[test]
fn html_comments_are_recognized_only_in_markup() {
    let repo = Repo::new("onboarding-html-comment-context");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    for html in [
        "<html><script>const comment='<!--';</script><div data-tour='one'></div></html>",
        "<html><body><div title='<!--' data-tour='one'></div></body></html>",
        "<html><body><div title=\"<!-- > <span data-tour='fake'>\" data-tour=one></div></body></html>",
        "<html><body><SCRIPT>'</scripture><div data-tour=fake>'</ScRiPt ><div DATA-TOUR=one></div></body></html>",
    ] {
        repo.file("web/src/Page.html", html);
        let output = run(&repo, &["sync", "--format", "json"], 0);
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["count"], 0, "{html}: {json}");
    }
}

#[test]
fn ui_init_preserves_the_repository_root_fallback() {
    let repo = Repo::new("ui-init-root-fallback");
    let backend = (0..601)
        .map(|i| format!("value_{i} = {i}\n"))
        .collect::<String>();
    repo.file("backend/main.py", &backend);
    repo.file("ui/dev-mock/server.ts", "export const server = 1;");
    repo.file("ui/src/App.tsx", "export const App = <main />;");
    repo.file(
        "ui/src/dependency.ts",
        "export { server } from '../dev-mock/server';",
    );
    run(&repo, &["init"], 0);
    run(&repo, &["init", "--force"], 0);
    let config = fs::read_to_string(repo.0.join(".repokit.toml")).unwrap();
    assert!(config.contains("include_dirs = [\".\"]"), "{config}");
    let map = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
    assert!(
        map.contains("`backend`") && map.contains("`ui/src`"),
        "{map}"
    );
    assert!(!map.contains("ui/dev-mock"), "{map}");
    let output = run(&repo, &["check", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2, "{json}");
    for (rule, file, line) in [
        ("file-size", "backend/main.py", 601),
        ("no-dev-mock-imports", "ui/src/dependency.ts", 1),
    ] {
        assert!(
            issues.iter().any(|issue| issue["rule"] == rule
                && issue["file"] == file
                && issue["line"] == line),
            "{json}"
        );
    }
}

#[test]
fn javascript_and_typescript_escapes_map_to_physical_lines() {
    let repo = Repo::new("onboarding-js-escapes");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}message_paths = ['web/messages/*.ts', 'web/messages/*.js']\ncheck_yo = true\nforbid_terms = ['legacy']\n"),
    );
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    repo.file(
        "web/src/Page.tsx",
        r#"export const Page = <main data-tour="one" />;"#,
    );
    repo.file(
        "web/messages/ts.ts",
        r#"export const escaped = "\u0401 \u0451 \nLegacy";
export const literal = "\\u0451 \\nLegacy";
export const template = `\u{401}${Legacy}
\t\x4cegacy ${"\u0451"}
\${interpolation} Legacy`;
export const continued = "Le\
gacy \u0451";
"#,
    );
    repo.file(
        "web/messages/js.js",
        r#"export const text = '\x4cegacy\t\u{0451}';"#,
    );
    let output = run(&repo, &["sync", "--format", "json"], 1);
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let issues = json["issues"].as_array().unwrap();
    let mut actual = issues
        .iter()
        .map(|issue| {
            (
                issue["file"].as_str().unwrap(),
                issue["rule"].as_str().unwrap(),
                issue["line"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    actual.sort_unstable();
    let mut expected = [
        ("web/messages/js.js", "forbidden-term", 1),
        ("web/messages/js.js", "forbidden-yo", 1),
        ("web/messages/ts.ts", "forbidden-term", 1),
        ("web/messages/ts.ts", "forbidden-yo", 1),
        ("web/messages/ts.ts", "forbidden-yo", 1),
        ("web/messages/ts.ts", "forbidden-yo", 3),
        ("web/messages/ts.ts", "forbidden-term", 4),
        ("web/messages/ts.ts", "forbidden-yo", 4),
        ("web/messages/ts.ts", "forbidden-term", 5),
        ("web/messages/ts.ts", "forbidden-term", 6),
        ("web/messages/ts.ts", "forbidden-yo", 7),
    ];
    expected.sort_unstable();
    assert_eq!(actual, expected, "{json}");
}

#[test]
fn script_double_escape_does_not_end_the_script_early() {
    let repo = Repo::new("onboarding-html-double-escape");
    repo.file(
        ".repokit.toml",
        &CONFIG.replace("web/tours/**/*.ts", "tour.ts"),
    );
    repo.file("tour.ts", r#"export const step = '[data-tour="one"]';"#);
    for html in [
        r#"<script>const text = '<!--<script></script><div data-tour="one"></div>-->';</script>"#,
        r#"<script>const text = '<!--<ScRiPt /></sCrIpT ><div data-tour="one"></div>-->';</script>"#,
    ] {
        repo.file("web/src/Page.html", html);
        let missing = run(&repo, &["sync", "--format", "json"], 1);
        let json: Value = serde_json::from_slice(&missing.stdout).unwrap();
        assert_eq!(json["count"], 1, "{html}: {json}");
        let issue = &json["issues"][0];
        assert_eq!(issue["rule"], "missing-target", "{html}: {json}");
        assert_eq!(issue["file"], "tour.ts");
        assert_eq!(issue["line"], 1);
    }
    for html in [
        r#"<script>const text = '<!--<script></script>-->';</script><div data-tour="one"></div>"#,
        r#"<script>const text = '<!--<script>-->';</script><div data-tour="one"></div>"#,
        r#"<script>const text = '<!--<script></script>';</script><div data-tour="one"></div>"#,
        r#"<script>const text = '<!--<scripture>';</script><div data-tour="one"></div>"#,
        r#"<script>const text = "<!--";</script><div data-tour="one"></div>"#,
    ] {
        repo.file("web/src/Page.html", html);
        run(&repo, &["sync"], 0);
    }
}

#[test]
fn self_closing_foreign_title_does_not_open_html_rcdata() {
    let repo = Repo::new("onboarding-html-foreign-title");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tours/guide.ts",
        r#"export const step = '[data-tour="one"]';"#,
    );
    for html in [
        r#"<svg><title/></svg><div data-tour="one"></div>"#,
        r#"<svg><title></title></svg><div data-tour="one"></div>"#,
        r#"<math><title/></math><div data-tour="one"></div>"#,
    ] {
        repo.file("web/src/Page.html", html);
        run(&repo, &["sync"], 0);
    }
    for html in [
        r#"<title/><div data-tour="one"></div></title>"#,
        r#"<svg/><title/><div data-tour="one"></div></title>"#,
        r#"<svg><title/></svg><title/><div data-tour="one"></div></title>"#,
    ] {
        repo.file("web/src/Page.html", html);
        let missing = run(&repo, &["check", "--format", "json"], 1);
        let json: Value = serde_json::from_slice(&missing.stdout).unwrap();
        assert_eq!(json["count"], 1, "{html}: {json}");
        assert_eq!(
            json["issues"][0]["rule"], "missing-target",
            "{html}: {json}"
        );
    }
}

#[test]
fn html_integration_points_apply_html_raw_text_rules() {
    let repo = Repo::new("onboarding-html-integration-points");
    repo.file(
        ".repokit.toml",
        &CONFIG.replace("web/tours/**/*.ts", "tour.ts"),
    );
    repo.file("tour.ts", r#"export const step = '[data-tour="one"]';"#);
    for html in [
        r#"<svg><foreignObject><textarea/><div data-tour="one"></div></textarea></foreignObject></svg>"#,
        r#"<svg><foreignObject><script/>const text = '<div data-tour="one"></div>';</script></foreignObject></svg>"#,
        r#"<svg><desc><textarea/><div data-tour="one"></div></textarea></desc></svg>"#,
        r#"<svg><title><textarea/><div data-tour="one"></div></textarea></title></svg>"#,
        r#"<math><annotation-xml encoding="TEXT/HTML"><textarea/><div data-tour="one"></div></textarea></annotation-xml></math>"#,
        r#"<math><mtext><textarea/><div data-tour="one"></div></textarea></mtext></math>"#,
        r#"<svg><g><div><textarea/><span data-tour="one"></span></textarea></div></g></svg>"#,
    ] {
        repo.file("web/src/Page.html", html);
        let missing = run(&repo, &["sync", "--format", "json"], 1);
        let json: Value = serde_json::from_slice(&missing.stdout).unwrap();
        assert_eq!(json["count"], 1, "{html}: {json}");
        let issue = &json["issues"][0];
        assert_eq!(issue["rule"], "missing-target", "{html}: {json}");
        assert_eq!(issue["file"], "tour.ts");
        assert_eq!(issue["line"], 1);
    }
    for html in [
        r#"<svg><title/></svg><div data-tour="one"></div>"#,
        r#"<svg><foreignObject><div></div></foreignObject><title/></svg><div data-tour="one"></div>"#,
        r#"<math><annotation-xml><svg><title/></svg></annotation-xml></math><div data-tour="one"></div>"#,
        r#"<svg><foreignObject><svg><title/></svg><div data-tour="one"></div></foreignObject></svg>"#,
    ] {
        repo.file("web/src/Page.html", html);
        run(&repo, &["check"], 0);
    }
}

#[test]
fn cdata_is_skipped_when_the_current_element_is_foreign() {
    let repo = Repo::new("onboarding-html-foreign-cdata");
    repo.file(
        ".repokit.toml",
        &CONFIG.replace("web/tours/**/*.ts", "tour.ts"),
    );
    repo.file("tour.ts", r#"export const step = '[data-tour="one"]';"#);
    for html in [
        r#"<svg><script><![CDATA[const text = '<!--<script>';]]></script></svg><div data-tour="one"></div>"#,
        r#"<svg><script><![CDATA[const text = '</script><div data-tour="fake">';]]></script></svg><div data-tour="one"></div>"#,
        r#"<svg><foreignObject><div><![CDATA[x > <span data-tour="one"></span>]]></div></foreignObject></svg>"#,
    ] {
        repo.file("web/src/Page.html", html);
        run(&repo, &["sync"], 0);
    }
    for html in [
        r#"<svg><![CDATA[x > <div data-tour="one"></div>]]></svg>"#,
        r#"<math><![CDATA[x > <div data-tour="one"></div>]]></math>"#,
        r#"<svg><foreignObject><![CDATA[x > <div data-tour="one"></div>]]></foreignObject></svg>"#,
        r#"<svg><![CDATA[x > <div data-tour="one"></div>"#,
        r#"<script>const text = '<!--<script></script><div data-tour="one"></div>-->';</script>"#,
    ] {
        repo.file("web/src/Page.html", html);
        let missing = run(&repo, &["check", "--format", "json"], 1);
        let json: Value = serde_json::from_slice(&missing.stdout).unwrap();
        assert_eq!(json["count"], 1, "{html}: {json}");
        assert_eq!(
            json["issues"][0]["rule"], "missing-target",
            "{html}: {json}"
        );
        assert_eq!(json["issues"][0]["file"], "tour.ts");
        assert_eq!(json["issues"][0]["line"], 1);
    }
}
