use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];
pub const TRUNCATED: &str = "... truncated";
const MAX_CHANGES: usize = 200;
const MAX_DEPTH: usize = 64;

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
        for method in METHODS {
            if resolve_local(value, &value["paths"][path])[method].is_object() {
                entries.insert((method.to_ascii_uppercase(), path));
            }
        }
    }
    entries
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Direction {
    #[default]
    Unknown,
    Response,
    Request,
    Both,
}

impl Direction {
    fn required_marker(self) -> &'static str {
        match self {
            Self::Request | Self::Both => "[BREAKING]",
            Self::Response => "[response]",
            Self::Unknown => "[usage unknown]",
        }
    }
}

pub fn openapi_diff(old: &Value, new: &Value) -> Vec<String> {
    let before = routes(old);
    let after = routes(new);
    let mut diff = SchemaDiff {
        old_doc: old,
        new_doc: new,
        changes: Vec::new(),
        seen_refs: BTreeSet::new(),
        truncated: false,
    };
    for (method, path) in before.difference(&after) {
        diff.emit(format!("- {method} {path} [BREAKING]"));
    }
    for (method, path) in after.difference(&before) {
        diff.emit(format!("+ {method} {path}"));
    }

    let mut usage = BTreeMap::new();
    collect_usage(old, &mut usage);
    collect_usage(new, &mut usage);
    let old_schemas = &old["components"]["schemas"];
    let new_schemas = &new["components"]["schemas"];
    let old_names = keys(old_schemas);
    let new_names = keys(new_schemas);
    for schema in old_names.difference(&new_names) {
        diff.emit(format!("- schema {schema} [BREAKING]"));
    }
    for schema in new_names.difference(&old_names) {
        diff.emit(format!("+ schema {schema}"));
    }
    for schema in old_names.intersection(&new_names) {
        let direction = usage.get(*schema).copied().unwrap_or_default();
        diff.compare(
            schema,
            &old_schemas[schema],
            &new_schemas[schema],
            direction,
            0,
        );
    }
    for (method, path) in before.intersection(&after) {
        let key = method.to_ascii_lowercase();
        let old_item = resolve_local(old, &old["paths"][path]);
        let new_item = resolve_local(new, &new["paths"][path]);
        let old_op = resolve_local(old, &old_item[&key]);
        let new_op = resolve_local(new, &new_item[&key]);
        let name = format!("{method} {path}");
        diff.compare_parameters(
            &name,
            parameters(old, old_item, old_op),
            parameters(new, new_item, new_op),
        );
        let old_body = resolve_local(old, &old_op["requestBody"]);
        let new_body = resolve_local(new, &new_op["requestBody"]);
        if !required(old_body) && required(new_body) {
            diff.emit(format!("+ required {name} request body [BREAKING]"));
        }
        diff.compare_payloads(
            &format!("{name} request"),
            old_body,
            new_body,
            Direction::Request,
        );
        let old_responses = &old_op["responses"];
        let new_responses = &new_op["responses"];
        for status in keys(old_responses)
            .union(&keys(new_responses))
            .filter(|status| !status.starts_with("x-"))
        {
            let response = format!("{name} response {status}");
            match (old_responses.get(*status), new_responses.get(*status)) {
                (Some(a), Some(b)) => {
                    let a = resolve_local(old, a);
                    let b = resolve_local(new, b);
                    diff.compare_payloads(&response, a, b, Direction::Response);
                    diff.compare_headers(&response, &a["headers"], &b["headers"]);
                }
                (Some(_), None) => diff.emit(format!("- {response} [BREAKING]")),
                (None, Some(_)) => diff.emit(format!("+ {response}")),
                (None, None) => {}
            }
        }
    }

    if diff.truncated {
        diff.changes.push(TRUNCATED.into());
    }
    diff.changes
}

fn required(item: &Value) -> bool {
    item["required"].as_bool().unwrap_or(false)
}

