use std::fmt::Write as _;
use std::fs;
use std::path::Path;

pub fn run_init(root: &Path, force: bool) -> Result<(), String> {
    let project_name = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".to_string());

    let mut include_dirs = Vec::new();
    for candidate in [
        "cmd",
        "internal",
        "pkg",
        "src",
        "crates",
        "services",
        "apps",
        "web/src",
        "frontend/src",
    ] {
        if root.join(candidate).is_dir() {
            include_dirs.push(candidate.to_string());
        }
    }
    if include_dirs.is_empty() {
        include_dirs.push(".".to_string());
    }

    let has_go = root.join("go.mod").is_file();
    let has_rust = root.join("Cargo.toml").is_file();
    let has_py = root.join("pyproject.toml").is_file() || root.join("requirements.txt").is_file();
    let has_web = root.join("web/src").is_dir();

    let openapi = ["web/openapi.json", "openapi.json", "docs/openapi.json"]
        .into_iter()
        .find(|p| root.join(p).is_file());
    let migrations_dir = ["migrations", "db/migrations"]
        .into_iter()
        .find(|p| root.join(p).is_dir());
    let adrs_dir = ["docs/adr", "docs/adrs"]
        .into_iter()
        .find(|p| root.join(p).is_dir());
    let env_file = [".env.example", ".env.sample"]
        .into_iter()
        .find(|p| root.join(p).is_file());
    let package_json = ["web/package.json", "package.json"]
        .into_iter()
        .find(|p| root.join(p).is_file());

    // 1. Write .repokit.toml
    let check_destination = |file: &str| {
        crate::atomicfile::project_path(root, Path::new(file))
            .map_err(|err| format!("failed to write {file}: {err}"))
    };
    let write = |file: &str, content: &str| {
        crate::atomicfile::write_project(
            root,
            Path::new(file),
            content.as_bytes(),
            crate::atomicfile::WriteMode::Unconditional,
        )
        .map_err(|err| format!("failed to write {file}: {err}"))
    };
    for file in [
        ".repokit.toml",
        "AGENTS.md",
        ".agents/hooks.json",
        ".claude/settings.json",
        ".codex/hooks.json",
    ] {
        check_destination(file)?;
    }
    let cfg_path = root.join(".repokit.toml");
    if !cfg_path.exists() || force {
        let mut toml = String::new();
        let _ = writeln!(toml, "[project]");
        let _ = writeln!(toml, "name = {}", toml::Value::String(project_name.clone()));
        let _ = writeln!(toml, "summary = \"TODO: one-line project summary\"\n");

        let _ = writeln!(toml, "[codemap]");
        let _ = writeln!(toml, "output = \"docs/CODEMAP.md\"");
        let _ = writeln!(toml, "max_symbols_per_module = 10");
        let dirs_list = include_dirs
            .iter()
            .map(|d| format!("\"{d}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(toml, "include_dirs = [{dirs_list}]");
        let _ = writeln!(
            toml,
            "exclude_patterns = [\"_test.go\", \".test.ts\", \".test.tsx\", \"_test.py\", \"__tests__\", \"testdata\", \"schema.d.ts\", \"fonts\"]"
        );
        if let Some(v) = openapi {
            let _ = writeln!(toml, "openapi = \"{v}\"");
        }
        if let Some(v) = migrations_dir {
            let _ = writeln!(toml, "migrations_dir = \"{v}\"");
        }
        if let Some(v) = adrs_dir {
            let _ = writeln!(toml, "adrs_dir = \"{v}\"");
        }
        if let Some(v) = env_file {
            let _ = writeln!(toml, "env_file = \"{v}\"");
        }
        if let Some(v) = package_json {
            let _ = writeln!(toml, "package_json = \"{v}\"");
        }
        let _ = writeln!(toml, "show_module_deps = true\n");

        if has_web {
            let _ = writeln!(toml, "[frontend]");
            if root.join("web/src/main.tsx").is_file() {
                let _ = writeln!(toml, "routes_file = \"web/src/main.tsx\"");
            }
            if root.join("web/src/components/ui.tsx").is_file() {
                let _ = writeln!(toml, "primitives_files = [\"web/src/components/ui.tsx\"]");
            }
            if root.join("web/src/theme.css").is_file() {
                let _ = writeln!(toml, "token_files = [\"web/src/theme.css\"]");
            }
            let _ = writeln!(
                toml,
                "api_scan_dirs = [\"web/src/api\", \"web/src/routes\", \"web/src/components\"]\n"
            );
        }

        let _ = writeln!(toml, "[doc_lint]");
        let mut docs = vec!["AGENTS.md", "README.md"];
        for (dir, pattern) in [
            ("docs", "docs/**/*.md"),
            ("internal", "internal/*/AGENTS.md"),
            ("web", "web/AGENTS.md"),
            ("src", "src/**/AGENTS.md"),
            ("crates", "crates/**/AGENTS.md"),
            ("apps", "apps/**/AGENTS.md"),
            ("services", "services/**/AGENTS.md"),
        ] {
            if root.join(dir).is_dir() {
                docs.push(pattern);
            }
        }
        let _ = writeln!(
            toml,
            "include = {}",
            toml::Value::Array(
                docs.into_iter()
                    .map(|doc| toml::Value::String(doc.into()))
                    .collect()
            )
        );
        let _ = writeln!(toml, "forbid_line_refs = true");
        let _ = writeln!(toml, "check_relative_links = true");
        let _ = writeln!(toml, "check_anchors = true");
        let _ = writeln!(toml, "check_backtick_paths = true");
        let _ = writeln!(toml, "max_agents_lines = 80");
        let _ = writeln!(toml, "max_domain_agents_lines = 45\n");

        toml.push_str(
            r#"[arch_lint]
forbid_cycles = true

[arch_lint.file_size]
max_lines = 600
strict_ratchet = true

[arch_lint.comments]
max_block_lines = 10
forbid_banners = true
check_doc_refs = true
forbid_commented_code = true

[arch_lint.duplicates]
min_lines = 18
similarity = 0.85

[arch_lint.test_hygiene]
forbid_fixed_sleep = true

[arch_lint.security]
forbid_secrets = true
forbid_insecure_tls = true
forbid_sql_concat = true
forbid_hardcoded_dsn = true
"#,
        );
        if has_go {
            toml.push_str("forbid_sql_without_ctx = true\n");
        }
        if migrations_dir.is_some() {
            toml.push_str(
                r#"
[arch_lint.sql_safety]
forbid_drop_table = true
forbid_drop_column = true
forbid_truncate = true
forbid_not_null_without_default = true
forbid_index_without_concurrently = true
"#,
            );
        }
        if env_file.is_some() {
            toml.push_str("\n[arch_lint.env_sync]\n");
        }
        if let Some(manifest) = package_json {
            let path = root.join(manifest);
            let content = fs::read_to_string(&path)
                .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
            if content.contains(r#""@tanstack/react-query""#) {
                let scan_dirs = toml::Value::Array(
                    include_dirs
                        .iter()
                        .cloned()
                        .map(toml::Value::String)
                        .collect(),
                );
                let _ = writeln!(toml, "\n[arch_lint.query_keys]\nscan_dirs = {scan_dirs}");
            }
        }
        toml.push('\n');

        if has_web {
            let _ = writeln!(toml, "[[arch_lint.rules]]");
            let _ = writeln!(toml, "name = \"ui-components-no-routes\"");
            let _ = writeln!(toml, "from = [\"web/src/components/**\"]");
            let _ = writeln!(toml, "forbid_imports = [\"web/src/routes\"]");
            let _ = writeln!(
                toml,
                "reason = \"shared UI components must not depend on route pages\"\n"
            );
        }

        if has_go {
            let _ = writeln!(
                toml,
                "[[doctor.tools]]\nname = \"go\"\nrequired = true\nversion_args = [\"version\"]\n"
            );
        }
        if has_rust {
            let _ = writeln!(toml, "[[doctor.tools]]\nname = \"cargo\"\nrequired = true\nversion_args = [\"--version\"]\n");
        }
        if has_py {
            let _ = writeln!(toml, "[[doctor.tools]]\nname = \"python3\"\nrequired = true\nversion_args = [\"--version\"]\n");
        }

        write(".repokit.toml", &toml)?;
        println!("init: created .repokit.toml");
    } else {
        println!("init: .repokit.toml already exists (skipped)");
    }

    // 2. Write AGENTS.md skeleton if missing
    let agents_path = root.join("AGENTS.md");
    if !agents_path.exists() {
        let readme = if root.join("README.md").is_file() {
            "- Setup and commands: [README.md](README.md).\n"
        } else {
            ""
        };
        let skeleton = format!(
            "# {project_name} — Agent Guide\n\n## Start Here\n\n- Start with [docs/CODEMAP.md](docs/CODEMAP.md) for modules, dependencies, routes, DB tables, and ADRs.\n{readme}\n## Core Invariants\n\n- Avoid code duplication: check [docs/CODEMAP.md](docs/CODEMAP.md) and reuse existing helpers, UI primitives, and tokens before creating new ones.\n- Keep files focused (enforced by `[arch_lint.file_size]` in `.repokit.toml`).\n\n## Verification\n\n- Before committing: run `./scripts/repokit sync` (updates `docs/CODEMAP.md` and verifies `doc-lint` + `arch-lint`).\n"
        );
        write("AGENTS.md", &skeleton)?;
        println!("init: created AGENTS.md");
    }

    // 3. Symlink CLAUDE.md -> AGENTS.md on Unix if missing
    #[cfg(unix)]
    {
        let claude_path = root.join("CLAUDE.md");
        if !claude_path.exists() && fs::symlink_metadata(&claude_path).is_err() {
            std::os::unix::fs::symlink("AGENTS.md", check_destination("CLAUDE.md")?)
                .map_err(|err| format!("failed to create CLAUDE.md: {err}"))?;
            crate::gitignore::GitIgnore::invalidate(root);
            println!("init: created CLAUDE.md -> AGENTS.md");
        }
    }

    // 4. Create agent Stop hooks if missing (Antigravity, Claude Code, Codex)
    let agy_hooks = root.join(".agents/hooks.json");
    if !agy_hooks.exists() {
        write(".agents/hooks.json",
            "{\n  \"repokit\": {\n    \"Stop\": [\n      {\n        \"type\": \"command\",\n        \"command\": \"../scripts/repokit hook-stop --format agy --sync\",\n        \"timeout\": 15\n      }\n    ]\n  }\n}\n",
        )?;
        println!("init: created .agents/hooks.json");
    }
    let claude_settings = root.join(".claude/settings.json");
    if !claude_settings.exists() {
        write(".claude/settings.json",
            "{\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"./scripts/repokit hook-stop --format claude --sync\"\n          }\n        ]\n      }\n    ]\n  }\n}\n",
        )?;
        println!("init: created .claude/settings.json");
    }
    let codex_hooks = root.join(".codex/hooks.json");
    if !codex_hooks.exists() {
        write(".codex/hooks.json",
            "{\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"./scripts/repokit hook-stop --format codex --sync\",\n            \"timeout\": 15,\n            \"statusMessage\": \"Checking CODEMAP, docs, and architecture rules\"\n          }\n        ]\n      }\n    ]\n  }\n}\n",
        )?;
        println!("init: created .codex/hooks.json");
    }

    if !root.join("scripts/repokit").is_file() {
        println!("init: Stop hooks require scripts/repokit (see repository setup instructions)");
    }
    Ok(())
}
