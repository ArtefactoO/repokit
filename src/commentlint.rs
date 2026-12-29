use crate::archlint::build_globset;
use crate::archlint::ArchViolation;
use crate::config::{CodemapConfig, CommentLintConfig};
use crate::docrefs::DocRefs;
use crate::gitdiff::Changes;
use crate::sources::language;
use regex::Regex;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use tree_sitter::Parser;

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
    changes: Option<&Changes>,
) -> Result<Vec<ArchViolation>, String> {
    let allow_set = build_globset(&cfg.allow_files)?;
    let references = DocRefs::new(root, codemap_cfg);
    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let mut seen = std::collections::BTreeSet::new();
    let mut violations = Vec::new();

    for inc in &codemap_cfg.include_dirs {
        let base = root.join(inc);
        if !base.exists() {
            continue;
        }
        for entry in crate::sources::walk(root, &base, &ignore).flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            let Some(language) = language(ext) else {
                continue;
            };
            let Ok(rel_path) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            if codemap_cfg
                .exclude_patterns
                .iter()
                .any(|p| rel.contains(p.as_str()))
                || allow_set.is_match(&rel)
                || changes.is_some_and(|c| !c.files.contains(&rel))
                || !seen.insert(rel.clone())
            {
                continue;
            }
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };
            let mut parser = Parser::new();
            parser.set_language(&language).map_err(|e| e.to_string())?;
            if let Some(tree) = parser.parse(&src, None) {
                let secrets = crate::seclint::secret_ranges(&src);
                for block in comment_blocks(tree.root_node(), &src) {
                    let ctx = CommentContext {
                        cfg,
                        references: &references,
                        check_adrs: codemap_cfg.adrs_dir.is_some(),
                        changes,
                        file: &rel,
                        python: ext == "py",
                        src: &src,
                        secrets: &secrets,
                    };
                    ctx.check(&block, &mut violations);
                }
            }
        }
    }

    Ok(violations)
}

