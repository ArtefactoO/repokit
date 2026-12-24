use crate::sources::{children, descendants};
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
    fn inferred<'a>(node: Node<'_>, scope_ref: Node<'_>, text: &'a str) -> Option<&'a str> {
        match node.kind() {
            "composite_literal" => go_type(node.child_by_field_name("type")?, text),
            "interpreted_string_literal" | "raw_string_literal" => Some("string"),
            "int_literal" | "float_literal" | "rune_literal" => Some("int"),
            "true" | "false" => Some("bool"),
            "unary_expression" => inferred(node.child_by_field_name("operand")?, scope_ref, text),
            "parenthesized_expression" => inferred(*children(node).first()?, scope_ref, text),
            "identifier" => {
                let rhs = &text[node.byte_range()];
                binding_type(scope_ref, rhs, text).flatten()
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

    fn declared<'a>(node: Node<'_>, name: &str, text: &'a str) -> Option<Option<&'a str>> {
        let named =
            |node: Node<'_>| node.kind() == "identifier" && &text[node.byte_range()] == name;
        if node.kind() == "range_clause" || node.kind() == "receive_statement" {
            let left = node.child_by_field_name("left")?;
            let mut cursor = node.walk();
            let declares = node.children(&mut cursor).any(|child| child.kind() == ":=");
            return (declares && children(left).into_iter().any(named)).then_some(None);
        }
        if node.kind() == "short_var_declaration" {
            let position = children(node.child_by_field_name("left")?)
                .into_iter()
                .position(named)?;
            let right = children(node.child_by_field_name("right")?);
            let ty = if right.len() == 1 && position == 0 {
                inferred(right[0], node, text)
            } else {
                right
                    .get(position)
                    .and_then(|rhs| inferred(*rhs, node, text))
            };
            return Some(ty);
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
                inferred(*values.get(position)?, node, text)
            }));
        }
        None
    }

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
            let found = if node.kind() == "var_declaration" {
                descendants(node)
                    .filter(|node| node.kind() == "var_spec")
                    .find_map(|node| declared(node, name, text))
            } else {
                declared(node, name, text)
            };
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
                    let ty = types.next().and_then(|ty| {
                        if types.next().is_none() {
                            go_type(ty, text)
                        } else {
                            None
                        }
                    });
                    return Some(ty);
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
                        .find_map(|node| declared(node, name, text))
                })
            {
                return Some(binding);
            }
        }
    }
    None
}
