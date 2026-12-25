use super::module_dir;
use crate::sources;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use tree_sitter::Parser;

pub(crate) struct Import {
    pub line: usize,
    pub targets: Vec<(usize, String)>,
    pub relative: Option<String>,
    pub specs: Vec<String>,
}

impl Import {
    fn new(line: usize) -> Self {
        Self {
            line,
            targets: Vec::new(),
            relative: None,
            specs: Vec::new(),
        }
    }
}

pub(crate) struct Resolver<'a> {
    root: &'a Path,
    files: &'a BTreeSet<String>,
    known_modules: &'a BTreeSet<String>,
    python_dirs: BTreeSet<String>,
    lint_imports: bool,
    go_manifests: BTreeMap<String, Option<Option<String>>>,
}

impl<'a> Resolver<'a> {
    pub fn new(
        root: &'a Path,
        files: &'a BTreeSet<String>,
        known_modules: &'a BTreeSet<String>,
        lint_imports: bool,
    ) -> Self {
        let python_dirs = files
            .iter()
            .filter(|file| file.ends_with(".py"))
            .flat_map(|file| {
                Path::new(module_dir(file))
                    .ancestors()
                    .map(normalized_module)
            })
            .collect();
        Self {
            root,
            files,
            known_modules,
            python_dirs,
            lint_imports,
            go_manifests: BTreeMap::new(),
        }
    }

    pub fn is_graph_target(&self, file: &str, target: &str) -> bool {
        (target != module_dir(file) && self.known_modules.contains(target))
            || (file.ends_with(".rs") && target.ends_with(".rs") && self.files.contains(target))
    }

    pub fn extract(
        &mut self,
        file: &str,
        src: &str,
        read: impl Fn(&str) -> Option<String>,
    ) -> Result<(Vec<Import>, bool), String> {
        let ext = sources::extension(file);
        let imports = match ext {
            "go" => {
                let module = Path::new(module_dir(file)).ancestors().find_map(|dir| {
                    let path =
                        crate::gitdiff::normalized_path(&dir.join("go.mod").to_string_lossy());
                    let prefix = self.go_manifests.entry(path.clone()).or_insert_with(|| {
                        read(&path).map(|manifest| go_module(&manifest).map(str::to_owned))
                    });
                    prefix.as_ref().map(|prefix| (dir, prefix.clone()))
                });
                extract_go_imports(
                    file,
                    src,
                    module
                        .as_ref()
                        .and_then(|(dir, prefix)| prefix.as_deref().map(|prefix| (*dir, prefix))),
                )?
            }
            "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs" => {
                return extract_ts_imports(
                    self.root,
                    file,
                    src,
                    ext,
                    self.known_modules,
                    self.lint_imports,
                );
            }
            "py" => extract_py_imports(file, src, self.files, &self.python_dirs),
            "rs" => extract_rs_imports(file, src, self.files, self.known_modules),
            _ => Vec::new(),
        };
        Ok((imports, false))
    }
}

fn is_relative(spec: &str) -> bool {
    matches!(spec, "." | "..") || spec.starts_with("./") || spec.starts_with("../")
}

