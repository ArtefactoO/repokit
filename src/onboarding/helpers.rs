use super::{inner, javascript_literals, Literal, SELECTOR};
use crate::sources::{children, unparenthesized};
use serde::Deserialize;
use tree_sitter::Node;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperConfig {
    name: String,
    #[serde(default)]
    arg: usize,
    variadic_from: Option<usize>,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    suffix: String,
    #[serde(default = "skip_explicit_by_default")]
    skip_when_explicit_selector: bool,
}

fn skip_explicit_by_default() -> bool {
    true
}

pub(super) fn infer(
    call: Node<'_>,
    text: &str,
    helpers: &[HelperConfig],
    found: &mut Vec<(String, usize)>,
) {
    let Some(function) = call.child_by_field_name("function") else {
        return;
    };
    if function.kind() != "identifier" {
        return;
    }
    let name = &text[function.byte_range()];
    let mut matching = helpers
        .iter()
        .filter(|helper| helper.name == name)
        .peekable();
    if matching.peek().is_none() {
        return;
    }
    let Some(args) = call.child_by_field_name("arguments") else {
        return;
    };
    let args = children(args);
    let mut explicit = None;
    for helper in matching {
        if helper.skip_when_explicit_selector
            && *explicit.get_or_insert_with(|| contains_selector(&args, text))
        {
            continue;
        }
        let selected = match helper.variadic_from {
            Some(start) => args.get(start..),
            None => args.get(helper.arg).map(std::slice::from_ref),
        };
        for arg in selected.unwrap_or_default() {
            if let Some(literal) =
                static_literal(*arg, text).filter(|literal| !literal.value.trim().is_empty())
            {
                found.push((
                    format!("{}{}{}", helper.prefix, literal.value, helper.suffix),
                    literal.start,
                ));
            }
        }
    }
}

fn static_literal<'a>(node: Node<'_>, text: &'a str) -> Option<Literal<'a>> {
    let node = unparenthesized(node);
    match node.kind() {
        "string" => {}
        "template_string"
            if !children(node)
                .iter()
                .any(|child| child.kind() == "template_substitution") => {}
        _ => return None,
    }
    let range = inner(node, text)?;
    Some(Literal::javascript(range.start, &text[range]))
}

fn contains_selector(args: &[Node<'_>], text: &str) -> bool {
    let mut pending = args.to_vec();
    while let Some(node) = pending.pop() {
        match node.kind() {
            "string" | "template_string" => {
                let mut explicit = false;
                javascript_literals(node, text, |literal| {
                    explicit |= SELECTOR.is_match(&literal.value);
                });
                if explicit {
                    return true;
                }
            }
            // Nested calls and callbacks do not supply a selector to the enclosing helper.
            "call_expression"
            | "new_expression"
            | "arrow_function"
            | "function_expression"
            | "generator_function"
            | "function_declaration"
            | "generator_function_declaration"
            | "method_definition" => {}
            _ => pending.extend(children(node)),
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onboarding::parse;
    use crate::sources::descendants;

    #[test]
    fn infers_only_static_arguments_of_free_calls() {
        let config: HelperConfig = toml::from_str("name = 'step'").unwrap();
        assert_eq!(config.arg, 0);
        assert!(config.skip_when_explicit_selector);
        let text = r#"
          function step(id: string) {}
          actions.step("method");
          stepLike("different");
          step(id);
          step(" ");
          step(`dynamic-${id}`);
          step(("st\x61tic"));
        "#;
        let tree = parse(text, false).unwrap();
        let mut inferred = Vec::new();
        for call in descendants(tree.root_node()).filter(|node| node.kind() == "call_expression") {
            infer(call, text, std::slice::from_ref(&config), &mut inferred);
        }
        assert_eq!(
            inferred,
            vec![("static".into(), text.find("st\\x61tic").unwrap())]
        );
    }
}
