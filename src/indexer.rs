use crate::config::CodemapConfig;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use tree_sitter::{Node, Parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SymbolKind {
    Interface,
    Trait,
    Struct,
    Enum,
    Class,
    Type,
    Component,
    Func,
    Method,
    Const,
}

impl SymbolKind {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Interface => "iface",
            Self::Trait => "trait",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Class => "class",
            Self::Type => "type",
            Self::Component => "ui",
            Self::Func => "fn",
            Self::Method => "method",
            Self::Const => "const",
        }
    }

    pub fn codemap_priority(self) -> u8 {
        match self {
            Self::Interface | Self::Trait => 0,
            Self::Struct | Self::Class | Self::Enum => 1,
            Self::Type | Self::Component => 2,
            Self::Func => 3,
            Self::Const => 4,
            Self::Method => 5,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub file: String,
    pub line: usize,
    pub exported: bool,
}

#[derive(Debug, Clone)]
pub struct ModuleInfo {
    pub dir: String,
    pub langs: BTreeSet<String>,
    pub file_count: usize,
    pub is_entrypoint: bool,
    pub doc_summary: Option<String>,
    pub symbols: Vec<Symbol>,
}

#[derive(Debug, Default)]
pub struct RepoIndex {
    pub modules: BTreeMap<String, ModuleInfo>,
    pub all_symbols: Vec<Symbol>,
    pub symbol_names: BTreeSet<String>,
}

pub fn build_index(root: &Path, cfg: &CodemapConfig) -> Result<RepoIndex, String> {
    build(root, cfg, false)
}

pub fn build_merge_index(root: &Path, cfg: &CodemapConfig) -> Result<RepoIndex, String> {
    build(root, cfg, true)
}

fn build(root: &Path, cfg: &CodemapConfig, check_conflicts: bool) -> Result<RepoIndex, String> {
    let mut index = RepoIndex::default();
    let ignore = crate::gitignore::GitIgnore::for_root(root);

    for inc in &cfg.include_dirs {
        let base = root.join(inc);
        if !base.exists() {
            continue;
        }
        for entry in crate::sources::walk(root, &base, &ignore) {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let rel = match path.strip_prefix(root) {
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            };
            if is_excluded(&rel, &cfg.exclude_patterns) {
                continue;
            }
            let Some(lang) = detect_lang(path) else {
                continue;
            };
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };

            if check_conflicts && has_conflict_block(&src) {
                return Err(format!("unresolved merge conflict in {rel}"));
            }

            let dir = Path::new(&rel)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ".".to_string());

            let (doc_comment, file_symbols, is_entrypoint) =
                parse_file(lang, &rel, &src, check_conflicts)?;

            let module = index
                .modules
                .entry(dir.clone())
                .or_insert_with(|| ModuleInfo {
                    dir,
                    langs: BTreeSet::new(),
                    file_count: 0,
                    is_entrypoint: false,
                    doc_summary: None,
                    symbols: Vec::new(),
                });
            module.langs.insert(lang.display_name().to_string());
            module.file_count += 1;
            module.is_entrypoint |= is_entrypoint;
            if module.doc_summary.is_none() {
                module.doc_summary = doc_comment;
            }

            for sym in file_symbols {
                index.symbol_names.insert(sym.name.clone());
                if let Some((_, short)) = sym.name.rsplit_once('.') {
                    index.symbol_names.insert(short.to_string());
                }
                index.all_symbols.push(sym.clone());
                if sym.exported && sym.kind != SymbolKind::Method {
                    module.symbols.push(sym);
                }
            }
        }
    }

    for module in index.modules.values_mut() {
        module.symbols.sort_by(|a, b| {
            a.kind
                .codemap_priority()
                .cmp(&b.kind.codemap_priority())
                .then_with(|| a.name.cmp(&b.name))
        });
        module.symbols.dedup_by(|a, b| a.name == b.name);
    }

    Ok(index)
}

#[derive(Debug, Clone, Copy)]
enum Lang {
    Go,
    TypeScript,
    Tsx,
    Python,
    Rust,
}

impl Lang {
    fn display_name(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::TypeScript | Self::Tsx => "ts",
            Self::Python => "py",
            Self::Rust => "rs",
        }
    }
}

