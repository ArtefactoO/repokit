use crate::config::CodemapConfig;
use crate::gitdiff::git;
use crate::sql::{
    self, column_action, column_definition, has_top_level, identifier, skip, starts, table,
    top_level,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub fn collect(
    root: &Path,
    cfg: &CodemapConfig,
    files: &BTreeSet<String>,
    base: Option<&str>,
) -> Result<Vec<(String, Vec<String>)>, String> {
    let openapi = cfg.openapi.as_deref().filter(|path| files.contains(*path));
    let env = cfg.env_file.as_deref().filter(|path| files.contains(*path));
    let migrations: Vec<_> = files
        .iter()
        .filter(|path| {
            cfg.migrations_dir
                .as_deref()
                .is_some_and(|dir| sql::is_migration(path, dir))
        })
        .collect();
    if openapi.is_none() && env.is_none() && migrations.is_empty() {
        return Ok(Vec::new());
    }
    let base = match git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{}^{{commit}}", base.unwrap_or("HEAD")),
        ],
    ) {
        Ok(hash) => Some(String::from_utf8_lossy(&hash).trim().to_owned()),
        Err(_) if base.is_none() => None,
        Err(e) => return Err(e),
    };
    let read = |path: &str| -> Result<_, String> {
        let old = match &base {
            Some(commit) if !git(root, &["ls-tree", "-z", commit, "--", path])?.is_empty() => {
                let bytes = git(root, &["show", &format!("{commit}:{path}")])?;
                Some(String::from_utf8(bytes).map_err(|e| format!("{path} at {commit}: {e}"))?)
            }
            _ => None,
        };
        let new = match fs::read_to_string(root.join(path)) {
            Ok(raw) => Some(raw),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(format!("cannot read {path}: {err}")),
        };
        Ok((old, new))
    };
    let mut groups = Vec::new();
    if let Some(path) = openapi {
        let (old, new) = read(path)?;
        let parse = |raw: Option<String>| -> Result<Value, String> {
            raw.map_or(Ok(Value::Null), |raw| {
                serde_json::from_str(&raw)
                    .map_err(|e| format!("invalid OpenAPI JSON in {path}: {e}"))
            })
        };
        groups.push(("OpenAPI".into(), openapi_diff(&parse(old)?, &parse(new)?)));
    }
    if !migrations.is_empty() {
        let mut changes = Vec::new();
        for path in migrations {
            let (old, new) = read(path)?;
            let marker = match (&old, &new) {
                (None, Some(_)) => "+",
                (Some(_), None) => "-",
                (Some(a), Some(b)) if a != b => "~",
                _ => continue,
            };
            changes.push(format!("{marker} {path}"));
            changes.extend(
                sql_diff(old.as_deref().unwrap_or(""), new.as_deref().unwrap_or(""))
                    .into_iter()
                    .map(|change| format!("  {change}")),
            );
        }
        groups.push(("SQL migrations".into(), changes));
    }
    if let Some(path) = env {
        let (old, new) = read(path)?;
        groups.push((
            "Env vars".into(),
            env_diff(old.as_deref().unwrap_or(""), new.as_deref().unwrap_or("")),
        ));
    }
    Ok(groups)
}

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

fn openapi_diff(old: &Value, new: &Value) -> Vec<String> {
    let before = routes(old);
    let after = routes(new);
    let mut changes = Vec::new();
    for (method, path) in before.difference(&after) {
        changes.push(format!("- {method} {path} [BREAKING]"));
    }
    for (method, path) in after.difference(&before) {
        changes.push(format!("+ {method} {path}"));
    }
    let old = &old["components"]["schemas"];
    let new = &new["components"]["schemas"];
    let before = keys(old);
    let after = keys(new);
    for schema in before.difference(&after) {
        changes.push(format!("- schema {schema} [BREAKING]"));
    }
    for schema in after.difference(&before) {
        changes.push(format!("+ schema {schema}"));
    }
    for schema in before.intersection(&after) {
        schema_diff(schema, &old[schema], &new[schema], &mut changes);
    }
    changes
}

fn strings(value: &Value) -> BTreeSet<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn schema_diff(name: &str, old: &Value, new: &Value, changes: &mut Vec<String>) {
    let old_props = &old["properties"];
    let new_props = &new["properties"];
    let before = keys(old_props);
    let after = keys(new_props);
    for prop in before.difference(&after) {
        changes.push(format!("- field {name}.{prop} [BREAKING]"));
    }
    for prop in after.difference(&before) {
        changes.push(format!("+ field {name}.{prop}"));
    }
    let old_required = strings(&old["required"]);
    let new_required = strings(&new["required"]);
    for prop in new_required.difference(&old_required) {
        changes.push(format!("+ required {name}.{prop} [BREAKING]"));
    }
    if let Some(enumeration) = new["enum"].as_array() {
        if old["enum"]
            .as_array()
            .is_none_or(|previous| previous.iter().any(|value| !enumeration.contains(value)))
        {
            changes.push(format!("~ narrowed enum {name} [BREAKING]"));
        }
    }
    for prop in before.intersection(&after) {
        schema_diff(
            &format!("{name}.{prop}"),
            &old_props[prop],
            &new_props[prop],
            changes,
        );
    }
    if old["items"].is_object() && new["items"].is_object() {
        schema_diff(&format!("{name}[]"), &old["items"], &new["items"], changes);
    }
}

