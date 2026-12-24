use crate::archlint::build_globset;
use crate::archlint::ArchViolation;
use crate::config::{CodemapConfig, DuplicateLintConfig};
use crate::indexer::language_for_ext;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::hash::{BuildHasher, RandomState};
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
    if !(0.5..=1.0).contains(&cfg.similarity) {
        return Err("arch_lint.duplicates.similarity must be between 0.5 and 1.0".into());
    }
    let allow_set = build_globset(&cfg.allow_files)?;
    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let mut functions = Vec::new();
    let mut seen = HashSet::new();

    for inc in &codemap_cfg.include_dirs {
        let base = root.join(inc);
        if !base.exists() {
            continue;
        }
        for entry in WalkDir::new(&base)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                e.file_name().to_str() != Some(".git") && !ignore.is_ignored_path(root, e.path())
            })
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            let Some(ts_lang) = language_for_ext(ext) else {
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
                || !seen.insert(rel.clone())
            {
                continue;
            }
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };
            collect_file_functions(ext, &ts_lang, &rel, &src, cfg, &mut functions)?;
        }
    }

    if cfg.similarity < 1.0 {
        return Ok(similar_functions(&functions, cfg.similarity));
    }
    let mut buckets: BTreeMap<String, Vec<&FnOccurrence>> = BTreeMap::new();
    for (tokens, function) in &functions {
        buckets.entry(tokens.join("|")).or_default().push(function);
    }
    let mut violations = Vec::new();
    for group in buckets.values() {
        let first = group[0];
        for dup in &group[1..] {
            violations.push(duplicate(dup, first, None));
        }
    }
    Ok(violations)
}

fn duplicate(dup: &FnOccurrence, first: &FnOccurrence, similarity: Option<f64>) -> ArchViolation {
    let relation = similarity.map_or_else(
        || "duplicates".to_owned(),
        |score| format!("is {:.0}% similar to", score * 100.0),
    );
    ArchViolation {
        rule: "duplicate-fn".into(),
        file: dup.file.clone(),
        line: dup.line,
        detail: format!(
            "`{}` ({} lines) {relation} `{}` at {}:{}",
            dup.name, dup.lines, first.name, first.file, first.line
        ),
        reason: "extract shared helper instead of duplicating logic".into(),
    }
}

fn similar_functions(
    functions: &[(Vec<String>, FnOccurrence)],
    threshold: f64,
) -> Vec<ArchViolation> {
    let hasher = RandomState::new();
    let signatures: Vec<HashSet<u64>> = functions
        .iter()
        .map(|(tokens, _)| {
            let body = &tokens[1..];
            body.windows(body.len().clamp(1, 5))
                .map(|window| hasher.hash_one(window))
                .collect()
        })
        .collect();
    let mut violations = Vec::new();
    for (i, current) in signatures.iter().enumerate() {
        let mut best = None;
        for (j, previous) in signatures[..i].iter().enumerate() {
            if functions[i].0[0] != functions[j].0[0] || current.is_empty() || previous.is_empty() {
                continue;
            }
            let (small, big) = if current.len() < previous.len() {
                (current, previous)
            } else {
                (previous, current)
            };
            // The smaller shingle count divided by the larger bounds Jaccard.
            if (small.len() as f64) < big.len() as f64 * threshold {
                continue;
            }
            let shared = small.intersection(big).count();
            let score = shared as f64 / (small.len() + big.len() - shared) as f64;
            if score >= threshold && best.is_none_or(|(_, old)| score > old) {
                best = Some((j, score));
            }
        }
        if let Some((j, score)) = best {
            violations.push(duplicate(&functions[i].1, &functions[j].1, Some(score)));
        }
    }
    violations
}

