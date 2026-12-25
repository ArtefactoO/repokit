use crate::archlint::build_globset;
use crate::config::{ArchLintConfig, CodemapConfig};
use crate::indexer::RepoIndex;
use crate::sources;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
pub(crate) mod imports;
use imports::Resolver;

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
    pub(crate) known_modules: BTreeSet<String>,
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
    let mut graph = graph_from_files(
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
    )?;
    graph.known_modules = known;
    Ok(graph)
}

pub fn module_dir(file: &str) -> &str {
    crate::gitdiff::repo_path(
        Path::new(file)
            .parent()
            .and_then(Path::to_str)
            .unwrap_or(""),
    )
}

pub(crate) fn excluded(file: &str, cfg: &CodemapConfig) -> bool {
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
    let mut resolver = Resolver::new(root, &files, known_modules, false);
    let mut graph = DepGraph::default();

    for rel in &files {
        let ext = sources::extension(rel);
        let from_mod = module_dir(rel).to_owned();
        let Some(src) = read(rel) else {
            if matches!(ext, "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs") {
                graph.incomplete_ts_modules.insert(from_mod);
            }
            continue;
        };
        let (imports, incomplete) = resolver.extract(rel, &src, &read)?;
        if incomplete {
            graph.incomplete_ts_modules.insert(from_mod.clone());
        }
        let mut targets: Vec<_> = imports
            .into_iter()
            .flat_map(|import| import.targets)
            .collect();

        targets.sort_unstable();
        targets.dedup();
        for (line, target_mod) in targets {
            // Flat Rust modules share a directory but still have distinct file imports.
            if !resolver.is_graph_target(rel, &target_mod) {
                continue;
            }
            graph.file_imports.push(FileImport {
                file: rel.clone(),
                from_module: from_mod.clone(),
                target_module: target_mod.clone(),
                line,
            });
            let target_mod =
                if target_mod.ends_with(".rs") && ext == "rs" && files.contains(&target_mod) {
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
