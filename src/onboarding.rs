mod helpers;
mod html;
mod strings;

use crate::report::{ReportIssue, Severity};
use crate::sources::{self, children, descendants, unparenthesized};
use helpers::HelperConfig;
use regex::Regex;
use serde::Deserialize;
use std::borrow::Cow;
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
    pub allow_missing: Vec<String>,
    pub helpers: Vec<HelperConfig>,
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
        let is_config = configs.contains(file);
        let helpers = if is_config {
            cfg.helpers.as_slice()
        } else {
            &[]
        };
        let collected = scan(file, &text, helpers)?;
        for (id, byte) in collected.inferred {
            let line = lines.partition_point(|start| *start <= byte);
            selectors.entry(id).or_default().push((file.clone(), line));
        }
        for literal in collected.literals {
            let line_at =
                |offset| lines.partition_point(|line| *line <= literal.source_byte(offset));
            let value = &literal.value;
            if is_config {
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
                prefixes.insert(id.into_owned());
            } else {
                if !selectors.contains_key(id.as_ref())
                    && !cfg
                        .allow_unused
                        .iter()
                        .any(|allowed| allowed == id.as_ref())
                {
                    add(
                        "unused-target",
                        file,
                        line,
                        format!("target `{id}` is not used by a tour"),
                    );
                }
                declared.insert(id.into_owned());
            }
        }
    }
    for (id, locations) in &selectors {
        if !declared.contains(id)
            && !cfg.allow_missing.contains(id)
            && !prefixes.iter().any(|prefix| id.starts_with(prefix))
        {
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

#[derive(Default)]
struct Scan<'a> {
    literals: Vec<Literal<'a>>,
    inferred: Vec<(String, usize)>,
}

fn scan<'a>(file: &str, text: &'a str, helpers: &[HelperConfig]) -> Result<Scan<'a>, String> {
    let mut collected = Scan::default();
    match sources::extension(file) {
        "json" => {
            collected.literals = JSON_STRING
                .find_iter(text)
                .map(|literal| {
                    serde_json::from_str::<String>(literal.as_str())
                        .map(|value| Literal::json(literal.start(), value))
                        .map_err(|err| {
                            format!("onboarding_tours: invalid JSON string in {file}: {err}")
                        })
                })
                .collect::<Result<_, _>>()?;
            return Ok(collected);
        }
        "html" => {
            collected.literals = html::attributes(text)
                .into_iter()
                .filter(|attr| attr.quoted)
                .map(|attr| Literal::raw(attr.value_start, attr.value))
                .collect();
            return Ok(collected);
        }
        _ if !is_ui_source(file) => {
            return Err(format!("onboarding_tours: unsupported literal file {file}"));
        }
        _ => {}
    }
    let tree = parse(text, !matches!(sources::extension(file), "ts" | "mts"))?;
    for node in descendants(tree.root_node()) {
        if !helpers.is_empty() && node.kind() == "call_expression" {
            helpers::infer(node, text, helpers, &mut collected.inferred);
        }
        if !matches!(node.kind(), "string" | "template_string") {
            continue;
        }
        javascript_literals(node, text, |literal| collected.literals.push(literal));
    }
    collected
        .literals
        .sort_unstable_by_key(|literal| literal.start);
    Ok(collected)
}

fn javascript_literals<'a>(node: Node<'_>, text: &'a str, mut append: impl FnMut(Literal<'a>)) {
    let Some(range) = inner(node, text) else {
        return;
    };
    if node
        .parent()
        .is_some_and(|parent| parent.kind() == "jsx_attribute")
    {
        append(Literal::raw(range.start, &text[range]));
        return;
    }
    let mut start = range.start;
    for expression in children(node)
        .into_iter()
        .filter(|child| child.kind() == "template_substitution")
    {
        append(Literal::javascript(
            start,
            &text[start..expression.start_byte()],
        ));
        start = expression.end_byte();
    }
    if start <= range.end {
        append(Literal::javascript(start, &text[start..range.end]));
    }
}

pub fn has_selectors(file: &str, text: &str) -> Result<bool, String> {
    Ok(
        (text.contains("data-tour")
            || (sources::extension(file) == "json" && text.contains(r"\u")))
            && scan(file, text, &[])?
                .literals
                .into_iter()
                .any(|literal| SELECTOR.is_match(&literal.value)),
    )
}

type Target<'a> = (Cow<'a, str>, usize, bool);

pub fn targets<'a>(file: &str, text: &'a str, props: &[String]) -> Result<Vec<Target<'a>>, String> {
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
                    Cow::Borrowed(attr.value),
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
        let is_expression = value.kind() == "jsx_expression";
        let expression = if is_expression {
            let parts = children(*value);
            let [expression] = parts.as_slice() else {
                continue;
            };
            *expression
        } else {
            *value
        };
        let line = attribute.start_position().row + 1;
        for value in jsx_values(expression) {
            let Some(mut range) = inner(value, text) else {
                continue;
            };
            let dynamic = children(value)
                .into_iter()
                .find(|child| child.kind() == "template_substitution");
            if let Some(substitution) = dynamic {
                range.end = range.end.min(substitution.start_byte());
            }
            let raw = &text[range.clone()];
            let id = if is_expression {
                Literal::javascript(range.start, raw).value
            } else {
                Cow::Borrowed(raw)
            };
            if !id.is_empty() {
                found.push((id, line, dynamic.is_some()));
            }
        }
    }
    Ok(found)
}

fn jsx_values(expression: Node<'_>) -> Vec<Node<'_>> {
    let mut found = Vec::new();
    let mut pending = vec![expression];
    while let Some(node) = pending.pop() {
        let node = unparenthesized(node);
        match node.kind() {
            "ternary_expression" => {
                pending.extend(
                    ["alternative", "consequence"]
                        .into_iter()
                        .filter_map(|field| node.child_by_field_name(field)),
                );
            }
            "binary_expression"
                if node
                    .child_by_field_name("operator")
                    .is_some_and(|op| op.kind() == "&&") =>
            {
                pending.extend(node.child_by_field_name("right"));
            }
            "string" | "template_string" => found.push(node),
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsx_targets_include_result_branches_and_logical_rhs() {
        let text = r#"<Page tour={debug("ignored") ? (enabled && "panel") : (mobile ? undefined : "search")} />"#;
        let targets = targets("Page.tsx", text, &["tour".into()]).unwrap();
        assert_eq!(
            targets,
            [
                (Cow::Borrowed("panel"), 1, false),
                (Cow::Borrowed("search"), 1, false),
            ]
        );
    }

    #[test]
    fn allowed_missing_targets_are_exact_ids() {
        let config: OnboardingConfig =
            toml::from_str("allow_missing = ['external', 'fallback']").unwrap();
        assert_eq!(config.allow_missing, ["external", "fallback"]);
        assert!(config.allow_unused.is_empty());
    }
}
