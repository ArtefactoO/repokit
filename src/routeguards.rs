use crate::archlint::{build_globset, ArchViolation};
use crate::sources::{self, children, closing, descendants, Source};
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
            let ty = go_binding(call, &text[operand.byte_range()], text)?;
            (Some(ty), &text[field.byte_range()])
        }
        "identifier" => (None, &text[handler.byte_range()]),
        _ => return None,
    };
    let [body] = bodies.get(&key)?.as_slice() else {
        return None;
    };
    Some(body.clone())
}

fn go_type<'a>(node: Node<'_>, text: &'a str) -> Option<&'a str> {
    match node.kind() {
        "type_identifier" => Some(&text[node.byte_range()]),
        "pointer_type" => go_type(*children(node).first()?, text),
        "generic_type" => go_type(node.child_by_field_name("type")?, text),
        _ => None,
    }
}

fn go_binding<'a>(call: Node<'_>, name: &str, text: &'a str) -> Option<&'a str> {
    fn inferred<'a>(node: Node<'_>, text: &'a str) -> Option<&'a str> {
        match node.kind() {
            "composite_literal" => go_type(node.child_by_field_name("type")?, text),
            "unary_expression" => inferred(node.child_by_field_name("operand")?, text),
            "call_expression"
                if node
                    .child_by_field_name("function")
                    .is_some_and(|f| &text[f.byte_range()] == "new") =>
            {
                let arg = *children(node.child_by_field_name("arguments")?).first()?;
                matches!(arg.kind(), "identifier" | "type_identifier")
                    .then(|| &text[arg.byte_range()])
            }
            _ => None,
        }
    }

    fn declared<'a>(node: Node<'_>, name: &str, text: &'a str) -> Option<Option<&'a str>> {
        let named =
            |node: Node<'_>| node.kind() == "identifier" && &text[node.byte_range()] == name;
        if node.kind() == "short_var_declaration" {
            let position = children(node.child_by_field_name("left")?)
                .into_iter()
                .position(named)?;
            let right = children(node.child_by_field_name("right")?);
            return Some(right.get(position).and_then(|node| inferred(*node, text)));
        }
        if matches!(
            node.kind(),
            "var_spec" | "parameter_declaration" | "variadic_parameter_declaration"
        ) {
            let mut cursor = node.walk();
            let position = node
                .children_by_field_name("name", &mut cursor)
                .position(named)?;
            let ty = node
                .child_by_field_name("type")
                .and_then(|node| go_type(node, text));
            return Some(ty.or_else(|| {
                let values = children(node.child_by_field_name("value")?);
                inferred(*values.get(position)?, text)
            }));
        }
        None
    }

    for scope in std::iter::successors(call.parent(), |node| node.parent()) {
        let statements = match scope.kind() {
            "block" | "source_file" => children(scope),
            "if_statement" | "expression_switch_statement" | "type_switch_statement" => scope
                .child_by_field_name("initializer")
                .into_iter()
                .collect(),
            "for_statement" => children(scope)
                .into_iter()
                .flat_map(|clause| clause.child_by_field_name("initializer"))
                .collect(),
            _ => Vec::new(),
        };
        for node in statements
            .into_iter()
            .rev()
            .filter(|node| scope.kind() == "source_file" || node.end_byte() <= call.start_byte())
        {
            let found = if node.kind() == "var_declaration" {
                descendants(node)
                    .filter(|node| node.kind() == "var_spec")
                    .find_map(|node| declared(node, name, text))
            } else {
                declared(node, name, text)
            };
            if let Some(binding) = found {
                return binding;
            }
        }
        for field in ["parameters", "receiver"] {
            if let Some(binding) = scope.child_by_field_name(field).and_then(|params| {
                children(params)
                    .into_iter()
                    .find_map(|node| declared(node, name, text))
            }) {
                return binding;
            }
        }
    }
    None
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
