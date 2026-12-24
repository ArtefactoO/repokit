use crate::config::CodemapConfig;
use crate::gitdiff::git;
use crate::openapidiff::openapi_diff;
use crate::sql::{
    self, column_action, column_definition, has_top_level, skip, starts, table, top_level,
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
    let read = |path: &str| -> Result<_, String> {
        let old = match base {
            Some(commit)
                if !git(
                    root,
                    &["--literal-pathspecs", "ls-tree", "-z", commit, "--", path],
                )?
                .is_empty() =>
            {
                let bytes = git(root, &["show", &format!("{commit}:./{path}")])?;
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

fn sql_changes(src: &str) -> BTreeSet<String> {
    let mut changes = BTreeSet::new();
    for statement in sql::up_statements(src) {
        let tokens = &statement.tokens;
        if let Some((name, body)) = table(tokens, "create") {
            let mut columns = Vec::new();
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
                        if let Some((column, tail)) = column_definition(definition) {
                            columns.push(format!("{column} {}", tail.join(" ")));
                        }
                        record_check(&mut changes, &name, definition);
                    }
                }
            }
            if columns.is_empty() {
                changes.insert(format!("CREATE TABLE {name}"));
            } else {
                changes.insert(format!("CREATE TABLE {name} ({})", columns.join(", ")));
            }
        }
        for name in sql::dropped_tables(tokens) {
            changes.insert(format!("DROP TABLE {name}"));
        }
        if let Some((name, actions)) = table(tokens, "alter") {
            for action in top_level(actions, ",") {
                for (keyword, label) in [("add", "ADD"), ("drop", "DROP"), ("alter", "ALTER")] {
                    if let Some((column, tail)) = column_action(action, keyword) {
                        let description = if !tail.is_empty() {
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
                "+ required Item.new [usage unknown]",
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
            "- CREATE TABLE old (id int)",
            "+ CREATE TABLE new (id int check ( id > 0 ))",
            "+ ADD COLUMN entry.a int",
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
    #[test]
    fn shows_ddl_context_and_definition_changes() {
        let old = "CREATE TABLE t (id int); ALTER TABLE u ADD COLUMN a int;";
        let new = "CREATE TABLE t (id bigint NOT NULL, identity uuid); ALTER TABLE u ADD COLUMN a text NOT NULL;";
        assert_eq!(
            sql_diff(old, new),
            [
                "- ADD COLUMN u.a int",
                "- CREATE TABLE t (id int)",
                "+ ADD COLUMN u.a text not null",
                "+ CREATE TABLE t (id bigint not null, identity uuid)",
            ]
        );
    }
    #[test]
    fn sql_constraints_never_appear_as_columns_in_the_brief() {
        let sql = "ALTER TABLE t ADD UNIQUE NULLS NOT DISTINCT (x);
ALTER TABLE t ADD UNIQUE USING INDEX idx;
ALTER TABLE t ADD UNIQUE (x);
ALTER TABLE t ADD EXCLUDE (x WITH =);
ALTER TABLE t ADD EXCLUDE USING gist (y WITH &&);
ALTER TABLE t ADD COLUMN IF NOT EXISTS \"unique\" text;
ALTER TABLE t ADD COLUMN \"exclude\" text;\nALTER TABLE t ADD exclude int;
ALTER TABLE t ADD COLUMN identity int;";
        assert_eq!(
            sql_diff("", sql),
            [
                "+ ADD COLUMN t.exclude int",
                "+ ADD COLUMN t.exclude text",
                "+ ADD COLUMN t.identity int",
                "+ ADD COLUMN t.unique text",
            ]
        );
    }
}
