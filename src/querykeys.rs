use crate::archlint::{build_globset, ArchViolation};
use crate::sources::{self, children, descendants, extension, Source};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use tree_sitter::Node;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub scan_dirs: Vec<String>,
    #[serde(default)]
    pub allow_keys: Vec<String>,
    #[serde(default)]
    pub allow_files: Vec<String>,
}

pub fn check(
    root: &Path,
    cfg: &Config,
    frontend_dirs: &[String],
) -> Result<Vec<ArchViolation>, String> {
    let dirs = if cfg.scan_dirs.is_empty() {
        frontend_dirs
    } else {
        &cfg.scan_dirs
    };
    let allowed = build_globset(&cfg.allow_files)?;
    let mut defined = BTreeSet::new();
    let mut used = Vec::new();

    for file in sources::files(root, dirs) {
        if !matches!(extension(&file), "ts" | "tsx")
            || crate::impact::is_test_path(&file)
            || allowed.is_match(&file)
        {
            continue;
        }
        let raw =
            fs::read_to_string(root.join(&file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        let Some(source) = Source::parse(&file, &raw) else {
            continue;
        };
        let text = source.uncommented.as_str();
        let secrets = crate::seclint::secret_ranges(&raw);
        let root = source.tree.root_node();
        let bindings = bindings(root, text);
        let mut filters = BTreeSet::new();
        for call in descendants(root).filter(|node| node.kind() == "call_expression") {
            let Some(function) = call.child_by_field_name("function") else {
                continue;
            };
            let name = function.child_by_field_name("property").unwrap_or(function);
            if !matches!(
                &text[name.byte_range()],
                "invalidateQueries"
                    | "refetchQueries"
                    | "removeQueries"
                    | "resetQueries"
                    | "cancelQueries"
                    | "setQueryData"
                    | "getQueryData"
            ) {
                continue;
            }
            let Some(first) = call
                .child_by_field_name("arguments")
                .and_then(|args| children(args).first().copied())
            else {
                continue;
            };
            let expressions = if first.kind() == "object" {
                children(first)
                    .into_iter()
                    .filter_map(|pair| {
                        let expression = query_value(pair, text)?;
                        filters.insert(pair.id());
                        Some(expression)
                    })
                    .collect()
            } else {
                vec![first]
            };
            for expression in expressions {
                if let Some(key) = resolve(expression, &bindings, text) {
                    if !source.escaped_at(
                        &raw,
                        expression.start_byte(),
                        call.byte_range(),
                        &["query-ok", "arch-ok"],
                    ) {
                        used.push((
                            file.clone(),
                            source.line(expression.start_byte()),
                            key.to_owned(),
                            crate::seclint::redact_slice(
                                key,
                                key.as_ptr() as usize - text.as_ptr() as usize,
                                &secrets,
                            ),
                        ));
                    }
                }
            }
        }
        for pair in descendants(root).filter(|node| !filters.contains(&node.id())) {
            if let Some(key) =
                query_value(pair, text).and_then(|value| resolve(value, &bindings, text))
            {
                defined.insert(key.to_owned());
            }
        }
    }

    Ok(used
        .into_iter()
        .filter(|(_, _, key, _)| !defined.contains(key) && !cfg.allow_keys.contains(key))
        .map(|(file, line, _, key)| ArchViolation {
            severity: crate::report::Severity::Error,
            rule: "query-key-orphan".into(),
            file,
            line,
            detail: format!("query key `{key}` has no local definition"),
            reason: "use a defined root query key or allow an external key".into(),
        })
        .collect())
}

fn query_value<'tree>(pair: Node<'tree>, text: &str) -> Option<Node<'tree>> {
    match pair.kind() {
        "shorthand_property_identifier" if &text[pair.byte_range()] == "queryKey" => Some(pair),
        "pair" => {
            let key = pair.child_by_field_name("key")?;
            if text[key.byte_range()].trim_matches(['\'', '"']) == "queryKey" {
                return pair.child_by_field_name("value");
            }
            None
        }
        _ => None,
    }
}

