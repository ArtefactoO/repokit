use crate::sources::children;
use std::collections::BTreeSet;
use tree_sitter::Node;

pub fn go_type<'a>(node: Node<'_>, text: &'a str) -> Option<&'a str> {
    match node.kind() {
        "type_identifier" | "qualified_type" => Some(&text[node.byte_range()]),
        "pointer_type" => go_type(*children(node).first()?, text),
        "generic_type" => go_type(node.child_by_field_name("type")?, text),
        _ => None,
    }
}

// A declared binding with an unknown type still shadows outer declarations.
pub fn binding_type<'a>(call: Node<'_>, name: &str, text: &'a str) -> Option<Option<&'a str>> {
    resolve(call, name, text, &mut BTreeSet::new(), 0)
}

fn resolve<'a>(
    call: Node<'_>,
    name: &str,
    text: &'a str,
    visited: &mut BTreeSet<(usize, String)>,
    depth: usize,
) -> Option<Option<&'a str>> {
    fn inferred<'a>(
        node: Node<'_>,
        scope_ref: Node<'_>,
        text: &'a str,
        visited: &mut BTreeSet<(usize, String)>,
        depth: usize,
    ) -> Option<&'a str> {
        if depth >= 16 {
            return None;
        }
        match node.kind() {
            "composite_literal" => go_type(node.child_by_field_name("type")?, text),
            "interpreted_string_literal" | "raw_string_literal" => Some("string"),
            "int_literal" | "float_literal" | "rune_literal" => Some("int"),
            "true" | "false" => Some("bool"),
            "unary_expression" => inferred(
                node.child_by_field_name("operand")?,
                scope_ref,
                text,
                visited,
                depth + 1,
            ),
            "parenthesized_expression" => inferred(
                *children(node).first()?,
                scope_ref,
                text,
                visited,
                depth + 1,
            ),
            "identifier" => {
                let rhs = &text[node.byte_range()];
                resolve(scope_ref, rhs, text, visited, depth + 1).flatten()
            }
            "call_expression" => {
                let func = node.child_by_field_name("function")?;
                let func_text = &text[func.byte_range()];
                if func_text == "new" {
                    let arg = *children(node.child_by_field_name("arguments")?).first()?;
                    return matches!(arg.kind(), "identifier" | "type_identifier")
                        .then(|| &text[arg.byte_range()]);
                }
                if matches!(
                    func_text,
                    "context.Background"
                        | "context.TODO"
                        | "context.WithTimeout"
                        | "context.WithTimeoutCause"
                        | "context.WithCancel"
                        | "context.WithCancelCause"
                        | "context.WithDeadline"
                        | "context.WithDeadlineCause"
                        | "context.WithValue"
                        | "context.WithoutCancel"
                ) || func_text.ends_with(".Context")
                {
                    return Some("context.Context");
                }
                None
            }
            _ => None,
        }
    }

    let binding = find_binding(call, name, text, false)?;
    let ty = binding.ty.and_then(|node| go_type(node, text));
    let inferred = ty.or_else(|| {
        let value = binding.value?;
        let key = (binding.node.id(), name.to_owned());
        if !visited.insert(key.clone()) {
            return None;
        }
        let ty = inferred(value, binding.node, text, visited, depth);
        visited.remove(&key);
        ty
    });
    Some(inferred)
}

struct Binding<'tree> {
    node: Node<'tree>,
    ty: Option<Node<'tree>>,
    value: Option<Node<'tree>>,
}

fn declaration<'tree>(node: Node<'tree>, name: &str, text: &str) -> Option<Binding<'tree>> {
    let named = |node: Node<'_>| node.kind() == "identifier" && &text[node.byte_range()] == name;
    let (ty, value) = match node.kind() {
        "range_clause" | "receive_statement" => {
            let left = node.child_by_field_name("left")?;
            let declares = node
                .children(&mut node.walk())
                .any(|child| child.kind() == ":=");
            if !declares || !children(left).into_iter().any(named) {
                return None;
            }
            (None, None)
        }
        "short_var_declaration" | "assignment_statement" => {
            let position = children(node.child_by_field_name("left")?)
                .into_iter()
                .position(named)?;
            let right = children(node.child_by_field_name("right")?);
            (None, right.get(position).copied())
        }
        "var_spec" | "const_spec" | "parameter_declaration" | "variadic_parameter_declaration" => {
            let position = node
                .children_by_field_name("name", &mut node.walk())
                .position(named)?;
            let value = node
                .child_by_field_name("value")
                .and_then(|values| children(values).get(position).copied());
            (node.child_by_field_name("type"), value)
        }
        _ => return None,
    };
    Some(Binding { node, ty, value })
}