fn has_conflict_block(src: &str) -> bool {
    let mut start = None;
    let mut separated = false;
    for line in src.lines() {
        let Some(marker) = line.as_bytes().first().copied() else {
            continue;
        };
        if !matches!(marker, b'<' | b'=' | b'>') {
            continue;
        }
        let width = line.bytes().take_while(|&b| b == marker).count();
        if width < 7 || !line[width..].starts_with(' ') && !line[width..].is_empty() {
            continue;
        }
        match marker {
            b'<' => {
                start = Some(width);
                separated = false;
            }
            b'=' if start == Some(width) && line[width..].is_empty() => separated = true,
            b'>' if start == Some(width) && separated => return true,
            _ => {}
        }
    }
    false
}

fn bare_merge_separator(src: &str, root: Node<'_>) -> bool {
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let marker = line.trim_end_matches(['\r', '\n']);
        if marker.len() >= 7 && marker.bytes().all(|b| b == b'=') {
            let mut node = root.descendant_for_byte_range(offset, offset + marker.len());
            let mut literal = false;
            while let Some(current) = node {
                if current.kind().contains("string") || current.kind().contains("comment") {
                    literal = true;
                    break;
                }
                node = current.parent();
            }
            if !literal {
                return true;
            }
        }
        offset += line.len();
    }
    false
}

fn detect_lang(path: &Path) -> Option<Lang> {
    lang_for_ext(path.extension()?.to_str()?)
}

fn lang_for_ext(ext: &str) -> Option<Lang> {
    match ext {
        "go" => Some(Lang::Go),
        "ts" | "mts" => Some(Lang::TypeScript),
        "tsx" => Some(Lang::Tsx),
        "py" => Some(Lang::Python),
        "rs" => Some(Lang::Rust),
        _ => None,
    }
}

fn is_excluded(rel: &str, patterns: &[String]) -> bool {
    for pat in patterns {
        if rel.contains(pat.as_str()) {
            return true;
        }
    }
    false
}

pub fn language_for_ext(ext: &str) -> Option<tree_sitter::Language> {
    lang_for_ext(ext).map(language)
}

fn language(lang: Lang) -> tree_sitter::Language {
    match lang {
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
    }
}

fn parse_file(
    lang: Lang,
    rel: &str,
    src: &str,
    check_conflicts: bool,
) -> Result<(Option<String>, Vec<Symbol>, bool), String> {
    let mut parser = Parser::new();
    parser
        .set_language(&language(lang))
        .map_err(|e| format!("tree-sitter language init failed for {rel}: {e}"))?;

    let Some(tree) = parser.parse(src, None) else {
        return Ok((None, Vec::new(), false));
    };
    let root = tree.root_node();
    if check_conflicts && root.has_error() && bare_merge_separator(src, root) {
        return Err(format!("unresolved merge conflict in {rel}"));
    }

    let (doc, symbols) = match lang {
        Lang::Go => return Ok(extract_go(root, rel, src)),
        Lang::TypeScript | Lang::Tsx => extract_ts(root, rel, src),
        Lang::Python => extract_python(root, rel, src),
        Lang::Rust => extract_rust(root, rel, src),
    };
    let is_entrypoint = match lang {
        Lang::Python => rel.rsplit('/').next() == Some("__main__.py"),
        Lang::Rust => matches!(
            rel.rsplitn(5, '/').collect::<Vec<_>>().as_slice(),
            [_, "bin", "src", ..] | ["main.rs", _, "bin", "src", ..]
        ),
        _ => false,
    };
    Ok((doc, symbols, is_entrypoint))
}

fn node_text<'a>(node: Node<'_>, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

fn first_sentence(raw: &str) -> Option<String> {
    let redacted = crate::seclint::redact(raw);
    let raw = redacted.as_ref();
    let cleaned = raw
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches("//!")
                .trim_start_matches("///")
                .trim_start_matches("//")
                .trim_start_matches("/*")
                .trim_end_matches("*/")
                .trim_start_matches('*')
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
        })
        .filter(|l| !l.is_empty() && !l.starts_with("go:") && !l.starts_with("Code generated"))
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return None;
    }
    // Prefer ending cleanly at the first sentence boundary if present
    let sentence = match cleaned.find(". ") {
        Some(pos) if (12..=130).contains(&pos) => cleaned[..=pos].to_string(),
        _ => cleaned,
    };
    Some(sentence)
}

