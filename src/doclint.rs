use crate::config::Config;
use crate::indexer::RepoIndex;
use globset::{Glob, GlobSetBuilder};
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};

use crate::report::ReportIssue;

const LINE_REF_ESCAPE: &str = "<!-- ref-line-ok -->";

pub fn collect_doc_lint_issues(
    root: &Path,
    cfg: &Config,
    index: &RepoIndex,
) -> Result<(usize, Vec<ReportIssue>), String> {
    let files = collect_doc_files(root, &cfg.doc_lint.include, &cfg.doc_lint.exclude)?;
    let line_ref_re = Regex::new(
        r"[\w./-]+\.(?:go|rs|py|tsx|ts|jsx|js|sql|json|yaml|yml|toml|sh|md):(?:\d+)(?:-\d+)?",
    )
    .map_err(|e| e.to_string())?;
    let md_link_re = Regex::new(r"!?\[[^\]]*\]\(([^)]+)\)").map_err(|e| e.to_string())?;
    let backtick_re = Regex::new(r"`([^`\n]+)`").map_err(|e| e.to_string())?;

    let top_dirs: std::collections::BTreeSet<String> = fs::read_dir(root)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();

    let mut issues = Vec::new();

    for doc in &files {
        let path = &doc.preferred.1;
        let rel = path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let Ok(content) = fs::read_to_string(path) else {
            issues.push(ReportIssue {
                severity: crate::report::Severity::Error,
                source: "doc",
                reason: String::new(),
                file: rel,
                rule: "read_error".into(),
                line: 1,
                detail: "cannot read file".to_string(),
            });
            continue;
        };

        // Line budget for AGENTS.md files prevents unbounded bloat
        let line_count = content.lines().count();
        for name in &doc.names {
            let (limit, label, advice) = if name == "AGENTS.md" {
                (
                    cfg.doc_lint.max_agents_lines,
                    "root",
                    "move details to domain docs or ADR",
                )
            } else if name.ends_with("/AGENTS.md") {
                (
                    cfg.doc_lint.max_domain_agents_lines,
                    "domain",
                    "keep only local invariants and commands",
                )
            } else {
                continue;
            };
            if let Some(limit) = limit.filter(|&limit| line_count > limit) {
                issues.push(ReportIssue {
                    severity: crate::report::Severity::Error,
                    source: "doc",
                    reason: String::new(),
                    file: name.clone(),
                    rule: "agents_bloat".into(),
                    line: line_count,
                    detail: format!(
                        "{label} AGENTS.md has {line_count} lines (budget: {limit}); {advice}"
                    ),
                });
            }
        }

        let (anchors, body_start_line) = parse_frontmatter_anchors(&content);

        if cfg.doc_lint.check_anchors {
            for anchor in anchors {
                let normalized = anchor.split('(').next().unwrap_or(&anchor).trim();
                if !normalized.is_empty() && !index.symbol_names.contains(normalized) {
                    issues.push(ReportIssue {
                        severity: crate::report::Severity::Error,
                        source: "doc",
                        reason: String::new(),
                        file: rel.clone(),
                        rule: "broken_anchor".into(),
                        line: 1,
                        detail: format!(
                            "anchor `{anchor}` not found in live tree-sitter symbol index"
                        ),
                    });
                }
            }
        }

        let mut fence = None;
        for (idx, line) in content.lines().enumerate() {
            let line_no = idx + 1;
            if line_no < body_start_line {
                continue;
            }
            let trimmed = line.trim_start();
            let marker = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~'));
            let width = marker.map_or(0, |ch| trimmed.chars().take_while(|&c| c == ch).count());
            if let Some((code, minimum)) = fence {
                if marker == Some(code) && width >= minimum && trimmed[width..].trim().is_empty() {
                    fence = None;
                }
                continue;
            }
            if let Some(marker) = marker.filter(|_| width >= 3) {
                if marker != '`' || !trimmed[width..].contains('`') {
                    fence = Some((marker, width));
                    continue;
                }
            }

            if cfg.doc_lint.forbid_line_refs && !line.contains(LINE_REF_ESCAPE) {
                for m in line_ref_re.find_iter(line) {
                    issues.push(ReportIssue {
                            severity: crate::report::Severity::Error,
                            source: "doc",
                            reason: String::new(),
                        file: rel.clone(),
                        rule: "line_ref".into(),
                        line: line_no,
                        detail: format!(
                            "line {line_no}: `{}` — reference symbol instead of line number (escape: {LINE_REF_ESCAPE})",
                            m.as_str()
                        ),
                    });
                }
            }

            if cfg.doc_lint.check_relative_links {
                let link_text = mask_code_spans(line);
                for cap in md_link_re.captures_iter(&link_text) {
                    let raw_target = cap[1].trim();
                    let target = raw_target
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_matches(|c| c == '<' || c == '>');
                    if target.is_empty()
                        || target.starts_with("http://")
                        || target.starts_with("https://")
                        || ["mailto:", "tel:", "data:", "javascript:"]
                            .iter()
                            .any(|scheme| {
                                target
                                    .get(..scheme.len())
                                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
                            })
                        || target.starts_with('#')
                    {
                        continue;
                    }
                    let path_part = target
                        .split(['#', '?'])
                        .next()
                        .unwrap_or(target)
                        .replace("%20", " ");
                    if path_part.is_empty() {
                        continue;
                    }
                    let resolved = path.parent().unwrap_or(root).join(path_part);
                    if !resolved.exists() {
                        issues.push(ReportIssue {
                            severity: crate::report::Severity::Error,
                            source: "doc",
                            reason: String::new(),
                            file: rel.clone(),
                            rule: "broken_link".into(),
                            line: line_no,
                            detail: format!(
                                "line {line_no}: relative link `{target}` does not exist"
                            ),
                        });
                    }
                }
            }

            if cfg.doc_lint.check_backtick_paths && !line.contains("<!-- path-ok -->") {
                for cap in backtick_re.captures_iter(line) {
                    let token = cap[1].trim();
                    if let Some(candidate) = extract_repo_path_candidate(token, &top_dirs) {
                        let exists_from_root = root.join(candidate).exists();
                        let exists_from_doc =
                            path.parent().is_some_and(|p| p.join(candidate).exists());
                        if !exists_from_root && !exists_from_doc {
                            issues.push(ReportIssue {
                                severity: crate::report::Severity::Error,
                                source: "doc",
                                reason: String::new(),
                                file: rel.clone(),
                                rule: "broken_path".into(),
                                line: line_no,
                                detail: format!(
                                    "line {line_no}: path `{token}` does not exist in repo"
                                ),
                            });
                        }
                    }
                }
            }
        }
    }

    Ok((files.len(), issues))
}

