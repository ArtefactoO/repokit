use crate::archlint::collect_arch_violations;
use crate::codemap::render_codemap;
use crate::doclint::collect_doc_lint_issues;
use crate::{config, deps, indexer};
use serde::Deserialize;
use serde_json::json;
use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookFormat {
    Agy,
    Claude,
    Codex,
}

impl HookFormat {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_lowercase().as_str() {
            "agy" | "antigravity" => Ok(Self::Agy),
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            other => Err(format!(
                "unsupported hook format `{other}` (expected: agy, claude, codex)"
            )),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopHookInput {
    #[serde(default)]
    termination_reason: Option<String>,
    #[serde(default)]
    continuation_active: bool,
    #[serde(default, alias = "stop_hook_active")]
    stop_hook_active: bool,
}

pub fn run_hook_stop(
    config_path: Option<&Path>,
    format: HookFormat,
    sync_codemap: bool,
) -> Result<(), String> {
    let details = match collect_stop_issues(config_path, format, sync_codemap) {
        Ok(details) => details,
        Err(err) if format == HookFormat::Agy => {
            println!(
                "{}",
                json!({"decision": "continue", "reason": crate::seclint::redact(&err)})
            );
            return Ok(());
        }
        Err(err) => return Err(err),
    };
    if details.is_empty() {
        if format == HookFormat::Agy {
            println!("{{}}");
        }
        return Ok(());
    }

    let capped: Vec<_> = details.iter().take(12).map(String::as_str).collect();
    let mut reason = format!(
        "repokit found {} issue(s) — fix before finishing:\n- {}",
        details.len(),
        capped.join("\n- ")
    );
    if details.len() > capped.len() {
        reason.push_str(&format!(
            "\n... and {} more (run `./scripts/repokit check`)",
            details.len() - capped.len()
        ));
    }
    // Both Claude and Codex block on a successful Stop response with decision=block.
    let decision = if format == HookFormat::Agy {
        "continue"
    } else {
        "block"
    };
    println!(
        "{}",
        json!({"decision": decision, "reason": crate::seclint::redact(&reason)})
    );
    Ok(())
}

fn collect_stop_issues(
    config_path: Option<&Path>,
    format: HookFormat,
    sync_codemap: bool,
) -> Result<Vec<String>, String> {
    if should_skip_for_input(&read_stdin_payload(), format) {
        return Ok(Vec::new());
    }
    let (root, path) = config::find_repo_root(config_path)?;
    if crate::gitdiff::git(&root, &["status", "--porcelain"])?.is_empty() {
        return Ok(Vec::new());
    }
    let cfg = config::load_config(&path)?;
    let index = indexer::build_index(&root, &cfg.codemap)?;
    let deps = deps::build_dep_graph(&root, &cfg.codemap, &index)?;

    let mut details = Vec::new();

    // Codemap sync or check (quiet: never pollute stdout for Antigravity JSON protocol)
    let rendered = render_codemap(&root, &cfg, &index, &deps)?;
    let out_rel = &cfg.codemap.output;
    let out_path = if sync_codemap {
        crate::atomicfile::project_path(&root, Path::new(out_rel)).map_err(|err| {
            let action = if root.join(out_rel).is_dir() {
                "read"
            } else {
                "write"
            };
            format!("failed to {action} {out_rel}: {err}")
        })?
    } else {
        root.join(out_rel)
    };
    let existing = match fs::read_to_string(&out_path) {
        Ok(existing) => Some(existing),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("failed to read {}: {err}", out_path.display())),
    };
    if existing.as_deref() != Some(&rendered) {
        if sync_codemap {
            if existing
                .as_deref()
                .is_some_and(|map| !crate::codemap::is_generated(map))
            {
                details.push(format!("[codemap] preserved existing handwritten {out_rel}; use an explicit codemap command to replace it"));
            } else {
                let write_mode = match existing.as_deref() {
                    Some(map) => crate::atomicfile::WriteMode::IfMatches(map.as_bytes()),
                    None => crate::atomicfile::WriteMode::IfAbsent,
                };
                crate::atomicfile::write_project(
                    &root,
                    Path::new(out_rel),
                    rendered.as_bytes(),
                    write_mode,
                )
                .map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
            }
        } else {
            details.push(format!(
                "[codemap] {out_rel} is out of date (run `./scripts/repokit sync`)"
            ));
        }
    }

    let doc_issues = match collect_doc_lint_issues(&root, &cfg, &index) {
        Ok((_, issues)) => issues,
        Err(err) if format == HookFormat::Agy => {
            details.push(format!("[doc-lint] {err}"));
            Vec::new()
        }
        Err(err) => return Err(err),
    };
    for iss in doc_issues {
        details.push(format!("[doc:{}] {}: {}", iss.rule, iss.file, iss.detail));
    }

    let arch_violations = match collect_arch_violations(
        &root,
        &cfg.arch_lint,
        &cfg.codemap,
        &deps,
        None,
        &cfg.frontend.api_scan_dirs,
    ) {
        Ok(violations) => violations,
        Err(err) if format == HookFormat::Agy => {
            details.push(format!("[arch-lint] {err}"));
            Vec::new()
        }
        Err(err) => return Err(err),
    };
    for v in arch_violations {
        details.push(format!(
            "[arch:{}] {}:{}: {}",
            v.rule, v.file, v.line, v.detail
        ));
    }

