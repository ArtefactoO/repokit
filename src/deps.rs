use crate::archlint::build_globset;
use crate::config::{ArchLintConfig, CodemapConfig};
use crate::indexer::{language_for_ext, RepoIndex};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use tree_sitter::Parser;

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
    pub(crate) incomplete_ts_modules: BTreeSet<String>,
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

    pub fn find_cycles(&self, cfg: &ArchLintConfig) -> Result<Vec<Vec<String>>, String> {
        let allowed: BTreeSet<&str> = cfg.allow_cycle_modules.iter().map(String::as_str).collect();
        let mut ignored = BTreeSet::new();
        for edge in &cfg.allow_cycle_edges {
            let (from, to) = edge
                .split_once("->")
                .filter(|(from, to)| {
                    !from.trim().is_empty() && !to.trim().is_empty() && !to.contains("->")
                })
                .ok_or_else(|| {
                    format!(
                        "invalid allow_cycle_edges entry {edge}; expected from_module -> to_module"
                    )
                })?;
            ignored.insert((from.trim(), to.trim()));
        }
        let rules: Vec<_> = cfg
            .rules
            .iter()
            .filter(|rule| !rule.forbid_imports.is_empty())
            .map(|rule| {
                Ok::<_, String>((
                    build_globset(&rule.from)?,
                    build_globset(&rule.forbid_imports)?,
                    build_globset(&rule.allow_files)?,
                ))
            })
            .collect::<Result<_, _>>()?;
        if rules.iter().any(|(_, _, allow)| !allow.is_empty()) {
            let mut covered = BTreeMap::new();
            for imp in &self.file_imports {
                let mut matching = rules
                    .iter()
                    .filter(|(from, to, _)| {
                        (from.is_match(&imp.file) || from.is_match(&imp.from_module))
                            && to.is_match(&imp.target_module)
                    })
                    .peekable();
                let permitted = !self.incomplete_ts_modules.contains(&imp.from_module)
                    && matching.peek().is_some()
                    && matching.all(|(_, _, allow)| allow.is_match(&imp.file));
                covered
                    .entry((imp.from_module.as_str(), imp.target_module.as_str()))
                    .and_modify(|all: &mut bool| *all &= permitted)
                    .or_insert(permitted);
            }
            ignored.extend(
                covered
                    .into_iter()
                    .filter_map(|(edge, allowed)| allowed.then_some(edge)),
            );
        }
        let mut adjacency = self.module_deps.clone();
        for (from, to) in ignored {
            if let Some(targets) = adjacency.get_mut(from) {
                targets.remove(to);
            }
        }
        let mut color: BTreeMap<&str, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
        let mut stack: Vec<&str> = Vec::new();
        let mut seen_keys: BTreeSet<String> = BTreeSet::new();
        let mut cycles: Vec<Vec<String>> = Vec::new();

        fn dfs<'a>(
            u: &'a str,
            adj: &'a BTreeMap<String, BTreeSet<String>>,
            allowed: &BTreeSet<&str>,
            color: &mut BTreeMap<&'a str, u8>,
            stack: &mut Vec<&'a str>,
            seen_keys: &mut BTreeSet<String>,
            cycles: &mut Vec<Vec<String>>,
        ) {
            color.insert(u, 1);
            stack.push(u);
            if let Some(neighbors) = adj.get(u) {
                for v in neighbors {
                    let v_str = v.as_str();
                    if allowed.contains(v_str) {
                        continue;
                    }
                    match color.get(v_str).copied().unwrap_or(0) {
                        0 => dfs(v_str, adj, allowed, color, stack, seen_keys, cycles),
                        1 => {
                            if let Some(pos) = stack.iter().position(|&x| x == v_str) {
                                let mut cyc: Vec<String> =
                                    stack[pos..].iter().map(|s| (*s).to_string()).collect();
                                // Canonicalize rotation so the same cycle is reported once
                                if let Some((min_idx, _)) =
                                    cyc.iter().enumerate().min_by(|a, b| a.1.cmp(b.1))
                                {
                                    cyc.rotate_left(min_idx);
                                }
                                let key = cyc.join("->");
                                if seen_keys.insert(key) {
                                    let first = cyc[0].clone();
                                    cyc.push(first);
                                    cycles.push(cyc);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            stack.pop();
            color.insert(u, 2);
        }

        for node in adjacency.keys() {
            if allowed.contains(node.as_str()) {
                continue;
            }
            if color.get(node.as_str()).copied().unwrap_or(0) == 0 {
                dfs(
                    node.as_str(),
                    &adjacency,
                    &allowed,
                    &mut color,
                    &mut stack,
                    &mut seen_keys,
                    &mut cycles,
                );
            }
        }
        Ok(cycles)
    }
}

pub fn build_dep_graph(
    root: &Path,
    cfg: &CodemapConfig,
    index: &RepoIndex,
) -> Result<DepGraph, String> {
    let files = crate::sources::files(root, &cfg.include_dirs);
    let known = index.modules.keys().cloned().collect();
    graph_from_files(
        root,
        files
            .into_iter()
            .filter(|file| {
                crate::indexer::language_for_ext(crate::sources::extension(file)).is_some()
                    && !excluded(file, cfg)
            })
            .collect(),
        &known,
        |path| fs::read_to_string(root.join(path)).ok(),
    )
}

pub fn module_dir(file: &str) -> &str {
    crate::gitdiff::repo_path(
        Path::new(file)
            .parent()
            .and_then(Path::to_str)
            .unwrap_or(""),
    )
}

fn excluded(file: &str, cfg: &CodemapConfig) -> bool {
    cfg.exclude_patterns
        .iter()
        .any(|pattern| file.contains(pattern))
}

pub fn affected_graph(
    root: &Path,
    files: &BTreeSet<String>,
    cfg: &CodemapConfig,
    read: impl Fn(&str) -> Option<String>,
) -> Result<DepGraph, String> {
    let known = files
        .iter()
        .map(|file| module_dir(file).to_owned())
        .collect();
    graph_from_files(
        root,
        files
            .iter()
            .filter(|file| crate::impact::is_test_path(file) || !excluded(file, cfg))
            .cloned()
            .collect(),
        &known,
        read,
    )
}

fn graph_from_files(
    root: &Path,
    files: BTreeSet<String>,
    known_modules: &BTreeSet<String>,
    read: impl Fn(&str) -> Option<String>,
) -> Result<DepGraph, String> {
    let python_dirs: BTreeSet<_> = files
        .iter()
        .filter(|file| file.ends_with(".py"))
        .flat_map(|file| {
            Path::new(module_dir(file))
                .ancestors()
                .map(normalized_module)
        })
        .collect();
    let mut go_manifests = BTreeMap::new();
    let mut graph = DepGraph::default();

    for rel in &files {
        let ext = crate::sources::extension(rel);
        let from_mod = module_dir(rel).to_owned();
        let Some(src) = read(rel) else {
            if matches!(ext, "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs") {
                graph.incomplete_ts_modules.insert(from_mod);
            }
            continue;
        };
        let mut targets: Vec<(usize, String)> = match ext {
            "go" => {
                let module = Path::new(&from_mod).ancestors().find_map(|dir| {
                    let path =
                        crate::gitdiff::normalized_path(&dir.join("go.mod").to_string_lossy());
                    let prefix = go_manifests.entry(path.clone()).or_insert_with(|| {
                        read(&path).map(|manifest| go_module(&manifest).map(str::to_owned))
                    });
                    prefix.as_ref().map(|prefix| (dir, prefix.clone()))
                });
                match module {
                    Some((dir, Some(prefix))) => extract_go_imports(&src, dir, &prefix)?,
                    _ => Vec::new(),
                }
            }
            "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs" => {
                let (targets, incomplete) =
                    extract_ts_imports(root, &root.join(rel), &src, ext, known_modules)?;
                if incomplete {
                    graph.incomplete_ts_modules.insert(from_mod.clone());
                }
                targets
            }
            "py" => extract_py_imports(rel, &src, &files, &python_dirs),
            "rs" => extract_rs_imports(rel, &src, &files, known_modules),
            _ => Vec::new(),
        };

        targets.sort_unstable();
        targets.dedup();
        for (line, target_mod) in targets {
            // Flat Rust modules share a directory but still have distinct file imports.
            let flat = ext == "rs" && target_mod.ends_with(".rs") && files.contains(&target_mod);
            if !flat && (target_mod == from_mod || !known_modules.contains(&target_mod)) {
                continue;
            }
            graph.file_imports.push(FileImport {
                file: rel.clone(),
                from_module: from_mod.clone(),
                target_module: target_mod.clone(),
                line,
            });
            let target_mod = if flat {
                module_dir(&target_mod).to_owned()
            } else {
                target_mod
            };
            if target_mod == from_mod {
                continue;
            }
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
    Ok(graph)
}

fn go_module(raw: &str) -> Option<&str> {
    raw.lines().find_map(|line| {
        let code = line.split("//").next().unwrap_or(line).trim();
        let rest = code.strip_prefix("module")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let token = rest.split_whitespace().next()?;
        let unquoted = token.trim_matches(['"', '`']);
        (!unquoted.is_empty()).then_some(unquoted)
    })
}

fn extract_go_imports(
    src: &str,
    dir: &Path,
    module_prefix: &str,
) -> Result<Vec<(usize, String)>, String> {
    let prefix_slash = format!("{module_prefix}/");
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .map_err(|e| format!("tree-sitter go init failed: {e}"))?;
    let Some(tree) = parser.parse(src, None) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_spec" {
            if let Some(path) = node.child_by_field_name("path") {
                if let Ok(raw) = path.utf8_text(src.as_bytes()) {
                    let import = raw.trim().trim_matches(['"', '`']);
                    let module = if import == module_prefix {
                        Some("")
                    } else {
                        import.strip_prefix(&prefix_slash)
                    };
                    if let Some(module) = module {
                        let target = if module.is_empty() {
                            dir.to_path_buf()
                        } else {
                            dir.join(module)
                        };
                        let target = normalized_module(&target);
                        out.push((path.start_position().row + 1, target));
                    }
                }
            }
            continue;
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    Ok(out)
}

fn extract_ts_imports(
    root: &Path,
    file_path: &Path,
    src: &str,
    ext: &str,
    known_modules: &BTreeSet<String>,
) -> Result<(Vec<(usize, String)>, bool), String> {
    let mut parser = Parser::new();
    parser
        .set_language(
            &language_for_ext(match ext {
                "js" | "mjs" | "cjs" => "ts",
                "jsx" => "tsx",
                ext => ext,
            })
            .expect("TypeScript extension"),
        )
        .map_err(|e| e.to_string())?;
    let tree = parser
        .parse(src, None)
        .ok_or("TypeScript import parsing failed")?;
    let mut pending = vec![tree.root_node()];
    let parent = file_path.parent().unwrap_or(root);
    let mut out = Vec::new();
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        pending.extend(children.into_iter().rev());
        let source = match node.kind() {
            "import_statement" | "export_statement" | "import_require_clause" => {
                node.child_by_field_name("source")
            }
            "call_expression"
                if node.child_by_field_name("function").is_some_and(|fun| {
                    fun.kind() == "import"
                        || (matches!(ext, "js" | "jsx" | "mjs" | "cjs")
                            && &src[fun.byte_range()] == "require")
                }) =>
            {
                node.child_by_field_name("arguments").and_then(|args| {
                    let mut cursor = args.walk();
                    let source = args
                        .named_children(&mut cursor)
                        .find(|arg| arg.kind() != "comment");
                    source
                })
            }
            _ => None,
        };
        let Some(source) = source.filter(|source| match source.kind() {
            "string" => true,
            "template_string" => {
                let mut cursor = source.walk();
                let literal = source
                    .named_children(&mut cursor)
                    .all(|node| node.kind() != "template_substitution");
                literal
            }
            _ => false,
        }) else {
            continue;
        };
        let text = &src[source.byte_range()];
        let Some(spec) = text.get(1..text.len().saturating_sub(1)) else {
            continue;
        };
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
            out.push((node.start_position().row + 1, rel_str));
        } else if let Some(dir) = Path::new(&rel_str).parent() {
            let d = crate::gitdiff::repo_path(dir.to_str().unwrap_or("")).to_owned();
            if known_modules.contains(&d) {
                out.push((node.start_position().row + 1, d));
            }
        }
    }
    Ok((out, tree.root_node().has_error()))
}

fn normalized_module(path: &Path) -> String {
    let path: PathBuf = path.components().collect();
    crate::gitdiff::normalized_path(&path.to_string_lossy())
}

fn extract_py_imports(
    file: &str,
    src: &str,
    files: &BTreeSet<String>,
    python_dirs: &BTreeSet<String>,
) -> Vec<(usize, String)> {
    use crate::sources::{descendants, Source};

    let Some(source) = Source::parse(file, src) else {
        return Vec::new();
    };
    let is_package = |path: &str| {
        python_dirs.contains(path)
            && (files.contains(&format!("{path}/__init__.py"))
                || !files.contains(&format!("{path}.py")))
    };
    let mut out = Vec::new();
    for node in descendants(source.tree.root_node()) {
        let imports: Vec<_> = match node.kind() {
            "import_from_statement" => node
                .child_by_field_name("module_name")
                .into_iter()
                .collect(),
            "import_statement" => node
                .children_by_field_name("name", &mut node.walk())
                .collect(),
            _ => continue,
        };
        for import in imports {
            let import = import.child_by_field_name("name").unwrap_or(import);
            let name = &source.uncommented[import.byte_range()];
            let dotted = name.trim_start_matches('.');
            let path = dotted.replace('.', "/");
            let level = name.len() - dotted.len();
            let is_regular = |candidate: &str| {
                files.contains(&format!("{candidate}/__init__.py"))
                    || files.contains(&format!("{candidate}.py"))
            };
            let matches = |candidate: &str| {
                is_package(candidate) || files.contains(&format!("{candidate}.py"))
            };
            let target = if level > 0 {
                Path::new(module_dir(file))
                    .ancestors()
                    .nth(level - 1)
                    .and_then(|base| {
                        let candidate = normalized_module(&base.join(&path));
                        matches(&candidate).then_some(candidate)
                    })
            } else {
                // Prefer regular packages/modules over namespace dirs without __init__.py.
                let local = Path::new(module_dir(file))
                    .ancestors()
                    .find_map(|base| {
                        let candidate = normalized_module(&base.join(&path));
                        is_regular(&candidate).then_some(candidate)
                    })
                    .or_else(|| {
                        Path::new(module_dir(file)).ancestors().find_map(|base| {
                            let candidate = normalized_module(&base.join(&path));
                            matches(&candidate).then_some(candidate)
                        })
                    });
                local.or_else(|| {
                    let suffix = format!("/{path}");
                    let py_suffix = format!("{suffix}.py");
                    let mut matches: BTreeSet<_> = python_dirs
                        .iter()
                        .filter(|dir| dir.ends_with(&suffix) && is_package(dir))
                        .cloned()
                        .collect();
                    matches.extend(
                        files
                            .iter()
                            .filter(|file| file.ends_with(&py_suffix))
                            .map(|file| file.trim_end_matches(".py").to_owned()),
                    );
                    (matches.len() == 1).then(|| matches.pop_first().unwrap())
                })
            };
            if let Some(target) = target {
                if node.kind() == "import_from_statement" && is_package(&target) {
                    for item in node.children_by_field_name("name", &mut node.walk()) {
                        let name = item.child_by_field_name("name").unwrap_or(item);
                        let path = source.uncommented[name.byte_range()].replace('.', "/");
                        let candidate = normalized_module(&Path::new(&target).join(path));
                        let file = format!("{candidate}.py");
                        let is_pkg = is_package(&candidate);
                        if is_pkg || files.contains(&file) {
                            let module = if is_pkg {
                                candidate.as_str()
                            } else {
                                module_dir(&file)
                            };
                            out.push((item.start_position().row + 1, module.to_owned()));
                        }
                    }
                }
                let target = if is_package(&target) {
                    target
                } else {
                    module_dir(&target).to_owned()
                };
                out.push((import.start_position().row + 1, target));
            }
        }
    }
    out
}

fn extract_rs_imports(
    file: &str,
    src: &str,
    files: &BTreeSet<String>,
    known_modules: &BTreeSet<String>,
) -> Vec<(usize, String)> {
    use crate::sources::{children, descendants, Source};

    let from = Path::new(module_dir(file));
    let Some(base) = from
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "src"))
    else {
        return Vec::new();
    };
    let Some(source) = Source::parse(file, src) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for node in descendants(source.tree.root_node()).filter(|node| node.kind() == "use_declaration")
    {
        let Some(arg) = node.child_by_field_name("argument") else {
            continue;
        };
        let mut pending = vec![(arg, String::new())];
        while let Some((arg, prefix)) = pending.pop() {
            let raw = |node: tree_sitter::Node<'_>| {
                source.uncommented[node.byte_range()]
                    .split_whitespace()
                    .collect::<String>()
            };
            let path = match arg.kind() {
                "scoped_use_list" => {
                    let path = arg.child_by_field_name("path").map(raw).unwrap_or_default();
                    if let Some(list) = arg.child_by_field_name("list") {
                        pending.extend(
                            children(list)
                                .into_iter()
                                .map(|item| (item, format!("{prefix}{path}::"))),
                        );
                    }
                    continue;
                }
                "use_list" => {
                    pending.extend(children(arg).into_iter().map(|item| (item, prefix.clone())));
                    continue;
                }
                "use_as_clause" => arg.child_by_field_name("path").map(raw).unwrap_or_default(),
                _ => raw(arg),
            };
            let path = format!("{prefix}{path}");
            let mut parts = path.split("::");
            let name = Path::new(file)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("");
            let mut current = if matches!(name, "lib" | "main" | "mod") {
                from.to_owned()
            } else {
                from.join(name)
            };
            for parent in std::iter::successors(node.parent(), |node| node.parent())
                .filter(|node| node.kind() == "mod_item")
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                if let Some(name) = parent.child_by_field_name("name") {
                    current.push(raw(name));
                }
            }
            let mut candidate = match parts.next() {
                Some("crate") => base.to_path_buf(),
                Some("self") => current,
                Some("super") if current != base => {
                    current.pop();
                    current
                }
                _ => continue,
            };
            for part in parts {
                match part {
                    "super" if candidate != base => {
                        candidate.pop();
                    }
                    "self" | "*" => {}
                    "super" | "" => break,
                    _ => candidate.push(part),
                }
            }
            while candidate.starts_with(base) {
                let module = normalized_module(&candidate);
                // foo.rs owns foo even when foo/ holds additional modules.
                if candidate != base {
                    let flat = format!("{module}.rs");
                    if files.contains(&flat) {
                        if flat != file {
                            out.push((arg.start_position().row + 1, flat));
                        }
                        break;
                    }
                }
                if known_modules.contains(&module) {
                    out.push((arg.start_position().row + 1, module));
                    break;
                }
                if candidate == base {
                    break;
                }
                candidate.pop();
            }
        }
    }
    out
}