fn mask_code_spans(line: &str) -> String {
    let mut runs = Vec::new();
    let mut bytes = line.bytes().enumerate().peekable();
    while let Some((start, byte)) = bytes.next() {
        if byte != b'`' {
            continue;
        }
        let mut end = start + 1;
        while bytes.next_if(|&(_, byte)| byte == b'`').is_some() {
            end += 1;
        }
        runs.push(start..end);
    }
    let mut masked = line.as_bytes().to_vec();
    let mut index = 0;
    while let Some(open) = runs.get(index) {
        index += 1;
        if let Some(close) = runs[index..]
            .iter()
            .position(|close| close.len() == open.len())
        {
            let close = index + close;
            masked[open.start..runs[close].end].fill(b' ');
            index = close + 1;
        }
    }
    String::from_utf8(masked).expect("masking complete UTF-8 spans preserves UTF-8")
}

pub fn run_doc_lint(root: &Path, cfg: &Config, index: &RepoIndex) -> Result<(), String> {
    let (file_count, issues) = collect_doc_lint_issues(root, cfg, index)?;
    if issues.is_empty() {
        println!(
            "doc-lint: {file_count} doc(s) ok (symbols indexed: {}) ✓",
            index.symbol_names.len()
        );
        return Ok(());
    }

    for iss in &issues {
        eprintln!("{}", crate::seclint::redact(&iss.text()));
    }
    Err(format!("doc-lint found {} issue(s)", issues.len()))
}

