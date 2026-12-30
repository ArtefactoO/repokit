use super::{build_globset, ArchViolation};
use crate::config::{ArchRule, CodemapConfig, RuleScope};
use crate::deps::imports::Resolver;
use crate::deps::{self, DepGraph};
use crate::gitdiff::Changes;
use crate::{seclint, sources};
use regex::Regex;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub(super) fn check(
    root: &Path,
    rules: &[ArchRule],
    codemap: &CodemapConfig,
    graph: &DepGraph,
    changes: Option<&Changes>,
) -> Result<Vec<ArchViolation>, String> {
    check_with_scan(root, rules, codemap, graph, changes, |dirs| {
        sources::files(root, dirs)
    })
}

fn check_with_scan(
    root: &Path,
    rules: &[ArchRule],
    codemap: &CodemapConfig,
    graph: &DepGraph,
    changes: Option<&Changes>,
    scan: impl Fn(&[String]) -> BTreeSet<String>,
) -> Result<Vec<ArchViolation>, String> {
    let repo = OnceCell::new();
    let code = OnceCell::new();
    let repo_files = || repo.get_or_init(|| scan(&[".".into()]));
    let code_files = || {
        if codemap.include_dirs.as_slice() == ["."] {
            if codemap.exclude_patterns.is_empty() && codemap.exclude_dirs.is_empty() {
                return repo_files();
            }
            return code.get_or_init(|| {
                repo_files()
                    .iter()
                    .filter(|file| !codemap.excludes(file))
                    .cloned()
                    .collect()
            });
        }
        code.get_or_init(|| {
            scan(&codemap.include_dirs)
                .into_iter()
                .filter(|file| !codemap.excludes(file))
                .collect()
        })
    };
    let mut resolver = None;
    let read = |file: &str| fs::read_to_string(root.join(file)).ok();
    let mut parsed = BTreeMap::new();
    let mut violations = Vec::new();
    let canonical_root = OnceCell::new();
    let mut canonical_imports = BTreeMap::new();

    for rule in rules {
        let from = build_globset(&rule.from)?;
        let allow = build_globset(&rule.allow_files)?;
        let forbid = build_globset(&rule.forbid_imports)?;
        let pattern = rule
            .forbid_pattern
            .as_ref()
            .map(|pat| {
                Regex::new(pat)
                    .map_err(|e| format!("invalid arch_lint regex in rule `{}`: {e}", rule.name))
            })
            .transpose()?;
        if forbid.is_empty() && pattern.is_none() {
            continue;
        }
        let files = match rule.scope {
            RuleScope::Code => code_files(),
            RuleScope::Repo => repo_files(),
        };
        let mut patterns = Vec::new();
        for file in files {
            if allow.is_match(file)
                || (rule.only_changed && changes.is_some_and(|c| !c.files.contains(file)))
            {
                continue;
            }
            let from_file = from.is_match(file);
            let mut add = |line, detail| {
                violations.push(ArchViolation {
                    severity: rule.severity,
                    rule: rule.name.clone(),
                    file: file.clone(),
                    line,
                    detail,
                    reason: rule.reason.clone(),
                });
            };
            if !forbid.is_empty()
                && (from_file || from.is_match(deps::module_dir(file)))
                && sources::language(sources::extension(file)).is_some()
            {
                let resolver = resolver.get_or_insert_with(|| {
                    Resolver::new(root, code_files(), &graph.known_modules, true)
                });
                let imports = match parsed.entry(file.clone()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let imports = if let Some(src) = read(file) {
                            resolver.extract(file, &src, read)?.0
                        } else {
                            Vec::new()
                        };
                        entry.insert(imports)
                    }
                };
                for import in imports {
                    let matched = import
                        .targets
                        .iter()
                        .find(|(_, target)| {
                            resolver.is_graph_target(file, target) && forbid.is_match(target)
                        })
                        .map(|(line, target)| (*line, target.as_str()))
                        .or_else(|| {
                            import
                                .relative
                                .iter()
                                .chain(&import.specs)
                                .find(|target| forbid.is_match(target))
                                .map(|target| (import.line, target.as_str()))
                        })
                        .or_else(|| {
                            let relative = import.relative.as_deref()?;
                            let canonical = canonical_imports
                                .entry(relative.to_owned())
                                .or_insert_with(|| {
                                    let root = canonical_root
                                        .get_or_init(|| root.canonicalize().ok())
                                        .as_deref()?;
                                    canonical_import(root, Path::new(relative))
                                });
                            canonical
                                .as_deref()
                                .filter(|target| forbid.is_match(target))
                                .map(|target| (import.line, target))
                        });
                    if let Some((line, target)) = matched {
                        add(
                            line,
                            format!("forbidden import `{}`", seclint::redact(target)),
                        );
                    }
                }
            }

            if let Some(re) = pattern.as_ref().filter(|_| from_file) {
                if let Some(src) = read(file) {
                    check_pattern(re, &src, |line, detail| {
                        patterns.push(ArchViolation {
                            severity: rule.severity,
                            rule: rule.name.clone(),
                            file: file.clone(),
                            line,
                            detail,
                            reason: rule.reason.clone(),
                        });
                    });
                }
            }
        }
        violations.extend(patterns);
    }
    Ok(violations)
}

fn canonical_import(root: &Path, relative: &Path) -> Option<String> {
    // Extensionless imports may have no entry at the full path.
    for prefix in relative.ancestors() {
        if let Ok(actual) = root.join(prefix).canonicalize() {
            let actual = actual.strip_prefix(root).ok()?;
            let suffix = relative.strip_prefix(prefix).ok()?;
            let canonical = if suffix.as_os_str().is_empty() {
                actual.to_owned()
            } else {
                actual.join(suffix)
            };
            return canonical.to_str().map(crate::gitdiff::normalized_path);
        }
    }
    None
}

fn check_pattern(re: &Regex, src: &str, mut add: impl FnMut(usize, String)) {
    let secrets = seclint::secret_ranges(src);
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
            let next = secrets.partition_point(|secret| secret.end <= absolute.start);
            let sensitive = secrets
                .get(next)
                .is_some_and(|secret| secret.start < absolute.end);
            let excerpt = if sensitive {
                "[REDACTED_SECRET]"
            } else {
                m.as_str()
            };
            add(idx + 1, format!("forbidden pattern `{excerpt}`"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn repo_text_rules_walk_root_once_without_import_resolution() {
        let config = crate::config::parse_config(
            r#"
[project]
name = "scans"
[codemap]
include_dirs = ["."]
[[arch_lint.rules]]
name = "first"
from = ["**"]
scope = "repo"
forbid_pattern = "one"
[[arch_lint.rules]]
name = "second"
from = ["**"]
scope = "repo"
forbid_pattern = "two"
"#,
        )
        .unwrap();
        let scans = Cell::new(0);
        let mut codemap = config.codemap;
        for include in [".", "code"] {
            codemap.include_dirs = vec![include.into()];
            scans.set(0);
            let graph = DepGraph::default();
            check_with_scan(
                Path::new("."),
                &config.arch_lint.rules,
                &codemap,
                &graph,
                None,
                |dirs| {
                    assert_eq!(dirs, ["."]);
                    scans.set(scans.get() + 1);
                    ["sample.ts".into()].into()
                },
            )
            .unwrap();
            assert_eq!(scans.get(), 1);
        }
    }
}
