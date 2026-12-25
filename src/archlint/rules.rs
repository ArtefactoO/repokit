use super::{build_globset, ArchViolation};
use crate::config::{ArchRule, CodemapConfig, RuleScope};
use crate::deps::imports::Resolver;
use crate::deps::{self, DepGraph};
use crate::gitdiff::Changes;
use crate::{seclint, sources};
use regex::Regex;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub(super) fn check(
    root: &Path,
    rules: &[ArchRule],
    codemap: &CodemapConfig,
    graph: &DepGraph,
    changes: Option<&Changes>,
) -> Result<Vec<ArchViolation>, String> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let code = sources::files(root, &codemap.include_dirs)
        .into_iter()
        .filter(|file| !deps::excluded(file, codemap))
        .collect();
    let mut repo = None;
    let mut resolver = Resolver::new(root, &code, &graph.known_modules);
    let read = |file: &str| fs::read_to_string(root.join(file)).ok();
    let mut parsed = BTreeMap::new();
    let mut violations = Vec::new();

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
            RuleScope::Code => &code,
            RuleScope::Repo => repo.get_or_insert_with(|| sources::files(root, &[".".into()])),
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
                        .map(|(line, target)| (*line, target))
                        .or_else(|| {
                            import
                                .relative
                                .iter()
                                .chain(&import.specs)
                                .find(|target| forbid.is_match(target))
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
