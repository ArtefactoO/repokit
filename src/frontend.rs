use crate::config::{CodemapConfig, FrontendConfig};
use crate::indexer::RepoIndex;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct FrontendRoute {
    pub path: String,
    pub component: String,
    pub file: Option<String>,
}

#[derive(Debug, Default)]
pub struct FrontendSummary {
    pub routes: Vec<FrontendRoute>,
    pub primitives: Vec<(String, Vec<String>)>,
    pub token_groups: BTreeMap<String, Vec<String>>,
    pub api_consumers: BTreeMap<String, BTreeSet<String>>,
}

pub fn extract_frontend(
    root: &Path,
    cfg: &FrontendConfig,
    codemap_cfg: &CodemapConfig,
    index: &RepoIndex,
) -> Result<FrontendSummary, String> {
    let mut out = FrontendSummary::default();

    if let Some(rf) = &cfg.routes_file {
        out.routes = extract_react_routes(root, rf)?;
    }

    for pf in &cfg.primitives_files {
        let mut syms: Vec<String> = index
            .all_symbols
            .iter()
            .filter(|s| s.exported && s.file == *pf)
            .map(|s| s.name.clone())
            .collect();
        syms.sort();
        syms.dedup();
        if !syms.is_empty() {
            out.primitives.push((pf.clone(), syms));
        }
    }

    if !cfg.token_files.is_empty() {
        out.token_groups = extract_css_tokens(root, &cfg.token_files)?;
    }

    if !cfg.api_scan_dirs.is_empty() {
        out.api_consumers =
            extract_api_consumers(root, &cfg.api_scan_dirs, &codemap_cfg.exclude_patterns)?;
    }

    Ok(out)
}

fn extract_react_routes(root: &Path, routes_file: &str) -> Result<Vec<FrontendRoute>, String> {
    let path = root.join(routes_file);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let src =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let parent = path.parent().unwrap_or(root);

    // Map component identifier -> relative source path from lazy(() => import('...')) or static imports
    let lazy_re = Regex::new(
        r#"const\s+([A-Z][A-Za-z0-9_]*)\s*=\s*lazy\s*\(\s*\(\)\s*=>\s*import\s*\(\s*['"]([^'"]+)['"]\s*\)"#,
    )
    .map_err(|e| e.to_string())?;
    let static_re =
        Regex::new(r#"import\s+(?:\{([^}]+)\}|([A-Z][A-Za-z0-9_]*))\s+from\s+['"]([^'"]+)['"]"#)
            .map_err(|e| e.to_string())?;

    let mut comp_to_file: BTreeMap<String, String> = BTreeMap::new();
    for cap in lazy_re.captures_iter(&src) {
        if let Some(resolved) = resolve_ts_file(root, parent, &cap[2]) {
            comp_to_file.insert(cap[1].to_string(), resolved);
        }
    }
    for cap in static_re.captures_iter(&src) {
        if let Some(resolved) = resolve_ts_file(root, parent, &cap[3]) {
            if let Some(named) = cap.get(1) {
                for item in named.as_str().split(',') {
                    let name = item.trim().split(" as ").last().unwrap_or("").trim();
                    if name.chars().next().is_some_and(|c| c.is_uppercase()) {
                        comp_to_file.insert(name.to_string(), resolved.clone());
                    }
                }
            } else if let Some(def) = cap.get(2) {
                comp_to_file.insert(def.as_str().to_string(), resolved);
            }
        }
    }

    let route_re =
        Regex::new(r#"<Route\b[^>]*\bpath\s*=\s*["']([^"']+)["'][^>]*\belement\s*=\s*\{\s*<([A-Z][A-Za-z0-9_]*)"#)
            .map_err(|e| e.to_string())?;

    let mut routes = Vec::new();
    for cap in route_re.captures_iter(&src) {
        let route_path = cap[1].to_string();
        let comp = cap[2].to_string();
        if route_path == "*" {
            continue;
        }
        let normalized_path = if route_path.starts_with('/') {
            route_path
        } else {
            format!("/{route_path}")
        };
        let file = comp_to_file.get(&comp).cloned();
        routes.push(FrontendRoute {
            path: normalized_path,
            component: comp,
            file,
        });
    }

    Ok(routes)
}

fn resolve_ts_file(root: &Path, base: &Path, spec: &str) -> Option<String> {
    if !spec.starts_with('.') {
        return None;
    }
    let joined = normalize_path(&base.join(spec));
    for suffix in ["", ".tsx", ".ts", "/index.tsx", "/index.ts"] {
        let candidate = PathBuf::from(format!("{}{}", joined.display(), suffix));
        if candidate.is_file() {
            return candidate
                .strip_prefix(root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"));
        }
    }
    None
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn extract_css_tokens(
    root: &Path,
    token_files: &[String],
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let tok_re = Regex::new(r"^\s*(--[a-zA-Z0-9_-]+)\s*:").map_err(|e| e.to_string())?;
    let mut unique = BTreeSet::new();
    for tf in token_files {
        let path = root.join(tf);
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            if let Some(cap) = tok_re.captures(line) {
                unique.insert(cap[1].to_string());
            }
        }
    }

    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for tok in unique {
        let group = classify_css_token(&tok);
        groups.entry(group.to_string()).or_default().push(tok);
    }
    Ok(groups)
}

fn classify_css_token(tok: &str) -> &'static str {
    if tok.starts_with("--font") {
        "typography"
    } else if tok.starts_with("--radius")
        || tok.starts_with("--space")
        || tok.starts_with("--sidebar")
        || tok.starts_with("--topbar")
        || tok.starts_with("--tabbar")
    {
        "layout & radius"
    } else if tok.starts_with("--z-")
        || tok.starts_with("--duration")
        || tok.starts_with("--shadow")
    {
        "elevation, z-index & motion"
    } else {
        "colors & surfaces"
    }
}

pub fn extract_api_consumers(
    root: &Path,
    api_scan_dirs: &[String],
    exclude_patterns: &[String],
) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let api_re = Regex::new(r#"['"](/api/[a-zA-Z0-9_{}/-]+)['"]"#).map_err(|e| e.to_string())?;
    let mut by_group: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for dir in api_scan_dirs {
        let base = root.join(dir);
        if !base.exists() {
            continue;
        }
        for entry in WalkDir::new(&base)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                e.file_name().to_str() != Some(".git") && !ignore.is_ignored_path(root, e.path())
            })
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "ts" | "tsx" | "mts") {
                continue;
            }
            let Ok(rel_path) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            if exclude_patterns.iter().any(|p| rel.contains(p.as_str())) {
                continue;
            }
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };
            for cap in api_re.captures_iter(&src) {
                let route = &cap[1];
                let segs: Vec<&str> = route.split('/').filter(|s| !s.is_empty()).collect();
                let group = match segs.as_slice() {
                    ["api", b, ..] => format!("/api/{b}"),
                    _ => "/api".to_string(),
                };
                by_group.entry(group).or_default().insert(rel.clone());
            }
        }
    }

    Ok(by_group)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_css_tokens_cleanly() {
        assert_eq!(classify_css_token("--font-ui"), "typography");
        assert_eq!(classify_css_token("--radius-card"), "layout & radius");
        assert_eq!(
            classify_css_token("--z-dialog"),
            "elevation, z-index & motion"
        );
        assert_eq!(classify_css_token("--surface"), "colors & surfaces");
    }
}