fn extract_go(root: Node<'_>, rel: &str, src: &str) -> (Option<String>, Vec<Symbol>, bool) {
    let mut symbols = Vec::new();
    let mut main_package = false;
    let mut main_function = false;
    let mut pkg_doc: Option<String> = None;
    let mut cursor = root.walk();
    let children: Vec<Node<'_>> = root.children(&mut cursor).collect();

    for (idx, child) in children.iter().enumerate() {
        match child.kind() {
            "package_clause" => {
                main_package = child.named_children(&mut child.walk()).any(|name| {
                    name.kind() == "package_identifier" && node_text(name, src) == "main"
                });
                // Collect contiguous comments right before package_clause
                let mut lines = Vec::new();
                let mut i = idx;
                while i > 0 {
                    i -= 1;
                    if children[i].kind() == "comment" {
                        lines.push(node_text(children[i], src));
                    } else {
                        break;
                    }
                }
                if !lines.is_empty() {
                    lines.reverse();
                    let joined = lines.join("\n");
                    if let Some(doc) = first_sentence(&joined) {
                        if doc.starts_with("Package ") || doc.len() > 15 {
                            pkg_doc = Some(doc);
                        }
                    }
                }
            }
            "type_declaration" => {
                let mut tc = child.walk();
                for spec in child.children(&mut tc) {
                    if spec.kind() == "type_spec" || spec.kind() == "type_alias" {
                        if let Some(name_node) = spec.child_by_field_name("name") {
                            let name = node_text(name_node, src).to_string();
                            let exported = is_go_exported(&name);
                            let kind = match spec.child_by_field_name("type").map(|t| t.kind()) {
                                Some("interface_type") => SymbolKind::Interface,
                                Some("struct_type") => SymbolKind::Struct,
                                _ => SymbolKind::Type,
                            };
                            symbols.push(Symbol {
                                name,
                                kind,
                                file: rel.to_string(),
                                line: name_node.start_position().row + 1,
                                exported,
                            });
                        }
                    }
                }
            }
            "function_declaration" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let name = node_text(name_node, src).to_string();
                    main_function |= name == "main"
                        && !child.has_error()
                        && child
                            .child_by_field_name("parameters")
                            .is_some_and(|params| {
                                !params
                                    .named_children(&mut params.walk())
                                    .any(|n| n.kind() != "comment")
                            })
                        && child.child_by_field_name("type_parameters").is_none()
                        && child.child_by_field_name("result").is_none()
                        && child.child_by_field_name("body").is_some();
                    let exported = is_go_exported(&name);
                    symbols.push(Symbol {
                        name,
                        kind: SymbolKind::Func,
                        file: rel.to_string(),
                        line: name_node.start_position().row + 1,
                        exported,
                    });
                }
            }
            "method_declaration" => {
                if let Some(name_node) = child.child_by_field_name("name") {
                    let method_name = node_text(name_node, src);
                    let exported = is_go_exported(method_name);
                    let full_name = if let Some(recv) = child.child_by_field_name("receiver") {
                        let recv_type = extract_go_receiver_type(recv, src);
                        if !recv_type.is_empty() {
                            format!("{recv_type}.{method_name}")
                        } else {
                            method_name.to_string()
                        }
                    } else {
                        method_name.to_string()
                    };
                    symbols.push(Symbol {
                        name: full_name,
                        kind: SymbolKind::Method,
                        file: rel.to_string(),
                        line: name_node.start_position().row + 1,
                        exported,
                    });
                }
            }
            _ => {}
        }
    }

    (
        pkg_doc,
        symbols,
        main_package && main_function && !rel.ends_with("_test.go"),
    )
}

fn is_go_exported(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_uppercase())
}

fn extract_go_receiver_type(recv: Node<'_>, src: &str) -> String {
    let mut stack = vec![recv];
    while let Some(n) = stack.pop() {
        if n.kind() == "type_identifier" {
            return node_text(n, src).to_string();
        }
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            stack.push(ch);
        }
    }
    String::new()
}

fn extract_ts(root: Node<'_>, rel: &str, src: &str) -> (Option<String>, Vec<Symbol>) {
    let mut symbols = Vec::new();
    let is_tsx = rel.ends_with(".tsx");
    let mut cursor = root.walk();

    for child in root.children(&mut cursor) {
        if child.kind() == "export_statement" {
            let mut ec = child.walk();
            for inner in child.children(&mut ec) {
                extract_ts_decl(inner, rel, src, is_tsx, true, &mut symbols);
            }
        } else {
            extract_ts_decl(child, rel, src, is_tsx, false, &mut symbols);
        }
    }

    (None, symbols)
}

