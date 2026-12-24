use crate::archlint::ArchViolation;
use crate::config::{CodemapConfig, CommentLintConfig};
use globset::{Glob, GlobSetBuilder};
use regex::Regex;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

const DIRECTIVE_PREFIXES: &[&str] = &[
    "go:",
    "nolint",
    "eslint-",
    "@ts-",
    "ts-ignore",
    "ts-expect-error",
    "ts-nocheck",
    "prettier-ignore",
    "biome-ignore",
    "noqa",
    "type:",
    "pyright:",
    "pylint:",
    "fmt:",
    "rustfmt::",
    "clippy::",
    "arch-ok",
    "comment-ok",
    "ref-line-ok",
    "path-ok",
    "Code generated",
    "DO NOT EDIT",
    "GENERATED",
    "+goose",
    "+build",
];

pub fn check_comments(
    root: &Path,
    cfg: &CommentLintConfig,
    codemap_cfg: &CodemapConfig,
) -> Result<Vec<ArchViolation>, String> {
    let mut allow_builder = GlobSetBuilder::new();
    for p in &cfg.allow_files {
        let g = Glob::new(p).map_err(|e| format!("invalid comment allow_files glob `{p}`: {e}"))?;
        allow_builder.add(g);
    }
    let allow_set = allow_builder.build().map_err(|e| e.to_string())?;

    let banner_re =
        Regex::new(r"^[=\-*#~─━]{4,}|[=\-*#~─━]{4,}$|^[=\-*#~─━]{3,}\s+.+\s+[=\-*#~─━]{3,}$")
            .map_err(|e| e.to_string())?;
    let doc_path_re =
        Regex::new(r"\b(docs/[a-zA-Z0-9_./-]+\.md|contracts/[a-zA-Z0-9_./-]+\.(?:ya?ml|json))\b")
            .map_err(|e| e.to_string())?;
    let adr_ref_re = Regex::new(r"\bADR-(\d{4})\b").map_err(|e| e.to_string())?;

    // Collect existing ADR numbers once if docs/adr (or configured adrs_dir) exists
    let mut existing_adrs = std::collections::BTreeSet::new();
    if let Some(adrs_dir) = &codemap_cfg.adrs_dir {
        if let Ok(entries) = fs::read_dir(root.join(adrs_dir)) {
            let num_re = Regex::new(r"^(\d+)-").map_err(|e| e.to_string())?;
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(cap) = num_re.captures(&name) {
                    if let Ok(n) = cap[1].parse::<u32>() {
                        existing_adrs.insert(n);
                    }
                }
            }
        }
    }

    let mut violations = Vec::new();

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
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "go" | "ts" | "tsx" | "mts" | "py" | "rs") {
                continue;
            }
            let Ok(rel_path) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            if codemap_cfg
                .exclude_patterns
                .iter()
                .any(|p| rel.contains(p.as_str()))
                || allow_set.is_match(&rel)
            {
                continue;
            }
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };
            let is_py = ext == "py";
            lint_file_comments(
                root,
                &rel,
                &src,
                is_py,
                cfg,
                codemap_cfg.adrs_dir.is_some(),
                &existing_adrs,
                &banner_re,
                &doc_path_re,
                &adr_ref_re,
                &mut violations,
            );
        }
    }

    Ok(violations)
}

