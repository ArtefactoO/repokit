mod html;
mod strings;

use crate::report::{ReportIssue, Severity};
use crate::sources::{self, children, descendants};
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use strings::Literal;
use tree_sitter::{Node, Parser, Tree};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OnboardingConfig {
    pub enabled: bool,
    pub config_paths: Vec<String>,
    pub source_roots: Vec<String>,
    pub prop_names: Vec<String>,
    pub allow_unused: Vec<String>,
    pub message_paths: Vec<String>,
    pub forbid_terms: Vec<String>,
    pub check_yo: bool,
    pub severity: Severity,
}

#[derive(Default)]
pub struct Check {
    pub status: Option<String>,
    pub issues: Vec<ReportIssue>,
}

static SELECTOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\[\s*data-tour\s*=\s*(?:"([^"\r\n]+)"|'([^'\r\n]+)')\s*\]"#).unwrap()
});
static JSON_STRING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:[^"\\\r\n]|\\.)*""#).unwrap());

impl OnboardingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.enabled && (self.config_paths.is_empty() || self.source_roots.is_empty()) {
            return Err("onboarding_tours requires config_paths and source_roots".into());
        }
        for (field, paths) in [
            ("config_paths", &self.config_paths),
            ("message_paths", &self.message_paths),
            ("source_roots", &self.source_roots),
        ] {
            for path in paths {
                if path.is_empty()
                    || path.contains('\\')
                    || Path::new(path).components().any(|component| {
                        !matches!(component, Component::Normal(_) | Component::CurDir)
                    })
                {
                    return Err(format!(
                        "onboarding_tours.{field}: expected a repository-relative path: {path}"
                    ));
                }
                if field != "source_roots" {
                    crate::archlint::build_globset(std::slice::from_ref(path))
                        .map_err(|err| format!("onboarding_tours.{field}: {err}"))?;
                }
            }
        }
        if self.forbid_terms.iter().any(|term| term.trim().is_empty()) {
            return Err("onboarding_tours.forbid_terms cannot contain blank terms".into());
        }
        Ok(())
    }
}