fn collect_file_functions(
    ext: &str,
    ts_lang: &tree_sitter::Language,
    rel: &str,
    src: &str,
    cfg: &DuplicateLintConfig,
    functions: &mut Vec<(Vec<String>, FnOccurrence)>,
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
            if span >= cfg.min_lines {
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
                    if effective_lines >= cfg.min_lines {
                        let sig = normalize_ast(ext, body_node, src, cfg.normalize_literals);
                        functions.push((
                            sig,
                            FnOccurrence {
                                file: rel.to_string(),
                                name,
                                line: node.start_position().row + 1,
                                lines: effective_lines,
                            },
                        ));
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

fn normalize_ast(ext: &str, body: Node<'_>, src: &str, literals: bool) -> Vec<String> {
    let mut tokens = vec![ext.to_string()];
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        if kind.contains("comment") {
            continue;
        }
        let literal = if literals {
            match kind {
                "interpreted_string_literal"
                | "raw_string_literal"
                | "rune_literal"
                | "string_literal"
                | "char_literal"
                | "string_fragment"
                | "string_content"
                | "escape_sequence" => Some("$STR"),
                "string" | "template_string" => {
                    let mut cursor = n.walk();
                    let interpolated = n.named_children(&mut cursor).any(|child| {
                        matches!(child.kind(), "interpolation" | "template_substitution")
                    });
                    (!interpolated).then_some("$STR")
                }
                "int_literal" | "float_literal" | "imaginary_literal" | "number" | "integer"
                | "float" | "integer_literal" => Some("$NUM"),
                _ => None,
            }
        } else {
            None
        };
        if let Some(token) = literal {
            tokens.push(token.into());
        } else if n.child_count() == 0 {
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
    tokens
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
            ..Default::default()
        };
        let v = check_duplicates(&tmp, &cfg, &cm).unwrap();
        assert_eq!(v.len(), 1, "expected 1 duplicate, got {v:?}");
        assert_eq!(v[0].rule, "duplicate-fn");
        let _ = fs::remove_dir_all(&tmp);
    }
    #[test]
    fn literal_normalization_is_opt_in() {
        let source = r#"
function one() {
    log("first", 1);
    return 3;
}
function two() {
    log("second", 2);
    return 4;
}
"#;
        let lang = language_for_ext("ts").unwrap();
        let mut functions = Vec::new();
        let mut cfg = DuplicateLintConfig {
            min_lines: 2,
            ..Default::default()
        };
        collect_file_functions("ts", &lang, "src/test.ts", source, &cfg, &mut functions).unwrap();
        assert_ne!(functions[0].0, functions[1].0);
        cfg.normalize_literals = true;
        functions.clear();
        collect_file_functions("ts", &lang, "src/test.ts", source, &cfg, &mut functions).unwrap();
        assert_eq!(functions[0].0, functions[1].0);
    }

    #[test]
    fn fuzzy_duplicates_find_small_edits_but_skip_different_functions() {
        let body = r#"
let sum = 0;
const values = [1, 2, 3];
for (const value of values) {
    if (value > 0) { sum += value * 2; }
    else { sum -= value; }
}
const pair = [sum, values.length];
if (sum > 100) { throw new Error("limit"); }
const options = { value: sum, count: pair[1], valid: true };
return [options.count, options.value, ...values];
"#;
        let source = format!(
            "function one() {{ {body} }} function two() {{ {} }} function different() {{\n return 'other';\n throw 1;\n }}",
            body.replace("sum -= value", "sum += value")
        );
        let mut functions = Vec::new();
        let cfg = DuplicateLintConfig {
            min_lines: 2,
            similarity: 0.85,
            ..Default::default()
        };
        collect_file_functions(
            "ts",
            &language_for_ext("ts").unwrap(),
            "src/test.ts",
            &source,
            &cfg,
            &mut functions,
        )
        .unwrap();
        assert_eq!(functions.len(), 3);
        let found = similar_functions(&functions, cfg.similarity);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].detail.contains("% similar to"));
        assert!(!found[0].detail.contains("different"));
        assert!(similar_functions(&functions, 1.0).is_empty());
    }
    #[test]
    fn normalizes_interpolated_text_without_removing_expressions() {
        for (ext, functions) in [
            (
                "ts",
                [
                    "function sample(x: number) { return `value=${x ** 2}`; }",
                    "function sample(x: number) { return `changed=${x ** 3}`; }",
                    "function sample(x: number) { return `value=${compute(x)}`; }",
                    "function sample(x: number) { return 'fixed'; }",
                ],
            ),
            (
                "py",
                [
                    "def sample(x):\n    return f'value={x ** 2}'\n",
                    "def sample(x):\n    return f'changed={x ** 3}'\n",
                    "def sample(x):\n    return f'value={compute(x)}'\n",
                    "def sample(x):\n    return 'fixed'\n",
                ],
            ),
        ] {
            let mut normalized = Vec::new();
            for source in functions {
                collect_file_functions(
                    ext,
                    &language_for_ext(ext).unwrap(),
                    "test",
                    source,
                    &DuplicateLintConfig {
                        min_lines: 1,
                        normalize_literals: true,
                        ..Default::default()
                    },
                    &mut normalized,
                )
                .unwrap();
            }
            assert_eq!(normalized[0].0, normalized[1].0);
            assert_ne!(normalized[0].0, normalized[2].0);
            assert_ne!(normalized[0].0, normalized[3].0);
        }
    }
}