fn lexical_scope(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "program" | "statement_block" | "for_statement" | "for_in_statement" | "switch_body"
    )
}

type Bindings<'a> = BTreeMap<usize, BTreeMap<&'a str, Option<&'a str>>>;

fn bindings<'a>(root: Node<'_>, text: &'a str) -> Bindings<'a> {
    let mut bindings = Bindings::new();
    for node in descendants(root).filter(|node| node.kind() == "variable_declarator") {
        let Some(pattern) = node.child_by_field_name("name") else {
            continue;
        };
        let Some(declaration) = node.parent() else {
            continue;
        };
        let Some(scope) = std::iter::successors(declaration.parent(), |node| node.parent())
            .find(|node| lexical_scope(*node))
        else {
            continue;
        };
        let key = if pattern.kind() == "identifier"
            && text[declaration.byte_range()].starts_with("const")
        {
            node.child_by_field_name("value")
                .and_then(|value| literal_array(value, text))
        } else {
            None
        };
        let scope = bindings.entry(scope.id()).or_default();
        for name in bound_names(pattern) {
            scope.insert(&text[name.byte_range()], key);
        }
    }
    for node in descendants(root).filter(|node| node.kind() == "for_in_statement") {
        let mut cursor = node.walk();
        let declares = node
            .children(&mut cursor)
            .any(|child| matches!(child.kind(), "const" | "let"));
        if !declares {
            continue;
        }
        let Some(left) = node.child_by_field_name("left") else {
            continue;
        };
        let scope = bindings.entry(node.id()).or_default();
        for name in bound_names(left) {
            scope.insert(&text[name.byte_range()], None);
        }
    }
    bindings
}

fn bound_names(pattern: Node<'_>) -> Vec<Node<'_>> {
    let mut names = Vec::new();
    let mut pending = vec![pattern];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => names.push(node),
            "array_pattern" | "object_pattern" | "rest_pattern" => pending.extend(children(node)),
            "pair_pattern" => pending.extend(node.child_by_field_name("value")),
            "assignment_pattern" | "object_assignment_pattern" => {
                pending.extend(node.child_by_field_name("left"))
            }
            _ => {}
        }
    }
    names
}

fn literal_array<'a>(mut node: Node<'_>, text: &'a str) -> Option<&'a str> {
    while matches!(node.kind(), "as_expression" | "parenthesized_expression") {
        node = *children(node).first()?;
    }
    if node.kind() != "array" {
        return None;
    }
    let first = *children(node).first()?;
    if first.kind() != "string"
        || !text[node.start_byte() + 1..first.start_byte()]
            .trim()
            .is_empty()
    {
        // A leading elision is unnamed in the syntax tree. Comment nodes
        // are stripped by the caller supplying the source text.
        return None;
    }
    let raw = &text[first.byte_range()];
    raw.get(1..raw.len().saturating_sub(1))
        .filter(|key| !key.is_empty())
}

fn resolve<'a>(expression: Node<'_>, bindings: &Bindings<'a>, text: &'a str) -> Option<&'a str> {
    if !matches!(
        expression.kind(),
        "identifier" | "shorthand_property_identifier"
    ) {
        return literal_array(expression, text);
    }
    let name = &text[expression.byte_range()];
    for scope in std::iter::successors(expression.parent(), |node| node.parent()) {
        if let Some(key) = bindings.get(&scope.id()).and_then(|scope| scope.get(name)) {
            return *key;
        }
        let parameter = scope.child_by_field_name("parameter");
        let matches = |node: Node<'_>| {
            let pattern = if matches!(node.kind(), "required_parameter" | "optional_parameter") {
                node.child_by_field_name("pattern")
                    .or_else(|| node.child_by_field_name("name"))
            } else {
                Some(node)
            };
            pattern.is_some_and(|pattern| {
                bound_names(pattern)
                    .into_iter()
                    .any(|binding| &text[binding.byte_range()] == name)
            })
        };
        if parameter.is_some_and(matches)
            || scope
                .child_by_field_name("parameters")
                .is_some_and(|params| children(params).into_iter().any(matches))
        {
            return None;
        }
    }
    None
}
