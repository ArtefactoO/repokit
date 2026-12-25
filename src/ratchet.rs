use crate::config::{Config, FileSizeConfig};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub enum Reduction {
    Delete,
    UnderBudget(usize),
    Tighten(usize),
}

pub fn reductions(
    root: &Path,
    cfg: &FileSizeConfig,
) -> Result<BTreeMap<String, Reduction>, String> {
    let mut edits = BTreeMap::new();
    if cfg.max_lines == 0 {
        return Ok(edits);
    }
    for (file, &limit) in &cfg.allow_max {
        let path = root.join(file);
        match fs::read_to_string(&path) {
            Ok(src) => {
                let lines = src.lines().count();
                if lines <= cfg.max_lines {
                    edits.insert(file.clone(), Reduction::UnderBudget(lines));
                } else if lines < limit {
                    edits.insert(file.clone(), Reduction::Tighten(lines));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                edits.insert(file.clone(), Reduction::Delete);
            }
            Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
        }
    }
    Ok(edits)
}

pub fn run(
    root: &Path,
    config_path: &Path,
    cfg: &Config,
    check: bool,
    quiet: bool,
) -> Result<(), String> {
    let Some(size) = &cfg.arch_lint.file_size else {
        if !quiet {
            println!("ratchet: no file-size budget configured");
        }
        return Ok(());
    };
    let edits: BTreeMap<_, _> = reductions(root, size)?
        .into_iter()
        .map(|(file, reduction)| {
            (
                file,
                match reduction {
                    Reduction::Tighten(lines) => Some(lines),
                    Reduction::Delete | Reduction::UnderBudget(_) => None,
                },
            )
        })
        .collect();
    if edits.is_empty() {
        if !quiet {
            println!("ratchet: allowances are up to date");
        }
        return Ok(());
    }
    for (file, lines) in edits.iter().filter(|_| !quiet) {
        match lines {
            Some(lines) => println!("ratchet: {file}: {} -> {lines}", size.allow_max[file]),
            None => println!("ratchet: {file}: remove obsolete allowance"),
        }
    }
    if check {
        return Err(format!(
            "{} file-size allowance(s) can be tightened; run repokit ratchet",
            edits.len()
        ));
    }
    let raw = fs::read_to_string(config_path)
        .map_err(|e| format!("cannot read {}: {e}", config_path.display()))?;
    let current: Config = crate::config::parse_config(&raw)
        .map_err(|e| format!("cannot read current file-size budget: {e}"))?;
    if current.arch_lint.file_size.as_ref().is_none_or(|current| {
        current.max_lines != size.max_lines || current.allow_max != size.allow_max
    }) {
        return Err("file-size budget changed while ratcheting; run repokit ratchet again".into());
    }
    let rewritten = rewrite(&raw, &edits)?;
    crate::atomicfile::write_project(
        root,
        config_path,
        rewritten.as_bytes(),
        crate::atomicfile::WriteMode::IfMatches(raw.as_bytes()),
    )
    .map_err(|e| format!("cannot write {}: {e}", config_path.display()))
}

#[derive(Deserialize)]
struct SourceConfig {
    arch_lint: SourceArchLint,
}

#[derive(Deserialize)]
struct SourceArchLint {
    file_size: SourceFileSize,
}

#[derive(Deserialize)]
struct SourceFileSize {
    allow_max: BTreeMap<String, toml::Spanned<usize>>,
}

fn rewrite(raw: &str, edits: &BTreeMap<String, Option<usize>>) -> Result<String, String> {
    // The parser supplies spans for the actual values, including quoted keys
    // and inline tables. Example text inside multiline strings has no entry.
    let source: SourceConfig =
        toml::from_str(raw).map_err(|e| format!("cannot locate allow_max entries: {e}"))?;
    let mut expected = toml::from_str::<toml::Value>(raw).map_err(|e| e.to_string())?;
    let allow_max = expected["arch_lint"]["file_size"]["allow_max"]
        .as_table_mut()
        .unwrap();
    let mut replacements = Vec::new();
    for (file, edit) in edits {
        let (file, value) = source
            .arch_lint
            .file_size
            .allow_max
            .iter()
            .find(|(original, _)| crate::gitdiff::normalized_path(original) == *file)
            .ok_or_else(|| format!("allow_max entry disappeared: {file}"))?;
        let span = value.span();
        if let Some(lines) = edit {
            let lines = i64::try_from(*lines).map_err(|e| e.to_string())?;
            allow_max.insert(file.clone(), toml::Value::Integer(lines));
            replacements.push((span, lines.to_string()));
        } else {
            allow_max.remove(file);
            let start = raw[..span.start].rfind('\n').map_or(0, |i| i + 1);
            let end = raw[span.end..]
                .find('\n')
                .map_or(raw.len(), |i| span.end + i + 1);
            let line = &raw[start..end];
            let entry = toml::from_str::<toml::Table>(line).ok();
            if !entry.is_some_and(|entry| entry.len() == 1 && entry.contains_key(file)) {
                return Err(format!("cannot remove {file}: put the allow_max entry on its own line in [arch_lint.file_size.allow_max]"));
            }
            let suffix = &raw[span.end..end];
            let comment = suffix.find('#').map_or_else(String::new, |offset| {
                let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
                format!("{}{}", &line[..indent], &suffix[offset..])
            });
            replacements.push((start..end, comment));
        }
    }
    replacements.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut updated = raw.to_owned();
    for (range, value) in replacements {
        updated.replace_range(range, &value);
    }
    let parsed = toml::from_str::<toml::Value>(&updated)
        .map_err(|e| format!("invalid ratchet result: {e}"))?;
    // Canonical serialization also compares valid TOML NaN values.
    if toml::to_string(&expected).map_err(|e| e.to_string())?
        != toml::to_string(&parsed).map_err(|e| e.to_string())?
    {
        return Err(
            "ratchet result would change TOML outside the selected allow_max entries".into(),
        );
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_only_allowances_and_preserves_comments() {
        let raw = "[arch_lint.file_size.allow_max] # budget\r\n# keep\r\n  \"src/a.rs\" = 1_000  # shrink\r\n  'src/b.rs' = 300 # keep note\r\n\"src/c.rs\" = 600\r\n\r\n[other]\r\n\"src/a.rs\" = 1000\r\n";
        let edits = BTreeMap::from([("src/a.rs".into(), Some(800)), ("src/b.rs".into(), None)]);
        assert_eq!(
            rewrite(raw, &edits).unwrap(),
            "[arch_lint.file_size.allow_max] # budget\r\n# keep\r\n  \"src/a.rs\" = 800  # shrink\r\n  # keep note\r\n\"src/c.rs\" = 600\r\n\r\n[other]\r\n\"src/a.rs\" = 1000\r\n"
        );
    }
    #[test]
    fn edits_only_real_spans_outside_both_multiline_string_styles() {
        let raw = r####"
['arch_lint'.'file_size'.'allow_max']
"src/foo.go" = 700 # real
[codemap.module_notes]
basic = """
[arch_lint.file_size.allow_max]
"src/foo.go" = 900
"""
literal = '''
[arch_lint.file_size.allow_max]
"src/foo.go" = 950
'''
unknown = nan
"####;
        let edits = BTreeMap::from([("src/foo.go".into(), Some(3))]);
        let changed = rewrite(raw, &edits).unwrap();
        assert_eq!(changed, raw.replace("700 # real", "3 # real"));
    }

    #[test]
    fn safely_tightens_inline_values_and_rejects_inline_removal() {
        let raw =
            r#"arch_lint.file_size.allow_max = { 'src/foo.go' = 700, 'src/bar.go' = 900 } # keep"#;
        let edits = BTreeMap::from([("src/foo.go".into(), Some(3))]);
        assert_eq!(rewrite(raw, &edits).unwrap(), raw.replace("700", "3"));
        assert!(rewrite(raw, &BTreeMap::from([("src/foo.go".into(), None)]))
            .unwrap_err()
            .contains("own line"));
    }
}
