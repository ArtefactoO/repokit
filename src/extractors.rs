use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct MigrationTable {
    pub name: String,
    pub migration_file: String,
}

#[derive(Debug, Clone)]
pub struct OpenApiGroup {
    pub prefix: String,
    pub endpoints: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AdrEntry {
    pub file: String,
    pub title: String,
    pub status: Option<String>,
}

#[derive(Debug, Default)]
pub struct AdrIndex {
    pub active: Vec<AdrEntry>,
    pub archived_count: usize,
    pub archived_range: Option<(u32, u32)>,
}

pub fn extract_migrations(
    root: &Path,
    migrations_dir: &str,
) -> Result<Vec<MigrationTable>, String> {
    let dir = root.join(migrations_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let create_re =
        Regex::new(r"(?i)\bCREATE\s+(?:UNLOGGED\s+|TEMP\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?([a-zA-Z0-9_.\x22]+)")
            .map_err(|e| e.to_string())?;
    let drop_re = Regex::new(r"(?i)\bDROP\s+TABLE\s+(?:IF\s+EXISTS\s+)?([a-zA-Z0-9_.\x22]+)")
        .map_err(|e| e.to_string())?;

    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let mut files: Vec<_> = fs::read_dir(&dir)
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()) == Some("sql")
                && !ignore.is_ignored_path(root, p)
        })
        .collect();
    files.sort();

    let mut tables: Vec<MigrationTable> = Vec::new();
    for path in files {
        let fname = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        // Stop at goose Down section so we don't scan rollback DDL
        let up_part = content.split("-- +goose Down").next().unwrap_or(&content);
        for cap in create_re.captures_iter(up_part) {
            let tbl = cap[1].trim_matches('"').to_string();
            if !tables.iter().any(|t| t.name == tbl) {
                tables.push(MigrationTable {
                    name: tbl,
                    migration_file: fname.clone(),
                });
            }
        }
        for cap in drop_re.captures_iter(up_part) {
            let dropped = cap[1].trim_matches('"');
            tables.retain(|t| t.name != dropped);
        }
    }
    Ok(tables)
}

pub fn extract_openapi(root: &Path, openapi_path: &str) -> Result<Vec<OpenApiGroup>, String> {
    let path = root.join(openapi_path);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in {openapi_path}: {e}"))?;

    let Some(paths) = val.get("paths").and_then(|v| v.as_object()) else {
        return Ok(Vec::new());
    };

    let http_methods = ["get", "post", "put", "patch", "delete", "head", "options"];
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (route, methods_val) in paths {
        let Some(methods_obj) = methods_val.as_object() else {
            continue;
        };
        let group_key = route_group(route);
        for m in http_methods {
            if methods_obj.contains_key(m) {
                grouped.entry(group_key.clone()).or_default().push(format!(
                    "{} {}",
                    m.to_uppercase(),
                    route
                ));
            }
        }
    }

    let mut result = Vec::new();
    for (prefix, mut endpoints) in grouped {
        endpoints.sort();
        result.push(OpenApiGroup { prefix, endpoints });
    }
    Ok(result)
}

fn route_group(route: &str) -> String {
    let segs: Vec<&str> = route.split('/').filter(|s| !s.is_empty()).collect();
    match segs.as_slice() {
        [] => "/".to_string(),
        [a] => format!("/{a}"),
        ["api", b, ..] => format!("/api/{b}"),
        [a, b, ..] if !b.starts_with('{') => format!("/{a}/{b}"),
        [a, ..] => format!("/{a}"),
    }
}

pub fn extract_adrs(root: &Path, adrs_dir: &str, min_id: Option<u32>) -> Result<AdrIndex, String> {
    let dir = root.join(adrs_dir);
    if !dir.is_dir() {
        return Ok(AdrIndex::default());
    }
    let num_re = Regex::new(r"^(\d+)-").map_err(|e| e.to_string())?;

    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let mut files: Vec<_> = fs::read_dir(&dir)
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()) == Some("md") && !ignore.is_ignored_path(root, p)
        })
        .collect();
    files.sort();

    let mut out = AdrIndex::default();
    let mut min_arch: Option<u32> = None;
    let mut max_arch: Option<u32> = None;

    for path in files {
        let fname = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let Some(cap) = num_re.captures(&fname) else {
            continue;
        };
        let Ok(id) = cap[1].parse::<u32>() else {
            continue;
        };

        if let Some(min) = min_id {
            if id < min {
                out.archived_count += 1;
                min_arch = Some(min_arch.map_or(id, |v| v.min(id)));
                max_arch = Some(max_arch.map_or(id, |v| v.max(id)));
                continue;
            }
        }

        let content = fs::read_to_string(&path).unwrap_or_default();
        let mut title = fname.clone();
        let mut status = None;
        for line in content.lines().take(12) {
            let t = line.trim();
            if let Some(h) = t.strip_prefix("# ") {
                title = h.trim().to_string();
            } else if t.starts_with("Статус:") || t.starts_with("Status:") {
                status = Some(
                    t.split_once(':')
                        .map(|(_, r)| r.trim().to_string())
                        .unwrap_or_default(),
                );
            }
        }

        let rel = path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or(fname);
        out.active.push(AdrEntry {
            file: rel,
            title,
            status,
        });
    }

    if let (Some(lo), Some(hi)) = (min_arch, max_arch) {
        out.archived_range = Some((lo, hi));
    }

    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ExtraRoute {
    pub file: String,
    pub pattern: String,
}

