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

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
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
            .unwrap();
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
        Command::new(env!("CARGO_BIN_EXE_repokit"))
            .args(args)
            .current_dir(&self.0)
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
    assert_eq!(fs::read_to_string(repo.0.join("ours")).unwrap(), generated);
    repo.file(
        "src/mod/mod.rs",
        "<<<<<<< ours\npub fn ours() {}\n=======\npub fn theirs() {}\n>>>>>>> branch\n",
    );
    assert!(!repo
        .repokit(&["merge-codemap", "base", "ours", "theirs"])
        .status
        .success());
    assert_eq!(fs::read_to_string(repo.0.join("ours")).unwrap(), generated);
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