struct DocFile {
    preferred: (bool, PathBuf),
    names: Vec<String>,
}

fn doc_globs(patterns: &[String]) -> Result<globset::GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = Glob::new(pat).map_err(|e| format!("invalid doc_lint glob `{pat}`: {e}"))?;
        builder.add(glob);
    }
    builder.build().map_err(|e| e.to_string())
}

fn collect_doc_files(
    root: &Path,
    include: &[String],
    exclude: &[String],
) -> Result<Vec<DocFile>, String> {
    let included = doc_globs(include)?;
    let excluded = doc_globs(exclude)?;
    if include.is_empty() {
        return Ok(Vec::new());
    }

    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let mut matched = std::collections::BTreeMap::new();
    for entry in crate::sources::walk(root, root, &ignore) {
        let Ok(entry) = entry else { continue };
        let symlink = entry.file_type().is_symlink();
        if !(entry.file_type().is_file() || symlink && entry.path().is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if included.is_match(&rel_str) && !excluded.is_match(&rel_str) {
            let canonical = entry
                .path()
                .canonicalize()
                .map_err(|e| format!("cannot resolve {}: {e}", entry.path().display()))?;
            let candidate = (symlink, entry.path().to_path_buf());
            let doc = matched.entry(canonical).or_insert_with(|| DocFile {
                preferred: candidate.clone(),
                names: Vec::new(),
            });
            doc.names.push(rel_str);
            if candidate < doc.preferred {
                doc.preferred = candidate;
            }
        }
    }
    let mut out: Vec<_> = matched.into_values().collect();
    out.sort_by(|a, b| a.preferred.1.cmp(&b.preferred.1));

    Ok(out)
}

fn parse_frontmatter_anchors(content: &str) -> (Vec<String>, usize) {
    let lines: Vec<&str> = content.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (Vec::new(), 1);
    }
    let mut end_idx = None;
    for (i, l) in lines.iter().enumerate().skip(1) {
        if l.trim() == "---" {
            end_idx = Some(i);
            break;
        }
    }
    let Some(end) = end_idx else {
        return (Vec::new(), 1);
    };

    let mut anchors = Vec::new();
    let mut in_anchors_list = false;
    for line in &lines[1..end] {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("anchors:") {
            let rest = rest.trim();
            if rest.starts_with('[') && rest.ends_with(']') {
                in_anchors_list = false;
                let inner = &rest[1..rest.len() - 1];
                for item in inner.split(',') {
                    let s = item.trim().trim_matches(|c| c == '"' || c == '\'');
                    if !s.is_empty() {
                        anchors.push(s.to_string());
                    }
                }
            } else if rest.is_empty() {
                in_anchors_list = true;
            }
        } else if in_anchors_list {
            if let Some(item) = t.strip_prefix("- ") {
                let s = item.trim().trim_matches(|c| c == '"' || c == '\'');
                if !s.is_empty() {
                    anchors.push(s.to_string());
                }
            } else if !t.is_empty() && !t.starts_with('#') {
                in_anchors_list = false;
            }
        }
    }

    (anchors, end + 2)
}