fn parameters<'a>(
    doc: &'a Value,
    path: &'a Value,
    operation: &'a Value,
) -> BTreeMap<(&'a str, &'a str), &'a Value> {
    [&path["parameters"], &operation["parameters"]]
        .into_iter()
        .filter_map(Value::as_array)
        .flatten()
        .map(|parameter| resolve_local(doc, parameter))
        .filter_map(|parameter| {
            Some((
                (parameter["in"].as_str()?, parameter["name"].as_str()?),
                parameter,
            ))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum WalkKind {
    Object,
    NamedMap,
    Responses,
}

fn collect_usage(doc: &Value, output: &mut BTreeMap<String, Direction>) {
    use WalkKind::{NamedMap, Object, Responses};

    let mut requests = Vec::new();
    let mut responses = Vec::new();
    for paths in [&doc["paths"], &doc["webhooks"]] {
        for path in keys(paths) {
            let item = resolve_local(doc, &paths[path]);
            requests.push((&item["parameters"], Object));
            for method in METHODS {
                let operation = &item[method];
                requests.push((&operation["requestBody"], Object));
                requests.push((&operation["parameters"], Object));
                responses.push((&operation["responses"], Responses));
            }
        }
    }
    for (mut pending, direction) in [
        (requests, Direction::Request),
        (responses, Direction::Response),
    ] {
        let mut seen = BTreeSet::new();
        while let Some((node, kind)) = pending.pop() {
            if matches!(kind, Object) {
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
                        *usage = match (*usage, direction) {
                            (Direction::Unknown, direction) => direction,
                            (previous, direction) if previous == direction => previous,
                            _ => Direction::Both,
                        };
                    }
                    if let Some(target) = local_ref(doc, node) {
                        pending.push((target, Object));
                    }
                }
            }
            if let Some(values) = node.as_array() {
                pending.extend(values.iter().map(|value| (value, Object)));
            }
            if let Some(pairs) = node.as_object() {
                for (key, value) in pairs {
                    let child_kind = match kind {
                        NamedMap => Object,
                        Responses if !key.starts_with("x-") => Object,
                        Responses => continue,
                        Object => match key.as_str() {
                            "$ref" | "example" | "examples" | "default" | "enum" | "const" => {
                                continue
                            }
                            key if key.starts_with("x-") => continue,
                            "properties" | "patternProperties" | "content" | "$defs"
                            | "definitions" => NamedMap,
                            "responses" => Responses,
                            _ => Object,
                        },
                    };
                    pending.push((value, child_kind));
                }
            }
        }
    }
}

fn local_ref<'a>(doc: &'a Value, node: &Value) -> Option<&'a Value> {
    doc.pointer(node["$ref"].as_str()?.strip_prefix('#')?)
}

fn resolve_local<'a>(doc: &'a Value, item: &'a Value) -> &'a Value {
    // Operations and payload wrappers can be shared through component references.
    let mut current = item;
    let mut seen = BTreeSet::new();
    while let Some(reference) = current["$ref"].as_str() {
        if !seen.insert(reference) {
            break;
        }
        let Some(next) = local_ref(doc, current) else {
            break;
        };
        current = next;
    }
    current
}

struct SchemaDiff<'a> {
    old_doc: &'a Value,
    new_doc: &'a Value,
    changes: Vec<String>,
    seen_refs: BTreeSet<(&'a str, &'a str, Direction)>,
    truncated: bool,
}

impl<'a> SchemaDiff<'a> {
    fn emit(&mut self, message: String) {
        if self.changes.len() < MAX_CHANGES {
            self.changes.push(message);
        } else {
            self.truncated = true;
        }
    }

