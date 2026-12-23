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

pub fn run_arch_lint(
    root: &Path,
    cfg: &ArchLintConfig,
    codemap_cfg: &CodemapConfig,
    deps: &DepGraph,
) -> Result<(), String> {
    if cfg.rules.is_empty() {
        println!("arch-lint: no rules configured ✓");
        return Ok(());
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

    if violations.is_empty() {
        println!("arch-lint: {} rule(s) ok ✓", cfg.rules.len());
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
        };
        let err = run_arch_lint(&tmp, &cfg, &CodemapConfig::default(), &deps).unwrap_err();
        assert!(err.contains("1 violation"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
