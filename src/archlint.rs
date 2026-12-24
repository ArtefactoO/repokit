use crate::config::{ArchLintConfig, CodemapConfig};
use crate::deps::DepGraph;
use crate::gitdiff::Changes;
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
    base: Option<&str>,
    frontend_dirs: &[String],
) -> Result<Vec<ArchViolation>, String> {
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
            let ignore = crate::gitignore::GitIgnore::for_root(root);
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
                    .filter_entry(|e| {
                        e.file_name().to_str() != Some(".git")
                            && !ignore.is_ignored_path(root, e.path())
                    })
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
                    let secrets = crate::seclint::secret_ranges(&src);
                    let mut offset = 0;
                    for (idx, raw_line) in src.split_inclusive('\n').enumerate() {
                        let start = offset;
                        offset += raw_line.len();
                        let line = raw_line
                            .strip_suffix('\n')
                            .map_or(raw_line, |line| line.strip_suffix('\r').unwrap_or(line));
                        if line.contains("arch-ok") {
                            continue;
                        }
                        if let Some(m) = re.find(line) {
                            let absolute = start + m.start()..start + m.end();
                            let next =
                                secrets.partition_point(|secret| secret.end <= absolute.start);
                            let sensitive = secrets
                                .get(next)
                                .is_some_and(|secret| secret.start < absolute.end);
                            let excerpt = if sensitive {
                                "[REDACTED_SECRET]"
                            } else {
                                m.as_str()
                            };
                            violations.push(ArchViolation {
                                rule: rule.name.clone(),
                                file: rel.clone(),
                                line: idx + 1,
                                detail: format!("forbidden pattern `{excerpt}`"),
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
            let ignore = crate::gitignore::GitIgnore::for_root(root);
            let mut seen = std::collections::BTreeSet::new();
            for inc in &codemap_cfg.include_dirs {
                let base = root.join(inc);
                if !base.exists() {
                    continue;
                }
                for entry in WalkDir::new(&base)
                    .sort_by_file_name()
                    .into_iter()
                    .filter_entry(|e| {
                        e.file_name().to_str() != Some(".git")
                            && !ignore.is_ignored_path(root, e.path())
                    })
                    .flatten()
                {
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let Ok(rel_path) = entry.path().strip_prefix(root) else {
                        continue;
                    };
                    let rel = rel_path.to_string_lossy().replace('\\', "/");
                    let Some(ceiling) = file_size_budget(&rel, codemap_cfg, fs_cfg, false) else {
                        continue;
                    };
                    if !seen.insert(rel.clone()) {
                        continue;
                    }
                    let Ok(src) = fs::read_to_string(entry.path()) else {
                        continue;
                    };
                    let lines = src.lines().count();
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
            for (file, lines) in crate::ratchet::reductions(root, fs_cfg)? {
                use crate::ratchet::Reduction;
                let detail = match lines {
                    Reduction::UnderBudget(lines) if fs_cfg.strict_ratchet => format!(
                        "file is now {lines} lines (<= max_lines {}); remove obsolete entry from arch_lint.file_size.allow_max (or run `repokit sync --ratchet`)",
                        fs_cfg.max_lines
                    ),
                    Reduction::Delete =>
                        "stale entry in arch_lint.file_size.allow_max (file removed); run `repokit sync --ratchet`".into(),
                    Reduction::Tighten(lines) if fs_cfg.allow_max[&file] - lines >= 20 => {
                        eprintln!("  [arch:file-size-ratchet] {file}: allowance {} can be lowered to {lines}; run repokit sync --ratchet", fs_cfg.allow_max[&file]);
                        continue;
                    }
                    _ => continue,
                };
                violations.push(ArchViolation {
                    rule: "file-size-ratchet".into(),
                    file,
                    line: 1,
                    detail,
                    reason: String::new(),
                });
            }
        }
    }

    let comments_changed = cfg.comments.as_ref().is_some_and(|c| c.only_changed);
    let comments_base = base.or(cfg
        .comments
        .as_ref()
        .and_then(|c| c.only_changed_base.as_deref()));
    let sql_changed = cfg.sql_safety.as_ref().is_some_and(|s| s.only_changed);
    let hygiene_changed = cfg
        .test_hygiene
        .as_ref()
        .is_some_and(|h| h.forbid_fixed_sleep && h.only_changed);
    let security_changed = cfg.security.as_ref().is_some_and(|s| s.only_changed);
    let changes = (sql_changed
        || hygiene_changed
        || security_changed
        || (comments_changed && comments_base == base))
        .then(|| Changes::collect(root, base))
        .transpose()?;
    if let Some(c_cfg) = &cfg.comments {
        let separate = (comments_changed && comments_base != base)
            .then(|| Changes::collect(root, comments_base))
            .transpose()?;
        let selected = separate
            .as_ref()
            .or(changes.as_ref())
            .filter(|_| comments_changed);
        violations.extend(crate::commentlint::check_comments(
            root,
            c_cfg,
            codemap_cfg,
            selected,
        )?);
    }
    if let Some(s_cfg) = &cfg.sql_safety {
        violations.extend(crate::sqlsafety::check(
            root,
            s_cfg,
            codemap_cfg,
            changes.as_ref().filter(|_| sql_changed),
        )?);
    }
    if let Some(h_cfg) = &cfg.test_hygiene {
        violations.extend(crate::testhygiene::check(
            root,
            codemap_cfg,
            h_cfg,
            changes.as_ref().filter(|_| hygiene_changed),
        )?);
    }
    if let Some(s_cfg) = &cfg.security {
        violations.extend(crate::seclint::check(
            root,
            codemap_cfg,
            s_cfg,
            changes.as_ref().filter(|_| security_changed),
        )?);
    }
    if let Some(q_cfg) = &cfg.query_keys {
        violations.extend(crate::querykeys::check(root, q_cfg, frontend_dirs)?);
    }
    violations.extend(crate::enumsync::check(root, codemap_cfg, &cfg.enum_sync)?);
    violations.extend(crate::routeguards::check(root, &cfg.route_guards)?);

    if cfg.forbid_cycles {
        for cyc in deps.find_cycles(cfg)? {
            let edge = cyc.windows(2).find_map(|pair| {
                deps.file_imports
                    .iter()
                    .find(|imp| imp.from_module == pair[0] && imp.target_module == pair[1])
            });
            violations.push(ArchViolation {
                rule: "module-cycle".to_string(),
                file: edge.map_or_else(String::new, |imp| imp.file.clone()),
                line: edge.map_or(1, |imp| imp.line),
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
    base: Option<&str>,
    frontend_dirs: &[String],
) -> Result<(), String> {
    if cfg.rules.is_empty()
        && cfg.file_size.is_none()
        && cfg.comments.is_none()
        && !cfg.forbid_cycles
        && cfg.env_sync.is_none()
        && cfg.duplicates.is_none()
        && cfg.sql_safety.is_none()
        && cfg.test_hygiene.is_none()
        && cfg.security.is_none()
        && cfg.query_keys.is_none()
        && cfg.enum_sync.is_empty()
        && cfg.route_guards.is_empty()
    {
        println!("arch-lint: no rules configured ✓");
        return Ok(());
    }

    let violations = collect_arch_violations(root, cfg, codemap_cfg, deps, base, frontend_dirs)?;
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
        if cfg.sql_safety.is_some() {
            extras.push("sql-safety".into());
        }
        for (enabled, label) in [
            (cfg.test_hygiene.is_some(), "test-hygiene"),
            (cfg.security.is_some(), "security"),
            (cfg.query_keys.is_some(), "query-keys"),
            (!cfg.enum_sync.is_empty(), "enum-sync"),
            (!cfg.route_guards.is_empty(), "route-guards"),
        ] {
            if enabled {
                extras.push(label.into());
            }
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

pub fn file_size_budget(
    file: &str,
    codemap: &CodemapConfig,
    size: &crate::config::FileSizeConfig,
    include_explicit: bool,
) -> Option<usize> {
    let path = Path::new(file);
    let allowed = size.allow_max.get(file).copied();
    let scoped = matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("go" | "ts" | "tsx" | "mts" | "py" | "rs")
    ) && codemap.include_dirs.iter().any(|dir| {
        let dir = crate::gitdiff::repo_path(dir);
        dir == "." || path.starts_with(dir)
    });
    if size.max_lines == 0
        || !(scoped || include_explicit && allowed.is_some())
        || codemap
            .exclude_patterns
            .iter()
            .chain(&size.exclude_patterns)
            .any(|pattern| file.contains(pattern))
    {
        return None;
    }
    Some(allowed.unwrap_or(size.max_lines))
}

pub fn build_globset(patterns: &[String]) -> Result<GlobSet, String> {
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
            ..Default::default()
        };
        let err =
            run_arch_lint(&tmp, &cfg, &CodemapConfig::default(), &deps, None, &[]).unwrap_err();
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
                strict_ratchet: true,
                exclude_patterns: vec![],
                allow_max,
            }),
            comments: None,
            forbid_cycles: false,
            allow_cycle_modules: vec![],
            env_sync: None,
            ..Default::default()
        };
        let cm = CodemapConfig {
            include_dirs: vec!["src".into()],
            ..Default::default()
        };
        let err = run_arch_lint(&tmp, &cfg, &cm, &DepGraph::default(), None, &[]).unwrap_err();
        assert!(err.contains("1 violation"), "unexpected: {err}");
        let _ = fs::remove_dir_all(&tmp);
    }
}
