use crate::config::CodemapConfig;
use crate::gitdiff::git;
use crate::openapidiff::openapi_diff;
use crate::sql::{
    self, column_action, column_definition, has_top_level, skip, starts, table, top_level,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub const DEPENDENCIES: &str = "Dependencies";

pub fn collect(
    root: &Path,
    cfg: &CodemapConfig,
    files: &BTreeSet<String>,
    base: Option<&str>,
    brief: bool,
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
    if brief {
        let mut dependencies = Vec::new();
        for file in files.iter().filter(|file| {
            let name = Path::new(file)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            matches!(name, "go.mod" | "Cargo.toml" | "pyproject.toml")
                || file.as_str() == "package.json"
                || cfg.package_json.as_deref() == Some(file.as_str())
        }) {
            let (old, new) = read(file)?;
            let previous = manifest(file, old.as_deref())?;
            let current = manifest(file, new.as_deref())?;
            for key in previous
                .keys()
                .chain(current.keys())
                .collect::<BTreeSet<_>>()
            {
                let key_label = format!("{file}: {key}");
                let key_label = crate::seclint::redact(&key_label);
                match (previous.get(key), current.get(key)) {
                    (None, Some(value)) => {
                        dependencies.push(format!("+ {key_label} {}", redact_urls(value)))
                    }
                    (Some(value), None) => {
                        dependencies.push(format!("- {key_label} {}", redact_urls(value)))
                    }
                    (Some(a), Some(b)) if a != b => dependencies.push(format!(
                        "~ {key_label} {} -> {}",
                        redact_urls(a),
                        redact_urls(b)
                    )),
                    _ => {}
                }
            }
        }
        if !dependencies.is_empty() {
            groups.push((DEPENDENCIES.into(), dependencies));
        }
    }
    Ok(groups)
}

fn redact_urls(spec: &str) -> String {
    static URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s"<>{}\\|]+"#).unwrap()
    });
    URL.replace_all(spec, |hit: &regex::Captures<'_>| {
        let (scheme, address) = hit[0].split_once("://").unwrap();
        let authority_end = address.find(['/', '?', '#']).unwrap_or(address.len());
        let (authority, suffix) = address.split_at(authority_end);
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let Some((path, query)) = suffix.split_once('?') else {
            return format!("{scheme}://{host}{suffix}");
        };
        if path.contains('#') {
            return format!("{scheme}://{host}{suffix}");
        }
        let (query, fragment) = query.split_once('#').map_or((query, ""), |(q, f)| (q, f));
        let query = query
            .split('&')
            .map(|parameter| {
                if let Some((name, _)) = parameter.split_once('=') {
                    if sensitive_parameter(name) {
                        return format!("{name}=<redacted>");
                    }
                }
                parameter.to_owned()
            })
            .collect::<Vec<_>>()
            .join("&");
        let suffix = if fragment.is_empty() {
            String::new()
        } else {
            format!("#{fragment}")
        };
        format!("{scheme}://{host}{path}?{query}{suffix}")
    })
    .into_owned()
}

fn sensitive_parameter(name: &str) -> bool {
    let mut decoded = Vec::new();
    let mut chars = name.bytes();
    while let Some(byte) = chars.next() {
        let byte = if byte == b'%' {
            let Some(high) = chars.next().and_then(|byte| (byte as char).to_digit(16)) else {
                return false;
            };
            let Some(low) = chars.next().and_then(|byte| (byte as char).to_digit(16)) else {
                return false;
            };
            (high * 16 + low) as u8
        } else {
            byte
        };
        decoded.push(byte.to_ascii_lowercase());
    }
    matches!(
        decoded.as_slice(),
        b"token"
            | b"key"
            | b"secret"
            | b"password"
            | b"auth"
            | b"access_token"
            | b"sig"
            | b"apikey"
            | b"api_key"
            | b"credential"
            | b"signature"
            | b"x-amz-signature"
            | b"x-amz-credential"
    )
}

