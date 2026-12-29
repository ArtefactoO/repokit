use crate::archlint::{build_globset, ArchViolation};
use crate::config::{default_true, CodemapConfig};
use crate::gitdiff::Changes;
use crate::sources::{self, arguments, closing, extension, Source};
use regex::Regex;
use serde::Deserialize;
use std::fs;
use std::path::Path;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_true")]
    pub forbid_fixed_sleep: bool,
    #[serde(default)]
    pub allow_files: Vec<String>,
    #[serde(default)]
    pub only_changed: bool,
}

pub fn is_test(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    match extension(file) {
        "go" => name.ends_with("_test.go"),
        "ts" | "tsx" | "js" | "jsx" | "mts" => {
            let stem = name.rsplit_once('.').unwrap().0;
            stem.ends_with(".test") || stem.ends_with(".spec")
        }
        "py" => name.starts_with("test_") || name.ends_with("_test.py"),
        "rs" => name.ends_with("_test.rs") || file.split('/').any(|part| part == "tests"),
        _ => false,
    }
}

pub fn check(
    root: &Path,
    codemap: &CodemapConfig,
    cfg: &Config,
    changes: Option<&Changes>,
) -> Result<Vec<ArchViolation>, String> {
    let allowed = build_globset(&cfg.allow_files)?;
    let mut violations = Vec::new();
    if !cfg.forbid_fixed_sleep {
        return Ok(violations);
    }
    let rules = [
        Regex::new(r"\btime\s*\.\s*Sleep\s*\(").unwrap(),
        Regex::new(r"\b(?:waitForTimeout|setTimeout)\s*\(").unwrap(),
        Regex::new(r"\b(?:time|asyncio)\s*\.\s*sleep\s*\(").unwrap(),
        Regex::new(r"\b(?:thread|tokio\s*::\s*time)\s*::\s*sleep\s*\(").unwrap(),
    ];

    for file in sources::files(root, &codemap.include_dirs) {
        if !is_test(&file)
            || allowed.is_match(&file)
            || changes.is_some_and(|changes| !changes.files.contains(&file))
        {
            continue;
        }
        let text =
            fs::read_to_string(root.join(&file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        let Some(source) = Source::parse(&file, &text) else {
            continue;
        };
        let rule = match extension(&file) {
            "go" => &rules[0],
            "py" => &rules[2],
            "rs" => &rules[3],
            _ => &rules[1],
        };
        for hit in rule.find_iter(&source.code) {
            let opening = hit.end() - 1;
            let Some(end) = closing(&source.code, opening) else {
                continue;
            };
            let args = arguments(&source.code, opening, end);
            let Some(first) = args.first().map(|range| source.code[range.clone()].trim()) else {
                continue;
            };
            let timeout = hit.as_str().starts_with("setTimeout");
            if timeout {
                let positive = sources::enclosing_call(&source, hit.range())
                    .and_then(|call| call.child_by_field_name("arguments"))
                    .and_then(|args| sources::children(args).get(1).copied())
                    .is_some_and(|delay| positive_js_number(delay, &text));
                if !positive {
                    continue;
                }
            } else {
                let zero = if extension(&file) == "rs" {
                    sources::enclosing_call(&source, hit.range())
                        .and_then(|call| call.child_by_field_name("arguments"))
                        .and_then(|args| sources::children(args).first().copied())
                        .is_some_and(|argument| zero_rust_duration(argument, &source.code))
                } else {
                    first.parse::<f64>() == Ok(0.0)
                };
                if zero {
                    continue;
                }
            }

            let line = source.line(hit.start());
            if source.escaped(&text, hit.start()..end + 1, &["test-ok", "arch-ok"]) {
                continue;
            }
            violations.push(ArchViolation {
                severity: crate::report::Severity::Error,
                rule: "fixed-test-sleep".into(),
                file: file.clone(),
                line,
                detail: "fixed sleep in test".into(),
                reason: "wait for the condition under test".into(),
            });
        }
    }
    Ok(violations)
}

fn zero_rust_duration(node: tree_sitter::Node<'_>, code: &str) -> bool {
    static ZERO: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^(?:\w+\s*::\s*)*Duration\s*::\s*ZERO$").unwrap());
    static CONSTRUCTOR: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^(?:\w+\s*::\s*)*Duration\s*::\s*from_(?:secs|millis)$").unwrap()
    });
    let node = sources::unparenthesized(node);
    match node.kind() {
        "scoped_identifier" => ZERO.is_match(&code[node.byte_range()]),
        "call_expression" => {
            let Some(function) = node.child_by_field_name("function") else {
                return false;
            };
            let Some(args) = node.child_by_field_name("arguments") else {
                return false;
            };
            let args = sources::children(args);
            matches!(args.as_slice(), [arg] if {
                let arg = sources::unparenthesized(*arg);
                arg.kind() == "integer_literal" && zero_rust_integer(&code[arg.byte_range()])
            }) && CONSTRUCTOR.is_match(&code[function.byte_range()])
        }
        _ => false,
    }
}

fn zero_rust_integer(text: &str) -> bool {
    static INTEGER: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^(?:0[box]_*)?0[0_]*(?:u64)?$").unwrap());
    INTEGER.is_match(text)
}

fn positive_js_number(mut node: tree_sitter::Node<'_>, text: &str) -> bool {
    node = sources::unparenthesized(node);
    if node.kind() == "unary_expression" && text[node.byte_range()].starts_with('+') {
        if let Some(argument) = node.child_by_field_name("argument") {
            node = sources::unparenthesized(argument);
        }
    }
    if node.kind() != "number" {
        return false;
    }
    let raw = text[node.byte_range()]
        .replace('_', "")
        .to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if let Some(digits) = raw.strip_prefix(prefix) {
            return digits.chars().all(|digit| digit.is_digit(radix))
                && digits.chars().any(|digit| digit != '0');
        }
    }
    raw.parse::<f64>().is_ok_and(|value| value > 0.0)
}

pub fn pyramid(root: &Path, codemap: &CodemapConfig) -> (usize, usize) {
    let (mut unit, mut integration) = (0, 0);
    for file in sources::files(root, &codemap.include_dirs) {
        if !is_test(&file) {
            continue;
        }
        if file
            .split('/')
            .any(|part| matches!(part, "e2e" | "integration" | "integration_tests"))
            || fs::read_to_string(root.join(&file))
                .is_ok_and(|text| text.contains("playwright") || text.contains("TEST_DATABASE_URL"))
        {
            integration += 1;
        } else {
            unit += 1;
        }
    }
    (unit, integration)
}
