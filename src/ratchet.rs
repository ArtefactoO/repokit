use crate::config::{Config, FileSizeConfig};
use regex::Regex;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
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

pub fn run(root: &Path, config_path: &Path, cfg: &Config, check: bool) -> Result<(), String> {
    let Some(size) = &cfg.arch_lint.file_size else {
        println!("ratchet: no file-size budget configured");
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
        println!("ratchet: allowances are up to date");
        return Ok(());
    }
    for (file, lines) in &edits {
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
    let rewritten = rewrite(&raw, &edits)?;
    let updated =
        toml::from_str::<Config>(&rewritten).map_err(|e| format!("invalid ratchet result: {e}"))?;
    let mut expected = size.allow_max.clone();
    for (file, value) in edits {
        if let Some(value) = value {
            expected.insert(file, value);
        } else {
            expected.remove(&file);
        }
    }
    if updated.arch_lint.file_size.as_ref().map(|s| &s.allow_max) != Some(&expected) {
        return Err(
            "ratchet could not update all entries in [arch_lint.file_size.allow_max]".into(),
        );
    }
    replace_config(config_path, &raw, &rewritten)
        .map_err(|e| format!("cannot write {}: {e}", config_path.display()))
}

fn replace_config(path: &Path, original: &str, updated: &str) -> std::io::Result<()> {
    let path = path.canonicalize()?;
    let temporary = path.with_extension(format!("ratchet-{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        file.set_permissions(fs::metadata(&path)?.permissions())?;
        file.write_all(updated.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if fs::read_to_string(&path)? != original {
            return Err(std::io::Error::other(
                "configuration changed while ratcheting",
            ));
        }
        fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn rewrite(raw: &str, edits: &BTreeMap<String, Option<usize>>) -> Result<String, String> {
    let table =
        Regex::new(r"^\s*\[\s*arch_lint\s*\.\s*file_size\s*\.\s*allow_max\s*\]\s*(?:#.*)?$")
            .unwrap();
    let assignment = Regex::new(r#"^([ \t]*)("(?:[^"\\]|\\.)*"|'[^']*'|[A-Za-z0-9_-]+)[ \t]*=[ \t]*(\+?(?:0[xob])?[0-9A-Fa-f_]+)([ \t]*)(#[^\r\n]*)?(\r?\n)?$"#).unwrap();
    let mut inside = false;
    let mut output = String::new();
    for line in raw.split_inclusive('\n') {
        if line.trim_start().starts_with('[') {
            inside = table.is_match(line.trim_end());
        }
        if inside {
            if let Some(captures) = assignment.captures(line) {
                let key = toml::from_str::<toml::Table>(&format!("{} = 0", &captures[2]))
                    .map_err(|e| format!("invalid allow_max key: {e}"))?;
                if let Some(edit) = key.keys().next().and_then(|path| edits.get(path)) {
                    if let Some(lines) = edit {
                        let span = captures.get(3).unwrap();
                        output.push_str(&line[..span.start()]);
                        output.push_str(&lines.to_string());
                        output.push_str(&line[span.end()..]);
                    } else if let Some(comment) = captures.get(5) {
                        output.push_str(&captures[1]);
                        output.push_str(comment.as_str());
                        output.push_str(captures.get(6).map_or("", |m| m.as_str()));
                    }
                    continue;
                }
            }
        }
        output.push_str(line);
    }
    Ok(output)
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
}