    fn compare_parameters(
        &mut self,
        name: &str,
        old: BTreeMap<(&str, &str), &'a Value>,
        new: BTreeMap<(&str, &str), &'a Value>,
    ) {
        for &(location, parameter) in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            let label = format!("{name} {location} parameter {parameter}");
            match (
                old.get(&(location, parameter)),
                new.get(&(location, parameter)),
            ) {
                (Some(a), Some(b)) => {
                    if !required(a) && required(b) {
                        self.emit(format!("+ required {label} [BREAKING]"));
                    }
                    self.compare(&label, &a["schema"], &b["schema"], Direction::Request, 0);
                    self.compare_payloads(&label, a, b, Direction::Request);
                }
                (Some(_), None) => self.emit(format!("- {label} [BREAKING]")),
                (None, Some(b)) if required(b) => {
                    self.emit(format!("+ required {label} [BREAKING]"))
                }
                (None, Some(_)) => self.emit(format!("+ {label}")),
                (None, None) => {}
            }
        }
    }

    fn compare_headers(&mut self, response: &str, old: &'a Value, new: &'a Value) {
        let header_map = |headers: &'a Value| -> BTreeMap<String, &'a Value> {
            headers
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, value)| (name.to_ascii_lowercase(), value))
                .collect()
        };
        let old = header_map(old);
        let new = header_map(new);
        for (name, header) in old {
            let label = format!("{response} header {name}");
            let Some(replacement) = new.get(&name) else {
                self.emit(format!("- {label} [BREAKING]"));
                continue;
            };
            let header = resolve_local(self.old_doc, header);
            let replacement = resolve_local(self.new_doc, replacement);
            if required(header) && !required(replacement) {
                self.emit(format!("- required {label} [BREAKING]"));
            }
            self.compare(
                &label,
                &header["schema"],
                &replacement["schema"],
                Direction::Response,
                0,
            );
            self.compare_payloads(&label, header, replacement, Direction::Response);
        }
    }

    fn compare_payloads(
        &mut self,
        name: &str,
        old: &'a Value,
        new: &'a Value,
        direction: Direction,
    ) {
        let old_content = &resolve_local(self.old_doc, old)["content"];
        let new_content = &resolve_local(self.new_doc, new)["content"];
        let previous = keys(old_content);
        let current = keys(new_content);
        for media in previous.difference(&current) {
            self.emit(format!("- {name} {media} [BREAKING]"));
        }
        for media in current.difference(&previous) {
            self.emit(format!("+ {name} {media}"));
        }
        for media in previous.intersection(&current) {
            let old_schema = &old_content[media]["schema"];
            let new_schema = &new_content[media]["schema"];
            if old_schema.is_object()
                && new_schema.is_object()
                && (old_schema.get("$ref").is_none() || old_schema["$ref"] != new_schema["$ref"])
            {
                self.compare(
                    &format!("{name} {media}"),
                    old_schema,
                    new_schema,
                    direction,
                    0,
                );
            }
        }
    }

    fn compare(
        &mut self,
        name: &str,
        old: &'a Value,
        new: &'a Value,
        direction: Direction,
        depth: usize,
    ) {
        if self.truncated || depth >= MAX_DEPTH {
            return;
        }
        let old_ref = old["$ref"].as_str();
        let new_ref = new["$ref"].as_str();
        if old_ref != new_ref {
            let old_label = old_ref.unwrap_or("inline schema");
            let new_label = new_ref.unwrap_or("inline schema");
            self.emit(format!("~ $ref {name}: {old_label} -> {new_label}"));

            // Report each changed location, but expand a pair of shared targets
            // just once per direction across the entire diff.
            if let (Some(left), Some(right)) = (old_ref, new_ref) {
                if !self.seen_refs.insert((left, right, direction)) {
                    return;
                }
            }
            let old_target = old_ref.map_or(Some(old), |_| local_ref(self.old_doc, old));
            let new_target = new_ref.map_or(Some(new), |_| local_ref(self.new_doc, new));
            if let (Some(a), Some(b)) = (old_target, new_target) {
                self.compare(name, a, b, direction, depth + 1);
            }
            return;
        }

        if old["type"] != new["type"] {
            self.emit(format!(
                "~ type {name}: {} -> {} [BREAKING]",
                old["type"], new["type"]
            ));
        }
        let was_nullable = old["nullable"].as_bool().unwrap_or(false);
        let is_nullable = new["nullable"].as_bool().unwrap_or(false);
        let breaks_nullability = if was_nullable {
            !is_nullable && matches!(direction, Direction::Request | Direction::Both)
        } else {
            is_nullable && matches!(direction, Direction::Response | Direction::Both)
        };
        if was_nullable != is_nullable {
            let marker = if breaks_nullability {
                " [BREAKING]"
            } else {
                ""
            };
            self.emit(format!(
                "~ nullable {name}: {was_nullable} -> {is_nullable}{marker}"
            ));
        }

        let old_props = &old["properties"];
        let new_props = &new["properties"];
        let before = keys(old_props);
        let after = keys(new_props);
        for prop in before.difference(&after) {
            self.emit(format!("- field {name}.{prop} [BREAKING]"));
        }
        for prop in after.difference(&before) {
            self.emit(format!("+ field {name}.{prop}"));
        }
        let old_required = strings(&old["required"]);
        let new_required = strings(&new["required"]);
        for prop in new_required.difference(&old_required) {
            self.emit(format!(
                "+ required {name}.{prop} {}",
                direction.required_marker()
            ));
        }
        if matches!(direction, Direction::Response | Direction::Both) {
            for prop in old_required.difference(&new_required) {
                self.emit(format!("- required {name}.{prop} [BREAKING]"));
            }
        }
        if let Some(enumeration) = new["enum"].as_array() {
            if old["enum"]
                .as_array()
                .is_none_or(|previous| previous.iter().any(|value| !enumeration.contains(value)))
            {
                self.emit(format!("~ narrowed enum {name} [BREAKING]"));
            }
        }
        for prop in before.intersection(&after) {
            self.compare(
                &format!("{name}.{prop}"),
                &old_props[prop],
                &new_props[prop],
                direction,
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
                self.compare(
                    &format!("{name}{suffix}"),
                    &old[key],
                    &new[key],
                    direction,
                    depth + 1,
                );
            }
        }
        for key in ["anyOf", "oneOf"] {
            if old[key] == new[key] {
                continue;
            }
            let mut a = variant_set(&old[key], key == "oneOf");
            let mut b = variant_set(&new[key], key == "oneOf");
            let exact: Vec<_> = a
                .keys()
                .filter(|key| b.contains_key(*key))
                .cloned()
                .collect();
            for key in exact {
                a.remove(&key);
                b.remove(&key);
            }
            let discriminator = new["discriminator"]["propertyName"]
                .as_str()
                .or_else(|| old["discriminator"]["propertyName"].as_str());
            loop {
                let pairs = pair_variants(&a, &b, discriminator);
                if pairs.is_empty() {
                    break;
                }
                for (left, right) in pairs {
                    let previous = a.remove(&left).unwrap();
                    let current = b.remove(&right).unwrap();
                    let label = variant_label(current);
                    let location = format!("{name}.{key}[{label}]");
                    // Keep a summary for edits outside the fields this diff tracks.
                    let count = self.changes.len();
                    self.compare(&location, previous, current, direction, depth + 1);
                    if self.changes.len() == count {
                        self.emit(format!("~ {location} variant changed"));
                    }
                }
            }
            for variant in a.values() {
                self.emit(format!("- {name}.{key} variant {}", variant_label(variant)));
            }
            for variant in b.values() {
                self.emit(format!("+ {name}.{key} variant {}", variant_label(variant)));
            }
        }
        self.compare_ordered(name, "allOf", old, new, direction, depth);
        self.compare_ordered(name, "prefixItems", old, new, direction, depth);
    }

    fn compare_ordered(
        &mut self,
        name: &str,
        key: &str,
        old: &'a Value,
        new: &'a Value,
        direction: Direction,
        depth: usize,
    ) {
        let a = old[key].as_array().map_or(&[][..], Vec::as_slice);
        let b = new[key].as_array().map_or(&[][..], Vec::as_slice);
        for (i, (a, b)) in a.iter().zip(b).enumerate() {
            let item = format!("{name}.{key}[{i}]");
            if key == "prefixItems" && a["$ref"] == b["$ref"] && a != b {
                self.emit(format!("~ {item} changed"));
            }
            self.compare(&item, a, b, direction, depth + 1);
        }
        for (i, a) in a.iter().enumerate().skip(b.len()) {
            self.emit(format!("- {name}.{key}[{i}] {}", variant_label(a)));
        }
        for (i, b) in b.iter().enumerate().skip(a.len()) {
            self.emit(format!("+ {name}.{key}[{i}] {}", variant_label(b)));
        }
    }
}

