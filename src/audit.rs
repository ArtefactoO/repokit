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
    let (missing, wrapper) = agent_hooks(root);
    let label = if missing.is_empty() {
        "All 3 agent Stop hooks wired (.agents, .claude, .codex)".into()
    } else {
        format!(
            "Agent Stop hooks incomplete (missing: {})",
            missing.join(", ")
        )
    };
    check(
        missing.is_empty(),
        &label,
        "add Stop hooks running `repokit hook-stop` (or run `repokit init`)",
    );
    if wrapper && !executable_wrapper(root) {
        check(
            false,
            "Agent Stop hooks reference scripts/repokit",
            "install scripts/repokit and make it executable",
        );
    }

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
            || dir == "e2e"
            || dir.starts_with("e2e/")
            || dir == "tests"
            || dir.starts_with("tests/")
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
    let cycles = deps.find_cycles(&cfg.arch_lint)?;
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

    let (unit, integration) = crate::testhygiene::pyramid(root, &cfg.codemap);
    println!("  [INFO] Test pyramid: {unit} unit test file(s), {integration} integration/E2E test file(s)");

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

fn agent_hooks(root: &Path) -> (Vec<&'static str>, bool) {
    use serde_json::Value;

    let mut missing = Vec::new();
    let mut wrapper = false;
    for (agent, path) in [
        (".agents", ".agents/hooks.json"),
        (".claude", ".claude/settings.json"),
        (".codex", ".codex/hooks.json"),
    ] {
        let config: Value = fs::read_to_string(root.join(path))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let stop = if agent == ".agents" {
            &config["repokit"]["Stop"]
        } else {
            &config["hooks"]["Stop"]
        };
        let groups = stop.as_array().into_iter().flatten();
        let entries: Vec<_> = if agent == ".agents" {
            groups.collect()
        } else {
            groups
                .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
                .collect()
        };
        let mut wired = false;
        for entry in entries {
            if entry.get("type").is_some_and(|kind| kind != "command") {
                continue;
            }
            if let Some(command) = entry["command"].as_str() {
                for executable in shell_executables(command) {
                    if Path::new(&executable)
                        .file_name()
                        .is_some_and(|name| name == "repokit")
                    {
                        wired = true;
                        wrapper |=
                            matches!(executable.as_str(), "scripts/repokit" | "./scripts/repokit")
                                || (agent == ".agents" && executable == "../scripts/repokit");
                    }
                }
            }
        }
        if !wired {
            missing.push(agent);
        }
    }
    (missing, wrapper)
}

// Read simple command positions without executing shell code or expanding variables.
fn shell_executables(command: &str) -> Vec<String> {
    fn record(words: &mut Vec<String>, commands: &mut Vec<String>) {
        if let Some(executable) = words.iter().find(|word| {
            !matches!(word.as_str(), "env" | "exec" | "command" | "--")
                && !word.split_once('=').is_some_and(|(key, _)| {
                    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
        }) {
            commands.push(executable.to_owned());
        }
        words.clear();
    }

    let mut commands = Vec::new();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None | Some('"'), '\\') => {
                if let Some(next) = chars.next().filter(|next| *next != '\n') {
                    word.push(next);
                }
            }
            (Some(_), _) => word.push(c),
            (None, '#') if word.is_empty() => {
                while chars.next_if(|next| *next != '\n').is_some() {}
            }
            (None, ';' | '&' | '|' | '\n') => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                record(&mut words, &mut commands);
            }
            (None, c) if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            (None, _) => word.push(c),
        }
    }
    if quote.is_none() {
        if !word.is_empty() {
            words.push(word);
        }
        record(&mut words, &mut commands);
    }
    commands
}

fn executable_wrapper(root: &Path) -> bool {
    let Ok(meta) = fs::metadata(root.join("scripts/repokit")) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    true
}
