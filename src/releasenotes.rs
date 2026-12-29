use crate::gitdiff::{git, is_worktree, read_at_commit, resolve_commit, Changes};
use crate::report::{ReportIssue, Severity};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReleaseNotesConfig {
    pub enabled: bool,
    pub path: String,
    pub locales: Vec<String>,
    pub require_on_change: bool,
    pub ignore_paths: Vec<String>,
    pub missing_behavior: MissingBehavior,
    pub severity: Severity,
}

impl Default for ReleaseNotesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: "src/release-notes.json".into(),
            locales: vec!["ru".into(), "en".into()],
            require_on_change: true,
            ignore_paths: Vec::new(),
            missing_behavior: MissingBehavior::Warn,
            severity: Severity::Error,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MissingBehavior {
    Warn,
    Error,
}

pub fn check(
    root: &Path,
    config: &crate::config::Config,
    base: Option<&str>,
) -> Result<Option<ReportIssue>, String> {
    let Some(cfg) = config.release_notes.as_ref().filter(|cfg| cfg.enabled) else {
        return Ok(None);
    };
    let path = Path::new(&cfg.path);
    let issue = |rule: &str, severity, line, detail| {
        Ok(Some(ReportIssue {
            source: "release-notes",
            severity,
            rule: rule.into(),
            file: cfg.path.clone(),
            line,
            detail,
            reason: String::new(),
        }))
    };

    let bytes = match crate::atomicfile::read_project(root, path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let severity = match cfg.missing_behavior {
                MissingBehavior::Warn => Severity::Warn,
                MissingBehavior::Error => Severity::Error,
            };
            return issue(
                "missing-file",
                severity,
                1,
                "create the release notes file or set enabled = false in [release_notes]".into(),
            );
        }
        Err(err) => return Err(format!("cannot read release notes at {}: {err}", cfg.path)),
    };
    let entries = match parse(&bytes) {
        Ok(entries) => entries,
        Err((line, detail)) => return issue("invalid-schema", cfg.severity, line, detail),
    };
    let current = match validate(&entries, &cfg.locales) {
        Ok(current) => current,
        Err(detail) => return issue("invalid-schema", cfg.severity, 1, detail),
    };

    if !cfg.require_on_change {
        return Ok(None);
    }
    if base.is_none() && !is_worktree(root)? {
        return Ok(None);
    }
    let base = base
        .map(|revision| resolve_commit(root, revision))
        .transpose()?;
    let changes = Changes::collect(root, base.as_deref())?;
    let ignore = crate::archlint::build_globset(&cfg.ignore_paths)?;
    // The working-copy read already checked that path stays inside the project.
    let path = path.strip_prefix(root).unwrap_or(path);
    let path = crate::gitdiff::normalized_path(&path.to_string_lossy());
    let path = path
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect::<Vec<_>>()
        .join("/");
    let map = Path::new(&config.codemap.output);
    let map = map.strip_prefix(root).unwrap_or(map);
    if !changes.files.iter().any(|file| {
        Path::new(file) != map && !ignore.is_match(file) && !same_worktree_file(root, file, &path)
    }) {
        return Ok(None);
    }

    let mut previous = Vec::new();
    if let Some(revision) = base.as_deref().or(changes.baseline.as_deref()) {
        if let Some(bytes) = read_previous(root, revision, &path)? {
            previous = match parse(&bytes) {
                Ok(entries) => entries,
                Err((_, detail)) => {
                    return issue(
                        "invalid-baseline",
                        cfg.severity,
                        1,
                        format!("release notes at {revision}: {detail}"),
                    );
                }
            };
        }
    }

    let old_ids: BTreeSet<_> = previous
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .collect();
    let old_texts: BTreeSet<_> = previous
        .iter()
        .filter_map(|entry| localized_text(entry, &cfg.locales).ok())
        .collect();
    if current
        .into_iter()
        .any(|(id, text)| !old_ids.contains(id) && !old_texts.contains(&text))
    {
        return Ok(None);
    }
    issue(
        "missing-entry",
        cfg.severity,
        1,
        "add a release note with a new id and new localized text for these changes".into(),
    )
}

fn read_previous(root: &Path, revision: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    if let Some(bytes) = read_at_commit(root, revision, path)? {
        return Ok(Some(bytes));
    }

    // Git tree lookups preserve case even when both names open the same worktree file.
    let names = git(root, &["ls-tree", "-r", "--name-only", "-z", revision])?;
    for name in names
        .split(|byte| *byte == 0)
        .filter_map(|name| std::str::from_utf8(name).ok())
    {
        if same_worktree_file(root, name, path) {
            return read_at_commit(root, revision, name);
        }
    }
    Ok(None)
}