type Variants<'a> = BTreeMap<(String, usize), &'a Value>;

fn variant_set(value: &Value, multiset: bool) -> Variants<'_> {
    let mut counts = BTreeMap::new();
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|variant| {
            let identity = variant_identity(variant);
            let ordinal = if multiset {
                let count = counts.entry(identity.clone()).or_insert(0);
                *count += 1;
                *count
            } else {
                0
            };
            ((identity, ordinal), variant)
        })
        .collect()
}

fn variant_identity(variant: &Value) -> String {
    fn normalize(value: &mut Value) {
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    normalize(child);
                    if matches!(key.as_str(), "anyOf" | "oneOf" | "required" | "enum") {
                        if let Some(items) = child.as_array_mut() {
                            items.sort_by_cached_key(Value::to_string);
                        }
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(normalize),
            _ => {}
        }
    }

    let mut normalized = variant.clone();
    normalize(&mut normalized);
    normalized.to_string()
}

fn pair_variants(
    old: &Variants<'_>,
    new: &Variants<'_>,
    discriminator: Option<&str>,
) -> Vec<((String, usize), (String, usize))> {
    fn discriminator_value<'a>(item: &'a Value, property: Option<&str>) -> Option<&'a Value> {
        let field = property.map_or(item, |property| &item["properties"][property]);
        field.get("const").or_else(|| {
            match property.and_then(|_| field["enum"].as_array())?.as_slice() {
                [tag] => Some(tag),
                _ => None,
            }
        })
    }

    fn compatible(a: &Value, b: &Value, discriminator: Option<&str>) -> bool {
        a.is_object()
            && b.is_object()
            && a.get("$ref").is_none()
            && b.get("$ref").is_none()
            && (a["type"].is_null() || b["type"].is_null() || a["type"] == b["type"])
            && (a["title"].is_null() || b["title"].is_null() || a["title"] == b["title"])
            && match (
                discriminator_value(a, discriminator),
                discriminator_value(b, discriminator),
            ) {
                (Some(left), Some(right)) => left == right,
                _ => true,
            }
    }

    fn best<'a>(
        item: &Value,
        candidates: &'a Variants<'_>,
        discriminator: Option<&str>,
    ) -> Option<&'a (String, usize)> {
        let properties = keys(&item["properties"]);
        let identity_tag = discriminator_value(item, discriminator);
        // A shared tag outranks a shared title, which outranks field overlap.
        let title_weight = properties.len() + 1;
        let tag_weight = title_weight * 2;
        let mut best = None;
        let mut score: Option<usize> = None;
        for (identity, candidate) in candidates {
            if !compatible(item, candidate, discriminator) {
                continue;
            }
            let titled = item["title"].as_str().is_some() && item["title"] == candidate["title"];
            let tagged = identity_tag.is_some()
                && identity_tag == discriminator_value(candidate, discriminator);
            let overlap = properties
                .intersection(&keys(&candidate["properties"]))
                .count();
            let next =
                usize::from(tagged) * tag_weight + usize::from(titled) * title_weight + overlap;
            if Some(next) > score {
                score = Some(next);
                best = Some(identity);
            } else if Some(next) == score {
                best = None;
            }
        }
        best
    }
    let mut pairs = Vec::new();
    for (identity, item) in old {
        if !item.is_object() || item.get("$ref").is_some() {
            continue;
        }
        if let Some(other) = best(item, new, discriminator) {
            if best(new[other], old, discriminator) == Some(identity) {
                pairs.push((identity.clone(), other.clone()));
            }
        }
    }
    pairs
}