pub fn extract_extra_routes(
    root: &Path,
    dirs: &[String],
    include_dirs: &[String],
) -> Result<Vec<ExtraRoute>, String> {
    let direct_re = Regex::new(
        r#"Handle(?:Func)?\(\s*"((?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+[^"]+)"\s*,"#,
    )
    .map_err(|e| e.to_string())?;
    let concat_re = Regex::new(
        r#"Handle(?:Func)?\(\s*"((?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+)"\s*\+\s*([a-zA-Z0-9_.]+)\s*\+\s*"([^"]+)"\s*,"#,
    )
    .map_err(|e| e.to_string())?;
    let prefix_def_re = Regex::new(r#"\b([a-zA-Z0-9_]+)\s*:?=\s*"(/[a-zA-Z0-9_/{}-]*)"#)
        .map_err(|e| e.to_string())?;
    let alias_def_re =
        Regex::new(r#"\b([a-zA-Z0-9_]+)\s*:?=\s*([a-zA-Z0-9_]+\.[A-Z][a-zA-Z0-9_]*)"#)
            .map_err(|e| e.to_string())?;
    let pkg_re = Regex::new(r"(?m)^\s*package\s+([a-zA-Z0-9_]+)").map_err(|e| e.to_string())?;

    let ignore = crate::gitignore::GitIgnore::for_root(root);
    // Collect exported Go path constants like `package deviceprotocol; const Prefix = "/..."`
    let mut pkg_consts: BTreeMap<String, String> = BTreeMap::new();
    for inc in include_dirs {
        let base = root.join(inc);
        if !base.exists() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&base)
            .into_iter()
            .filter_entry(|e| {
                e.file_name().to_str() != Some(".git") && !ignore.is_ignored_path(root, e.path())
            })
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("go")
                || p.to_string_lossy().ends_with("_test.go")
            {
                continue;
            }
            let Ok(src) = fs::read_to_string(p) else {
                continue;
            };
            let Some(pkg) = pkg_re.captures(&src).map(|c| c[1].to_string()) else {
                continue;
            };
            for cap in prefix_def_re.captures_iter(&src) {
                let name = &cap[1];
                if name.chars().next().is_some_and(|c| c.is_uppercase()) {
                    pkg_consts.insert(format!("{pkg}.{name}"), cap[2].to_string());
                }
            }
        }
    }

    let mut out = Vec::new();
    for d in dirs {
        let base = root.join(d);
        if !base.exists() {
            continue;
        }
        let mut files: Vec<_> = walkdir::WalkDir::new(&base)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                e.file_name().to_str() != Some(".git") && !ignore.is_ignored_path(root, e.path())
            })
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(|e| e.path().to_path_buf())
            .filter(|p| {
                p.extension().and_then(|s| s.to_str()) == Some("go")
                    && !p.to_string_lossy().ends_with("_test.go")
            })
            .collect();
        files.sort();

        for path in files {
            let Ok(src) = fs::read_to_string(&path) else {
                continue;
            };
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();

            let mut prefixes: BTreeMap<String, String> = BTreeMap::new();
            for cap in prefix_def_re.captures_iter(&src) {
                prefixes
                    .entry(cap[1].to_string())
                    .or_insert_with(|| cap[2].to_string());
            }
            for cap in alias_def_re.captures_iter(&src) {
                if let Some(resolved) = pkg_consts.get(&cap[2]) {
                    prefixes
                        .entry(cap[1].to_string())
                        .or_insert_with(|| resolved.clone());
                }
            }

            for cap in direct_re.captures_iter(&src) {
                out.push(ExtraRoute {
                    file: rel.clone(),
                    pattern: cap[1].to_string(),
                });
            }
            for cap in concat_re.captures_iter(&src) {
                let method = cap[1].trim();
                let var = &cap[2];
                let suffix = &cap[3];
                let pfx = prefixes
                    .get(var)
                    .or_else(|| pkg_consts.get(var))
                    .map(|s| s.as_str())
                    .unwrap_or("/<prefix>");
                out.push(ExtraRoute {
                    file: rel.clone(),
                    pattern: format!("{method} {pfx}{suffix}"),
                });
            }
        }
    }
    out.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.pattern.cmp(&b.pattern)));
    out.dedup_by(|a, b| a.file == b.file && a.pattern == b.pattern);
    Ok(out)
}

pub fn extract_env_vars(root: &Path, env_file: &str) -> Result<Vec<String>, String> {
    let path = root.join(env_file);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    Ok(env_var_names(&raw))
}

pub fn env_var_names(raw: &str) -> Vec<String> {
    let mut vars = Vec::new();
    let mut quote = None;
    let mut continued = false;
    for line in raw.lines() {
        let value = if quote.is_some() || continued {
            line
        } else {
            let line = line.trim_start();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key
                .strip_prefix("export")
                .filter(|rest| rest.starts_with(char::is_whitespace))
                .map_or(key, str::trim_start)
                .trim_end();
            if key
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                vars.push(key.to_owned());
            }
            let value = value.trim_start();
            if let Some(delimiter @ ('\x22' | '\'')) = value.chars().next() {
                quote = Some(delimiter);
                &value[1..]
            } else {
                value
            }
        };
        let mut escaped = false;
        let mut previous_whitespace = true;
        for ch in value.chars() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if quote == Some(ch) {
                quote = None;
            } else if quote.is_none() && ch == '#' && previous_whitespace {
                break;
            }
            previous_whitespace = ch.is_whitespace();
        }
        continued = escaped;
    }
    vars
}

pub fn extract_package_scripts(
    root: &Path,
    pkg_path: &str,
) -> Result<Vec<(String, String)>, String> {
    let path = root.join(pkg_path);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in {pkg_path}: {e}"))?;
    let Some(scripts) = val.get("scripts").and_then(|v| v.as_object()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (k, v) in scripts {
        if let Some(cmd) = v.as_str() {
            out.push((k.clone(), cmd.to_string()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}