fn same_worktree_file(root: &Path, name: &str, path: &str) -> bool {
    if name == path {
        return true;
    }
    if name.to_lowercase() != path.to_lowercase() {
        return false;
    }

    let name = root.join(name);
    let path = root.join(path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (name.symlink_metadata(), path.symlink_metadata()) {
            (Ok(name), Ok(path)) => (name.dev(), name.ino()) == (path.dev(), path.ino()),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        name.canonicalize()
            .is_ok_and(|name| path.canonicalize().is_ok_and(|path| name == path))
    }
}

fn parse(bytes: &[u8]) -> Result<Vec<Value>, (usize, String)> {
    match serde_json::from_slice(bytes) {
        Ok(Value::Array(entries)) => Ok(entries),
        Ok(_) => Err((1, "release notes must be a JSON array".into())),
        Err(err) => Err((
            err.line().max(1),
            format!("invalid release notes JSON: {err}"),
        )),
    }
}

type LocalizedText<'a> = Vec<Vec<&'a str>>;

fn validate<'a>(
    entries: &'a [Value],
    locales: &[String],
) -> Result<Vec<(&'a str, LocalizedText<'a>)>, String> {
    static ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").unwrap());
    let mut ids = BTreeSet::new();
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let mut validate_entry = || {
                if !entry.is_object() {
                    return Err("expected an object".into());
                }
                let id = entry["id"]
                    .as_str()
                    .filter(|id| ID.is_match(id))
                    .ok_or("id must be a kebab-case string")?;
                if !ids.insert(id) {
                    return Err("duplicate id".into());
                }
                if !entry["date"].as_str().is_some_and(valid_date) {
                    return Err("date must be a valid calendar date in YYYY-MM-DD format".into());
                }
                if !entry["version"].is_null() && nonblank(&entry["version"]).is_none() {
                    return Err("version must be a non-empty string".into());
                }
                let text = localized_text(entry, locales)?;
                if let Some(first) = locales.first() {
                    if locales
                        .iter()
                        .any(|locale| entry[locale].is_array() != entry[first].is_array())
                    {
                        return Err("localized fields must all be strings or all arrays".into());
                    }
                }
                if let Some(first) = text.first() {
                    if text.iter().any(|lines| lines.len() != first.len()) {
                        return Err("localized arrays must have the same length".into());
                    }
                    let unique: BTreeSet<_> = text.iter().collect();
                    if unique.len() != text.len() {
                        return Err("localized fields must have different text".into());
                    }
                }
                Ok((id, text))
            };
            validate_entry().map_err(|detail: String| format!("entry {}: {detail}", index + 1))
        })
        .collect()
}

fn localized_text<'a>(entry: &'a Value, locales: &[String]) -> Result<LocalizedText<'a>, String> {
    locales
        .iter()
        .map(|locale| {
            let value = &entry[locale];
            let lines = match value {
                Value::Array(lines) if !lines.is_empty() => lines.iter().map(nonblank).collect(),
                _ => nonblank(value).map(|line| vec![line]),
            };
            lines.ok_or_else(|| {
                format!("{locale} must be a non-empty string or array of non-empty strings")
            })
        })
        .collect()
}

fn nonblank(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn valid_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || ![&bytes[..4], &bytes[5..7], &bytes[8..]]
            .into_iter()
            .flatten()
            .all(u8::is_ascii_digit)
    {
        return false;
    }

    let year: u32 = date[..4].parse().unwrap();
    let month: u32 = date[5..7].parse().unwrap();
    let day: u32 = date[8..].parse().unwrap();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    year > 0 && (1..=days).contains(&day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_calendar_dates() {
        for date in ["0001-01-01", "2000-02-29", "2024-02-29", "9999-12-31"] {
            assert!(valid_date(date), "{date}");
        }
        for date in [
            "0000-01-01",
            "1900-02-29",
            "2023-02-29",
            "2024-04-31",
            "2024-01-00",
            "2024-00-01",
            "2024-13-01",
            "2024-2-29",
            "2024-02-+1",
            "2024/02/29",
            "２０２４-02-01",
        ] {
            assert!(!valid_date(date), "{date}");
        }
    }
}
