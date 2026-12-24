use crate::archlint::{build_globset, ArchViolation};
use crate::config::CodemapConfig;
use crate::gitdiff::repo_path;
use crate::sources;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumSyncRule {
    pub name: String,
    #[serde(default)]
    pub source_files: Vec<String>,
    #[serde(default)]
    pub source_pattern: Option<String>,
    #[serde(default)]
    pub source_openapi_enum: Option<String>,
    pub target_file: String,
    pub target_pattern: String,
    #[serde(default)]
    pub ignore: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

pub fn check(
    root: &Path,
    codemap: &CodemapConfig,
    rules: &[EnumSyncRule],
) -> Result<Vec<ArchViolation>, String> {
    let mut violations = Vec::new();
    for rule in rules {
        let context = format!("enum_sync `{}`", rule.name);
        let target_path = repo_path(&rule.target_file);
        let target_regex =
            capture_regex(&rule.target_pattern, &format!("{context} target_pattern"))?;
        let source = match (&rule.source_openapi_enum, rule.source_files.is_empty(), &rule.source_pattern) {
            (Some(location), true, None) => openapi_keys(root, codemap, location)
                .map_err(|error| format!("{context}: {error}"))?,
            (None, false, Some(pattern)) => {
                let paths: Vec<_> = rule.source_files.iter().map(|path| repo_path(path).to_owned()).collect();
                let files = build_globset(&paths)?;
                let regex = capture_regex(pattern, &format!("{context} source_pattern"))?;
                let mut keys = BTreeSet::new();
                for file in sources::files(root, &[".".into()]).into_iter().filter(|file| files.is_match(file)) {
                    keys.extend(matches(&regex, &read(root, &file, &context)?));
                }
                keys
            }
            _ => return Err(format!("{context}: set exactly one source: source_files with source_pattern, or source_openapi_enum")),
        };
        let target = matches(&target_regex, &read(root, target_path, &context)?);
        for key in source
            .difference(&target)
            .filter(|key| !rule.ignore.contains(key))
        {
            violations.push(ArchViolation {
                rule: format!("enum-sync:{}", rule.name),
                file: target_path.into(),
                line: 1,
                detail: format!("missing key `{key}` required by {}", rule.name),
                reason: rule.reason.clone(),
            });
        }
    }
    Ok(violations)
}

pub fn capture_regex(pattern: &str, context: &str) -> Result<Regex, String> {
    let regex = Regex::new(pattern).map_err(|err| format!("{context}: {err}"))?;
    if regex.captures_len() < 2 {
        return Err(format!("{context}: regex must define capture group 1"));
    }
    Ok(regex)
}

fn read(root: &Path, file: &str, context: &str) -> Result<String, String> {
    fs::read_to_string(root.join(file))
        .map_err(|err| format!("{context}: cannot read {file}: {err}"))
}

fn matches(regex: &Regex, content: &str) -> BTreeSet<String> {
    regex
        .captures_iter(content)
        .filter_map(|captures| captures.get(1).map(|key| key.as_str().to_owned()))
        .collect()
}

fn openapi_keys(
    root: &Path,
    codemap: &CodemapConfig,
    location: &str,
) -> Result<BTreeSet<String>, String> {
    let (schema, property) = location
        .rsplit_once('.')
        .filter(|(schema, property)| !schema.is_empty() && !property.is_empty())
        .ok_or("source_openapi_enum must be SchemaName.propertyName")?;
    let file = codemap
        .openapi
        .as_deref()
        .map(repo_path)
        .ok_or("source_openapi_enum requires codemap.openapi")?;
    let document: Value = serde_json::from_str(&read(root, file, "source_openapi_enum")?)
        .map_err(|err| format!("invalid OpenAPI JSON in {file}: {err}"))?;
    let schema = resolve_refs(&document, &document["components"]["schemas"][schema])?;
    let property = resolve_refs(&document, &schema["properties"][property])?;
    let variants = property["enum"]
        .as_array()
        .ok_or_else(|| format!("no enum array at {location} in {file}"))?;
    Ok(variants
        .iter()
        .map(|value| {
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
        })
        .collect())
}

fn resolve_refs<'a>(document: &'a Value, mut value: &'a Value) -> Result<&'a Value, String> {
    let mut seen = BTreeSet::new();
    while let Some(reference) = value.get("$ref").and_then(Value::as_str) {
        if !seen.insert(reference) {
            return Err(format!("cyclic local OpenAPI ref: {reference}"));
        }
        if seen.len() > 64 {
            return Err("OpenAPI ref chain exceeds 64 references".into());
        }
        let pointer = reference
            .strip_prefix("#/")
            .ok_or_else(|| format!("expected a local OpenAPI JSON Pointer, got {reference}"))?;
        value = document
            .pointer(&format!("/{pointer}"))
            .ok_or_else(|| format!("unresolved local OpenAPI ref: {reference}"))?;
    }
    Ok(value)
}
