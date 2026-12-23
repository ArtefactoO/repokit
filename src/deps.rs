use crate::config::CodemapConfig;
use crate::indexer::RepoIndex;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct FileImport {
    pub file: String,
    pub from_module: String,
    pub target_module: String,
    pub line: usize,
}

#[derive(Debug, Default)]
pub struct DepGraph {
    pub file_imports: Vec<FileImport>,
    pub module_deps: BTreeMap<String, BTreeSet<String>>,
    pub reverse_deps: BTreeMap<String, BTreeSet<String>>,
}

impl DepGraph {
    pub fn transitive_dependents(&self, seeds: &BTreeSet<String>) -> BTreeSet<String> {
        let mut visited = BTreeSet::new();
        let mut queue: VecDeque<String> = seeds.iter().cloned().collect();
        while let Some(cur) = queue.pop_front() {
            if let Some(parents) = self.reverse_deps.get(&cur) {
                for p in parents {
                    if !seeds.contains(p) && visited.insert(p.clone()) {
                        queue.push_back(p.clone());
                    }
                }
            }
        }
        visited
    }
}

const HARD_SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".cache",
    "__pycache__",
    ".venv",
    "vendor",
];

pub fn build_dep_graph(
    root: &Path,
    cfg: &CodemapConfig,
    index: &RepoIndex,
) -> Result<DepGraph, String> {
    let go_module = read_go_module(root);
    let known_modules: BTreeSet<String> = index.modules.keys().cloned().collect();

    let go_imp_re = Regex::new(r#""([^"]+)""#).map_err(|e| e.to_string())?;
    let ts_imp_re = Regex::new(
        r#"(?:(?:import|export)\s+(?:[^'"]*\s+from\s+)?|import\s*\(\s*)['"]([^'"]+)['"]"#,
    )
    .map_err(|e| e.to_string())?;
    let py_from_re =
        Regex::new(r"^\s*from\s+([a-zA-Z0-9_.]+)\s+import\b").map_err(|e| e.to_string())?;
    let rs_use_re =
        Regex::new(r"^\s*(?:pub\s+)?use\s+crate::([a-zA-Z0-9_:]+)").map_err(|e| e.to_string())?;

    let mut graph = DepGraph::default();

    for inc in &cfg.include_dirs {
        let base = root.join(inc);
        if !base.exists() {
            continue;
        }
        for entry in WalkDir::new(&base)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                !(e.file_type().is_dir() && HARD_SKIP_DIRS.contains(&name.as_ref()))
            })
        {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let Ok(rel_path) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            if cfg
                .exclude_patterns
                .iter()
                .any(|p| rel.contains(p.as_str()))
            {
                continue;
            }
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "go" | "ts" | "tsx" | "mts" | "py" | "rs") {
                continue;
            }
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };
            let from_mod = rel_path
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ".".to_string());

            let targets: Vec<(usize, String)> = match ext {
                "go" => extract_go_imports(&src, go_module.as_deref(), &go_imp_re),
                "ts" | "tsx" | "mts" => {
                    extract_ts_imports(root, path, &src, &ts_imp_re, &known_modules)
                }
                "py" => extract_py_imports(&src, &py_from_re, &known_modules),
                "rs" => extract_rs_imports(&from_mod, &src, &rs_use_re, &known_modules),
                _ => Vec::new(),
            };

            for (line, target_mod) in targets {
                if target_mod == from_mod || !known_modules.contains(&target_mod) {
                    continue;
                }
                graph.file_imports.push(FileImport {
                    file: rel.clone(),
                    from_module: from_mod.clone(),
                    target_module: target_mod.clone(),
                    line,
                });
                graph
                    .module_deps
                    .entry(from_mod.clone())
                    .or_default()
                    .insert(target_mod.clone());
                graph
                    .reverse_deps
                    .entry(target_mod)
                    .or_default()
                    .insert(from_mod.clone());
            }
        }
    }

    Ok(graph)
}

fn read_go_module(root: &Path) -> Option<String> {
    let raw = fs::read_to_string(root.join("go.mod")).ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.trim().strip_prefix("module ") {
            return Some(rest.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn extract_go_imports(src: &str, go_module: Option<&str>, imp_re: &Regex) -> Vec<(usize, String)> {
    let Some(module_prefix) = go_module else {
        return Vec::new();
    };
    let prefix_slash = format!("{module_prefix}/");
    let mut out = Vec::new();
    let mut in_import_block = false;

    for (idx, line) in src.lines().enumerate() {
        let t = line.trim();
        if t.starts_with("//") {
            continue;
        }
        if t.starts_with("import (") {
            in_import_block = true;
            continue;
        }
        if in_import_block {
            if t == ")" {
                in_import_block = false;
                continue;
            }
            if let Some(cap) = imp_re.captures(t) {
                if let Some(rel) = cap[1].strip_prefix(&prefix_slash) {
                    out.push((idx + 1, rel.to_string()));
                }
            }
        } else if t.starts_with("import ") {
            if let Some(cap) = imp_re.captures(t) {
                if let Some(rel) = cap[1].strip_prefix(&prefix_slash) {
                    out.push((idx + 1, rel.to_string()));
                }
            }
        }
    }
    out
}

fn extract_ts_imports(
    root: &Path,
    file_path: &Path,
    src: &str,
    ts_re: &Regex,
    known_modules: &BTreeSet<String>,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let parent = file_path.parent().unwrap_or(root);
    for (idx, line) in src.lines().enumerate() {
        for cap in ts_re.captures_iter(line) {
            let spec = &cap[1];
            if !spec.starts_with('.') {
                continue;
            }
            if spec.ends_with(".css")
                || spec.ends_with(".scss")
                || spec.ends_with(".sass")
                || spec.ends_with(".less")
                || spec.ends_with(".svg")
                || spec.ends_with(".png")
                || spec.ends_with(".jpg")
                || spec.ends_with(".webp")
                || spec.ends_with(".woff2")
            {
                continue;
            }
            let joined = normalize_path(&parent.join(spec));
            let Ok(rel) = joined.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if known_modules.contains(&rel_str) {
                out.push((idx + 1, rel_str));
            } else if let Some(dir) = Path::new(&rel_str).parent() {
                let d = dir.to_string_lossy().replace('\\', "/");
                if known_modules.contains(&d) {
                    out.push((idx + 1, d));
                }
            }
        }
    }
    out
}

fn extract_py_imports(
    src: &str,
    py_re: &Regex,
    known_modules: &BTreeSet<String>,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (idx, line) in src.lines().enumerate() {
        if let Some(cap) = py_re.captures(line) {
            let dotted = cap[1].trim_start_matches('.');
            let as_path = dotted.replace('.', "/");
            for m in known_modules {
                if m == &as_path || m.ends_with(&format!("/{as_path}")) {
                    out.push((idx + 1, m.clone()));
                    break;
                }
            }
        }
    }
    out
}

fn extract_rs_imports(
    from_mod: &str,
    src: &str,
    rs_re: &Regex,
    known_modules: &BTreeSet<String>,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let base_src = from_mod.split("/src").next().map(|p| format!("{p}/src"));
    let Some(base) = base_src else {
        return out;
    };
    for (idx, line) in src.lines().enumerate() {
        if let Some(cap) = rs_re.captures(line) {
            let first = cap[1].split("::").next().unwrap_or("");
            let candidate = format!("{base}/{first}");
            if known_modules.contains(&candidate) {
                out.push((idx + 1, candidate));
            }
        }
    }
    out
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