pub fn normalize_path(path: &Path) -> PathBuf {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_module_cycles_and_respects_allowlist() {
        let mut g = DepGraph::default();
        g.module_deps
            .entry("a".into())
            .or_default()
            .insert("b".into());
        g.module_deps
            .entry("b".into())
            .or_default()
            .insert("a".into());
        g.module_deps
            .entry("c".into())
            .or_default()
            .insert("d".into());

        let cycles = g.find_cycles(&ArchLintConfig::default()).unwrap();
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0], vec!["a", "b", "a"]);

        assert!(g
            .find_cycles(&ArchLintConfig {
                allow_cycle_modules: vec!["b".into()],
                ..Default::default()
            })
            .unwrap()
            .is_empty());
    }
    #[test]
    fn exempts_cycle_edge_only_when_all_file_imports_are_allowed() {
        let api = "web/src/api";
        let components = "web/src/components";
        let mut graph = DepGraph {
            module_deps: BTreeMap::from([
                (api.into(), BTreeSet::from([components.into()])),
                (components.into(), BTreeSet::from([api.into()])),
            ]),
            file_imports: vec![
                FileImport {
                    file: format!("{api}/ws.ts"),
                    from_module: api.into(),
                    target_module: components.into(),
                    line: 1,
                },
                FileImport {
                    file: format!("{components}/X.tsx"),
                    from_module: components.into(),
                    target_module: api.into(),
                    line: 2,
                },
            ],
            ..Default::default()
        };
        let mut cfg: ArchLintConfig = toml::from_str(
            r#"
[[rules]]
name = "api-boundary"
from = ["web/src/api/**"]
forbid_imports = ["web/src/components"]
allow_files = ["web/src/api/ws.ts"]
"#,
        )
        .unwrap();
        assert!(graph.find_cycles(&cfg).unwrap().is_empty());
        graph.file_imports.push(FileImport {
            file: format!("{api}/bad.ts"),
            from_module: api.into(),
            target_module: components.into(),
            line: 3,
        });
        assert_eq!(graph.find_cycles(&cfg).unwrap().len(), 1);
        cfg.allow_cycle_edges.push(format!("{components} -> {api}"));
        assert!(graph.find_cycles(&cfg).unwrap().is_empty());
    }
}