fn manifest_toml_error(file: &str, body: &str, err: &toml::de::Error) -> String {
    // Parser messages can include user-supplied names and values.
    let reason = [
        "invalid inline table",
        "invalid array",
        "invalid string",
        "invalid table header",
        "duplicate key",
        "unexpected content",
    ]
    .into_iter()
    .find(|reason| err.message().starts_with(reason))
    .unwrap_or("invalid TOML syntax");
    if let Some(span) = err.span() {
        let line = body
            .bytes()
            .take(span.start)
            .filter(|&byte| byte == b'\n')
            .count()
            + 1;
        format!("invalid dependency manifest {file} at line {line}: {reason}")
    } else {
        format!("invalid dependency manifest {file}: {reason}")
    }
}

fn manifest(file: &str, body: Option<&str>) -> Result<BTreeMap<String, String>, String> {
    let mut deps = BTreeMap::new();
    let Some(body) = body else { return Ok(deps) };
    let invalid =
        |err: &dyn std::fmt::Display| format!("invalid dependency manifest {file}: {err}");
    match Path::new(file).file_name().and_then(|name| name.to_str()) {
        Some("go.mod") => {
            let mut in_require = false;
            for line in body.lines().map(str::trim) {
                let (code, comment) = line.split_once("//").unwrap_or((line, ""));
                let fields: Vec<_> = code.split_whitespace().collect();
                match fields.as_slice() {
                    ["require", "("] => in_require = true,
                    [")"] => in_require = false,
                    [module, version]
                        if in_require && !comment.trim_start().starts_with("indirect") =>
                    {
                        deps.insert(module.trim_matches('"').into(), (*version).into());
                    }
                    ["require", module, version]
                        if !comment.trim_start().starts_with("indirect") =>
                    {
                        deps.insert(module.trim_matches('"').into(), (*version).into());
                    }
                    _ => {}
                }
            }
        }
        Some("Cargo.toml") => {
            let document: toml::Value =
                toml::from_str(body).map_err(|err| manifest_toml_error(file, body, &err))?;
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(table) = document.get(kind).and_then(toml::Value::as_table) {
                    deps.extend(table.iter().map(|(name, spec)| {
                        (
                            format!("{kind}/{name}"),
                            spec.as_str()
                                .map_or_else(|| spec.to_string(), str::to_owned),
                        )
                    }));
                }
            }
        }
        Some("pyproject.toml") => {
            let document: toml::Value =
                toml::from_str(body).map_err(|err| manifest_toml_error(file, body, &err))?;
            let package = regex::Regex::new(r"^\s*([A-Za-z0-9][A-Za-z0-9._-]*)(.*)$").unwrap();
            let canonical = regex::Regex::new(r"[-_.]+").unwrap();
            let mut requirements = BTreeMap::new();
            if let Some(items) = document
                .get("project")
                .and_then(|project| project.get("dependencies"))
                .and_then(toml::Value::as_array)
            {
                for item in items.iter().filter_map(toml::Value::as_str) {
                    if let Some(parts) = package.captures(item) {
                        let name = canonical.replace_all(&parts[1], "-").to_ascii_lowercase();
                        let version = parts.get(2).unwrap().as_str().trim();
                        requirements
                            .entry(name)
                            .or_insert_with(BTreeSet::new)
                            .insert(version);
                    }
                }
            }
            return Ok(requirements
                .into_iter()
                .map(|(name, specs)| {
                    let versions = specs
                        .into_iter()
                        .map(|spec| if spec.is_empty() { "*" } else { spec })
                        .collect::<Vec<_>>()
                        .join(" | ");
                    (name, versions)
                })
                .collect());
        }
        _ => {
            let document: Value = serde_json::from_str(body).map_err(|err| invalid(&err))?;
            for kind in ["dependencies", "devDependencies"] {
                if let Some(table) = document[kind].as_object() {
                    deps.extend(table.iter().filter_map(|(name, spec)| {
                        Some((format!("{kind}/{name}"), spec.as_str()?.to_owned()))
                    }));
                }
            }
        }
    }
    Ok(deps)
}