// Stop at the first attempt to leave the repository, even if later components
// would lead the path back inside it.
fn repo_relative(parent: &Path, spec: &str) -> Option<String> {
    let mut path = parent.to_path_buf();
    for component in Path::new(spec).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => path.push(part),
            Component::ParentDir if path != Path::new(".") && path.pop() => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let relative = path
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    Some(crate::gitdiff::repo_path(&relative).to_owned())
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
    file: &str,
    src: &str,
    module: Option<(&Path, &str)>,
) -> Result<Vec<Import>, String> {
    let prefix_slash = module.map(|(_, prefix)| format!("{prefix}/"));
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
                    let line = path.start_position().row + 1;
                    let mut entry = Import::new(line);
                    entry.specs.push(import.to_owned());
                    if is_relative(import) {
                        entry.relative = repo_relative(Path::new(module_dir(file)), import);
                    }
                    if let Some((dir, prefix)) = module {
                        let subpath = if import == prefix {
                            Some("")
                        } else {
                            import.strip_prefix(prefix_slash.as_deref().unwrap())
                        };
                        if let Some(subpath) = subpath {
                            entry
                                .targets
                                .push((line, normalized_module(&dir.join(subpath))));
                        }
                    }
                    out.push(entry);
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
    file: &str,
    src: &str,
    ext: &str,
    known_modules: &BTreeSet<String>,
    lint_imports: bool,
) -> Result<(Vec<Import>, bool), String> {
    let mut parser = Parser::new();
    parser
        .set_language(&sources::language(ext).expect("TypeScript extension"))
        .map_err(|e| e.to_string())?;
    let tree = parser
        .parse(src, None)
        .ok_or("TypeScript import parsing failed")?;
    let mut pending = vec![tree.root_node()];
    let parent = Path::new(module_dir(file));
    // Keep TypeScript CommonJS calls out of the module graph.
    let require_calls = lint_imports || matches!(ext, "js" | "jsx" | "mjs" | "cjs");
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
                        || (require_calls
                            && fun.kind() == "identifier"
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
        let line = node.start_position().row + 1;
        let mut import = Import::new(line);
        import.specs.push(spec.to_owned());
        if is_relative(spec) {
            import.relative = repo_relative(parent, spec);
            if import.relative.is_none() {
                out.push(import);
                continue;
            }
        }
        if spec.starts_with('.')
            && ![
                ".css", ".scss", ".sass", ".less", ".svg", ".png", ".jpg", ".webp", ".woff2",
            ]
            .iter()
            .any(|ext| spec.ends_with(ext))
        {
            let joined = super::normalize_path(&root.join(parent).join(spec));
            if let Ok(relative) = joined.strip_prefix(root) {
                let relative = relative.to_string_lossy().replace('\\', "/");
                if known_modules.contains(&relative) {
                    import.targets.push((line, relative));
                } else if let Some(dir) = Path::new(&relative).parent() {
                    let dir = crate::gitdiff::repo_path(dir.to_str().unwrap_or(""));
                    if known_modules.contains(dir) {
                        import.targets.push((line, dir.to_owned()));
                    }
                }
            }
        }
        out.push(import);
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
) -> Vec<Import> {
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
        let mut entry = Import::new(node.start_position().row + 1);
        for import in imports {
            let import = import.child_by_field_name("name").unwrap_or(import);
            let name = &source.uncommented[import.byte_range()];
            entry.specs.push(name.to_owned());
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
                            entry
                                .targets
                                .push((item.start_position().row + 1, module.to_owned()));
                        }
                    }
                }
                let target = if is_package(&target) {
                    target
                } else {
                    module_dir(&target).to_owned()
                };
                entry
                    .targets
                    .push((import.start_position().row + 1, target));
            }
        }
        out.push(entry);
    }
    out
}

fn extract_rs_imports(
    file: &str,
    src: &str,
    files: &BTreeSet<String>,
    known_modules: &BTreeSet<String>,
) -> Vec<Import> {
    use crate::sources::{children, descendants, Source};

    let from = Path::new(module_dir(file));
    let base = from
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "src"));
    let Some(source) = Source::parse(file, src) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for node in descendants(source.tree.root_node()).filter(|node| node.kind() == "use_declaration")
    {
        let Some(arg) = node.child_by_field_name("argument") else {
            continue;
        };
        let mut entry = Import::new(node.start_position().row + 1);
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
            entry.specs.push(path.clone());
            let Some(base) = base else { continue };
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
                            entry.targets.push((arg.start_position().row + 1, flat));
                        }
                        break;
                    }
                }
                if known_modules.contains(&module) {
                    entry.targets.push((arg.start_position().row + 1, module));
                    break;
                }
                if candidate == base {
                    break;
                }
                candidate.pop();
            }
        }
        out.push(entry);
    }
    out
}
