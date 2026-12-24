use crate::archlint::{build_globset, ArchViolation};
use crate::config::{CodemapConfig, SqlSafetyConfig};
use crate::gitdiff::Changes;
use crate::sql::{self, column_action, has_top_level, identifier, skip, starts, table, top_level};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

pub fn check(
    root: &Path,
    cfg: &SqlSafetyConfig,
    codemap: &CodemapConfig,
    changes: Option<&Changes>,
) -> Result<Vec<ArchViolation>, String> {
    let dir = cfg
        .migrations_dir
        .as_deref()
        .or(codemap.migrations_dir.as_deref())
        .ok_or("sql_safety needs migrations_dir or codemap.migrations_dir")?;
    let allow = build_globset(&cfg.allow_files)?;
    let base = root.join(dir);
    let mut violations = Vec::new();
    if !base.is_dir() {
        return Ok(violations);
    }
    for entry in WalkDir::new(base).sort_by_file_name() {
        let entry = entry.map_err(|e| format!("cannot scan migrations: {e}"))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let file = entry
            .path()
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy();
        if !sql::is_migration(&file, dir)
            || allow.is_match(file.as_ref())
            || changes.is_some_and(|c| !c.files.contains(file.as_ref()))
        {
            continue;
        }
        let src =
            fs::read_to_string(entry.path()).map_err(|e| format!("cannot read {file}: {e}"))?;
        violations.extend(lint(&file, &src, cfg));
    }
    Ok(violations)
}

fn lint(file: &str, src: &str, cfg: &SqlSafetyConfig) -> Vec<ArchViolation> {
    let mut violations = Vec::new();
    let mut created = BTreeSet::new();
    for statement in sql::up_statements(src) {
        let tokens = &statement.tokens;
        if let Some((name, _)) = table(tokens, "create") {
            if !has_top_level(tokens, &["if", "not", "exists"]) {
                created.insert(name);
            }
        }
        if let Some((name, _)) = table(tokens, "drop") {
            created.remove(&name);
        }
        if statement.allowed {
            continue;
        }
        let mut add = |rule: &str, detail: String| {
            violations.push(ArchViolation {
                rule: format!("sql-{rule}"),
                file: file.into(),
                line: statement.line,
                detail,
                reason: "use a safe rollout or document the exception with -- sql-ok".into(),
            })
        };
        if cfg.forbid_drop_table && table(tokens, "drop").is_some() {
            add("drop-table", "DROP TABLE in an Up migration".into());
        }
        if let Some((name, actions)) = table(tokens, "alter") {
            for action in top_level(actions, ",") {
                if cfg.forbid_not_null_without_default {
                    if let Some((column, definition)) = column_action(action, "add") {
                        if has_top_level(definition, &["not", "null"])
                            && !has_top_level(definition, &["default"])
                        {
                            add(
                                "not-null-without-default",
                                format!("ADD COLUMN {name}.{column} uses NOT NULL without DEFAULT"),
                            );
                        }
                    }
                }
                if cfg.forbid_drop_column {
                    if let Some((column, _)) = column_action(action, "drop") {
                        add(
                            "drop-column",
                            format!("DROP COLUMN {name}.{column} in an Up migration"),
                        );
                    }
                }
                if cfg.forbid_alter_column_type {
                    if let Some((column, definition)) = column_action(action, "alter") {
                        if starts(skip(definition, &["set", "data"]), &["type"]) {
                            add(
                                "alter-column-type",
                                format!("ALTER COLUMN {name}.{column} changes its type"),
                            );
                        }
                    }
                }
            }
        }
        if cfg.forbid_index_without_concurrently && starts(tokens, &["create"]) {
            let index = skip(&tokens[1..], &["unique"]);
            if starts(index, &["index"]) && !starts(&index[1..], &["concurrently"]) {
                if let Some(target) = index
                    .iter()
                    .position(|word| word == "on")
                    .and_then(|i| identifier(skip(&index[i + 1..], &["only"])))
                    .map(|(name, _)| name)
                {
                    if !created.contains(&target) {
                        add(
                            "index-without-concurrently",
                            format!("CREATE INDEX on {target} without CONCURRENTLY"),
                        );
                    }
                }
            }
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_up_statements_and_respects_exceptions() {
        let cfg = toml::from_str("").unwrap();
        let sql = r#"
-- +goose Up
ALTER TABLE items ADD COLUMN bad text NOT NULL, DROP COLUMN deprecated, ALTER COLUMN label SET DATA TYPE varchar(20);
ALTER TABLE items ADD good int NOT NULL DEFAULT (1);
ALTER TABLE items ADD COLUMN ok text CHECK (ok IS NOT NULL);
ALTER TABLE items DROP CONSTRAINT old_check;
DROP TABLE obsolete;
-- sql-ok: intentionally remove staging table
DROP TABLE staging;
DROP TABLE preview; -- sql-ok
DROP TABLE still_unsafe;
CREATE UNIQUE INDEX idx ON items(label);
CREATE INDEX CONCURRENTLY safe_idx ON items(label);
CREATE TABLE public."new_table" (id bigint PRIMARY KEY);
CREATE UNIQUE INDEX new_idx ON public.new_table(id);
CREATE TABLE IF NOT EXISTS maybe_existing (id int);
CREATE INDEX maybe_idx ON maybe_existing(id);
SELECT '-- +goose Down; DROP TABLE hidden', $$; DROP TABLE hidden$$;
/* ; DROP TABLE hidden; */
-- +goose Down
DROP TABLE items;
"#;
        let found = lint("test.sql", sql, &cfg);
        let rules: Vec<_> = found.iter().map(|v| v.rule.as_str()).collect();
        assert_eq!(
            rules,
            [
                "sql-not-null-without-default",
                "sql-drop-column",
                "sql-alter-column-type",
                "sql-drop-table",
                "sql-drop-table",
                "sql-index-without-concurrently",
                "sql-index-without-concurrently",
            ]
        );
        assert_eq!(found[0].line, 3);
    }

    #[test]
    fn ignores_only_allowlisted_migration_files() {
        let root = std::env::temp_dir().join(format!("repokit-sql-{}", std::process::id()));
        fs::create_dir_all(root.join("migrations")).unwrap();
        for file in ["0001_legacy.sql", "0002_current.sql"] {
            fs::write(root.join("migrations").join(file), "DROP TABLE demo;").unwrap();
        }
        let cfg = toml::from_str("allow_files = ['migrations/0001_*.sql']").unwrap();
        let codemap = CodemapConfig {
            migrations_dir: Some("migrations".into()),
            ..Default::default()
        };
        let found = check(&root, &cfg, &codemap, None).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file, "migrations/0002_current.sql");
        fs::remove_dir_all(root).unwrap();
    }
}
