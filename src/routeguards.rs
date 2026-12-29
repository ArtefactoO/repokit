use crate::archlint::{build_globset, ArchViolation};
use crate::gobindings::{binding_type, binding_value, go_type};
use crate::sources::{self, children, closing, descendants, Source};
use regex::Regex;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::path::Path;
use tree_sitter::Node;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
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

impl RouteGuardRule {
    pub fn required_patterns(&self) -> Result<Vec<Regex>, String> {
        let context = format!("route_guards `{}`", self.name);
        if self.require_any.is_empty() || self.window_lines == 0 {
            return Err(format!(
                "{context}: require_any must contain patterns and window_lines must be positive"
            ));
        }
        self.require_any
            .iter()
            .map(|pattern| {
                let re =
                    Regex::new(pattern).map_err(|err| format!("{context} require_any: {err}"))?;
                if re.is_match("") {
                    return Err(format!(
                        "{context} require_any: pattern matches the empty string"
                    ));
                }
                Ok(re)
            })
            .collect()
    }
}

fn default_window() -> usize {
    50
}

pub fn check(
    root: &Path,
    include_dirs: &[String],
    rules: &[RouteGuardRule],
) -> Result<Vec<ArchViolation>, String> {
    let mut violations = Vec::new();
    if rules.is_empty() {
        return Ok(violations);
    }
    let mut dirs = include_dirs.to_vec();
    dirs.push(".".into());
    let files = sources::files(root, &dirs);
    for rule in rules {
        let context = format!("route_guards `{}`", rule.name);
        let globs = build_globset(&rule.files)?;
        let allow = build_globset(&rule.allow_routes)?;
        let route = crate::enumsync::capture_regex(
            &rule.route_pattern,
            &format!("{context} route_pattern"),
        )?;
        let required = rule.required_patterns()?;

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
            let secrets = crate::seclint::secret_ranges(&text);
            let line_at = |offset| lines.partition_point(|start| *start <= offset);
            let limit = |offset| {
                lines
                    .get(line_at(offset).saturating_add(rule.window_lines - 1))
                    .copied()
                    .unwrap_or(text.len())
            };
            let bodies = source
                .as_ref()
                .map(|source| named_bodies(source.tree.root_node(), uncommented));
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
                let call = source
                    .as_ref()
                    .and_then(|source| sources::enclosing_call(source, path.range()));
                let end = limit(start);
                let registration_end = call.map(|call| call.end_byte()).or_else(|| {
                    let opening = code[start..entire.end()].find('(')? + start;
                    closing(code, opening).map(|close| close + 1)
                });
                let escaped = source.as_ref().is_some_and(|source| {
                    source.escaped(
                        &text,
                        start..registration_end.unwrap_or(entire.end()),
                        &["guard-ok", "arch-ok"],
                    )
                });
                if escaped {
                    continue;
                }

                let mut scan_end = registration_end.unwrap_or(end).min(end);
                if let Some(decorated) = source
                    .as_ref()
                    .and_then(|source| decorator_body(source, start, entire.end()))
                {
                    scan_end = decorated.end.min(end);
                }
                let named = call
                    .filter(|call| call.end_byte() <= end)
                    .and_then(|call| {
                        let handler = if let Some(group) = found.get(2) {
                            let raw = group.as_str().trim();
                            let start = group.start() + group.as_str().len()
                                - group.as_str().trim_start().len();
                            call.named_descendant_for_byte_range(start, start + raw.len())
                                .filter(|node| node.byte_range() == (start..start + raw.len()))
                        } else {
                            call.child_by_field_name("arguments")
                                .and_then(|args| children(args).last().copied())
                        }?;
                        let handler = unwrap_handler(handler, uncommented);
                        handler_body(handler, call, uncommented, bodies.as_ref()?)
                    })
                    .is_some_and(|body| guarded(body.start..body.end.min(limit(body.start))));
                if named || guarded(start..scan_end.max(start)) {
                    continue;
                }

                violations.push(ArchViolation {
                    severity: crate::report::Severity::Error,
                    rule: format!("route-guard:{}", rule.name),
                    file: file.clone(),
                    line,
                    detail: format!(
                        "route `{}` is missing a required guard",
                        crate::seclint::redact_slice(path.as_str(), path.start(), &secrets)
                    ),
                    reason: rule.reason.clone(),
                });
            }
        }
    }
    Ok(violations)
}

type Bodies<'a> = BTreeMap<(Option<&'a str>, &'a str), Vec<Range<usize>>>;

fn named_bodies<'a>(root: Node<'_>, text: &'a str) -> Bodies<'a> {
    let mut result = Bodies::new();
    for node in descendants(root).filter(|node| {
        matches!(
            node.kind(),
            "function_declaration"
                | "method_declaration"
                | "method_definition"
                | "function_definition"
                | "function_item"
        )
    }) {
        let (Some(name), Some(body)) = (
            node.child_by_field_name("name"),
            node.child_by_field_name("body"),
        ) else {
            continue;
        };
        let receiver = if node.kind() == "method_declaration" {
            let Some(name) = node
                .child_by_field_name("receiver")
                .and_then(|receiver| children(receiver).first().copied())
                .and_then(|receiver| receiver.child_by_field_name("type"))
                .and_then(|ty| go_type(ty, text))
            else {
                continue;
            };
            Some(name)
        } else if node.kind() == "method_definition" {
            // A JavaScript method without a resolved receiver cannot stand in for a free function.
            continue;
        } else {
            None
        };
        result
            .entry((receiver, &text[name.byte_range()]))
            .or_default()
            .push(body.byte_range());
    }
    result
}

fn unwrap_handler<'tree>(handler: Node<'tree>, text: &str) -> Node<'tree> {
    if handler.kind() == "call_expression" {
        if let (Some(function), Some(arguments)) = (
            handler.child_by_field_name("function"),
            handler.child_by_field_name("arguments"),
        ) {
            if matches!(
                &text[function.byte_range()],
                "get" | "post" | "put" | "patch" | "delete" | "head" | "options" | "any"
            ) {
                if let [argument] = children(arguments).as_slice() {
                    return *argument;
                }
            }
        }
    }
    handler
}

fn handler_body(
    handler: Node<'_>,
    call: Node<'_>,
    text: &str,
    bodies: &Bodies<'_>,
) -> Option<Range<usize>> {
    let key = match handler.kind() {
        "selector_expression" => {
            let field = handler.child_by_field_name("field")?;
            let operand = handler.child_by_field_name("operand")?;
            let ty = binding_type(call, &text[operand.byte_range()], text).flatten()?;
            (Some(ty), &text[field.byte_range()])
        }
        "identifier" => {
            let name = &text[handler.byte_range()];
            if call.kind() == "call_expression" {
                if let Some(value) = binding_value(call, name, text) {
                    let handler = sources::unparenthesized(value?);
                    return (handler.kind() == "func_literal")
                        .then(|| {
                            handler
                                .child_by_field_name("body")
                                .map(|body| body.byte_range())
                        })
                        .flatten();
                }
            }
            (None, name)
        }
        _ => return None,
    };
    let [body] = bodies.get(&key)?.as_slice() else {
        return None;
    };
    Some(body.clone())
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