fn sql_changes(src: &str) -> BTreeSet<String> {
    let mut changes = BTreeSet::new();
    for statement in sql::up_statements(src) {
        let tokens = &statement.tokens;
        if let Some((name, body)) = table(tokens, "create") {
            changes.insert(format!("CREATE TABLE {name}"));
            if starts(body, &["("]) {
                let mut depth = 1usize;
                if let Some(end) = body.iter().enumerate().skip(1).find_map(|(i, token)| {
                    if token == "(" {
                        depth += 1;
                    }
                    if token == ")" {
                        depth -= 1;
                    }
                    (depth == 0).then_some(i)
                }) {
                    for definition in top_level(&body[1..end], ",") {
                        if let Some((column, _)) = column_definition(definition) {
                            changes.insert(format!("ADD COLUMN {name}.{column}"));
                        }
                        record_check(&mut changes, &name, definition);
                    }
                }
            }
        }
        if let Some((first, rest)) = table(tokens, "drop") {
            changes.insert(format!("DROP TABLE {first}"));
            for part in top_level(rest, ",").into_iter().skip(1) {
                if let Some((name, _)) = identifier(part) {
                    changes.insert(format!("DROP TABLE {name}"));
                }
            }
        }
        if let Some((name, actions)) = table(tokens, "alter") {
            for action in top_level(actions, ",") {
                for (keyword, label) in [("add", "ADD"), ("drop", "DROP"), ("alter", "ALTER")] {
                    if let Some((column, tail)) = column_action(action, keyword) {
                        let description = if keyword == "alter" {
                            format!(" {}", tail.join(" "))
                        } else {
                            String::new()
                        };
                        changes.insert(format!("{label} COLUMN {name}.{column}{description}"));
                    }
                }
                record_check(&mut changes, &name, skip(action, &["add"]));
            }
        }
    }
    changes
}

fn record_check(changes: &mut BTreeSet<String>, table: &str, definition: &[String]) {
    if has_top_level(definition, &["check"]) {
        changes.insert(format!("CHECK {table} {}", definition.join(" ")));
    }
}

fn sql_diff(old: &str, new: &str) -> Vec<String> {
    let before = sql_changes(old);
    let after = sql_changes(new);
    before
        .difference(&after)
        .map(|s| format!("- {s}"))
        .chain(after.difference(&before).map(|s| format!("+ {s}")))
        .collect()
}

fn env_diff(old: &str, new: &str) -> Vec<String> {
    let before: BTreeSet<_> = crate::extractors::env_var_names(old).into_iter().collect();
    let after: BTreeSet<_> = crate::extractors::env_var_names(new).into_iter().collect();
    before
        .difference(&after)
        .map(|name| format!("- {name}"))
        .chain(after.difference(&before).map(|name| format!("+ {name}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_openapi_operations_and_schemas() {
        let old = json!({"paths": {"/items": {"delete": {}}}, "components": {"schemas": {
            "Item": {"properties": {"old": {}, "kind": {"enum": ["a", "b"]}}}
        }}});
        let new = json!({"paths": {"/items": {"post": {}}}, "components": {"schemas": {
            "Extra": {}, "Item": {"required": ["new"], "properties": {"new": {}, "kind": {"enum": ["a"]}}}
        }}});
        assert_eq!(
            openapi_diff(&old, &new),
            [
                "- DELETE /items [BREAKING]",
                "+ POST /items",
                "+ schema Extra",
                "- field Item.old [BREAKING]",
                "+ field Item.new",
                "+ required Item.new [BREAKING]",
                "~ narrowed enum Item.kind [BREAKING]",
            ]
        );
    }

    #[test]
    fn compares_sql_up_ddl() {
        let old = "CREATE TABLE old (id int);";
        let new = "CREATE TABLE new (id int CHECK (id > 0)); ALTER TABLE entry ADD a int, DROP COLUMN b, ALTER c SET NOT NULL; DROP TABLE old;\n-- +goose Down\nDROP TABLE new;";
        let diff = sql_diff(old, new);
        for expected in [
            "- CREATE TABLE old",
            "+ CREATE TABLE new",
            "+ ADD COLUMN entry.a",
            "+ DROP COLUMN entry.b",
            "+ ALTER COLUMN entry.c set not null",
            "+ DROP TABLE old",
        ] {
            assert!(diff.iter().any(|s| s == expected), "{diff:?}");
        }
        assert!(diff.iter().any(|s| s.starts_with("+ CHECK new")));
        assert!(!diff.iter().any(|s| s.contains("DROP TABLE new")));
    }

    #[test]
    fn compares_env_names_without_values() {
        assert_eq!(
            env_diff("OLD=hidden\nUP=before", "export NEW=secret\nUP=after"),
            ["- OLD", "+ NEW"]
        );
    }
}
