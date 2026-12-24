use crate::gitdiff::repo_path;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;
use tree_sitter::{Node, Parser, Tree};
use walkdir::WalkDir;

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

pub fn walk<'a>(
    root: &'a Path,
    base: impl AsRef<Path>,
    ignore: &'a crate::gitignore::GitIgnore,
) -> impl Iterator<Item = walkdir::Result<walkdir::DirEntry>> + 'a {
    let base = base.as_ref();
    let safe_base = !root.is_symlink()
        && base.strip_prefix(root).ok().is_some_and(|relative| {
            let mut path = root.to_path_buf();
            relative.components().all(|component| {
                path.push(component);
                !matches!(component, std::path::Component::ParentDir) && !path.is_symlink()
            })
        });
    WalkDir::new(base)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(move |entry| {
            safe_base
                && !(entry.depth() > 0
                    && entry.file_type().is_dir()
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| HARD_SKIP_DIRS.contains(&name)))
                && !ignore.is_ignored_path(root, entry.path())
        })
}

pub fn includes_file(roots: &[std::path::PathBuf], file: &Path) -> bool {
    roots.iter().any(|root| {
        file.strip_prefix(root)
            .is_ok_and(|relative| relative.parent().is_some_and(included_dirs))
    })
}

fn included_dirs(path: &Path) -> bool {
    path.components().all(|component| {
        !component
            .as_os_str()
            .to_str()
            .is_some_and(|name| HARD_SKIP_DIRS.contains(&name))
    })
}

pub fn include_paths(root: &Path, dirs: &[String]) -> Vec<std::path::PathBuf> {
    dirs.iter()
        .filter_map(|dir| {
            let path = crate::deps::normalize_path(&root.join(repo_path(dir)));
            path.strip_prefix(root).ok().map(Path::to_owned)
        })
        .collect()
}

pub fn files(root: &Path, dirs: &[String]) -> BTreeSet<String> {
    let ignore = crate::gitignore::GitIgnore::for_root(root);
    include_paths(root, dirs)
        .into_iter()
        .flat_map(|dir| {
            walk(root, root.join(dir), &ignore)
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_file())
                .filter_map(|entry| {
                    let rel = entry.path().strip_prefix(root).ok()?.to_str()?;
                    Some(rel.replace(std::path::MAIN_SEPARATOR, "/"))
                })
        })
        .collect()
}

pub fn extension(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
}

pub fn language(ext: &str) -> Option<tree_sitter::Language> {
    let grammar = match ext {
        "js" | "mjs" | "cjs" => "ts",
        "jsx" => "tsx",
        _ => ext,
    };
    crate::indexer::language_for_ext(grammar)
}

pub fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .collect()
}

pub struct Source {
    pub uncommented: String,
    pub code: String,
    pub tree: Tree,
    lines: Vec<usize>,
    comments: Vec<Range<usize>>,
}

impl Source {
    pub fn parse(file: &str, text: &str) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&language(extension(file))?).ok()?;
        let tree = parser.parse(text, None)?;
        let mut uncommented = text.as_bytes().to_vec();
        let mut code = uncommented.clone();
        let mut comments = Vec::new();
        mask_nodes(tree.root_node(), &mut uncommented, &mut code, &mut comments);
        Some(Self {
            uncommented: String::from_utf8(uncommented).unwrap(),
            code: String::from_utf8(code).unwrap(),
            tree,
            lines: line_starts(text),
            comments,
        })
    }

    pub fn line(&self, byte: usize) -> usize {
        self.lines.partition_point(|offset| *offset <= byte)
    }

    pub fn line_end(&self, line: usize) -> usize {
        self.lines.get(line).copied().unwrap_or(self.code.len())
    }

    pub fn escaped(&self, text: &str, range: Range<usize>, markers: &[&str]) -> bool {
        self.escaped_at(text, range.start, range, markers)
    }

    pub fn escaped_at(
        &self,
        text: &str,
        position: usize,
        range: Range<usize>,
        markers: &[&str],
    ) -> bool {
        [position, range.start, range.end.saturating_sub(1)]
            .into_iter()
            .any(|offset| {
                let line = self.line(offset);
                let start = self.lines[line - 1];
                let end = self.line_end(line);
                self.comments.iter().any(|comment| {
                    comment.start < end
                        && comment.end > start
                        && text[comment.clone()]
                            .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                            .any(|token| markers.contains(&token))
                })
            })
    }
}

pub fn descendants(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut pending = vec![node];
    std::iter::from_fn(move || {
        let node = pending.pop()?;
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        pending.extend(children.into_iter().rev());
        Some(node)
    })
}

pub fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !is_comment(child.kind()))
        .collect()
}

fn is_comment(kind: &str) -> bool {
    matches!(kind, "comment" | "line_comment" | "block_comment")
}

pub fn unparenthesized(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let args = children(node);
        let [expression] = args.as_slice() else { break };
        node = *expression;
    }
    node
}

pub fn enclosing_call(source: &Source, range: Range<usize>) -> Option<Node<'_>> {
    let node = source
        .tree
        .root_node()
        .named_descendant_for_byte_range(range.start, range.end)?;
    std::iter::successors(Some(node), |node| node.parent())
        .find(|node| matches!(node.kind(), "call_expression" | "call"))
}

fn mask_nodes(
    node: Node<'_>,
    uncommented: &mut [u8],
    code: &mut [u8],
    comments: &mut Vec<Range<usize>>,
) {
    let range = node.byte_range();
    match node.kind() {
        kind if is_comment(kind) => {
            blank(&mut uncommented[range.clone()]);
            blank(&mut code[range.clone()]);
            comments.push(range);
        }
        "string"
        | "interpreted_string_literal"
        | "raw_string_literal"
        | "rune_literal"
        | "string_literal"
        | "char_literal"
        | "template_string"
        | "regex"
        | "jsx_text" => {
            blank(&mut code[range.clone()]);
            // Keep a token so literal arguments never look like whitespace.
            if !range.is_empty() {
                code[range.start] = b'~';
            }
            if matches!(node.kind(), "string" | "template_string") {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor).filter(|child| {
                    matches!(child.kind(), "interpolation" | "template_substitution")
                }) {
                    let expression = child.byte_range();
                    code[expression.clone()].copy_from_slice(&uncommented[expression]);
                    mask_nodes(child, uncommented, code, comments);
                }
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                mask_nodes(child, uncommented, code, comments);
            }
        }
    }
}

fn blank(bytes: &mut [u8]) {
    for byte in bytes {
        if *byte != b'\n' && *byte != b'\r' {
            *byte = b' ';
        }
    }
}

pub fn closing(code: &str, opening: usize) -> Option<usize> {
    let mut stack = Vec::new();
    for (offset, byte) in code.as_bytes()[opening..].iter().enumerate() {
        match byte {
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'{' => stack.push(b'}'),
            b')' | b']' | b'}' => {
                if stack.pop() != Some(*byte) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(opening + offset);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn arguments(code: &str, opening: usize, end: usize) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = opening + 1;
    let mut index = start;
    let bytes = code.as_bytes();
    while index < end {
        match bytes[index] {
            b'(' | b'[' | b'{' => index = closing(code, index).unwrap_or(end),
            b',' => {
                ranges.push(start..index);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    if !code[start..end].trim().is_empty() {
        ranges.push(start..end);
    }
    ranges
}
