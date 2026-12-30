use super::Repo;
use serde_json::Value;

const CONFIG: &str = r#"
[project]
name = "tours"
[codemap]
include_dirs = ["web/src"]
[onboarding_tours]
enabled = true
config_paths = ["web/tour.ts"]
source_roots = ["web/src"]
prop_names = ["tour"]
"#;

fn report(repo: &Repo, command: &str, code: i32) -> Value {
    let output = repo.repokit(&[command, "--format", "json"]);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{command}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn helpers_resolve_static_arguments_and_preserve_explicit_selectors() {
    let repo = Repo::new("onboarding-helpers");
    repo.file(
        ".repokit.toml",
        &format!(
            r#"{CONFIG}
message_paths = ["web/copy.ts"]
[[onboarding_tours.helpers]]
name = "step"
[[onboarding_tours.helpers]]
name = "destination"
arg = 1
suffix = "-heading"
[[onboarding_tours.helpers]]
name = "tabStep"
prefix = "tab-"
[[onboarding_tours.helpers]]
name = "tour"
arg = 0
variadic_from = 2
[[onboarding_tours.helpers]]
name = "hybrid"
prefix = "prefix-"
suffix = "-suffix"
skip_when_explicit_selector = false
"#
        ),
    );
    repo.file(
        "web/tour.ts",
        r#"
function step(id: string) { return { id }; }
export const steps = [
  step("welcome", () => ({ a: ["a,b"], b: ready ? call(1, 2) : null })),
  step("with,comma"),
  step("se\x74tings"),
  destination({ choices: ["ignore"], callback: (a, b) => [a,b] }, ready ? "ignore-a" : "ignore-b"),
  destination(ready ? ["other"] : choose(1, 2), "docs"),
  tabStep("profile"),
  tour("section", enabled, "first", ["ignore-array"], ready ? "ignore-a" : "ignore-b", id, "last"),
  step("discard-direct", 'before [data-tour="explicit"] after'),
  step("discard-options", { selected: ready ? '[data-tour="advanced"]' : undefined }),
  step("discard-template", `[data-tour="template-explicit"] ${scope}`),
  step("outer", step("discard-inner", '[data-tour="inner-explicit"]')),
  hybrid("both", '[data-tour="hybrid-explicit"]'),
  forms.step("method"), stepMore("other-name"), step(variable), step(""), step(),
];
"#,
    );
    repo.file("web/copy.ts", r#"step("message-only", "copy");"#);
    repo.file(
        "web/src/Page.tsx",
        r#"
export const Page = <main data-tour="welcome">
    <i data-tour="with,comma" />
    <i data-tour="settings" />
    <i data-tour="docs-heading" />
    <i data-tour="tab-profile" />
    <i data-tour="first" />
    <i data-tour="last" />
    <i data-tour="explicit" />
    <i data-tour="advanced" />
    <i data-tour="template-explicit" />
    <i data-tour="outer" />
    <i data-tour="inner-explicit" />
    <i data-tour="prefix-both-suffix" />
    <i data-tour="hybrid-explicit" />
</main>;
"#,
    );
    let json = report(&repo, "sync", 0);
    assert_eq!(json["count"], 0, "{json}");
    let output = repo.repokit(&["check"]);
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout)
        .unwrap()
        .contains("onboarding-tours: 14 target(s) ok ✓"));
}

#[test]
fn missing_helper_target_reports_the_selected_argument_line() {
    let repo = Repo::new("helper-argument-line");
    repo.file(
        ".repokit.toml",
        &format!("{CONFIG}[[onboarding_tours.helpers]]\nname = 'step'\narg = 1\n"),
    );
    repo.file(
        "web/tour.ts",
        "step(\n  choice ? ['a', 'b'] : call('x,y', 2),\n  'missing'\n);\n",
    );
    repo.file("web/src/Page.tsx", "export const Page = <main />;");
    let json = report(&repo, "sync", 1);
    assert_eq!(json["count"], 1, "{json}");
    assert_eq!(json["issues"][0]["rule"], "missing-target");
    assert_eq!(json["issues"][0]["file"], "web/tour.ts");
    assert_eq!(json["issues"][0]["line"], 3);
    assert!(json["issues"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("`missing`"));
}

#[test]
fn jsx_conditionals_extract_result_strings_for_attributes_and_props() {
    let repo = Repo::new("jsx-conditional-targets");
    repo.file(".repokit.toml", CONFIG);
    repo.file(
        "web/tour.ts",
        r#"
export const tour = [
    '[data-tour="search"]', '[data-tour="yes"]', '[data-tour="no"]', '[data-tour="panel"]',
    '[data-tour="heading"]', '[data-tour="row-123"]', '[data-tour="visible"]',
];
"#,
    );
    repo.file(
        "web/src/Page.tsx",
        r#"
export const Page = <>
    <main data-tour={mobile ? undefined : "search"} />
    <aside data-tour={check("condition-only") ? "yes" : "no"} />
    <aside data-tour={enabled && "panel"} />
    <PageHeading tour={mobile ? null : "heading"} />
    <Row tour={enabled ? `row-${id}` : false} />
    <PageHeading tour={canSee && (mobile ? true : "visible")} />
    <aside data-tour={enabled && false} />
</>;
"#,
    );
    let json = report(&repo, "sync", 0);
    assert_eq!(json["count"], 0, "{json}");
}

#[test]
fn allow_missing_only_exempts_matching_target_ids() {
    let repo = Repo::new("allow-missing-targets");
    repo.file(".repokit.toml", &format!("{CONFIG}allow_missing = ['external', 'fallback', 'unused']\n[[onboarding_tours.helpers]]\nname = 'step'\n"));
    repo.file(
        "web/tour.ts",
        r#"
export const tour = [
    '[data-tour="external"]', '[data-tour="external-extra"]',
    step("fallback", { selector: ".widget" }),
];
"#,
    );
    repo.file(
        "web/src/Page.tsx",
        r#"export const Page = <main data-tour="unused" />;"#,
    );
    let json = report(&repo, "sync", 1);
    let issues = json["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2, "{json}");
    for (rule, id) in [
        ("missing-target", "external-extra"),
        ("unused-target", "unused"),
    ] {
        assert!(
            issues.iter().any(|issue| issue["rule"] == rule
                && issue["detail"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("`{id}`"))),
            "{json}"
        );
    }
}

#[test]
fn mathml_integration_points_decode_encoding_references() {
    let repo = Repo::new("annotation-encoded-integration");
    repo.file(".repokit.toml", CONFIG);
    repo.file("web/tour.ts", r#"export const step = '[data-tour="one"]';"#);
    for encoding in [
        "text&#47;html",
        "text&#x2F;html",
        "application/xhtml&#43;xml",
    ] {
        repo.file(
            "web/src/page.html",
            &format!(r#"<math><annotation-xml encoding="{encoding}"><script>const text = '<div data-tour="one"></div>';</script></annotation-xml></math>"#),
        );
        let json = report(&repo, "sync", 1);
        assert_eq!(json["count"], 1, "{encoding}: {json}");
        let issue = &json["issues"][0];
        assert_eq!(issue["rule"], "missing-target");
        assert_eq!(issue["file"], "web/tour.ts");
        assert_eq!(issue["line"], 1);
    }
}
