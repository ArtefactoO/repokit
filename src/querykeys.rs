use crate::archlint::{build_globset, ArchViolation};
use crate::sources::{self, arguments, closing, extension, Source};
use regex::Regex;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub scan_dirs: Vec<String>,
    #[serde(default)]
    pub allow_keys: Vec<String>,
    #[serde(default)]
    pub allow_files: Vec<String>,
}

pub fn check(
    root: &Path,
    cfg: &Config,
    frontend_dirs: &[String],
) -> Result<Vec<ArchViolation>, String> {
    let dirs = if cfg.scan_dirs.is_empty() {
        frontend_dirs
    } else {
        &cfg.scan_dirs
    };
    let allowed = build_globset(&cfg.allow_files)?;
    let property = Regex::new(r"\bqueryKey\s*:\s*\[\s*~").unwrap();
    let literal = Regex::new(r#"^\[\s*(?:"([^"\r\n]+)"|'([^'\r\n]+)')"#).unwrap();
    let calls = Regex::new(r"\b(?:invalidateQueries|refetchQueries|removeQueries|resetQueries|cancelQueries|setQueryData|getQueryData)\s*\(").unwrap();
    let first_array = Regex::new(r"^\s*\[\s*~").unwrap();
    let mut defined = BTreeSet::new();
    let mut used = Vec::new();

    for file in sources::files(root, dirs) {
        if !matches!(extension(&file), "ts" | "tsx")
            || crate::impact::is_test_path(&file)
            || allowed.is_match(&file)
        {
            continue;
        }
        let text =
            fs::read_to_string(root.join(&file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        let Some(source) = Source::parse(&file, &text) else {
            continue;
        };
        let key = |offset: usize| {
            let array = source.code[offset..].find('[')? + offset;
            let cap = literal.captures(&source.uncommented[array..])?;
            Some(cap.get(1).or_else(|| cap.get(2))?.as_str().to_owned())
        };
        let mut filters = BTreeSet::new();
        for call in calls.find_iter(&source.code) {
            let opening = call.end() - 1;
            let Some(end) = closing(&source.code, opening) else {
                continue;
            };
            let args = arguments(&source.code, opening, end);
            let first = &args[0];
            let mut keys = Vec::new();
            if first_array.is_match(&source.code[first.clone()]) {
                keys.extend(key(first.start).map(|name| (first.start, name)));
            } else if source.code[first.clone()].trim_start().starts_with('{') {
                // Inspect top-level filter properties. Nested query options can
                // introduce a real definition even inside a consumer callback.
                let opening = first.start + source.code[first.clone()].find('{').unwrap();
                if let Some(end) = closing(&source.code, opening) {
                    for range in arguments(&source.code, opening, end) {
                        if let Some(hit) = property.find_at(&source.code, range.start) {
                            if hit.end() <= range.end
                                && source.code[range.start..hit.start()].trim().is_empty()
                            {
                                filters.insert(hit.start());
                                keys.extend(key(hit.start()).map(|name| (hit.start(), name)));
                            }
                        }
                    }
                }
            }
            for (offset, name) in keys {
                if !source.escaped(&text, call.start()..end + 1, &["query-ok", "arch-ok"]) {
                    used.push((file.clone(), source.line(offset), name));
                }
            }
        }
        for found in property.find_iter(&source.code) {
            if !filters.contains(&found.start()) {
                defined.extend(key(found.start()));
            }
        }
    }

    Ok(used
        .into_iter()
        .filter(|(_, _, key)| !defined.contains(key) && !cfg.allow_keys.contains(key))
        .map(|(file, line, key)| ArchViolation {
            rule: "query-key-orphan".into(),
            file,
            line,
            detail: format!("query key `{key}` has no local definition"),
            reason: "use a defined root query key or allow an external key".into(),
        })
        .collect())
}