pub fn binding_value<'tree>(
    call: Node<'tree>,
    name: &str,
    text: &str,
) -> Option<Option<Node<'tree>>> {
    find_binding(call, name, text, true).map(|binding| binding.value)
}

pub fn binding_is_const(call: Node<'_>, name: &str, text: &str) -> Option<bool> {
    find_binding(call, name, text, false).map(|binding| binding.node.kind() == "const_spec")
}

fn conditional_reassignment<'tree>(
    statement: Node<'tree>,
    call: Node<'tree>,
    name: &str,
    text: &str,
) -> bool {
    if !matches!(
        statement.kind(),
        "block"
            | "if_statement"
            | "expression_switch_statement"
            | "type_switch_statement"
            | "select_statement"
            | "for_statement"
    ) {
        return false;
    }
    let binding = find_binding(call, name, text, false).map(|binding| binding.node);
    let mut pending = vec![statement];
    while let Some(node) = pending.pop() {
        if node.kind() == "func_literal" {
            continue;
        }
        if node.kind() == "assignment_statement"
            && declaration(node, name, text).is_some()
            && find_binding(node, name, text, false).map(|binding| binding.node) == binding
        {
            return true;
        }
        pending.extend(children(node));
    }
    false
}

fn find_binding<'tree>(
    call: Node<'tree>,
    name: &str,
    text: &str,
    include_assignments: bool,
) -> Option<Binding<'tree>> {
    for scope in std::iter::successors(call.parent(), |node| node.parent()) {
        let statements = match scope.kind() {
            "block" | "source_file" | "statement_list" | "type_case" | "expression_case"
            | "communication_case" | "default_case" => {
                let mut stmts = children(scope);
                if scope.kind() == "communication_case" {
                    if let Some(comm) = scope.child_by_field_name("communication") {
                        stmts.push(comm);
                    }
                }
                stmts
            }
            "if_statement" | "expression_switch_statement" | "type_switch_statement" => scope
                .child_by_field_name("initializer")
                .into_iter()
                .collect(),
            "for_statement" => children(scope)
                .into_iter()
                .filter_map(|clause| {
                    if clause.kind() == "range_clause" {
                        Some(clause)
                    } else {
                        clause.child_by_field_name("initializer")
                    }
                })
                .collect(),
            _ => Vec::new(),
        };
        for node in statements
            .into_iter()
            .rev()
            .filter(|node| scope.kind() == "source_file" || node.end_byte() <= call.start_byte())
        {
            let found = match node.kind() {
                "var_declaration" | "const_declaration" => children(node)
                    .into_iter()
                    .flat_map(|child| {
                        if child.kind() == "var_spec_list" {
                            children(child)
                        } else {
                            vec![child]
                        }
                    })
                    .rev()
                    .find_map(|spec| declaration(spec, name, text)),
                "assignment_statement" if !include_assignments => None,
                _ => declaration(node, name, text),
            };
            if include_assignments && conditional_reassignment(node, call, name, text) {
                return Some(Binding {
                    node,
                    ty: None,
                    value: None,
                });
            }
            if let Some(binding) = found {
                return Some(binding);
            }
        }
        if matches!(scope.kind(), "type_case" | "default_case") {
            if let Some(alias) = scope
                .parent()
                .and_then(|switch| switch.child_by_field_name("alias"))
            {
                if children(alias)
                    .into_iter()
                    .any(|node| node.kind() == "identifier" && &text[node.byte_range()] == name)
                {
                    let mut cursor = scope.walk();
                    let mut types = scope
                        .children_by_field_name("type", &mut cursor)
                        .filter(|node| node.is_named());
                    let ty = types.next().filter(|_| types.next().is_none());
                    return Some(Binding {
                        node: scope,
                        ty,
                        value: None,
                    });
                }
            }
        }
        for field in ["parameters", "receiver", "result"] {
            if let Some(binding) = scope
                .child_by_field_name(field)
                .filter(|params| params.kind() == "parameter_list")
                .and_then(|params| {
                    children(params)
                        .into_iter()
                        .find_map(|node| declaration(node, name, text))
                })
            {
                return Some(binding);
            }
        }
    }
    None
}
