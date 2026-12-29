use super::Repo;
use serde_json::{json, Value};
use std::fs;
use std::process::Output;

const PROJECT: &str = "[project]\nname = 'demo'\n[codemap]\ninclude_dirs = ['src']\n";
const WARN_RULE: &str = r#"
[[arch_lint.rules]]
name = "advisory"
from = ["src/**"]
forbid_pattern = "TODO"
severity = "warn"
"#;
const ERROR_RULE: &str = r#"
[[arch_lint.rules]]
name = "blocking"
from = ["src/**"]
forbid_pattern = "TODO"
"#;
const NOTES: &str = "src/release-notes.json";

fn output_text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn run(repo: &Repo, args: &[&str], success: bool) -> Output {
    let output = repo.repokit(args);
    assert_eq!(
        output.status.success(),
        success,
        "{args:?}\n{}",
        output_text(&output)
    );
    output
}

fn report(repo: &Repo, args: &[&str], success: bool) -> Value {
    let args: Vec<_> = args.iter().copied().chain(["--format", "json"]).collect();
    serde_json::from_slice(&run(repo, &args, success).stdout).unwrap()
}

fn note(id: &str, ru: Value, en: Value) -> Value {
    json!({"id": id, "date": "2024-02-29", "version": null, "ru": ru, "en": en})
}

fn write_notes(repo: &Repo, path: &str, entries: &[Value]) {
    repo.file(path, &serde_json::to_string(entries).unwrap());
}

#[test]
fn advisory_rules_are_nonblocking_in_every_report_and_hook() {
    let repo = Repo::new("v055-formats");
    repo.file(".repokit.toml", &format!("{PROJECT}{WARN_RULE}"));
    repo.file("src/main.ts", "export const example = 'TODO';\n");
    for args in [
        &["sync"][..],
        &["check"],
        &["check", "--fix"],
        &["arch-lint"],
        &["hook-pre-commit", "--sync"],
        &["hook-stop", "--format", "codex"],
        &["hook-stop", "--format", "claude"],
        &["hook-stop", "--format", "agy"],
    ] {
        let output = run(&repo, args, true);
        let text = output_text(&output);
        assert!(
            text.contains("  [warn][arch:advisory] src/main.ts:1:"),
            "{text}"
        );
        assert!(!text.contains("\"block\""), "{text}");
    }

    let json = report(&repo, &["check"], true);
    assert_eq!(json["ok"], true);
    assert_eq!(json["count"], 1);
    assert_eq!(json["warnings"], 1);
    assert_eq!(json["issues"][0]["severity"], "warn");

    let github = run(&repo, &["arch-lint", "--format", "github"], true);
    assert!(String::from_utf8_lossy(&github.stdout)
        .starts_with("::warning file=src/main.ts,line=1,title=arch%3Aadvisory::"));
    let gitlab = run(&repo, &["arch-lint", "--format", "gitlab"], true);
    let quality: Value = serde_json::from_slice(&gitlab.stdout).unwrap();
    assert_eq!(quality[0]["severity"], "minor");

    let out = run(&repo, &["arch-lint", "--report-out", "report.txt"], true);
    assert!(output_text(&out).contains("0 error(s); 1 warning(s); report written"));
    assert!(fs::read_to_string(repo.0.join("report.txt"))
        .unwrap()
        .contains("[warn][arch:advisory]"));
}

#[test]
fn default_error_blocks_and_preserves_warning_in_reports() {
    let repo = Repo::new("v055-mixed");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}{WARN_RULE}{ERROR_RULE}"),
    );
    repo.file("src/main.ts", "export const example = 'TODO';\n");

    let text = output_text(&run(&repo, &["arch-lint"], false));
    assert!(text.contains("  [arch:blocking] src/main.ts:1:"), "{text}");
    assert!(text.contains("  [warn][arch:advisory]"), "{text}");
    assert!(text.contains("1 violation(s); 1 warning(s)"), "{text}");
    let json = report(&repo, &["arch-lint"], false);
    assert_eq!(json["ok"], false);
    assert_eq!(json["count"], 2);
    assert_eq!(json["warnings"], 1);
    assert_eq!(json["issues"][1]["severity"], "error");

    let github = output_text(&run(&repo, &["arch-lint", "--format", "github"], false));
    assert!(
        github.contains("::error file=") && github.contains("::warning file="),
        "{github}"
    );
    let gitlab = run(&repo, &["arch-lint", "--format", "gitlab"], false);
    let quality: Value = serde_json::from_slice(&gitlab.stdout).unwrap();
    assert_eq!(quality[0]["severity"], "minor");
    assert_eq!(quality[1]["severity"], "major");
}

