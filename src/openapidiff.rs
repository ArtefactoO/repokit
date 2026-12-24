use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys().map(String::as_str))
        .collect()
}

fn routes(value: &Value) -> BTreeSet<(String, &str)> {
    let mut entries = BTreeSet::new();
    for path in keys(&value["paths"]) {
        for method in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ] {
            if value["paths"][path][method].is_object() {
                entries.insert((method.to_ascii_uppercase(), path));
            }
        }
    }
    entries
}

#[derive(Clone, Copy, Default)]
struct Usage {
    request: bool,
    response: bool,
}

impl Usage {
    fn required_marker(self) -> &'static str {
        match (self.request, self.response) {
            (true, _) => "[BREAKING]",
            (false, true) => "[response]",
            (false, false) => "[usage unknown]",
        }
    }
}

pub fn openapi_diff(old: &Value, new: &Value) -> Vec<String> {
    let before = routes(old);
    let after = routes(new);
    let mut changes = Vec::new();
    for (method, path) in before.difference(&after) {
        changes.push(format!("- {method} {path} [BREAKING]"));
    }
    for (method, path) in after.difference(&before) {
        changes.push(format!("+ {method} {path}"));
    }

    let mut usage = BTreeMap::new();
    collect_usage(old, &mut usage);
    collect_usage(new, &mut usage);
    let old_schemas = &old["components"]["schemas"];
    let new_schemas = &new["components"]["schemas"];
    let before = keys(old_schemas);
    let after = keys(new_schemas);
    for schema in before.difference(&after) {
        changes.push(format!("- schema {schema} [BREAKING]"));
    }
    for schema in after.difference(&before) {
        changes.push(format!("+ schema {schema}"));
    }
    for schema in before.intersection(&after) {
        let mut diff = SchemaDiff {
            old_doc: old,
            new_doc: new,
            changes: &mut changes,
            active_refs: BTreeSet::new(),
            usage: usage.get(*schema).copied().unwrap_or_default(),
        };
        diff.compare(schema, &old_schemas[schema], &new_schemas[schema], 0);
    }
    changes
}

fn collect_usage(doc: &Value, output: &mut BTreeMap<String, Usage>) {
    let mut requests = Vec::new();
    let mut responses = Vec::new();
    for paths in [&doc["paths"], &doc["webhooks"]] {
        for path in keys(paths) {
            let item = &paths[path];
            let item = local_ref(doc, item).unwrap_or(item);
            requests.push(&item["parameters"]);
            for method in METHODS {
                let operation = &item[method];
                requests.push(&operation["requestBody"]);
                requests.push(&operation["parameters"]);
                responses.push(&operation["responses"]);
            }
        }
    }
    for (mut pending, request) in [(requests, true), (responses, false)] {
        let mut seen = BTreeSet::new();
        while let Some(node) = pending.pop() {
            if let Some(reference) = node["$ref"]
                .as_str()
                .filter(|reference| seen.insert(*reference))
            {
                if let Some(name) = reference
                    .strip_prefix("#/components/schemas/")
                    .and_then(|path| path.split('/').next())
                {
                    let usage = output
                        .entry(name.replace("~1", "/").replace("~0", "~"))
                        .or_default();
                    if request {
                        usage.request = true;
                    } else {
                        usage.response = true;
                    }
                }
                if let Some(target) = local_ref(doc, node) {
                    pending.push(target);
                }
            }
            if let Some(values) = node.as_array() {
                pending.extend(values);
            }
            if let Some(pairs) = node.as_object() {
                pending.extend(
                    pairs
                        .iter()
                        .filter(|(key, _)| {
                            !matches!(
                                key.as_str(),
                                "$ref" | "example" | "examples" | "default" | "enum"
                            ) && !key.starts_with("x-")
                        })
                        .map(|(_, value)| value),
                );
            }
        }
    }
}

fn local_ref<'a>(doc: &'a Value, node: &Value) -> Option<&'a Value> {
    doc.pointer(node["$ref"].as_str()?.strip_prefix('#')?)
}

struct SchemaDiff<'a> {
    old_doc: &'a Value,
    new_doc: &'a Value,
    changes: &'a mut Vec<String>,
    active_refs: BTreeSet<(String, String)>,
    usage: Usage,
}

