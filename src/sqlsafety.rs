use crate::archlint::{build_globset, ArchViolation};
use crate::config::{CodemapConfig, SqlSafetyConfig};
use crate::gitdiff::Changes;
use crate::sql::{self, column_action, has_top_level, identifier, skip, starts, table, top_level};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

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
    let base = root.join(crate::gitdiff::repo_path(dir));
    let mut violations = Vec::new();
    if !base.is_dir() {
        return Err(format!(
            "sql_safety migrations directory does not exist: {dir}"
        ));
    }
    let ignore = crate::gitignore::GitIgnore::for_root(root);
    for entry in crate::sources::walk(root, base, &ignore) {
        let entry = entry.map_err(|e| format!("cannot scan migrations: {e}"))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let file = entry
            .path()
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        if !sql::is_sql(entry.path())
            || allow.is_match(&file)
            || changes.is_some_and(|c| !c.files.contains(&file))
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
        let dropped = sql::dropped_tables(tokens);
        for name in &dropped {
            created.remove(name);
        }
        let alteration = table(tokens, "alter");
        if let Some((name, actions)) = &alteration {
            if let Some(target) = sql::renamed_table(name, actions) {
                if created.remove(name) {
                    created.insert(target);
                }
            }
        }
        if statement.allowed {
            continue;
        }
        let mut add = |rule: &str, detail: String| {
            violations.push(ArchViolation {
                severity: crate::report::Severity::Error,
                rule: format!("sql-{rule}"),
                file: file.into(),
                line: statement.line,
                detail,
                reason: "use a safe rollout or document the exception with -- sql-ok".into(),
            })
        };
        if cfg.forbid_drop_table && !dropped.is_empty() {
            add("drop-table", "DROP TABLE in an Up migration".into());
        }
        if cfg.forbid_truncate && starts(tokens, &["truncate"]) {
            add("truncate", "TRUNCATE in an Up migration".into());
        }
        if let Some((name, actions)) = alteration {
            for action in top_level(actions, ",") {
                if cfg.forbid_not_null_without_default {
                    if let Some((column, definition)) = column_action(action, "add") {
                        if has_top_level(definition, &["not", "null"])
                            && !sql::has_column_default(definition)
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
    #[test]
    fn sql_ok_applies_to_one_statement_and_only_standalone_down_ends_up() {
        let cfg = toml::from_str("").unwrap();
        let sql = r#"ALTER TABLE t
-- sql-ok
ADD COLUMN safe int; DROP TABLE live;
SELECT 1; -- +goose Down
DROP TABLE still_live;
-- sql-ok
DROP TABLE allowed; DROP TABLE also_live;
DROP TABLE another; -- sql-ok
  -- +goose Down
DROP TABLE down_only;"#;
        let found = lint("test.sql", sql, &cfg);
        assert_eq!(
            found
                .iter()
                .map(|v| (v.rule.as_str(), v.line))
                .collect::<Vec<_>>(),
            [
                ("sql-drop-table", 3),
                ("sql-drop-table", 5),
                ("sql-drop-table", 7)
            ]
        );
    }

    #[test]
    fn accepts_explicit_column_names_that_are_nonreserved_keywords() {
        let cfg = toml::from_str("").unwrap();
        let found = lint("test.sql", "ALTER TABLE t DROP COLUMN IF EXISTS identity, ADD COLUMN IF NOT EXISTS generated text NOT NULL, ALTER COLUMN partition TYPE int; ALTER TABLE t DROP CONSTRAINT identity;", &cfg);
        assert_eq!(
            found.iter().map(|x| x.rule.as_str()).collect::<Vec<_>>(),
            [
                "sql-drop-column",
                "sql-not-null-without-default",
                "sql-alter-column-type"
            ]
        );
    }

    #[test]
    fn foreign_key_actions_are_not_column_defaults() {
        let cfg = toml::from_str("").unwrap();
        let sql = "ALTER TABLE t ADD COLUMN x int NOT NULL REFERENCES p(id) ON UPDATE SET DEFAULT, ADD COLUMN y int NOT NULL REFERENCES p(id) ON DELETE SET DEFAULT, ADD COLUMN z int DEFAULT 1 NOT NULL REFERENCES p(id) ON DELETE SET DEFAULT;";
        let found = lint("test.sql", sql, &cfg);
        assert_eq!(found.len(), 2);
        assert!(found[0].detail.contains("t.x"));
        assert!(found[1].detail.contains("t.y"));
    }

    #[test]
    fn rename_moves_index_exception_and_drop_clears_all_table_names() {
        let cfg = toml::from_str("").unwrap();
        let sql = r#"
CREATE TABLE public.tmp (id int);
ALTER TABLE public.tmp RENAME TO fresh;
CREATE INDEX safe ON public.fresh(id);
ALTER TABLE public.old RENAME TO tmp;
CREATE INDEX unsafe_tmp ON public.tmp(id);
CREATE TABLE a (id int);
CREATE TABLE b (id int);
DROP TABLE a, b; -- sql-ok
ALTER TABLE old_a RENAME TO a;
ALTER TABLE old_b RENAME TO b;
CREATE INDEX unsafe_a ON a(id);
CREATE INDEX unsafe_b ON b(id);
"#;
        let found = lint("test.sql", sql, &cfg);
        assert_eq!(
            found.iter().map(|v| v.line).collect::<Vec<_>>(),
            [6, 12, 13]
        );
    }

    #[test]
    fn preserves_non_ascii_case_sensitive_dollar_quote_tags() {
        let cfg = toml::from_str("").unwrap();
        let sql = "DO $Метка$ BEGIN PERFORM '$метка$'; DROP TABLE hidden; END; $Метка$;\nDROP TABLE live;";
        let found = lint("test.sql", sql, &cfg);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line, 2);
    }
}