#[test]
fn release_notes_are_opt_in_and_missing_behavior_is_independent() {
    let repo = Repo::new("v055-opt-in");
    for config in [
        PROJECT.to_owned(),
        format!("{PROJECT}[release_notes]\nenabled = false\n"),
    ] {
        repo.file(".repokit.toml", &config);
        repo.file(NOTES, "malformed JSON");
        assert!(!output_text(&run(&repo, &["sync"], true)).contains("release-notes"));
        assert!(!output_text(&run(&repo, &["audit"], true)).contains("release-notes"));
        assert_eq!(report(&repo, &["check"], true)["issues"], json!([]));
    }
    fs::remove_file(repo.0.join(NOTES)).unwrap();

    let options = [
        ("", true, "warn"),
        (
            "severity = 'error'\nmissing_behavior = 'warn'",
            true,
            "warn",
        ),
        (
            "severity = 'warn'\nmissing_behavior = 'error'",
            false,
            "error",
        ),
    ];
    for (options, success, severity) in options {
        repo.file(
            ".repokit.toml",
            &format!("{PROJECT}[release_notes]\n{options}\n"),
        );
        let json = report(&repo, &["check"], success);
        assert_eq!(json["count"], 1);
        assert_eq!(json["warnings"], usize::from(success));
        let issue = &json["issues"][0];
        assert_eq!(issue["source"], "release-notes");
        assert_eq!(issue["rule"], "missing-file");
        assert_eq!(issue["severity"], severity);
        assert!(issue["detail"]
            .as_str()
            .unwrap()
            .contains("enabled = false"));
    }
}

#[test]
fn release_notes_validate_strings_arrays_and_schema_severity() {
    let repo = Repo::new("v055-schema");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[release_notes]\nrequire_on_change = false\n"),
    );
    let entry = note("one", json!("Новая команда"), json!("New command"));
    let list = note(
        "two",
        json!(["Первая", "Вторая"]),
        json!(["First", "Second"]),
    );
    write_notes(&repo, NOTES, &[entry.clone(), list.clone()]);
    assert_eq!(report(&repo, &["sync"], true)["count"], 0);

    for (field, value, diagnostic) in [
        ("id", json!("A--b"), "kebab-case"),
        ("date", json!("1900-02-29"), "valid calendar date"),
        ("version", json!(" \t"), "non-empty string"),
        ("version", json!(3), "non-empty string"),
        ("ru", Value::Null, "non-empty string"),
        ("ru", json!("  "), "non-empty string"),
        ("ru", json!([]), "non-empty string"),
        ("ru", json!(["value", " "]), "non-empty string"),
        ("ru", json!(["value", 3]), "non-empty string"),
        ("ru", json!(["value"]), "all be strings or all arrays"),
        ("ru", json!(" New command "), "different text"),
    ] {
        let mut bad = entry.clone();
        bad[field] = value;
        write_notes(&repo, NOTES, &[bad]);
        let json = report(&repo, &["check"], false);
        assert_eq!(json["issues"][0]["rule"], "invalid-schema");
        assert!(
            json["issues"][0]["detail"]
                .as_str()
                .unwrap()
                .contains(diagnostic),
            "{json}"
        );
    }

    for (entries, diagnostic) in [
        (vec![entry.clone(), entry.clone()], "duplicate id"),
        (
            vec![note("unequal", json!(["Один"]), list["en"].clone())],
            "same length",
        ),
        (
            vec![note(
                "identical",
                json!(["First ", "Second"]),
                list["en"].clone(),
            )],
            "different text",
        ),
        (vec![json!(7)], "expected an object"),
    ] {
        write_notes(&repo, NOTES, &entries);
        let json = report(&repo, &["check"], false);
        assert!(
            json["issues"][0]["detail"]
                .as_str()
                .unwrap()
                .contains(diagnostic),
            "{json}"
        );
    }

    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[release_notes]\nseverity = 'warn'\n"),
    );
    for body in ["{}", "[\ninvalid]"] {
        repo.file(NOTES, body);
        let json = report(&repo, &["check", "--fix"], true);
        assert_eq!(
            json["issues"][0]["line"],
            if body.starts_with('[') { 2 } else { 1 }
        );
        assert_eq!(json["warnings"], 1);
        let hook = run(&repo, &["hook-stop", "--format", "agy"], true);
        assert_eq!(
            serde_json::from_slice::<Value>(&hook.stdout).unwrap(),
            json!({})
        );
        assert!(output_text(&hook).contains("[warn][release-notes:invalid-schema]"));
        let hook = run(&repo, &["hook-pre-commit", "--sync"], true);
        assert!(output_text(&hook).contains("[warn][release-notes:invalid-schema]"));
    }
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[release_notes]\nseverity = 'error'\n"),
    );
    let hook = run(&repo, &["hook-stop", "--format", "codex"], true);
    let decision: Value = serde_json::from_slice(&hook.stdout).unwrap();
    assert_eq!(decision["decision"], "block");
    assert!(decision["reason"]
        .as_str()
        .unwrap()
        .contains("[release-notes:invalid-schema]"));
}