static BANNER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[=\-*#~─━]{4,}|[=\-*#~─━]{4,}$|^[=\-*#~─━]{3,}\s+.+\s+[=\-*#~─━]{3,}$").unwrap()
});
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^(?:
         (?:func|fn|def|function)\s+\w+\s*(?:\[[^\]]+\]\s*)?\(
        |func\s*\([^)]*\)\s*\w+\s*\(
        |type\s+\w+\s+struct\b
        |return(?:\s+(?:[-+\w.]+|[^;]*[()'=\x22!<>+*/][^;]*))?;\s*$
        |(?:const|let|var)\s+(?:mut\s+)?\w+(?:\s*:\s*[^=]+)?\s*=\s*\S
        |export\s+(?:default\s+)?(?:function|const|class|type|interface)\s+\w+
        |import\s+.+\s+from\s+['\x22]
        |pub\s+(?:fn|struct|enum)\s+\w+
        |(?:if|for)\s*\(.+\)\s*\{
        |class\s+\w+(?:\s+(?:extends|implements)\s+\w+)?\s*\{
        |[\w.]+(?:\?\.)?!?\([^;]*\)\s*[;{]\s*$
        |[\w.]+\s*=\s*.+[;{]\s*$
        |\w+(?:\s*,\s*\w+)*\s*:=\s*\S
        |if\s+\w+\s*!=\s*nil\s*\{
    )",
    )
    .unwrap()
});

static PY_CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*\s*\([^;]*\)|[A-Za-z_]\w*\s*=\s*[^=;\s][^;]*)$")
        .unwrap()
});

struct Comment<'a> {
    line: usize,
    indent: usize,
    doc: bool,
    block: bool,
    trailing: bool,
    lines: Vec<&'a str>,
}

fn comment_blocks<'a>(root: tree_sitter::Node<'_>, src: &'a str) -> Vec<Comment<'a>> {
    let mut result: Vec<Comment<'_>> = Vec::new();
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        let text = &src[node.byte_range()];
        let pos = node.start_position();
        if matches!(node.kind(), "comment" | "line_comment" | "block_comment") {
            let prefix = &src[node.start_byte() - pos.column..node.start_byte()];
            let inline = !prefix.trim().is_empty();
            let (block, doc, lines) = if let Some(body) = text.strip_prefix("/*") {
                let body = body.strip_suffix("*/").unwrap_or(body);
                let body = if text.starts_with("/**") || text.starts_with("/*!") {
                    body.strip_prefix(['*', '!']).unwrap_or(body)
                } else {
                    body
                };
                (
                    true,
                    text.starts_with("/**") || text.starts_with("/*!"),
                    body.split('\n')
                        .map(|s| {
                            let s = s.trim();
                            s.strip_prefix("* ")
                                .unwrap_or(if matches!(s, "*" | "!") { &s[..0] } else { s })
                                .trim()
                        })
                        .collect(),
                )
            } else {
                let (body, doc) = parse_comment_line(text);
                if let Some(last) = result.last_mut() {
                    if !inline
                        && !last.trailing
                        && !last.block
                        && last.doc == doc
                        && last.indent == pos.column
                        && last.line + last.lines.len() == pos.row + 1
                    {
                        last.lines.push(body);
                        continue;
                    }
                }
                (false, doc, vec![body])
            };
            result.push(Comment {
                line: pos.row + 1,
                indent: pos.column,
                doc,
                block,
                trailing: inline,
                lines,
            });
            continue;
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        nodes.extend(children.into_iter().rev());
    }
    result
}

fn parse_comment_line(text: &str) -> (&str, bool) {
    for marker in ["///", "//!"] {
        if let Some(body) = text.strip_prefix(marker) {
            return (body.trim(), true);
        }
    }
    (
        text.strip_prefix("//")
            .or_else(|| text.strip_prefix('#'))
            .unwrap_or(text)
            .trim(),
        false,
    )
}

struct CommentContext<'a> {
    cfg: &'a CommentLintConfig,
    references: &'a DocRefs<'a>,
    check_adrs: bool,
    changes: Option<&'a Changes>,
    file: &'a str,
    python: bool,
    src: &'a str,
    secrets: &'a [std::ops::Range<usize>],
}

impl CommentContext<'_> {
    fn excerpt(&self, text: &str) -> String {
        let offset = text.as_ptr() as usize - self.src.as_ptr() as usize;
        truncate(
            &crate::seclint::redact_slice(text, offset, self.secrets),
            60,
        )
    }

    fn check(&self, block: &Comment<'_>, violations: &mut Vec<ArchViolation>) {
        if block
            .lines
            .iter()
            .any(|text| text.contains("comment-ok") || text.contains("arch-ok"))
        {
            return;
        }

        let changed = |line| self.changes.is_none_or(|c| c.line_changed(self.file, line));
        let mut add = |line, rule: &str, detail, reason: &str| {
            violations.push(ArchViolation {
                severity: crate::report::Severity::Error,
                rule: rule.into(),
                file: self.file.into(),
                line,
                detail,
                reason: reason.into(),
            });
        };
        let touched = (block.line..block.line + block.lines.len()).find(|&line| changed(line));
        if let Some(line) = touched {
            if self
                .cfg
                .max_block_lines
                .is_some_and(|max| block.lines.len() > max)
            {
                let max = self.cfg.max_block_lines.unwrap();
                add(
                    line,
                    "comment-block-size",
                    format!("comment block has {} lines (max: {max})", block.lines.len()),
                    "move long explanations to ADR/docs and keep code comments concise",
                );
            }
        }

        for (offset, &body) in block.lines.iter().enumerate() {
            let line = block.line + offset;
            if body.is_empty() || !changed(line) {
                continue;
            }
            if self.cfg.forbid_banners && BANNER.is_match(body) {
                add(
                    line,
                    "comment-banner",
                    "visual banner separator comment".into(),
                    "avoid section divider banners in code",
                );
            }
            if self.cfg.check_doc_refs {
                let safe_body = crate::seclint::redact_slice(
                    body,
                    body.as_ptr() as usize - self.src.as_ptr() as usize,
                    self.secrets,
                );
                for (reference, adr) in self.references.missing(&safe_body, self.check_adrs) {
                    let rule = if adr {
                        "comment-dead-adr-ref"
                    } else {
                        "comment-dead-doc-ref"
                    };
                    let label = if adr { "" } else { "path " };
                    add(
                        line,
                        rule,
                        format!("comment references missing {label}`{}`", reference.as_str()),
                        "remove or update stale doc reference",
                    );
                }
            }
            if self.cfg.forbid_commented_code
                && !block.doc
                && !is_directive(body)
                && (CODE.is_match(body) || self.python && PY_CODE.is_match(body))
            {
                add(
                    line,
                    "commented-code",
                    format!(
                        "comment appears to contain disabled code: `{}`",
                        self.excerpt(body)
                    ),
                    "remove disabled code or mark an intentional example with comment-ok",
                );
            }
        }

        if let Some((offset, &text)) = block
            .lines
            .iter()
            .enumerate()
            .find(|(_, text)| !text.is_empty())
        {
            let line = block.line + offset;
            if changed(line)
                && !block.trailing
                && block.indent > 0
                && !block.doc
                && !is_directive(text)
                && !self.cfg.require_inline_tags.is_empty()
                && !self
                    .cfg
                    .require_inline_tags
                    .iter()
                    .any(|tag| text.starts_with(tag))
            {
                add(
                    line,
                    "comment-tag",
                    format!(
                        "inline comment missing required tag ({}): `{}`",
                        self.cfg.require_inline_tags.join("|"),
                        self.excerpt(text)
                    ),
                    "inline comments must state WHY/INVARIANT/SECURITY or be removed",
                );
            }
        }
    }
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
            ..Default::default()
        };

        let v = check_comments(&tmp, &cfg, &cm, None).unwrap();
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
            ..Default::default()
        };
        let v = check_comments(&tmp, &cfg, &cm, None).unwrap();
        assert_eq!(
            v.len(),
            1,
            "expected 1 untagged inline violation, got {v:?}"
        );
        assert_eq!(v[0].rule, "comment-tag");
        let _ = fs::remove_dir_all(&tmp);
    }
    #[test]
    fn checks_block_comments_and_ignores_literals_examples_and_prose() {
        let root = std::env::temp_dir().join(format!("repokit-blocks-{}", std::process::id()));
        fs::create_dir_all(root.join("src")).unwrap();
        let sample = r#"
const text = "https://example.test/* const fake = 1; */";
const template = §/* docs/99 */§;
function run() {
    // return nil on timeout
    // if user is authenticated, continue
    // Состояние меняется только после сохранения в БД.
    // import configuration from the workspace before enabling the feature
    const n = 1; /* See docs/99 §5 */
    /*
     * === BANNER ===
     * let disabled = 1;
     * Здесь описано, почему значение по умолчанию безопасно.
     */
    /** A code example:
     * if (ready) {
     *   send();
     * }
     */
    /* nolint return false; */
    /* let allowed = 1; comment-ok */
}
"#;
        let sample = sample.replace("§/* docs/99 */§", "\x60/* docs/99 */\x60");
        fs::write(root.join("src/a.ts"), sample).unwrap();
        let cfg = CommentLintConfig {
            check_doc_refs: true,
            forbid_commented_code: true,
            forbid_banners: true,
            ..Default::default()
        };
        let codemap = CodemapConfig {
            include_dirs: vec!["src".into()],
            ..Default::default()
        };
        let violations = check_comments(&root, &cfg, &codemap, None).unwrap();
        assert_eq!(
            violations
                .iter()
                .map(|v| v.rule.as_str())
                .collect::<Vec<_>>(),
            ["comment-dead-doc-ref", "comment-banner", "commented-code"]
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recognizes_language_specific_disabled_code_without_matching_prose() {
        for prose in [
            "return early if already closed; this is intentional.",
            "return nil on timeout",
            "return to the main section;",
            "Получить(значение); затем обновить индекс.",
            "if user is authenticated, continue",
        ] {
            assert!(!CODE.is_match(prose) && !PY_CODE.is_match(prose), "{prose}");
        }
        for code in [
            "data, err := read()",
            "function f() { return false; }",
            "let mut x = Vec::new();",
            "println!(\"Привет\");",
            "return false;",
        ] {
            assert!(CODE.is_match(code), "{code}");
        }
        let source = "# print(\"🌟\")\n# a = 3\nprint(0)\n";
        let mut parser = Parser::new();
        parser.set_language(&language("py").unwrap()).unwrap();
        let tree = parser.parse(source, None).unwrap();
        let config = CodemapConfig::default();
        let refs = DocRefs::new(Path::new("."), &config);
        let cfg = CommentLintConfig {
            forbid_commented_code: true,
            ..Default::default()
        };
        let ctx = CommentContext {
            cfg: &cfg,
            references: &refs,
            check_adrs: false,
            changes: None,
            file: "a.py",
            python: true,
            src: source,
            secrets: &[],
        };
        let mut found = Vec::new();
        for block in comment_blocks(tree.root_node(), source) {
            ctx.check(&block, &mut found);
        }
        assert_eq!(found.len(), 2);
    }
}
