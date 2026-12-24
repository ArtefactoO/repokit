use crate::config::{ArchLintConfig, CodemapConfig};
use crate::deps::DepGraph;
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

#[derive(Debug)]
pub struct ArchViolation {
    pub rule: String,
    pub file: String,
    pub line: usize,
    pub detail: String,
    pub reason: String,
}

pub fn collect_arch_violations(
    root: &Path,
    cfg: &ArchLintConfig,
    codemap_cfg: &CodemapConfig,
    deps: &DepGraph,
) -> Result<Vec<ArchViolation>, String> {
    if cfg.rules.is_empty()
        && cfg.file_size.is_none()
        && cfg.comments.is_none()
        && !cfg.forbid_cycles
        && cfg.env_sync.is_none()
        && cfg.duplicates.is_none()
    {
        return Ok(Vec::new());
    }

    let mut violations = Vec::new();

    for rule in &cfg.rules {
        let from_set = build_globset(&rule.from)?;
        let allow_set = build_globset(&rule.allow_files)?;

        if !rule.forbid_imports.is_empty() {
            let forbid_set = build_globset(&rule.forbid_imports)?;
            for imp in &deps.file_imports {
                if !(from_set.is_match(&imp.file) || from_set.is_match(&imp.from_module)) {
                    continue;
                }
                if allow_set.is_match(&imp.file) {
                    continue;
                }
                if forbid_set.is_match(&imp.target_module) {
                    violations.push(ArchViolation {
                        rule: rule.name.clone(),
                        file: imp.file.clone(),
                        line: imp.line,
                        detail: format!("forbidden import `{}`", imp.target_module),
                        reason: rule.reason.clone(),
                    });
                }
            }
        }

        if let Some(pat) = &rule.forbid_pattern {
            let re = Regex::new(pat)
                .map_err(|e| format!("invalid arch_lint regex in rule `{}`: {e}", rule.name))?;
            for inc in &codemap_cfg.include_dirs {
                let base = root.join(inc);
                if !base.exists() {
                    continue;
                }
                for entry in WalkDir::new(&base)
                    .sort_by_file_name()
                    .into_iter()
                    .flatten()
                {
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let Ok(rel_path) = entry.path().strip_prefix(root) else {
                        continue;
                    };
                    let rel = rel_path.to_string_lossy().replace('\\', "/");
                    if codemap_cfg
                        .exclude_patterns
                        .iter()
                        .any(|p| rel.contains(p.as_str()))
                    {
                        continue;
                    }
                    if !from_set.is_match(&rel) || allow_set.is_match(&rel) {
                        continue;
                    }
                    let Ok(src) = fs::read_to_string(entry.path()) else {
                        continue;
                    };
                    for (idx, line) in src.lines().enumerate() {
                        if line.contains("arch-ok") {
                            continue;
                        }
                        if let Some(m) = re.find(line) {
                            violations.push(ArchViolation {
                                rule: rule.name.clone(),
                                file: rel.clone(),
                                line: idx + 1,
                                detail: format!("forbidden pattern `{}`", m.as_str()),
                                reason: rule.reason.clone(),
                            });
                        }
                    }
                }
            }
        }
    }

    // God-file size budget check with per-file ratchet (allow_max)
    if let Some(fs_cfg) = &cfg.file_size {
        if fs_cfg.max_lines > 0 {
            let mut seen_allowed = std::collections::BTreeSet::new();
            for inc in &codemap_cfg.include_dirs {
                let base = root.join(inc);
                if !base.exists() {
                    continue;
                }
                for entry in WalkDir::new(&base)
                    .sort_by_file_name()
                    .into_iter()
                    .flatten()
                {
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let ext = entry
                        .path()
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    if !matches!(ext, "go" | "ts" | "tsx" | "mts" | "py" | "rs") {
                        continue;
                    }
                    let Ok(rel_path) = entry.path().strip_prefix(root) else {
                        continue;
                    };
                    let rel = rel_path.to_string_lossy().replace('\\', "/");
                    if codemap_cfg
                        .exclude_patterns
                        .iter()
                        .chain(fs_cfg.exclude_patterns.iter())
                        .any(|p| rel.contains(p.as_str()))
                    {
                        continue;
                    }
                    let Ok(src) = fs::read_to_string(entry.path()) else {
                        continue;
                    };
                    let lines = src.lines().count();
                    let ceiling = match fs_cfg.allow_max.get(&rel) {
                        Some(&allowed) => {
                            seen_allowed.insert(rel.clone());
                            allowed
                        }
                        None => fs_cfg.max_lines,
                    };
                    if lines > ceiling {
                        violations.push(ArchViolation {
                            rule: "file-size".to_string(),
                            file: rel,
                            line: lines,
                            detail: format!(
                                "{lines} lines exceeds budget {ceiling} (default max_lines: {})",
                                fs_cfg.max_lines
                            ),
                            reason: "split large god-file into focused modules".to_string(),
                        });
                    }
                }
            }
            for allowed_file in fs_cfg.allow_max.keys() {
                if !seen_allowed.contains(allowed_file) && !root.join(allowed_file).exists() {
                    violations.push(ArchViolation {
                        rule: "file-size".to_string(),
                        file: allowed_file.clone(),
                        line: 1,
                        detail: "stale entry in arch_lint.file_size.allow_max (file removed)"
                            .to_string(),
                        reason: "remove obsolete ratchet entry from .repokit.toml".to_string(),
                    });
                }
            }
        }
    }

    if let Some(c_cfg) = &cfg.comments {
        let comment_violations = crate::commentlint::check_comments(root, c_cfg, codemap_cfg)?;
        violations.extend(comment_violations);
    }

    if cfg.forbid_cycles {
        for cyc in deps.find_cycles(&cfg.allow_cycle_modules) {
            violations.push(ArchViolation {
                rule: "module-cycle".to_string(),
                file: cyc.first().cloned().unwrap_or_default(),
                line: 1,
                detail: format!("cyclic module dependency: {}", cyc.join(" -> ")),
                reason: "break circular dependency between modules".to_string(),
            });
        }
    }

    if let Some(e_cfg) = &cfg.env_sync {
        violations.extend(crate::envsync::check_env_sync(root, e_cfg, codemap_cfg)?);
    }

    if let Some(d_cfg) = &cfg.duplicates {
        violations.extend(crate::duplint::check_duplicates(root, d_cfg, codemap_cfg)?);
    }

    Ok(violations)
}

