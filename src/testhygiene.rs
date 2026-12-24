use crate::archlint::{build_globset, ArchViolation};
use crate::config::{default_true, CodemapConfig};
use crate::gitdiff::Changes;
use crate::sources::{self, arguments, closing, extension, Source};
use regex::Regex;
use serde::Deserialize;
use std::fs;
use std::path::Path;

#[derive(Debug, Deserialize)]
pub struct Config {
    #[serde(default = "default_true")]
    pub forbid_fixed_sleep: bool,
    #[serde(default)]
    pub allow_files: Vec<String>,
    #[serde(default)]
    pub only_changed: bool,
}

pub fn is_test(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    match extension(file) {
        "go" => name.ends_with("_test.go"),
        "ts" | "tsx" | "js" | "jsx" | "mts" => {
            let stem = name.rsplit_once('.').unwrap().0;
            stem.ends_with(".test") || stem.ends_with(".spec")
        }
        "py" => name.starts_with("test_") || name.ends_with("_test.py"),
        "rs" => name.ends_with("_test.rs") || file.split('/').any(|part| part == "tests"),
        _ => false,
    }
}

pub fn check(
    root: &Path,
    codemap: &CodemapConfig,
    cfg: &Config,
    changes: Option<&Changes>,
) -> Result<Vec<ArchViolation>, String> {
    let allowed = build_globset(&cfg.allow_files)?;
    let mut violations = Vec::new();
    if !cfg.forbid_fixed_sleep {
        return Ok(violations);
    }
    let rules = [
        Regex::new(r"\btime\s*\.\s*Sleep\s*\(").unwrap(),
        Regex::new(r"\b(?:waitForTimeout|setTimeout)\s*\(").unwrap(),
        Regex::new(r"\b(?:time|asyncio)\s*\.\s*sleep\s*\(").unwrap(),
        Regex::new(r"\b(?:thread|tokio\s*::\s*time)\s*::\s*sleep\s*\(").unwrap(),
    ];
    let zero_duration =
        Regex::new(r"\b(?:Duration\s*::\s*ZERO|from_(?:secs|millis)\s*\(\s*0\s*\))$").unwrap();
    let positive_number = Regex::new(r"^\+?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$").unwrap();
    for file in sources::files(root, &codemap.include_dirs) {
        if !is_test(&file)
            || allowed.is_match(&file)
            || changes.is_some_and(|changes| !changes.files.contains(&file))
        {
            continue;
        }
        let text =
            fs::read_to_string(root.join(&file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        let Some(source) = Source::parse(&file, &text) else {
            continue;
        };
        let rule = match extension(&file) {
            "go" => &rules[0],
            "py" => &rules[2],
            "rs" => &rules[3],
            _ => &rules[1],
        };
        for hit in rule.find_iter(&source.code) {
            let opening = hit.end() - 1;
            let Some(end) = closing(&source.code, opening) else {
                continue;
            };
            let args = arguments(&source.code, opening, end);
            let first = source.code[args[0].clone()].trim();
            let timeout = hit.as_str().starts_with("setTimeout");
            if timeout {
                let Some(delay) = args.get(1).map(|range| source.code[range.clone()].trim()) else {
                    continue;
                };
                if !positive_number.is_match(delay)
                    || !delay.parse::<f64>().is_ok_and(|ms| ms > 0.0)
                {
                    continue;
                }
            } else if extension(&file) != "rs" && first.parse::<f64>() == Ok(0.0)
                || extension(&file) == "rs" && zero_duration.is_match(first)
            {
                continue;
            }

            let line = source.line(hit.start());
            if source.escaped(&text, hit.start()..end + 1, &["test-ok", "arch-ok"]) {
                continue;
            }
            violations.push(ArchViolation {
                rule: "fixed-test-sleep".into(),
                file: file.clone(),
                line,
                detail: "fixed sleep in test".into(),
                reason: "wait for the condition under test".into(),
            });
        }
    }
    Ok(violations)
}

pub fn pyramid(root: &Path, codemap: &CodemapConfig) -> (usize, usize) {
    let (mut unit, mut integration) = (0, 0);
    for file in sources::files(root, &codemap.include_dirs) {
        if !is_test(&file) {
            continue;
        }
        if file
            .split('/')
            .any(|part| matches!(part, "e2e" | "integration" | "integration_tests"))
            || fs::read_to_string(root.join(&file))
                .is_ok_and(|text| text.contains("playwright") || text.contains("TEST_DATABASE_URL"))
        {
            integration += 1;
        } else {
            unit += 1;
        }
    }
    (unit, integration)
}
