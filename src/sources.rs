use crate::gitdiff::repo_path;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;
use tree_sitter::{Node, Parser, Tree};
use walkdir::WalkDir;

const HARD_SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", "dist", "vendor"];

pub fn files(root: &Path, dirs: &[String]) -> BTreeSet<String> {
    dirs.iter()
        .flat_map(|dir| {
            WalkDir::new(root.join(repo_path(dir)))
                .into_iter()
                .filter_entry(|entry| {
                    !HARD_SKIP_DIRS.contains(&entry.file_name().to_str().unwrap_or(""))
                })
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
        let lang = match extension(file) {
            "js" => "ts",
            "jsx" => "tsx",
            ext => ext,
        };
        let mut parser = Parser::new();
        parser
            .set_language(&crate::indexer::language_for_ext(lang)?)
            .ok()?;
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
        let first = self.line(range.start);
        let last = self.line(range.end.saturating_sub(1));
        let start = self.lines[first - 1];
        let end = self.line_end(last);
        self.comments.iter().any(|comment| {
            comment.start < end
                && comment.end > start
                && markers
                    .iter()
                    .any(|marker| text[comment.clone()].contains(marker))
        })
    }
}

fn mask_nodes(
    node: Node<'_>,
    uncommented: &mut [u8],
    code: &mut [u8],
    comments: &mut Vec<Range<usize>>,
) {
    let range = node.byte_range();
    match node.kind() {
        "comment" | "line_comment" | "block_comment" => {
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
    ranges.push(start..end);
    ranges
}