pub fn run_arch_lint(
    root: &Path,
    cfg: &ArchLintConfig,
    codemap_cfg: &CodemapConfig,
    deps: &DepGraph,
) -> Result<(), String> {
    if cfg.rules.is_empty()
        && cfg.file_size.is_none()
        && cfg.comments.is_none()
        && !cfg.forbid_cycles
        && cfg.env_sync.is_none()
        && cfg.duplicates.is_none()
    {
        println!("arch-lint: no rules configured ✓");
        return Ok(());
    }

    let violations = collect_arch_violations(root, cfg, codemap_cfg, deps)?;
    if violations.is_empty() {
        let mut extras = Vec::new();
        if let Some(f) = &cfg.file_size {
            extras.push(format!("file_size<={}", f.max_lines));
        }
        if cfg.comments.is_some() {
            extras.push("comments".to_string());
        }
        if cfg.forbid_cycles {
            extras.push("no-cycles".to_string());
        }
        if cfg.env_sync.is_some() {
            extras.push("env-sync".to_string());
        }
        if let Some(d) = &cfg.duplicates {
            extras.push(format!("no-dups(>={}L)", d.min_lines));
        }
        let suffix = if extras.is_empty() {
            String::new()
        } else {
            format!(" + {}", extras.join(" + "))
        };
        println!("arch-lint: {} rule(s){suffix} ok ✓", cfg.rules.len());
        return Ok(());
    }

    for v in &violations {
        let suffix = if v.reason.is_empty() {
            String::new()
        } else {
            format!(" ({})", v.reason)
        };
        eprintln!(
            "  [arch:{}] {}:{}: {}{}",
            v.rule, v.file, v.line, v.detail, suffix
        );
    }
    Err(format!("arch-lint found {} violation(s)", violations.len()))
}

fn build_globset(patterns: &[String]) -> Result<GlobSet, String> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        let g = Glob::new(p).map_err(|e| format!("invalid glob `{p}`: {e}"))?;
        b.add(g);
    }
    b.build().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ArchRule;
    use crate::deps::FileImport;

    #[test]
    fn enforces_forbidden_imports() {
        let tmp = std::env::temp_dir().join(format!("repokit-arch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let deps = DepGraph {
            file_imports: vec![FileImport {
                file: "internal/agent/reconcile/loop.go".into(),
                from_module: "internal/agent/reconcile".into(),
                target_module: "internal/db".into(),
                line: 12,
            }],
            ..Default::default()
        };
        let cfg = ArchLintConfig {
            rules: vec![ArchRule {
                name: "agent-no-db".into(),
                from: vec!["internal/agent/**".into()],
                forbid_imports: vec!["internal/db".into(), "internal/db/**".into()],
                forbid_pattern: None,
                allow_files: vec![],
                reason: "agent runs on router, not DB".into(),
            }],
            file_size: None,
            comments: None,
            forbid_cycles: false,
            allow_cycle_modules: vec![],
            env_sync: None,
            duplicates: None,
        };
        let err = run_arch_lint(&tmp, &cfg, &CodemapConfig::default(), &deps).unwrap_err();
        assert!(err.contains("1 violation"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn enforces_file_size_budget_with_ratchet() {
        let tmp = std::env::temp_dir().join(format!("repokit-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/ok.go"), "package s\n".repeat(10)).unwrap();
        fs::write(tmp.join("src/legacy.go"), "package s\n".repeat(25)).unwrap();
        fs::write(tmp.join("src/god.go"), "package s\n".repeat(20)).unwrap();

        let mut allow_max = std::collections::BTreeMap::new();
        allow_max.insert("src/legacy.go".to_string(), 25);

        let cfg = ArchLintConfig {
            rules: vec![],
            file_size: Some(crate::config::FileSizeConfig {
                max_lines: 15,
                exclude_patterns: vec![],
                allow_max,
            }),
            comments: None,
            forbid_cycles: false,
            allow_cycle_modules: vec![],
            env_sync: None,
            duplicates: None,
        };
        let cm = CodemapConfig {
            include_dirs: vec!["src".into()],
            ..Default::default()
        };
        let err = run_arch_lint(&tmp, &cfg, &cm, &DepGraph::default()).unwrap_err();
        assert!(err.contains("1 violation"), "unexpected: {err}");
        let _ = fs::remove_dir_all(&tmp);
    }
}