fn variant_label(variant: &Value) -> &str {
    variant["$ref"]
        .as_str()
        .or_else(|| variant["title"].as_str())
        .or_else(|| variant["type"].as_str())
        .unwrap_or("inline schema")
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

    #[test]
    fn distinguishes_schema_names_from_metadata_keys_during_usage_walk() {
        let block =
            |reference| json!({"content":{"application/json":{"schema":{"$ref":reference}}}});
        let document = |required: &[&str]| {
            json!({
                "paths":{"/sample":{"post":{
                    "requestBody": block("#/components/schemas/Req"),
                    "responses":{"200":block("#/components/schemas/Shared"), "default":block("#/components/schemas/Fallback")}
                }}},
                "components":{"schemas":{
                    "Req":{
                        "example":{"$ref":"#/components/schemas/Fallback"},
                        "default":{"$ref":"#/components/schemas/Fallback"},
                        "enum":[{"$ref":"#/components/schemas/Fallback"}],
                        "x-payload":{"$ref":"#/components/schemas/Fallback"},
                        "properties":{
                            "default":{"$ref":"#/components/schemas/Shared"},
                            "example":{"$ref":"#/components/schemas/ByExample"},
                            "enum":{"$ref":"#/components/schemas/ByEnum"},
                            "x-id":{"$ref":"#/components/schemas/ByExtensionName"}
                        }
                    },
                    "Shared":{"required":required},
                    "Fallback":{"required":required},
                    "ByExample":{"required":required},
                    "ByEnum":{"required":required},
                    "ByExtensionName":{"required":required}
                }}
            })
        };
        let changes = openapi_diff(&document(&[]), &document(&["value"]));
        assert_eq!(
            changes,
            [
                "+ required ByEnum.value [BREAKING]",
                "+ required ByExample.value [BREAKING]",
                "+ required ByExtensionName.value [BREAKING]",
                "+ required Fallback.value [response]",
                "+ required Shared.value [BREAKING]",
            ]
        );
    }

    #[test]
    fn compares_root_refs_for_shared_request_and_response_payloads() {
        let document = |schema: &str| {
            let content = json!({"application/json":{"schema":{"$ref":schema}}});
            json!({
                "paths":{"/sample":{"post":{
                    "requestBody":{"$ref":"#/components/requestBodies/Body"},
                    "responses":{"default":{"$ref":"#/components/responses/Result"}}
                }}},
                "components":{
                    "requestBodies":{"Body":{"content":content}},
                    "responses":{"Result":{"content":content}},
                    "schemas":{
                        "Old":{"properties":{"value":{}}},
                        "New":{"properties":{"value":{}},"required":["value"]}
                    }
                }
            })
        };
        let changes = openapi_diff(
            &document("#/components/schemas/Old"),
            &document("#/components/schemas/New"),
        );
        assert_eq!(changes, [
            "~ $ref POST /sample request application/json: #/components/schemas/Old -> #/components/schemas/New",
            "+ required POST /sample request application/json.value [BREAKING]",
            "~ $ref POST /sample response default application/json: #/components/schemas/Old -> #/components/schemas/New",
            "+ required POST /sample response default application/json.value [response]",
        ]);
    }

    #[test]
    fn compares_union_variants_by_membership_and_tuple_items_by_position() {
        let a = json!({"$ref":"#/components/schemas/A"});
        let b = json!({"$ref":"#/components/schemas/B"});
        let c = json!({"type":"boolean"});
        let document = |one, any, prefix| {
            json!({"components":{"schemas":{
                "X":{"oneOf":one,"anyOf":any,"prefixItems":prefix},"A":{},"B":{}
            }}})
        };
        let before = document(vec![&a, &b], vec![&a, &b], vec![&a, &b]);
        let reordered = document(vec![&b, &a], vec![&b, &a], vec![&a, &b]);
        assert!(openapi_diff(&before, &reordered).is_empty());
        let varied = document(vec![&a], vec![&b, &c], vec![&b, &a]);
        assert_eq!(
            openapi_diff(&before, &varied),
            [
                "- X.anyOf variant #/components/schemas/A",
                "+ X.anyOf variant boolean",
                "- X.oneOf variant #/components/schemas/B",
                "~ $ref X.prefixItems[0]: #/components/schemas/A -> #/components/schemas/B",
                "~ $ref X.prefixItems[1]: #/components/schemas/B -> #/components/schemas/A",
            ]
        );
    }

    #[test]
    fn inline_unions_report_field_changes_and_ignore_order() {
        for union in ["oneOf", "anyOf"] {
            let a = json!({"properties":{"kind":{"enum":["a","b"]},"old":{}}});
            let b = json!({"properties":{"kind":{"enum":["a"]}},"required":["kind"]});
            let other = json!({"type":"string"});
            let doc = |variants| {
                json!({"paths":{"/sample":{"post":{"requestBody":{"content":{
                    "application/json":{"schema":{(union):variants}}
                }}}}}})
            };
            let before = doc(vec![&a, &other]);
            assert!(openapi_diff(&before, &doc(vec![&other, &a])).is_empty());
            let diff = openapi_diff(&before, &doc(vec![&other, &b]));
            for suffix in [".old [BREAKING]", ".kind [BREAKING]"] {
                assert!(
                    diff.iter().any(|change| change.ends_with(suffix)),
                    "{diff:?}"
                );
            }
            assert!(
                diff.iter().any(|change| change.starts_with("+ required")
                    && change.ends_with(".kind [BREAKING]")),
                "{diff:?}"
            );
            assert!(
                diff.iter()
                    .any(|change| change.starts_with("~ narrowed enum")),
                "{diff:?}"
            );
        }
    }

    #[test]
    fn union_discriminator_pairs_edits_without_hiding_additions_or_removals() {
        let variant = |kind, fields| json!({"properties":{"kind":{"const":kind},"data":{"properties":fields}}});
        let before = variant("edit", json!({"changed":{},"removed":{}}));
        let after = variant("edit", json!({"changed":{}}));
        let dropped = variant("drop", json!({"changed":{}}));
        let added = variant("add", json!({"changed":{}}));
        let doc = |variants| {
            json!({"components":{"schemas":{"Shape":{
                "oneOf":variants,"discriminator":{"propertyName":"kind"}
            }}}})
        };
        let diff = openapi_diff(&doc(vec![&before, &dropped]), &doc(vec![&added, &after]));
        assert_eq!(
            diff,
            [
                "- field Shape.oneOf[inline schema].data.removed [BREAKING]",
                "- Shape.oneOf variant inline schema",
                "+ Shape.oneOf variant inline schema",
            ]
        );
    }

    #[test]
    fn nested_union_reordering_does_not_change_variant_identity() {
        let a = json!({"type":"string"});
        let b = json!({"type":"boolean"});
        let doc = |variants| {
            json!({"components":{"schemas":{"Shape":{
                "anyOf":[{"properties":{"nested":{"oneOf":variants}}}]
            }}}})
        };
        assert!(openapi_diff(&doc(vec![&a, &b]), &doc(vec![&b, &a])).is_empty());
    }

    #[test]
    fn union_pairs_with_zero_overlap_after_an_addition_or_another_match() {
        let new_branch = json!({"type":"boolean"});
        let stable = json!({"$ref":"#/components/schemas/Boolean"});
        for union in ["oneOf", "anyOf"] {
            let doc = |variants| {
                json!({"paths":{"/sample":{"post":{"requestBody":{"content":{
                    "application/json":{"schema":{(union):variants}}
                }}}}}})
            };
            let a = json!({"type":"string","enum":["a","b"]});
            let b = json!({"type":"string","enum":["a"]});
            let diff = openapi_diff(
                &doc(vec![&a, &stable]),
                &doc(vec![&new_branch, &b, &stable]),
            );
            assert!(
                diff.iter()
                    .any(|change| change.starts_with("~ narrowed enum")
                        && change.ends_with("[BREAKING]")),
                "{diff:?}"
            );

            let primary = json!({"title":"Primary","properties":{"shared":{},"old":{}}});
            let primary_new = json!({"title":"Primary","properties":{"shared":{},"new":{}}});
            let fallback = json!({"properties":{"shared":{}}});
            let fallback_new = json!({"properties":{"different":{}}});
            let diff = openapi_diff(
                &doc(vec![&primary, &fallback]),
                &doc(vec![&primary_new, &fallback_new]),
            );
            assert!(
                diff.iter()
                    .any(|change| change.ends_with("[inline schema].shared [BREAKING]")),
                "{diff:?}"
            );
        }
    }

    #[test]
    fn oneof_duplicate_multiplicity_is_visible_and_order_is_ignored() {
        let a = json!({"type":"string","enum":["a","b"]});
        let duplicate = json!({"enum":["b","a"],"type":"string"});
        let b = json!({"type":"boolean"});
        let doc = |variants| json!({"components":{"schemas":{"Variant":{"oneOf":variants}}}});
        assert_eq!(
            openapi_diff(&doc(vec![&a, &b]), &doc(vec![&duplicate, &b, &a])),
            ["+ Variant.oneOf variant string"]
        );
        assert_eq!(
            openapi_diff(&doc(vec![&a, &duplicate, &b]), &doc(vec![&b, &a])),
            ["- Variant.oneOf variant string"]
        );
        assert!(openapi_diff(
            &doc(vec![&a, &duplicate, &b]),
            &doc(vec![&b, &duplicate, &a])
        )
        .is_empty());
    }

    #[test]
    fn shared_dag_targets_expand_only_once_per_direction() {
        let depth = 14;
        let mut schemas = serde_json::Map::new();
        for prefix in ["A", "B"] {
            for i in 0..depth {
                let child = json!({"$ref":format!("#/components/schemas/{prefix}{}", i + 1)});
                let schema = if i + 1 < depth {
                    json!({"properties":{"left":child,"right":child}})
                } else {
                    json!({"required": if prefix == "B" { vec!["leaf"] } else { Vec::new() }})
                };
                schemas.insert(format!("{prefix}{i}"), schema);
            }
        }
        let doc = |root| {
            let mut schemas = schemas.clone();
            schemas.insert("Root".into(), json!({"properties":{"root":{"$ref":root}}}));
            json!({"components":{"schemas":schemas}})
        };
        let changes = openapi_diff(
            &doc("#/components/schemas/A0"),
            &doc("#/components/schemas/B0"),
        );
        assert_eq!(changes.len(), depth * 2, "{changes:?}");
        assert_eq!(
            changes
                .iter()
                .filter(|line| line.starts_with("+ required "))
                .count(),
            1
        );
    }

    #[test]
    fn caps_openapi_report_and_marks_truncation() {
        let before = json!({"components":{"schemas":{"Demo":{"properties":{}}}}});
        let properties: serde_json::Map<String, Value> = (0..MAX_CHANGES + 10)
            .map(|i| (format!("field_{i}"), json!({})))
            .collect();
        let after = json!({"components":{"schemas":{"Demo":{"properties":properties}}}});
        let changes = openapi_diff(&before, &after);
        assert_eq!(changes.len(), MAX_CHANGES + 1);
        assert_eq!(changes.last().unwrap(), "... truncated");
    }
}