fn extract_repo_path_candidate<'a>(
    token: &'a str,
    top_dirs: &std::collections::BTreeSet<String>,
) -> Option<&'a str> {
    if token.is_empty()
        || token.contains(char::is_whitespace)
        || token.starts_with('/')
        || token.starts_with("./")
        || token.starts_with("http://")
        || token.starts_with("https://")
        || token.contains('*')
        || token.contains('{')
        || token.contains('}')
        || token.contains('<')
        || token.contains('>')
        || token.contains("..")
        || token.contains(':')
        || token.contains('?')
        || token.contains('=')
        || token.contains('$')
    {
        return None;
    }
    let clean = token.trim_end_matches('/');
    let (first, rest) = clean.split_once('/')?;
    if rest.is_empty() || !top_dirs.contains(first) {
        return None;
    }
    Some(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inline_and_block_anchors() {
        let inline = "---\nanchors: [Server, Handler(), \"Config\"]\n---\nbody\n";
        let (a, start) = parse_frontmatter_anchors(inline);
        assert_eq!(a, vec!["Server", "Handler()", "Config"]);
        assert_eq!(start, 4);

        let block = "---\nanchors:\n  - Foo\n  - Bar\nother: 1\n---\nbody\n";
        let (b, start2) = parse_frontmatter_anchors(block);
        assert_eq!(b, vec!["Foo", "Bar"]);
        assert_eq!(start2, 7);
    }

    #[test]
    fn filters_backtick_path_candidates_precisely() {
        let dirs: std::collections::BTreeSet<String> = ["internal", "web", "docs"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            extract_repo_path_candidate("internal/api/api.go", &dirs),
            Some("internal/api/api.go")
        );
        assert_eq!(
            extract_repo_path_candidate("web/src/routes/", &dirs),
            Some("web/src/routes")
        );
        // Non-repo paths, API routes, globs, MIME types are ignored
        assert_eq!(extract_repo_path_candidate("/api/ws", &dirs), None);
        assert_eq!(extract_repo_path_candidate("application/json", &dirs), None);
        assert_eq!(extract_repo_path_candidate("internal/agent/*", &dirs), None);
        assert_eq!(extract_repo_path_candidate("docs/01..31-*.md", &dirs), None);
    }

    #[test]
    fn catches_all_doc_lint_violation_classes() {
        let tmp = std::env::temp_dir().join(format!("repokit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("internal/api")).unwrap();
        fs::write(
            tmp.join("internal/api/api.go"),
            "package api\ntype Server struct{}\n",
        )
        .unwrap();

        let bad_agents = "---\nanchors: [Server, GhostSymbol]\n---\n# Title\nSee [missing](no-such-file.md)\nAlso `internal/api/deleted.go` and internal/api/api.go:42\nline4\nline5\nline6\n";
        fs::write(tmp.join("AGENTS.md"), bad_agents).unwrap();

        let cfg = Config {
            project: crate::config::ProjectConfig {
                name: "test".into(),
                summary: String::new(),
            },
            codemap: crate::config::CodemapConfig {
                include_dirs: vec!["internal".into()],
                ..Default::default()
            },
            frontend: Default::default(),
            doc_lint: crate::config::DocLintConfig {
                include: vec!["AGENTS.md".into()],
                exclude: Vec::new(),
                forbid_line_refs: true,
                check_relative_links: true,
                check_anchors: true,
                check_backtick_paths: true,
                max_agents_lines: Some(5),
                max_domain_agents_lines: Some(5),
            },
            arch_lint: Default::default(),
            audit: Default::default(),
            impact: Default::default(),
            doctor: Default::default(),
            release_notes: None,
            onboarding_tours: Default::default(),
        };
        let idx = crate::indexer::build_index(&tmp, &cfg.codemap).unwrap();
        let err = run_doc_lint(&tmp, &cfg, &idx).unwrap_err();
        // Should catch all 5: agents_bloat, broken_anchor, broken_link, broken_path, line_ref
        assert!(err.contains("5 issue(s)"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&tmp);
    }
    #[cfg(unix)]
    #[test]
    fn follows_matching_file_symlinks_and_checks_canonical_file_once() {
        let root = std::env::temp_dir().join(format!("repokit-doc-symlink-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("AGENTS.md"), "# Agent instructions").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
        std::os::unix::fs::symlink(".", root.join("loop")).unwrap();
        assert_eq!(
            collect_doc_files(&root, &["CLAUDE.md".into()], &[])
                .unwrap()
                .into_iter()
                .map(|doc| doc.preferred.1)
                .collect::<Vec<_>>(),
            vec![root.join("CLAUDE.md")]
        );
        assert_eq!(
            collect_doc_files(&root, &["**/*.md".into()], &[])
                .unwrap()
                .into_iter()
                .map(|doc| doc.preferred.1)
                .collect::<Vec<_>>(),
            vec![root.join("AGENTS.md")]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