#[allow(clippy::too_many_arguments)]
fn lint_file_comments(
    root: &Path,
    rel: &str,
    src: &str,
    is_py: bool,
    cfg: &CommentLintConfig,
    has_adrs_dir: bool,
    existing_adrs: &std::collections::BTreeSet<u32>,
    banner_re: &Regex,
    doc_path_re: &Regex,
    adr_ref_re: &Regex,
    violations: &mut Vec<ArchViolation>,
) {
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let raw = lines[i];
        let Some((indent, body, is_doc_syntax)) = parse_comment_line(raw, is_py) else {
            i += 1;
            continue;
        };

        // Gather a contiguous comment block
        let block_start = i;
        let mut block_lines = vec![(i + 1, indent, body, is_doc_syntax)];
        i += 1;
        while i < lines.len() {
            if let Some((ind2, b2, doc2)) = parse_comment_line(lines[i], is_py) {
                block_lines.push((i + 1, ind2, b2, doc2));
                i += 1;
            } else {
                break;
            }
        }

        // Ignore block if any line opts out explicitly
        if block_lines
            .iter()
            .any(|(_, _, b, _)| b.contains("comment-ok") || b.contains("arch-ok"))
        {
            continue;
        }

        // 1. Max consecutive comment block lines
        if let Some(max_lines) = cfg.max_block_lines {
            if block_lines.len() > max_lines {
                violations.push(ArchViolation {
                    rule: "comment-block-size".to_string(),
                    file: rel.to_string(),
                    line: block_start + 1,
                    detail: format!(
                        "comment block has {} lines (max: {max_lines})",
                        block_lines.len()
                    ),
                    reason: "move long explanations to ADR/docs and keep code comments concise"
                        .to_string(),
                });
            }
        }

        // 2. Banner separators + 3. Dead doc/ADR references
        for &(line_no, _, text, _) in &block_lines {
            if cfg.forbid_banners && banner_re.is_match(text) {
                violations.push(ArchViolation {
                    rule: "comment-banner".to_string(),
                    file: rel.to_string(),
                    line: line_no,
                    detail: "visual banner separator comment".to_string(),
                    reason: "avoid section divider banners in code".to_string(),
                });
            }
            if cfg.check_doc_refs {
                for cap in doc_path_re.captures_iter(text) {
                    let doc_ref = &cap[1];
                    if !root.join(doc_ref).exists() {
                        violations.push(ArchViolation {
                            rule: "comment-dead-doc-ref".to_string(),
                            file: rel.to_string(),
                            line: line_no,
                            detail: format!("comment references missing path `{doc_ref}`"),
                            reason: "remove or update stale doc reference".to_string(),
                        });
                    }
                }
                if has_adrs_dir {
                    for cap in adr_ref_re.captures_iter(text) {
                        if let Ok(num) = cap[1].parse::<u32>() {
                            if !existing_adrs.contains(&num) {
                                violations.push(ArchViolation {
                                    rule: "comment-dead-adr-ref".to_string(),
                                    file: rel.to_string(),
                                    line: line_no,
                                    detail: format!("comment references missing `ADR-{num:04}`"),
                                    reason: "remove or update stale ADR reference".to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }

        // 4. Optional strict inline tag requirement (for indented comments inside function bodies)
        if !cfg.require_inline_tags.is_empty() {
            let (first_line, first_indent, first_text, first_is_doc) = block_lines[0];
            let is_inline = first_indent > 0 && !first_is_doc;
            if is_inline && !first_text.is_empty() && !is_directive(first_text) {
                let has_tag = cfg
                    .require_inline_tags
                    .iter()
                    .any(|tag| first_text.starts_with(tag.as_str()));
                if !has_tag {
                    violations.push(ArchViolation {
                        rule: "comment-tag".to_string(),
                        file: rel.to_string(),
                        line: first_line,
                        detail: format!(
                            "inline comment missing required tag ({}): `{}`",
                            cfg.require_inline_tags.join("|"),
                            truncate(first_text, 60)
                        ),
                        reason: "inline comments must state WHY/INVARIANT/SECURITY or be removed"
                            .to_string(),
                    });
                }
            }
        }
    }
}

fn parse_comment_line(raw: &str, is_py: bool) -> Option<(usize, &str, bool)> {
    let trimmed = raw.trim_start();
    let indent = raw.len() - trimmed.len();
    if is_py {
        if let Some(rest) = trimmed.strip_prefix('#') {
            return Some((indent, rest.trim(), false));
        }
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("///") {
        return Some((indent, rest.trim(), true));
    }
    if let Some(rest) = trimmed.strip_prefix("//!") {
        return Some((indent, rest.trim(), true));
    }
    if let Some(rest) = trimmed.strip_prefix("//") {
        return Some((indent, rest.trim(), false));
    }
    None
}

fn is_directive(text: &str) -> bool {
    DIRECTIVE_PREFIXES.iter().any(|p| text.starts_with(p))
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let t: String = s.chars().take(max_chars).collect();
        format!("{t}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_comment_tags_banners_and_block_limit() {
        let tmp = std::env::temp_dir().join(format!("repokit-comments-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join("docs/adr")).unwrap();
        fs::write(tmp.join("docs/adr/0086-v2.md"), "# ADR-0086\n").unwrap();

        let sample = "\
// Package s handles core logic (top-level doc is allowed).
package s

func Run() {
    // WHY: keep order deterministic
    // continuation line does not need tag
    // increment counter
    // === HELPERS ===
    //go:noinline
    // See docs/missing.md and ADR-0002
}
";
        fs::write(tmp.join("src/s.go"), sample).unwrap();

        let cm = CodemapConfig {
            include_dirs: vec!["src".into()],
            adrs_dir: Some("docs/adr".into()),
            ..Default::default()
        };
        let cfg = CommentLintConfig {
            max_block_lines: Some(3),
            forbid_banners: true,
            check_doc_refs: true,
            require_inline_tags: vec!["WHY:".into(), "INVARIANT:".into()],
            allow_files: vec![],
        };

        let v = check_comments(&tmp, &cfg, &cm).unwrap();
        let rules: Vec<&str> = v.iter().map(|x| x.rule.as_str()).collect();
        assert!(rules.contains(&"comment-block-size"), "got {rules:?}");
        assert!(rules.contains(&"comment-banner"), "got {rules:?}");
        assert!(rules.contains(&"comment-dead-doc-ref"), "got {rules:?}");
        assert!(rules.contains(&"comment-dead-adr-ref"), "got {rules:?}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn enforces_inline_tag_on_standalone_untagged_comment() {
        let tmp = std::env::temp_dir().join(format!("repokit-ctag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        let sample = "\
package s

func Run() {
    // WHY: valid tagged comment
    x := 1
    // increment counter
    _ = x
}
";
        fs::write(tmp.join("src/s.go"), sample).unwrap();
        let cm = CodemapConfig {
            include_dirs: vec!["src".into()],
            ..Default::default()
        };
        let cfg = CommentLintConfig {
            max_block_lines: None,
            forbid_banners: false,
            check_doc_refs: false,
            require_inline_tags: vec!["WHY:".into(), "SECURITY:".into()],
            allow_files: vec![],
        };
        let v = check_comments(&tmp, &cfg, &cm).unwrap();
        assert_eq!(
            v.len(),
            1,
            "expected 1 untagged inline violation, got {v:?}"
        );
        assert_eq!(v[0].rule, "comment-tag");
        let _ = fs::remove_dir_all(&tmp);
    }
}
