use crate::config::Config;
use crate::deps::DepGraph;
use crate::indexer::RepoIndex;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub fn run_audit(
    root: &Path,
    cfg: &Config,
    index: &RepoIndex,
    deps: &DepGraph,
) -> Result<(), String> {
    let mut ok_count = 0usize;
    let mut todo_count = 0usize;

    let mut check = |passed: bool, label: &str, hint: &str| {
        if passed {
            ok_count += 1;
            println!("  [OK]   {label}");
        } else {
            todo_count += 1;
            println!("  [TODO] {label} -> {hint}");
        }
    };

    // 1. Root docs & symlinks
    let agents_path = root.join("AGENTS.md");
    let agents_exists = agents_path.is_file();
    check(
        agents_exists,
        "AGENTS.md present in repo root",
        "create a concise AGENTS.md (<=80 lines) or run `repokit init`",
    );

    let claude_path = root.join("CLAUDE.md");
    let claude_ok = claude_path.exists()
        || fs::symlink_metadata(&claude_path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
    check(
        claude_ok,
        "CLAUDE.md symlink/file present",
        "run `ln -s AGENTS.md CLAUDE.md` so Claude Code and Codex share one file",
    );

    let readme_exists = root.join("README.md").is_file();
    check(
        readme_exists,
        "README.md present",
        "add README.md with setup and verification commands",
    );

    let codemap_path = root.join(&cfg.codemap.output);
    check(
        codemap_path.is_file(),
        &format!("{} generated", cfg.codemap.output),
        "run `repokit sync`",
    );

    if agents_exists {
        let content = fs::read_to_string(&agents_path).unwrap_or_default();
        let refs_codemap = content.contains(&cfg.codemap.output);
        check(
            refs_codemap,
            &format!("AGENTS.md links to {}", cfg.codemap.output),
            &format!(
                "add a pointer to `{}` at the top of AGENTS.md",
                cfg.codemap.output
            ),
        );
        let lines = content.lines().count();
        let limit = cfg.doc_lint.max_agents_lines.unwrap_or(80);
        check(
            lines <= limit,
            &format!("AGENTS.md within line budget ({lines}/{limit})"),
            "trim AGENTS.md and move deep details to domain AGENTS.md or ADRs",
        );
    }

    // 2. Domain AGENTS.md coverage for large areas (>= 10 source files)
    let mut top_area_files: BTreeMap<String, usize> = BTreeMap::new();
    for module in index.modules.values() {
        let parts: Vec<&str> = module.dir.split('/').collect();
        let area = match parts.as_slice() {
            [a, b, ..]
                if matches!(*a, "internal" | "apps" | "services" | "crates" | "packages") =>
            {
                format!("{a}/{b}")
            }
            [a, ..] => (*a).to_string(),
            _ => continue,
        };
        *top_area_files.entry(area).or_insert(0) += module.file_count;
    }
    let mut missing_domain_agents = Vec::new();
    for (area, count) in &top_area_files {
        if *count >= 10 && !root.join(area).join("AGENTS.md").is_file() {
            missing_domain_agents.push(format!("{area} ({count} files)"));
        }
    }
    check(
        missing_domain_agents.is_empty(),
        "Large domains (>=10 files) have local AGENTS.md",
        &format!(
            "consider adding domain AGENTS.md in: {}",
            missing_domain_agents.join(", ")
        ),
    );

    // 3. Agent Stop hooks & CI integration
    let has_agy_hook = fs::read_to_string(root.join(".agents/hooks.json"))
        .map(|s| s.contains("repokit"))
        .unwrap_or(false);
    let has_claude_hook = fs::read_to_string(root.join(".claude/settings.json"))
        .map(|s| s.contains("repokit"))
        .unwrap_or(false);
    let has_codex_hook = fs::read_to_string(root.join(".codex/hooks.json"))
        .map(|s| s.contains("repokit"))
        .unwrap_or(false);
    check(
        has_agy_hook || has_claude_hook || has_codex_hook,
        "Agent Stop hook wired (.agents/hooks.json, .claude/settings.json, or .codex/hooks.json)",
        "add Stop hooks running `repokit hook-stop` (or run `repokit init`)",
    );

    let has_ci_repokit = ci_mentions_repokit(root);
    check(
        has_ci_repokit,
        "CI runs repokit check",
        "add a `./scripts/repokit check` step to GitHub Actions / GitLab CI",
    );

    // 4. Architecture & god-file guards
    check(
        !cfg.arch_lint.rules.is_empty(),
        &format!(
            "arch_lint boundary rules configured ({})",
            cfg.arch_lint.rules.len()
        ),
        "add [[arch_lint.rules]] in .repokit.toml to enforce module/UI boundaries",
    );
    check(
        cfg.arch_lint
            .file_size
            .as_ref()
            .is_some_and(|f| f.max_lines > 0),
        "God-file size budget configured ([arch_lint.file_size])",
        "set `max_lines = 600` (with optional `allow_max` ratchet) in .repokit.toml",
    );

    // 5. Non-blocking orphan module check (modules with 0 incoming imports, excluding entrypoints)
    let mut orphan_modules = Vec::new();
    for dir in index.modules.keys() {
        let is_entrypoint = dir == "."
            || dir.starts_with("cmd/")
            || dir == "cmd"
            || dir == "web/src"
            || dir == "src"
            || dir.ends_with("/src")
            || dir.ends_with("/routes")
            || dir.ends_with("/pages")
            || dir.ends_with("/app");
        if is_entrypoint {
            continue;
        }
        let has_incoming = deps.reverse_deps.get(dir).is_some_and(|s| !s.is_empty());
        if !has_incoming {
            orphan_modules.push(dir.clone());
        }
    }
    check(
        orphan_modules.is_empty(),
        "No orphan modules (every non-entrypoint module is imported)",
        &format!(
            "review potentially unused modules: {}",
            orphan_modules.join(", ")
        ),
    );

    // 6. Module cycles visibility (informational even if forbid_cycles is off)
    let cycles = deps.find_cycles(&cfg.arch_lint.allow_cycle_modules);
    check(
        cycles.is_empty(),
        "No cyclic module dependencies",
        &format!(
            "found {} cycle(s): {}",
            cycles.len(),
            cycles
                .iter()
                .map(|c| c.join(" -> "))
                .collect::<Vec<_>>()
                .join("; ")
        ),
    );

    println!("\naudit summary: {ok_count} ok, {todo_count} recommendation(s)");
    Ok(())
}

fn ci_mentions_repokit(root: &Path) -> bool {
    let wf_dir = root.join(".github/workflows");
    if let Ok(entries) = fs::read_dir(&wf_dir) {
        for e in entries.flatten() {
            if let Ok(txt) = fs::read_to_string(e.path()) {
                if txt.contains("repokit") {
                    return true;
                }
            }
        }
    }
    if let Ok(txt) = fs::read_to_string(root.join(".gitlab-ci.yml")) {
        if txt.contains("repokit") {
            return true;
        }
    }
    false
}