impl SchemaDiff<'_> {
    fn compare(&mut self, name: &str, old: &Value, new: &Value, depth: usize) {
        if depth >= 64 {
            return;
        }
        let old_ref = old["$ref"].as_str();
        let new_ref = new["$ref"].as_str();
        if old_ref != new_ref {
            let old_label = old_ref.unwrap_or("inline schema");
            let new_label = new_ref.unwrap_or("inline schema");
            self.changes
                .push(format!("~ $ref {name}: {old_label} -> {new_label}"));
            let pair = (old_label.to_owned(), new_label.to_owned());
            let old_target = old_ref.map_or(Some(old), |_| local_ref(self.old_doc, old));
            let new_target = new_ref.map_or(Some(new), |_| local_ref(self.new_doc, new));
            if let (Some(a), Some(b)) = (old_target, new_target) {
                if self.active_refs.insert(pair.clone()) {
                    self.compare(name, a, b, depth + 1);
                    self.active_refs.remove(&pair);
                }
            }
            return;
        }

        let old_props = &old["properties"];
        let new_props = &new["properties"];
        let before = keys(old_props);
        let after = keys(new_props);
        for prop in before.difference(&after) {
            self.changes
                .push(format!("- field {name}.{prop} [BREAKING]"));
        }
        for prop in after.difference(&before) {
            self.changes.push(format!("+ field {name}.{prop}"));
        }
        let old_required = strings(&old["required"]);
        let new_required = strings(&new["required"]);
        for prop in new_required.difference(&old_required) {
            self.changes.push(format!(
                "+ required {name}.{prop} {}",
                self.usage.required_marker()
            ));
        }
        if let Some(enumeration) = new["enum"].as_array() {
            if old["enum"]
                .as_array()
                .is_none_or(|previous| previous.iter().any(|value| !enumeration.contains(value)))
            {
                self.changes
                    .push(format!("~ narrowed enum {name} [BREAKING]"));
            }
        }
        for prop in before.intersection(&after) {
            self.compare(
                &format!("{name}.{prop}"),
                &old_props[prop],
                &new_props[prop],
                depth + 1,
            );
        }
        for key in ["items", "additionalProperties", "not"] {
            if old[key].is_object() && new[key].is_object() {
                let suffix = if key == "items" {
                    "[]".into()
                } else {
                    format!(".{key}")
                };
                self.compare(&format!("{name}{suffix}"), &old[key], &new[key], depth + 1);
            }
        }
        for key in ["allOf", "anyOf", "oneOf", "prefixItems"] {
            if let (Some(a), Some(b)) = (old[key].as_array(), new[key].as_array()) {
                for (i, (a, b)) in a.iter().zip(b).enumerate() {
                    self.compare(&format!("{name}.{key}[{i}]"), a, b, depth + 1);
                }
            }
        }
    }
}

fn strings(value: &Value) -> BTreeSet<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn distinguishes_response_request_and_shared_required_fields() {
        let paths = json!({"/demo":{"post":{
            "requestBody":{"$ref":"#/components/requestBodies/Body"},
            "responses":{"200":{"$ref":"#/components/responses/Result"}}
        }}});
        let make = |required: &[&str]| {
            json!({"paths":paths,"components":{
                "requestBodies":{"Body":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/Request"}}}}},
                "responses":{"Result":{"content":{"application/json":{"schema":{"$ref":"#/components/schemas/Response"}}}}},
                "schemas":{
                    "Request":{"properties":{"value":{},"shared":{"$ref":"#/components/schemas/Shared"}},"required":required},
                    "Response":{"properties":{"value":{},"shared":{"$ref":"#/components/schemas/Shared"}},"required":required},
                    "Shared":{"properties":{"value":{},"again":{"$ref":"#/components/schemas/Shared"}},"required":required}
                }
            }})
        };
        let changes = openapi_diff(&make(&[]), &make(&["value"]));
        assert_eq!(
            changes,
            [
                "+ required Request.value [BREAKING]",
                "+ required Response.value [response]",
                "+ required Shared.value [BREAKING]",
            ]
        );
    }

    #[test]
    fn changed_local_refs_compare_targets_without_recursing_forever() {
        let make = |reference| {
            json!({"paths":{"/test":{"post":{"requestBody":{"content":{
                "application/json":{"schema":{"$ref":"#/components/schemas/Req"}}
            }}}}},"components":{"schemas":{
                 "Req":{"properties":{"nested":{"$ref":reference}}},
                 "First":{"properties":{"nested":{"$ref":"#/components/schemas/First"}}},
                 "Other":{"properties":{"nested":{"$ref":"#/components/schemas/Other"},"value":{}},"required":["value"]}
            }}})
        };
        let diff = openapi_diff(
            &make("#/components/schemas/First"),
            &make("#/components/schemas/Other"),
        );
        assert!(
            diff.contains(
                &"~ $ref Req.nested: #/components/schemas/First -> #/components/schemas/Other"
                    .into()
            ),
            "{diff:?}"
        );
        assert!(
            diff.contains(&"+ required Req.nested.value [BREAKING]".into()),
            "{diff:?}"
        );
        assert!(diff.len() < 8, "{diff:?}");
    }
}
