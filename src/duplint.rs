use crate::archlint::ArchViolation;
use crate::config::{CodemapConfig, DuplicateLintConfig};
use globset::{Glob, GlobSetBuilder};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use tree_sitter::{Node, Parser};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
struct FnOccurrence {
    file: String,
    name: String,
    line: usize,
    lines: usize,
}

pub fn check_duplicates(
    root: &Path,
    cfg: &DuplicateLintConfig,
    codemap_cfg: &CodemapConfig,
) -> Result<Vec<ArchViolation>, String> {
    if cfg.min_lines == 0 {
        return Ok(Vec::new());
    }
    let mut allow_b = GlobSetBuilder::new();
    for p in &cfg.allow_files {
        let g =
            Glob::new(p).map_err(|e| format!("invalid duplicates allow_files glob `{p}`: {e}"))?;
        allow_b.add(g);
    }
    let allow_set = allow_b.build().map_err(|e| e.to_string())?;

    let mut buckets: BTreeMap<String, Vec<FnOccurrence>> = BTreeMap::new();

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
            let Some(ts_lang) = lang_for_ext(ext) else {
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
            {
                continue;
            }
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };
            collect_file_functions(ext, &ts_lang, &rel, &src, cfg.min_lines, &mut buckets)?;
        }
    }

    let mut violations = Vec::new();
    for group in buckets.values() {
        if group.len() < 2 {
            continue;
        }
        let first = &group[0];
        for dup in &group[1..] {
            violations.push(ArchViolation {
                rule: "duplicate-fn".to_string(),
                file: dup.file.clone(),
                line: dup.line,
                detail: format!(
                    "`{}` ({} lines) duplicates `{}` at {}:{}",
                    dup.name, dup.lines, first.name, first.file, first.line
                ),
                reason: "extract shared helper instead of duplicating logic".to_string(),
            });
        }
    }

    Ok(violations)
}

fn lang_for_ext(ext: &str) -> Option<tree_sitter::Language> {
    match ext {
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        "ts" | "mts" => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        "tsx" => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        "py" => Some(tree_sitter_python::LANGUAGE.into()),
        "rs" => Some(tree_sitter_rust::LANGUAGE.into()),
        _ => None,
    }
}

fn collect_file_functions(
    ext: &str,
    ts_lang: &tree_sitter::Language,
    rel: &str,
    src: &str,
    min_lines: usize,
    buckets: &mut BTreeMap<String, Vec<FnOccurrence>>,
) -> Result<(), String> {
    let mut parser = Parser::new();
    parser
        .set_language(ts_lang)
        .map_err(|e| format!("tree-sitter init failed for {rel}: {e}"))?;
    let Some(tree) = parser.parse(src, None) else {
        return Ok(());
    };

    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if let Some((name, body_node)) = extract_function_node(node, src) {
            let start_row = body_node.start_position().row;
            let end_row = body_node.end_position().row;
            let span = end_row.saturating_sub(start_row) + 1;
            if span >= min_lines {
                let raw_text = node.utf8_text(src.as_bytes()).unwrap_or("");
                if !raw_text.contains("arch-ok") && !raw_text.contains("dup-ok") {
                    let effective_lines = raw_text
                        .lines()
                        .map(|l| l.trim())
                        .filter(|l| {
                            !l.is_empty()
                                && !l.starts_with("//")
                                && !l.starts_with('#')
                                && *l != "{"
                                && *l != "}"
                        })
                        .count();
                    if effective_lines >= min_lines {
                        let sig = normalize_ast(ext, body_node, src);
                        buckets.entry(sig).or_default().push(FnOccurrence {
                            file: rel.to_string(),
                            name,
                            line: node.start_position().row + 1,
                            lines: effective_lines,
                        });
                    }
                }
            }
            // Don't descend into nested closures to avoid double-reporting the same block
            continue;
        }
        let mut cursor = node.walk();
        for ch in node.children(&mut cursor) {
            stack.push(ch);
        }
    }

    Ok(())
}

fn extract_function_node<'a>(node: Node<'a>, src: &str) -> Option<(String, Node<'a>)> {
    match node.kind() {
        "function_declaration" | "method_declaration" | "function_definition" | "function_item" => {
            let name = node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                .unwrap_or("<anon>")
                .to_string();
            let body = node.child_by_field_name("body")?;
            Some((name, body))
        }
        "variable_declarator" => {
            let val = node.child_by_field_name("value")?;
            if matches!(val.kind(), "arrow_function" | "function_expression") {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                    .unwrap_or("<anon>")
                    .to_string();
                let body = val.child_by_field_name("body")?;
                return Some((name, body));
            }
            None
        }
        _ => None,
    }
}

fn normalize_ast(ext: &str, body: Node<'_>, src: &str) -> String {
    let mut tokens = vec![ext.to_string()];
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        if kind.contains("comment") {
            continue;
        }
        if n.child_count() == 0 {
            let tok = if matches!(
                kind,
                "identifier"
                    | "type_identifier"
                    | "field_identifier"
                    | "property_identifier"
                    | "shorthand_property_identifier"
            ) {
                "$ID".to_string()
            } else {
                let raw = n.utf8_text(src.as_bytes()).unwrap_or(kind);
                format!("{kind}:{raw}")
            };
            tokens.push(tok);
        } else {
            let mut cursor = n.walk();
            let children: Vec<Node<'_>> = n.children(&mut cursor).collect();
            for ch in children.into_iter().rev() {
                stack.push(ch);
            }
        }
    }
    tokens.join("|")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_structurally_identical_functions_with_renamed_vars() {
        let tmp = std::env::temp_dir().join(format!("repokit-dup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();

        let fn_a = "\
package s

func ProcessAlpha(items []int) int {
	total := 0
	for _, x := range items {
		if x > 0 {
			total += x * 2
		} else if x < 0 {
			total -= x
		} else {
			total += 1
		}
	}
	if total > 100 {
		return 100
	}
	return total
}
";
        let fn_b = "\
package s

func ProcessBeta(values []int) int {
	sum := 0
	for _, v := range values {
		if v > 0 {
			sum += v * 2
		} else if v < 0 {
			sum -= v
		} else {
			sum += 1
		}
	}
	if sum > 100 {
		return 100
	}
	return sum
}
";
        fs::write(tmp.join("src/a.go"), fn_a).unwrap();
        fs::write(tmp.join("src/b.go"), fn_b).unwrap();

        let cm = CodemapConfig {
            include_dirs: vec!["src".into()],
            ..Default::default()
        };
        let cfg = DuplicateLintConfig {
            min_lines: 10,
            allow_files: vec![],
        };
        let v = check_duplicates(&tmp, &cfg, &cm).unwrap();
        assert_eq!(v.len(), 1, "expected 1 duplicate, got {v:?}");
        assert_eq!(v[0].rule, "duplicate-fn");
        let _ = fs::remove_dir_all(&tmp);
    }
}