    Ok(details)
}

fn read_stdin_payload() -> StopHookInput {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return StopHookInput::default();
    }
    let mut buf = String::new();
    if stdin.lock().read_to_string(&mut buf).is_err() || buf.trim().is_empty() {
        return StopHookInput::default();
    }
    serde_json::from_str(&buf).unwrap_or_default()
}

fn should_skip_for_input(input: &StopHookInput, format: HookFormat) -> bool {
    match format {
        HookFormat::Agy => {
            if input.continuation_active {
                return true;
            }
            if let Some(reason) = &input.termination_reason {
                if !reason.is_empty() && reason != "NO_TOOL_CALL" {
                    return true;
                }
            }
            false
        }
        HookFormat::Claude | HookFormat::Codex => input.stop_hook_active,
    }
}

pub fn install(root: &Path, output: &str, sync: bool, force: bool) -> Result<(), String> {
    use crate::atomicfile::{project_path, read_project, write_executable_project, WriteMode};
    use crate::gitdiff::git;
    use std::process::Command;

    let top = git(root, &["rev-parse", "--show-prefix"])?;
    if top != b"\n" {
        return Err("install-hooks requires .repokit.toml at the Git worktree root".into());
    }
    let hooks_path = Command::new("git")
        .args(["config", "--get", "core.hooksPath"])
        .current_dir(root)
        .output()
        .map_err(|err| format!("cannot run git config: {err}"))?;
    if hooks_path.status.success() {
        if hooks_path.stdout != b".githooks\n" && !force {
            return Err(
                "core.hooksPath already points elsewhere; use --force to replace it".into(),
            );
        }
    } else if hooks_path.status.code() != Some(1) || !hooks_path.stderr.is_empty() {
        return Err(format!(
            "cannot read core.hooksPath: {}",
            String::from_utf8_lossy(&hooks_path.stderr).trim()
        ));
    }

    let path = Path::new(".githooks/pre-commit");
    let previous = match read_project(root, path) {
        Ok(content) => Some(content),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    const MARKER: &str = "# generated by repokit";
    if !force
        && previous.as_ref().is_some_and(|content| {
            !content
                .split(|byte| *byte == b'\n')
                .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == MARKER.as_bytes())
        })
    {
        return Err(
            "handwritten .githooks/pre-commit already exists; use --force to replace it".into(),
        );
    }

    let action = if sync {
        let map = project_path(root, Path::new(output))
            .map_err(|err| format!("invalid codemap.output: {err}"))?;
        let root = root.canonicalize().map_err(|err| err.to_string())?;
        let relative = map.strip_prefix(root).map_err(|err| err.to_string())?;
        let relative = relative
            .to_str()
            .filter(|path| !path.chars().any(char::is_control))
            .ok_or("codemap.output must be UTF-8 and free of control characters")?;
        let quoted = relative.replace('\'', "'\\''");
        format!(
            "\"$repokit_bin\" sync\nif [ -f './{quoted}' ]; then\n    git --literal-pathspecs add -- './{quoted}'\nfi\n"
        )
    } else {
        "exec \"$repokit_bin\" check\n".into()
    };

    let script = format!(
        r#"#!/bin/sh
set -eu
{MARKER}
root=$(git rev-parse --show-toplevel)
cd "$root"
if [ -x "$root/scripts/repokit" ]; then
    repokit_bin="$root/scripts/repokit"
elif ! repokit_bin=$(command -v repokit); then
    echo "repokit pre-commit: repokit not found in scripts/repokit or PATH" >&2
    exit 1
fi
{action}"#
    );
    let mode = previous
        .as_deref()
        .map_or(WriteMode::IfAbsent, WriteMode::IfMatches);
    write_executable_project(root, path, script.as_bytes(), mode)
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    git(
        root,
        &[
            "config",
            "--local",
            "--replace-all",
            "core.hooksPath",
            ".githooks",
        ],
    )?;
    println!("install-hooks: installed {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_agy_when_continuation_active_or_canceled() {
        let cont: StopHookInput = serde_json::from_str(
            r#"{"terminationReason":"NO_TOOL_CALL","continuationActive":true}"#,
        )
        .unwrap();
        assert!(should_skip_for_input(&cont, HookFormat::Agy));

        let canceled: StopHookInput = serde_json::from_str(
            r#"{"terminationReason":"USER_CANCELED","continuationActive":false}"#,
        )
        .unwrap();
        assert!(should_skip_for_input(&canceled, HookFormat::Agy));

        let normal: StopHookInput = serde_json::from_str(
            r#"{"terminationReason":"NO_TOOL_CALL","continuationActive":false}"#,
        )
        .unwrap();
        assert!(!should_skip_for_input(&normal, HookFormat::Agy));
    }

    #[test]
    fn skips_claude_when_stop_hook_active() {
        let active: StopHookInput = serde_json::from_str(r#"{"stop_hook_active":true}"#).unwrap();
        assert!(should_skip_for_input(&active, HookFormat::Claude));
    }
}
