use crate::archlint::{build_globset, ArchViolation};
use crate::sources::{self, arguments, closing, Source};
use regex::Regex;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::path::Path;
use tree_sitter::Node;

#[derive(Debug, Deserialize)]
pub struct RouteGuardRule {
    pub name: String,
    pub files: Vec<String>,
    pub route_pattern: String,
    pub require_any: Vec<String>,
    #[serde(default = "default_window")]
    pub window_lines: usize,
    #[serde(default)]
    pub allow_routes: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

fn default_window() -> usize {
    50
}

pub fn check(root: &Path, rules: &[RouteGuardRule]) -> Result<Vec<ArchViolation>, String> {
    let mut violations = Vec::new();
    if rules.is_empty() {
        return Ok(violations);
    }
    let files = sources::files(root, &[".".into()]);
    let handle = Regex::new(r"^(?:(\w+)\s*\.\s*)?(\w+)$").unwrap();
    for rule in rules {
        let context = format!("route_guards `{}`", rule.name);
        let globs = build_globset(&rule.files)?;
        let allow = build_globset(&rule.allow_routes)?;
        let route = crate::enumsync::capture_regex(
            &rule.route_pattern,
            &format!("{context} route_pattern"),
        )?;
        if rule.require_any.is_empty()
            || rule.window_lines == 0
            || rule.require_any.iter().any(String::is_empty)
        {
            return Err(format!("{context}: require_any must contain nonempty patterns and window_lines must be positive"));
        }
        let required: Vec<_> = rule
            .require_any
            .iter()
            .map(|pattern| {
                Regex::new(pattern).unwrap_or_else(|_| Regex::new(&regex::escape(pattern)).unwrap())
            })
            .collect();

        for file in files.iter().filter(|file| globs.is_match(file)) {
            let text = fs::read_to_string(root.join(file))
                .map_err(|err| format!("{context}: cannot read {file}: {err}"))?;
            let source = Source::parse(file, &text);
            let uncommented = source
                .as_ref()
                .map_or(text.as_str(), |source| source.uncommented.as_str());
            let code = source
                .as_ref()
                .map_or(text.as_str(), |source| source.code.as_str());
            let lines = sources::line_starts(&text);
            let line_at = |offset| lines.partition_point(|start| *start <= offset);
            let limit = |offset| {
                lines
                    .get(line_at(offset).saturating_add(rule.window_lines - 1))
                    .copied()
                    .unwrap_or(text.len())
            };
            let mut bodies = BTreeMap::new();
            if let Some(source) = &source {
                named_bodies(source.tree.root_node(), uncommented, &mut bodies);
            }
            let guarded = |range: Range<usize>| {
                required
                    .iter()
                    .any(|guard| guard.is_match(&code[range.clone()]))
            };
            for found in route.captures_iter(uncommented) {
                let Some(path) = found.get(1) else { continue };
                let entire = found.get(0).unwrap();
                // Route patterns match literals, but a registration cannot
                // start inside a literal.
                let start =
                    entire.start() + entire.as_str().len() - entire.as_str().trim_start().len();
                if code
                    .as_bytes()
                    .get(start)
                    .is_some_and(|byte| matches!(byte, b' ' | b'~'))
                    || allow.is_match(path.as_str())
                {
                    continue;
                }
                let line = line_at(start);
                let escaped = source.as_ref().is_some_and(|source| {
                    source.escaped(&text, start..entire.end(), &["guard-ok", "arch-ok"])
                });
                if escaped {
                    continue;
                }

                let mut end = limit(start);
                let mut named = false;
                if let Some(opening) = code[start..entire.end()]
                    .find('(')
                    .map(|offset| start + offset)
                {
                    if let Some(close) = closing(code, opening).filter(|close| *close < end) {
                        end = close + 1;
                        if let Some(arg) = arguments(code, opening, close).last() {
                            if let Some(reference) = handle.captures(code[arg.clone()].trim()) {
                                if let Some(body) =
                                    bodies.get(&reference[2]).filter(|bodies| bodies.len() == 1)
                                {
                                    let body = &body[0];
                                    named = guarded(body.start..body.end.min(limit(body.start)));
                                }
                            }
                        }
                    }
                }
                if let Some(source) = &source {
                    if let Some(decorated) = decorator_body(source, start, entire.end()) {
                        end = decorated.end.min(limit(start));
                    }
                }
                if named || guarded(start..end) {
                    continue;
                }

                violations.push(ArchViolation {
                    rule: format!("route-guard:{}", rule.name),
                    file: file.clone(),
                    line,
                    detail: format!("route `{}` is missing a required guard", path.as_str()),
                    reason: rule.reason.clone(),
                });
            }
        }
    }
    Ok(violations)
}

fn named_bodies(node: Node<'_>, text: &str, bodies: &mut BTreeMap<String, Vec<Range<usize>>>) {
    if matches!(
        node.kind(),
        "function_declaration" | "method_declaration" | "method_definition" | "function_definition"
    ) {
        if let (Some(name), Some(body)) = (
            node.child_by_field_name("name"),
            node.child_by_field_name("body"),
        ) {
            bodies
                .entry(text[name.byte_range()].to_owned())
                .or_default()
                .push(body.byte_range());
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        named_bodies(child, text, bodies);
    }
}

fn decorator_body(source: &Source, start: usize, end: usize) -> Option<Range<usize>> {
    let mut node = source
        .tree
        .root_node()
        .named_descendant_for_byte_range(start, end)?;
    loop {
        if node.kind() == "decorated_definition" {
            return node
                .child_by_field_name("definition")
                .map(|body| body.byte_range());
        }
        node = node.parent()?;
    }
}