fn extract_ts_decl(
    node: Node<'_>,
    rel: &str,
    src: &str,
    is_tsx: bool,
    exported: bool,
    out: &mut Vec<Symbol>,
) {
    match node.kind() {
        "function_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                let name = node_text(n, src).to_string();
                let kind = if is_tsx && name.chars().next().is_some_and(|c| c.is_uppercase()) {
                    SymbolKind::Component
                } else {
                    SymbolKind::Func
                };
                out.push(Symbol {
                    name,
                    kind,
                    file: rel.to_string(),
                    line: n.start_position().row + 1,
                    exported,
                });
            }
        }
        "class_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                out.push(Symbol {
                    name: node_text(n, src).to_string(),
                    kind: SymbolKind::Class,
                    file: rel.to_string(),
                    line: n.start_position().row + 1,
                    exported,
                });
            }
        }
        "interface_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                out.push(Symbol {
                    name: node_text(n, src).to_string(),
                    kind: SymbolKind::Interface,
                    file: rel.to_string(),
                    line: n.start_position().row + 1,
                    exported,
                });
            }
        }
        "type_alias_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                out.push(Symbol {
                    name: node_text(n, src).to_string(),
                    kind: SymbolKind::Type,
                    file: rel.to_string(),
                    line: n.start_position().row + 1,
                    exported,
                });
            }
        }
        "enum_declaration" => {
            if let Some(n) = node.child_by_field_name("name") {
                out.push(Symbol {
                    name: node_text(n, src).to_string(),
                    kind: SymbolKind::Enum,
                    file: rel.to_string(),
                    line: n.start_position().row + 1,
                    exported,
                });
            }
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut vc = node.walk();
            for decl in node.children(&mut vc) {
                if decl.kind() == "variable_declarator" {
                    if let Some(n) = decl.child_by_field_name("name") {
                        if n.kind() == "identifier" {
                            let name = node_text(n, src).to_string();
                            let is_fn_val = decl.child_by_field_name("value").is_some_and(|v| {
                                matches!(v.kind(), "arrow_function" | "function_expression")
                            });
                            let kind = if is_tsx
                                && name.chars().next().is_some_and(|c| c.is_uppercase())
                            {
                                SymbolKind::Component
                            } else if is_fn_val {
                                SymbolKind::Func
                            } else {
                                SymbolKind::Const
                            };
                            out.push(Symbol {
                                name,
                                kind,
                                file: rel.to_string(),
                                line: n.start_position().row + 1,
                                exported,
                            });
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn extract_python(root: Node<'_>, rel: &str, src: &str) -> (Option<String>, Vec<Symbol>) {
    let mut symbols = Vec::new();
    let mut mod_doc: Option<String> = None;
    let mut cursor = root.walk();

    for (idx, child) in root.children(&mut cursor).enumerate() {
        if idx == 0 && child.kind() == "expression_statement" {
            if let Some(first) = child.child(0) {
                if first.kind() == "string" {
                    mod_doc = first_sentence(node_text(first, src));
                }
            }
        }
        let target = if child.kind() == "decorated_definition" {
            child.child_by_field_name("definition").unwrap_or(child)
        } else {
            child
        };
        match target.kind() {
            "class_definition" => {
                if let Some(n) = target.child_by_field_name("name") {
                    let name = node_text(n, src).to_string();
                    let exported = !name.starts_with('_');
                    symbols.push(Symbol {
                        name,
                        kind: SymbolKind::Class,
                        file: rel.to_string(),
                        line: n.start_position().row + 1,
                        exported,
                    });
                }
            }
            "function_definition" => {
                if let Some(n) = target.child_by_field_name("name") {
                    let name = node_text(n, src).to_string();
                    let exported = !name.starts_with('_');
                    symbols.push(Symbol {
                        name,
                        kind: SymbolKind::Func,
                        file: rel.to_string(),
                        line: n.start_position().row + 1,
                        exported,
                    });
                }
            }
            _ => {}
        }
    }

    (mod_doc, symbols)
}

fn extract_rust(root: Node<'_>, rel: &str, src: &str) -> (Option<String>, Vec<Symbol>) {
    let mut symbols = Vec::new();
    let mut doc_lines = Vec::new();
    let mut cursor = root.walk();

    for child in root.children(&mut cursor) {
        if child.kind() == "line_comment" {
            let txt = node_text(child, src);
            if txt.starts_with("//!") {
                doc_lines.push(txt);
            }
            continue;
        }
        let exported = has_rust_pub(child, src);
        let kind = match child.kind() {
            "struct_item" => Some(SymbolKind::Struct),
            "enum_item" => Some(SymbolKind::Enum),
            "trait_item" => Some(SymbolKind::Trait),
            "type_item" => Some(SymbolKind::Type),
            "function_item" => Some(SymbolKind::Func),
            _ => None,
        };
        if let (Some(kind), Some(n)) = (kind, child.child_by_field_name("name")) {
            symbols.push(Symbol {
                name: node_text(n, src).to_string(),
                kind,
                file: rel.to_string(),
                line: n.start_position().row + 1,
                exported,
            });
        }
    }

    let mod_doc = if doc_lines.is_empty() {
        None
    } else {
        first_sentence(&doc_lines.join("\n"))
    };
    (mod_doc, symbols)
}

fn has_rust_pub(node: Node<'_>, src: &str) -> bool {
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        if ch.kind() == "visibility_modifier" {
            return node_text(ch, src).starts_with("pub");
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_go_ts_python_rust_symbols() {
        let (_, go_syms, _) = parse_file(
            Lang::Go,
            "a.go",
            "// Package a does things.\npackage a\ntype Store interface{}\ntype Server struct{}\nfunc New() {}\nfunc (s *Server) Handle() {}\nfunc helper() {}\n",
            false,
        )
        .unwrap();
        let go_names: Vec<_> = go_syms
            .iter()
            .map(|s| (s.name.as_str(), s.exported))
            .collect();
        assert!(go_names.contains(&("Store", true)));
        assert!(go_names.contains(&("Server", true)));
        assert!(go_names.contains(&("New", true)));
        assert!(go_names.contains(&("Server.Handle", true)));
        assert!(go_names.contains(&("helper", false)));

        let (_, ts_syms, _) = parse_file(
            Lang::Tsx,
            "App.tsx",
            "export interface Props { id: string }\nexport default function App() { return <div/> }\nexport const helper = () => 1;\nfunction priv() {}\n",
            false,
        )
        .unwrap();
        let ts_names: Vec<_> = ts_syms
            .iter()
            .map(|s| (s.name.as_str(), s.kind, s.exported))
            .collect();
        assert!(ts_names.contains(&("Props", SymbolKind::Interface, true)));
        assert!(ts_names.contains(&("App", SymbolKind::Component, true)));
        assert!(ts_names.contains(&("helper", SymbolKind::Func, true)));
        assert!(ts_names.contains(&("priv", SymbolKind::Func, false)));

        let (py_doc, py_syms, _) = parse_file(
            Lang::Python,
            "svc.py",
            "\"\"\"Catalog service.\"\"\"\nclass Catalog:\n    pass\n@dec\ndef load_items():\n    pass\ndef _internal():\n    pass\n",
            false,
        )
        .unwrap();
        assert_eq!(py_doc.as_deref(), Some("Catalog service."));
        let py_names: Vec<_> = py_syms
            .iter()
            .map(|s| (s.name.as_str(), s.exported))
            .collect();
        assert!(py_names.contains(&("Catalog", true)));
        assert!(py_names.contains(&("load_items", true)));
        assert!(py_names.contains(&("_internal", false)));

        let (rs_doc, rs_syms, _) = parse_file(
            Lang::Rust,
            "lib.rs",
            "//! Core engine.\npub trait Engine {}\npub struct Kernel;\npub fn boot() {}\nfn secret() {}\n",
            false,
        )
        .unwrap();
        assert_eq!(rs_doc.as_deref(), Some("Core engine."));
        let rs_names: Vec<_> = rs_syms
            .iter()
            .map(|s| (s.name.as_str(), s.kind, s.exported))
            .collect();
        assert!(rs_names.contains(&("Engine", SymbolKind::Trait, true)));
        assert!(rs_names.contains(&("Kernel", SymbolKind::Struct, true)));
        assert!(rs_names.contains(&("boot", SymbolKind::Func, true)));
        assert!(rs_names.contains(&("secret", SymbolKind::Func, false)));
    }
}