fn sql_changes(src: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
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
                            columns.push(sql_definition(&column, tail));
                        }
                        record_check(&mut changes, &name, definition);
                    }
                }
            }
            if columns.is_empty() {
                let definition = format!("CREATE TABLE {name}");
                changes.insert(definition.clone(), definition);
            } else {
                let (raw, display): (Vec<_>, Vec<_>) = columns.into_iter().unzip();
                changes.insert(
                    format!("CREATE TABLE {name} ({})", raw.join(", ")),
                    format!("CREATE TABLE {name} ({})", display.join(", ")),
                );
            }
        }
        for name in sql::dropped_tables(tokens) {
            let definition = format!("DROP TABLE {name}");
            changes.insert(definition.clone(), definition);
        }
        if let Some((name, actions)) = table(tokens, "alter") {
            for action in top_level(actions, ",") {
                for (keyword, label) in [("add", "ADD"), ("drop", "DROP"), ("alter", "ALTER")] {
                    if let Some((column, tail)) = column_action(action, keyword) {
                        let (raw, display) =
                            sql_definition(&format!("{label} COLUMN {name}.{column}"), tail);
                        changes.insert(raw, display);
                    }
                }
                record_check(&mut changes, &name, skip(action, &["add"]));
            }
        }
    }
    changes
}

fn sql_definition(label: &str, tokens: &[String]) -> (String, String) {
    if tokens.is_empty() {
        (label.into(), label.into())
    } else {
        // Compare original definitions internally so a default-only edit remains visible.
        (
            format!("{label} {}", tokens.join(" ")),
            format!("{label} {}", safe_sql_definition(tokens)),
        )
    }
}

fn safe_sql_definition(tokens: &[String]) -> String {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut default = false;
    let mut cases = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1).map(String::as_str);
        let constraint = match token.as_str() {
            "not" => next == Some("null"),
            "primary" => next == Some("key"),
            "constraint" | "check" | "unique" | "references" | "generated" => true,
            _ => false,
        };
        if default && depth == 0 && cases == 0 && constraint {
            default = false;
        }
        if !default {
            parts.push(token.as_str());
            if depth == 0 && token == "default" {
                parts.push("<redacted>");
                default = true;
            }
        }
        match token.as_str() {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            "case" if default => cases += 1,
            "end" if default => cases = cases.saturating_sub(1),
            _ => {}
        }
    }
    parts.join(" ")
}

fn record_check(changes: &mut BTreeMap<String, String>, table: &str, definition: &[String]) {
    if has_top_level(definition, &["check"]) {
        let (raw, display) = sql_definition(&format!("CHECK {table}"), definition);
        changes.insert(raw, display);
    }
}

fn sql_diff(old: &str, new: &str) -> Vec<String> {
    let before = sql_changes(old);
    let after = sql_changes(new);
    before
        .iter()
        .filter(|(raw, _)| !after.contains_key(*raw))
        .map(|(_, display)| format!("- {display}"))
        .chain(
            after
                .iter()
                .filter(|(raw, _)| !before.contains_key(*raw))
                .map(|(_, display)| format!("+ {display}")),
        )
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
    fn reports_default_only_edits_without_values() {
        let old = "CREATE TABLE example (name bool DEFAULT NOT parse('old-secret') NOT NULL);";
        let new = "CREATE TABLE example (name bool DEFAULT NOT parse('new-secret') NOT NULL);";
        assert_eq!(
            sql_diff(old, new),
            [
                "- CREATE TABLE example (name bool default <redacted> not null)",
                "+ CREATE TABLE example (name bool default <redacted> not null)"
            ]
        );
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