#[test]
fn release_notes_require_new_id_and_content_for_worktree_and_base_changes() {
    let repo = Repo::new("v055-changes");
    let path = "-notes [test].json";
    let config = format!(
        "{PROJECT}[release_notes]\npath = './{path}'\nignore_paths = ['docs/internal/**']\n"
    );
    repo.file(".repokit.toml", &config);
    let original = note("original", json!("Запись"), json!("Entry"));
    write_notes(&repo, path, std::slice::from_ref(&original));
    run(&repo, &["sync"], true);
    let base = repo.commit();
    assert_eq!(report(&repo, &["check"], true)["count"], 0);

    repo.file("docs/internal/readme.md", "# ignored\n");
    let mut renamed = original.clone();
    renamed["id"] = json!("renamed");
    renamed["en"] = json!(" Entry ");
    write_notes(&repo, path, &[original.clone(), renamed.clone()]);
    assert_eq!(report(&repo, &["sync"], true)["count"], 0);

    repo.file("src/main.ts", "export const version = 1;\n");
    let json = report(&repo, &["check", "--fix"], false);
    assert_eq!(json["issues"][0]["rule"], "missing-entry");
    let mut edited = original.clone();
    edited["en"] = json!("Edited entry");
    write_notes(&repo, path, &[edited, renamed]);
    assert_eq!(
        report(&repo, &["check"], false)["issues"][0]["rule"],
        "missing-entry"
    );

    repo.commit();
    assert_eq!(report(&repo, &["check"], true)["count"], 0);
    assert_eq!(
        report(&repo, &["check", "--base", &base], false)["issues"][0]["rule"],
        "missing-entry"
    );
    let absolute = repo.0.canonicalize().unwrap().join(path);
    repo.file(
        ".repokit.toml",
        &format!(
            "{PROJECT}[release_notes]\npath = {:?}\n",
            absolute.to_str().unwrap()
        ),
    );
    assert_eq!(
        report(&repo, &["check", "--base", &base], false)["issues"][0]["rule"],
        "missing-entry"
    );
    let new = note("new", json!("Новая запись"), json!("New entry"));
    write_notes(&repo, path, &[original, new]);
    assert_eq!(report(&repo, &["check", "--base", &base], true)["count"], 0);
    assert!(output_text(&run(&repo, &["check", "--base=--help"], false))
        .contains("cannot resolve base ref"));
}

#[test]
fn release_notes_handle_absent_and_invalid_baselines() {
    let repo = Repo::new("v055-baselines");
    repo.file(".repokit.toml", &format!("{PROJECT}[release_notes]\n"));
    run(&repo, &["sync"], true);
    let absent = repo.commit();
    repo.file("src/main.ts", "export const feature = 1;\n");
    repo.file(NOTES, "[invalid]");
    let invalid = repo.commit();
    let first = note("first", json!("Первая запись"), json!("First entry"));
    write_notes(&repo, NOTES, &[first]);
    assert_eq!(
        report(&repo, &["sync", "--base", &absent], true)["count"],
        0
    );
    repo.file("src/main.ts", "export const feature = 2;\n");
    let json = report(&repo, &["sync", "--base", &invalid], false);
    assert_eq!(json["issues"][0]["rule"], "invalid-baseline");

    fs::remove_dir_all(repo.0.join(".git")).unwrap();
    assert_eq!(report(&repo, &["check"], true)["count"], 0);
}

#[test]
fn release_notes_propagate_git_failures_but_allow_a_directory_without_git() {
    let repo = Repo::new("v055-git-discovery");
    repo.file(".repokit.toml", &format!("{PROJECT}[release_notes]\n"));
    let entry = note(
        "original",
        json!("Исходная запись"),
        json!("Original entry"),
    );
    write_notes(&repo, NOTES, &[entry]);
    repo.file("src/main.ts", "export const example = 1;\n");
    run(&repo, &["codemap"], true);
    repo.commit();
    repo.file("src/main.ts", "export const example = 2;\n");
    assert_eq!(
        report(&repo, &["check"], false)["issues"][0]["rule"],
        "missing-entry"
    );

    let without_git = || {
        repo.command(env!("CARGO_BIN_EXE_repokit"))
            .args(["check", "--format", "json"])
            .env("PATH", repo.0.join("empty-bin"))
            .output()
            .unwrap()
    };
    fs::create_dir(repo.0.join("empty-bin")).unwrap();
    let output = without_git();
    assert!(!output.status.success(), "{}", output_text(&output));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot run git"));

    repo.file(".git/config", "[invalid\n");
    let output = run(&repo, &["check", "--format", "json"], false);
    assert!(String::from_utf8_lossy(&output.stderr).contains("bad config"));

    fs::remove_dir_all(repo.0.join(".git")).unwrap();
    assert_eq!(report(&repo, &["check"], true)["count"], 0);
    let output = without_git();
    assert!(output.status.success(), "{}", output_text(&output));
    assert!(output.stderr.is_empty(), "{}", output_text(&output));
}

