use crate::config::Config;
use crate::deps::DepGraph;
use crate::indexer::RepoIndex;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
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
    let map = fs::metadata(&codemap_path).and_then(|meta| {
        if meta.is_file() {
            fs::read_to_string(&codemap_path)
        } else {
            Err(std::io::Error::other("expected a regular file"))
        }
    });
    let (generated, hint) = match map {
        Ok(map) if crate::codemap::is_generated(&map) => (true, String::new()),
        Ok(_) => (
            false,
            "existing map lacks the repokit marker; run `repokit codemap` to replace it".into(),
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            (false, "run `repokit sync`".into())
        }
        Err(err) => (false, format!("cannot read {}: {err}", cfg.codemap.output)),
    };
    check(
        generated,
        &format!("{} generated", cfg.codemap.output),
        &hint,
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
    let mut allowed = BTreeSet::new();
    for entry in &cfg.audit.allow_orphan_modules {
        let path = entry.replace('\\', "/");
        let path = Path::new(&path);
        if path.components().any(|component| {
            !matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            return Err(format!(
                "audit.allow_orphan_modules entry `{entry}` must be a repository-relative path without parent traversal"
            ));
        }
        let path = crate::deps::normalize_path(path);
        allowed.insert(crate::gitdiff::normalized_path(&path.to_string_lossy()));
    }
    let mut orphan_modules = Vec::new();
    for (dir, module) in &index.modules {
        let is_entrypoint = module.is_entrypoint
            || dir == "."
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
        if is_entrypoint || allowed.contains(dir) {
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
    let github_workflows = fs::read_dir(root.join(".github/workflows"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("yml" | "yaml")
            )
        });
    github_workflows
        .filter_map(|path| fs::read_to_string(path).ok())
        .any(|yaml| workflow_runs_check(&yaml, &["run:"]))
        || fs::read_to_string(root.join(".gitlab-ci.yml")).is_ok_and(|yaml| {
            workflow_runs_check(&yaml, &["script:", "before_script:", "after_script:"])
        })
}

fn workflow_runs_check(yaml: &str, keys: &[&str]) -> bool {
    let mut block = String::new();
    let mut block_indent = None;
    for raw in yaml.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        let value = line.strip_prefix("- ").unwrap_or(line);
        if block_indent
            .is_some_and(|start| indent > start || indent == start && line.starts_with("- "))
        {
            let command = if line.starts_with("- ") {
                yaml_command(value)
            } else {
                Cow::Borrowed(line)
            };
            block.push_str(&command);
            block.push('\n');
            continue;
        }
        if shell_runs_check(&block) {
            return true;
        }
        block.clear();
        block_indent = None;
        if let Some(command) = keys.iter().find_map(|key| value.strip_prefix(key)) {
            let command = command.trim();
            if command.is_empty() || command.starts_with(['|', '>', '#']) {
                block_indent = Some(indent + line.len() - value.len());
            } else if shell_runs_check(&yaml_command(command)) {
                return true;
            }
        }
    }
    shell_runs_check(&block)
}

// Recognize common quoted YAML scalars, including JSON-style escapes in double quotes.
fn yaml_command(command: &str) -> Cow<'_, str> {
    if command.starts_with('"') {
        let mut quoted = serde_json::Deserializer::from_str(command).into_iter::<String>();
        if let Some(Ok(value)) = quoted.next() {
            let tail = command[quoted.byte_offset()..].trim_start();
            if tail.is_empty() || tail.starts_with('#') {
                return Cow::Owned(value);
            }
        }
    }
    if let Some(mut rest) = command.strip_prefix('\'') {
        let mut value = String::new();
        while let Some((part, tail)) = rest.split_once('\'') {
            value.push_str(part);
            if let Some(next) = tail.strip_prefix('\'') {
                value.push('\'');
                rest = next;
            } else {
                let tail = tail.trim_start();
                if tail.is_empty() || tail.starts_with('#') {
                    return Cow::Owned(value);
                }
                break;
            }
        }
    }
    Cow::Borrowed(command)
}

fn shell_runs_check(command: &str) -> bool {
    shell_commands(command).iter().any(|words| {
        let Some((executable, args)) = words.split_first() else {
            return false;
        };
        match Path::new(executable)
            .file_name()
            .and_then(|name| name.to_str())
        {
            Some("repokit") => {
                let mut args = args.iter();
                while let Some(arg) = args.next() {
                    if arg == "--config" {
                        args.next();
                    } else if !arg.starts_with("--config=") {
                        return arg == "check";
                    }
                }
                false
            }
            Some("cargo") if args.first().is_some_and(|arg| arg == "run") => args
                .iter()
                .skip(1)
                .skip_while(|arg| *arg != "--")
                .nth(1)
                .is_some_and(|arg| arg == "check"),
            _ => false,
        }
    })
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
                for words in shell_commands(command) {
                    let executable = &words[0];
                    if Path::new(executable)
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
fn shell_commands(command: &str) -> Vec<Vec<String>> {
    fn record(words: &mut Vec<String>, commands: &mut Vec<Vec<String>>) {
        if let Some(executable) = words.iter().position(|word| {
            !matches!(word.as_str(), "env" | "exec" | "command" | "--")
                && !word.split_once('=').is_some_and(|(key, _)| {
                    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
        }) {
            commands.push(words.drain(executable..).collect());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_quoted_ci_steps_keep_hashes_inside_the_command() {
        let run = "      - run: './scripts/repokit --config ''#team.toml'' check' # team's config";
        assert!(workflow_runs_check(run, &["run:"]));
        let echo = "      - run: 'echo ''#; repokit check''' # only an example";
        assert!(!workflow_runs_check(echo, &["run:"]));
    }
}