pub fn check(root: &Path, cfg: &OnboardingConfig) -> Result<Check, String> {
    let mut result = Check::default();
    if !cfg.enabled {
        return Ok(result);
    }
    let root = &root.canonicalize().map_err(|err| err.to_string())?;
    let configs = expand_files(root, &cfg.config_paths)?;
    let messages = expand_files(root, &cfg.message_paths)?;
    let terms = cfg
        .forbid_terms
        .iter()
        .map(|term| {
            Regex::new(&format!(r"(?i)\b{}\b", regex::escape(term)))
                .map(|pattern| (term, pattern))
                .map_err(|err| format!("onboarding_tours.forbid_terms: {err}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut add = |rule: &str, file: &str, line, detail| {
        result.issues.push(ReportIssue {
            source: "onboarding-tours",
            severity: cfg.severity,
            rule: rule.into(),
            file: file.into(),
            line,
            detail,
            reason: String::new(),
        });
    };
    let mut selectors = BTreeMap::<String, Vec<(String, usize)>>::new();
    for file in configs.union(&messages) {
        let text = read(root, file)?;
        let lines = sources::line_starts(&text);
        for literal in literals(file, &text)? {
            let line_at =
                |offset| lines.partition_point(|line| *line <= literal.source_byte(offset));
            let value = &literal.value;
            if configs.contains(file) {
                for captures in SELECTOR.captures_iter(value) {
                    let id = captures
                        .get(1)
                        .or_else(|| captures.get(2))
                        .unwrap()
                        .as_str();
                    let line = line_at(captures.get(0).unwrap().start());
                    selectors
                        .entry(id.into())
                        .or_default()
                        .push((file.clone(), line));
                }
            }
            for (term, pattern) in &terms {
                for found in pattern.find_iter(value) {
                    add(
                        "forbidden-term",
                        file,
                        line_at(found.start()),
                        format!("forbidden term `{term}`"),
                    );
                }
            }
            if cfg.check_yo {
                for (offset, _) in value.match_indices(['ё', 'Ё']) {
                    add(
                        "forbidden-yo",
                        file,
                        line_at(offset),
                        "use е/Е instead of ё/Ё".into(),
                    );
                }
            }
        }
    }

    let roots = cfg
        .source_roots
        .iter()
        .map(|dir| directory(root, Path::new(dir)))
        .collect::<Result<Vec<_>, _>>()?;
    let files = sources::files(root, &roots);
    let mut declared = BTreeSet::new();
    let mut prefixes = BTreeSet::new();
    for file in files
        .iter()
        .filter(|file| is_ui_source(file) && !crate::impact::is_test_path(file))
    {
        let text = read(root, file)?;
        for (id, line, dynamic) in targets(file, &text, &cfg.prop_names)? {
            if dynamic {
                prefixes.insert(id.to_owned());
            } else {
                declared.insert(id.to_owned());
                if !selectors.contains_key(id)
                    && !cfg.allow_unused.iter().any(|allowed| allowed == id)
                {
                    add(
                        "unused-target",
                        file,
                        line,
                        format!("target `{id}` is not used by a tour"),
                    );
                }
            }
        }
    }
    for (id, locations) in &selectors {
        if !declared.contains(id) && !prefixes.iter().any(|prefix| id.starts_with(prefix)) {
            for (file, line) in locations {
                add(
                    "missing-target",
                    file,
                    *line,
                    format!("no declaration for target `{id}`"),
                );
            }
        }
    }
    if result.issues.is_empty() {
        result.status = Some(format!(
            "onboarding-tours: {} target(s) ok ✓",
            selectors.len()
        ));
    }
    Ok(result)
}

fn read(root: &Path, file: &str) -> Result<String, String> {
    crate::atomicfile::read_project(root, Path::new(file))
        .map_err(|err| err.to_string())
        .and_then(|bytes| String::from_utf8(bytes).map_err(|err| err.to_string()))
        .map_err(|err| format!("onboarding_tours: cannot read {file}: {err}"))
}

fn relative(root: &Path, path: &Path) -> Result<String, String> {
    let canonical = path
        .canonicalize()
        .map_err(|err| format!("{}: {err}", path.display()))?;
    canonical
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .map(|path| crate::gitdiff::repo_path(path).to_owned())
        .ok_or_else(|| format!("onboarding_tours: invalid project path {}", path.display()))
}

fn directory(root: &Path, dir: &Path) -> Result<String, String> {
    let mut path = root.to_path_buf();
    for part in dir.components() {
        path.push(part);
        if !fs::symlink_metadata(&path).is_ok_and(|info| info.is_dir()) {
            return Err(format!(
                "onboarding_tours: expected an ordinary directory at {}",
                dir.display()
            ));
        }
    }
    relative(root, &path)
}

fn expand_files(root: &Path, patterns: &[String]) -> Result<BTreeSet<String>, String> {
    let mut files = BTreeSet::new();
    let mut scans = BTreeMap::new();
    for pattern in patterns {
        let mut prefix = PathBuf::new();
        let mut parts = Path::new(pattern).components().peekable();
        while parts.peek().is_some_and(|part| {
            !part
                .as_os_str()
                .to_string_lossy()
                .contains(['*', '?', '[', '{'])
        }) {
            prefix.push(parts.next().unwrap());
        }
        let suffix: PathBuf = parts.collect();
        if suffix.as_os_str().is_empty() {
            let path = crate::atomicfile::project_path(root, &prefix)
                .map_err(|err| format!("onboarding_tours: {pattern}: {err}"))?;
            files.insert(relative(root, &path)?);
            continue;
        }
        // Resolve literal path components with the filesystem before matching wildcards.
        let dir = directory(root, &prefix)?;
        let glob = crate::archlint::build_globset(&[suffix.to_string_lossy().into_owned()])?;
        let candidates = scans
            .entry(dir.clone())
            .or_insert_with(|| sources::files(root, std::slice::from_ref(&dir)));
        let mut matched = false;
        for file in candidates.iter() {
            let name = Path::new(file)
                .strip_prefix(&dir)
                .unwrap_or(Path::new(file));
            if glob.is_match(name) {
                files.insert(file.clone());
                matched = true;
            }
        }
        if !matched {
            return Err(format!(
                "onboarding_tours: {pattern} did not match any files"
            ));
        }
    }
    Ok(files)
}

pub fn is_ui_source(file: &str) -> bool {
    matches!(
        sources::extension(file),
        "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs" | "html"
    )
}

fn parse(text: &str, jsx: bool) -> Result<Tree, String> {
    let language = if jsx {
        tree_sitter_typescript::LANGUAGE_TSX
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT
    };
    let mut parser = Parser::new();
    parser
        .set_language(&language.into())
        .map_err(|err| err.to_string())?;
    parser
        .parse(text, None)
        .ok_or_else(|| "onboarding_tours: parsing failed".into())
}

fn inner(node: Node<'_>, text: &str) -> Option<Range<usize>> {
    let range = node.byte_range();
    let raw = text.get(range.clone())?;
    let quote = raw.as_bytes().first()?;
    (raw.len() >= 2 && matches!(quote, b'\'' | b'"' | b'`') && raw.as_bytes().last() == Some(quote))
        .then(|| range.start + 1..range.end - 1)
}

fn literals<'a>(file: &str, text: &'a str) -> Result<Vec<Literal<'a>>, String> {
    match sources::extension(file) {
        "json" => {
            return JSON_STRING
                .find_iter(text)
                .map(|literal| {
                    serde_json::from_str::<String>(literal.as_str())
                        .map(|value| Literal::json(literal.start(), value))
                        .map_err(|err| {
                            format!("onboarding_tours: invalid JSON string in {file}: {err}")
                        })
                })
                .collect()
        }
        "html" => {
            return Ok(html::attributes(text)
                .into_iter()
                .filter(|attr| attr.quoted)
                .map(|attr| Literal::raw(attr.value_start, attr.value))
                .collect())
        }
        _ if !is_ui_source(file) => {
            return Err(format!("onboarding_tours: unsupported literal file {file}"));
        }
        _ => {}
    }
    let tree = parse(text, !matches!(sources::extension(file), "ts" | "mts"))?;
    let mut found = Vec::new();
    for node in descendants(tree.root_node()) {
        if !matches!(node.kind(), "string" | "template_string") {
            continue;
        }
        let Some(range) = inner(node, text) else {
            continue;
        };
        if node
            .parent()
            .is_some_and(|parent| parent.kind() == "jsx_attribute")
        {
            found.push(Literal::raw(range.start, &text[range]));
            continue;
        }
        let mut start = range.start;
        for expression in children(node)
            .into_iter()
            .filter(|child| child.kind() == "template_substitution")
        {
            found.push(Literal::javascript(
                start,
                &text[start..expression.start_byte()],
            ));
            start = expression.end_byte();
        }
        if start <= range.end {
            found.push(Literal::javascript(start, &text[start..range.end]));
        }
    }
    found.sort_unstable_by_key(|literal| literal.start);
    Ok(found)
}

pub fn has_selectors(file: &str, text: &str) -> Result<bool, String> {
    Ok(
        (text.contains("data-tour")
            || (sources::extension(file) == "json" && text.contains(r"\u")))
            && literals(file, text)?
                .into_iter()
                .any(|literal| SELECTOR.is_match(&literal.value)),
    )
}

pub fn targets<'a>(
    file: &str,
    text: &'a str,
    props: &[String],
) -> Result<Vec<(&'a str, usize, bool)>, String> {
    if sources::extension(file) == "html" {
        let lines = sources::line_starts(text);
        return Ok(html::attributes(text)
            .into_iter()
            .filter(|attr| {
                !attr.value.is_empty()
                    && (attr.name.eq_ignore_ascii_case("data-tour")
                        || props
                            .iter()
                            .any(|prop| attr.name.eq_ignore_ascii_case(prop)))
            })
            .map(|attr| {
                (
                    attr.value,
                    lines.partition_point(|line| *line <= attr.name_start),
                    false,
                )
            })
            .collect());
    }
    if !text.contains("data-tour") && props.is_empty() {
        return Ok(Vec::new());
    }
    let tree = parse(text, true)?;
    let mut found = Vec::new();
    for attribute in descendants(tree.root_node()).filter(|node| node.kind() == "jsx_attribute") {
        let parts = children(attribute);
        let [name, value] = parts.as_slice() else {
            continue;
        };
        let name = &text[name.byte_range()];
        if name != "data-tour" && !props.iter().any(|prop| prop == name) {
            continue;
        }
        let expression = if value.kind() == "jsx_expression" {
            let parts = children(*value);
            let [expression] = parts.as_slice() else {
                continue;
            };
            *expression
        } else {
            *value
        };
        if !matches!(expression.kind(), "string" | "template_string") {
            continue;
        }
        let Some(mut range) = inner(expression, text) else {
            continue;
        };
        let dynamic = children(expression)
            .into_iter()
            .find(|child| child.kind() == "template_substitution");
        if let Some(expression) = dynamic {
            range.end = range.end.min(expression.start_byte());
        }
        if !range.is_empty() {
            found.push((
                &text[range],
                attribute.start_position().row + 1,
                dynamic.is_some(),
            ));
        }
    }
    Ok(found)
}