#[test]
fn release_notes_use_the_tracked_path_on_case_insensitive_volumes() {
    let repo = Repo::new("v055-case-alias");
    repo.file(".repokit.toml", &format!("{PROJECT}[release_notes]\n"));
    let tracked = "src/Release-Notes.json";
    let original = note(
        "original",
        json!("Исходная запись"),
        json!("Original entry"),
    );
    write_notes(&repo, tracked, std::slice::from_ref(&original));
    repo.file("src/main.ts", "export const example = 1;\n");
    run(&repo, &["codemap"], true);
    let base = repo.commit();

    let aliases_tracked_file = repo.0.join(NOTES).is_file();
    write_notes(
        &repo,
        NOTES,
        &[note("original", json!("Правка"), json!("Edited entry"))],
    );
    assert_eq!(report(&repo, &["check"], true)["count"], 0);
    write_notes(&repo, NOTES, std::slice::from_ref(&original));
    repo.file("src/main.ts", "export const example = 2;\n");

    for args in [&["check"][..], &["check", "--base", &base]] {
        let json = report(&repo, args, !aliases_tracked_file);
        if aliases_tracked_file {
            assert_eq!(json["issues"][0]["rule"], "missing-entry");
        } else {
            assert_eq!(json["count"], 0);
        }
    }
}

#[test]
fn release_notes_compare_with_the_named_ref_and_can_warn_on_missing_entries() {
    let repo = Repo::new("v055-diverged");
    repo.file(
        ".repokit.toml",
        &format!("{PROJECT}[release_notes]\nseverity = 'warn'\n"),
    );
    let original = note(
        "original",
        json!("Исходная запись"),
        json!("Original entry"),
    );
    write_notes(&repo, NOTES, std::slice::from_ref(&original));
    run(&repo, &["sync"], true);
    let common = repo.commit();

    repo.git(&["checkout", "-qb", "target"]);
    let used = note("shared", json!("Общая запись"), json!("Shared entry"));
    write_notes(&repo, NOTES, &[original, used]);
    repo.commit();
    repo.git(&["checkout", "-qb", "feature", &common]);
    repo.git(&["checkout", "target", "--", NOTES]);
    repo.file("src/main.ts", "export const feature = 1;\n");
    repo.git(&["add", "src/main.ts"]);
    assert_eq!(report(&repo, &["sync"], true)["count"], 0);
    repo.commit();

    let json = report(&repo, &["check", "--base", "target"], true);
    assert_eq!(json["ok"], true);
    assert_eq!(json["warnings"], 1);
    assert_eq!(json["issues"][0]["rule"], "missing-entry");
}

#[test]
fn release_notes_ignore_generated_map_and_reject_invalid_configuration() {
    let repo = Repo::new("v055-config");
    let config = format!("{PROJECT}[release_notes]\n");
    repo.file(".repokit.toml", &config);
    repo.file(NOTES, "[]");
    // Make the tracked map stale without changing any source files.
    run(&repo, &["codemap"], true);
    let map = fs::read_to_string(repo.0.join("docs/CODEMAP.md")).unwrap();
    repo.file("docs/CODEMAP.md", &(map + "\nextra\n"));
    repo.commit();
    assert_eq!(report(&repo, &["sync"], true)["count"], 0);

    for (setting, diagnostic) in [
        ("ignore_paths = ['[']", "release_notes.ignore_paths"),
        ("severity = 'info'", "unknown variant"),
        ("unknown = true", "unknown field"),
        ("locales = []", "release_notes.locales"),
    ] {
        repo.file(".repokit.toml", &format!("{config}{setting}\n"));
        assert!(output_text(&run(&repo, &["check"], false)).contains(diagnostic));
    }
    repo.file(
        ".repokit.toml",
        &format!("{config}enabled = false\nlocales = []\n"),
    );
    assert_eq!(report(&repo, &["check"], true)["count"], 0);
}
