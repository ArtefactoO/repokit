use regex::{Captures, Regex};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::LazyLock;

pub(super) struct Attribute<'a> {
    pub name: &'a str,
    pub value: &'a str,
    pub name_start: usize,
    pub value_start: usize,
    pub quoted: bool,
}

pub(super) fn attributes(text: &str) -> Vec<Attribute<'_>> {
    let mut found = Vec::new();
    let mut remaining = text;
    let mut open: Vec<Element<'_>> = Vec::new();
    while let Some(opening) = remaining.find('<') {
        remaining = &remaining[opening + 1..];
        if let Some(comment) = remaining.strip_prefix("!--") {
            remaining = after_comment(comment);
            continue;
        }
        if let Some(cdata) = remaining.strip_prefix("![CDATA[") {
            if open
                .last()
                .is_some_and(|node| node.namespace != Namespace::Html)
            {
                remaining = cdata.split_once("]]>").map_or("", |(_, rest)| rest);
                continue;
            }
        }
        if remaining.starts_with(['!', '?']) {
            remaining = remaining.split_once('>').map_or("", |(_, rest)| rest);
            continue;
        }
        let name_text = remaining.strip_prefix('/').unwrap_or(remaining);
        if !name_text
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        {
            continue;
        }
        let name_end = name_text.find(tag_delimiter).unwrap_or(name_text.len());
        let (name, rest) = name_text.split_at(name_end);
        let Some((after_tag, attrs, self_closing)) = tag_attributes(rest, text.len()) else {
            break;
        };
        let closing = remaining.starts_with('/');
        remaining = after_tag;
        let name = if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(name.to_ascii_lowercase())
        } else {
            Cow::Borrowed(name)
        };
        let foreign = open.last().filter(|node| {
            node.namespace != Namespace::Html && (closing || !node.integrates(&name))
        });
        let mut namespace = foreign.map_or(Namespace::Html, |node| node.namespace);
        if foreign.is_some() && exits_foreign(&name, &attrs, closing) {
            while open.last().is_some_and(|node| {
                node.namespace != Namespace::Html && node.integration == Integration::None
            }) {
                open.pop();
            }
            namespace = Namespace::Html;
        }

        if closing {
            if let Some(index) = open.iter().rposition(|node| node.name == name) {
                open.truncate(index);
            }
            continue;
        }

        if namespace == Namespace::Html {
            namespace = match name.as_ref() {
                "svg" => Namespace::Svg,
                "math" => Namespace::MathMl,
                _ => Namespace::Html,
            };
        }
        if namespace != Namespace::Html {
            if !self_closing {
                let integration = integration_point(namespace, &name, &attrs);
                open.push(Element {
                    name,
                    namespace,
                    integration,
                });
            }
        } else {
            remaining = match name.as_ref() {
                "script" => script_end(remaining),
                "style" | "textarea" | "title" => raw_end(remaining, &name),
                _ => remaining,
            };
            // Ordinary HTML outside a foreign subtree cannot affect namespace state.
            if !open.is_empty() && !HTML_VOID_ELEMENTS.contains(&name.as_ref()) {
                open.push(Element {
                    name,
                    namespace,
                    integration: Integration::None,
                });
            }
        }
        found.extend(attrs);
    }
    found
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Namespace {
    Html,
    Svg,
    MathMl,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Integration {
    None,
    Html,
    MathText,
}

struct Element<'a> {
    name: Cow<'a, str>,
    namespace: Namespace,
    integration: Integration,
}

impl Element<'_> {
    fn integrates(&self, child: &str) -> bool {
        self.integration == Integration::Html
            || (self.integration == Integration::MathText
                && !matches!(child, "mglyph" | "malignmark"))
            || (self.namespace == Namespace::MathMl
                && self.name == "annotation-xml"
                && child == "svg")
    }
}

fn integration_point(namespace: Namespace, name: &str, attrs: &[Attribute<'_>]) -> Integration {
    match (namespace, name) {
        (Namespace::Svg, "foreignobject" | "desc" | "title") => Integration::Html,
        (Namespace::MathMl, "mi" | "mo" | "mn" | "ms" | "mtext") => Integration::MathText,
        (Namespace::MathMl, "annotation-xml")
            if attrs.iter().any(|attr| {
                attr.name.eq_ignore_ascii_case("encoding") && is_html_encoding(attr.value)
            }) =>
        {
            Integration::Html
        }
        _ => Integration::None,
    }
}

fn is_html_encoding(value: &str) -> bool {
    // Only references that can contribute to one of the two ASCII MIME types matter.
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(?:#(?:[xX]([a-fA-F0-9]+)|([0-9]+));?|sol;|plus;)").unwrap()
    });
    let decoded = REFERENCE.replace_all(value, |reference: &Captures<'_>| {
        let raw = &reference[0];
        let code = match raw {
            "&sol;" => Some(u32::from('/')),
            "&plus;" => Some(u32::from('+')),
            _ => match reference.get(1) {
                Some(hex) => u32::from_str_radix(hex.as_str(), 16).ok(),
                None => reference[2].parse().ok(),
            },
        };
        code.and_then(char::from_u32)
            .map_or_else(|| raw.to_owned(), |value| value.to_string())
    });
    ["text/html", "application/xhtml+xml"]
        .iter()
        .any(|expected| decoded.eq_ignore_ascii_case(expected))
}

const HTML_VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta", "param",
    "source", "track", "wbr",
];

fn exits_foreign(name: &str, attrs: &[Attribute<'_>], closing: bool) -> bool {
    if closing {
        return matches!(name, "br" | "p");
    }
    const HTML_BREAKOUT: &[&str] = &[
        "b",
        "big",
        "blockquote",
        "body",
        "br",
        "center",
        "code",
        "dd",
        "div",
        "dl",
        "dt",
        "em",
        "embed",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "head",
        "hr",
        "i",
        "img",
        "li",
        "listing",
        "menu",
        "meta",
        "nobr",
        "ol",
        "p",
        "pre",
        "ruby",
        "s",
        "small",
        "span",
        "strike",
        "strong",
        "sub",
        "sup",
        "table",
        "tt",
        "u",
        "ul",
        "var",
    ];
    HTML_BREAKOUT.contains(&name)
        || (name == "font"
            && attrs.iter().any(|attr| {
                ["color", "face", "size"]
                    .iter()
                    .any(|name| attr.name.eq_ignore_ascii_case(name))
            }))
}

fn after_comment(comment: &str) -> &str {
    if let Some(rest) = comment
        .strip_prefix('>')
        .or_else(|| comment.strip_prefix("->"))
    {
        return rest;
    }
    match (comment.find("-->"), comment.find("--!>")) {
        (end, Some(bang)) if end.is_none_or(|end| bang < end) => &comment[bang + 4..],
        (Some(end), _) => &comment[end + 3..],
        _ => "",
    }
}

fn raw_end<'a>(text: &'a str, name: &str) -> &'a str {
    text.match_indices("</")
        .find_map(|(offset, _)| {
            let tail = &text[offset + 2..];
            let candidate = tail.get(..name.len())?;
            let next = tail[name.len()..].chars().next()?;
            (candidate.eq_ignore_ascii_case(name) && tag_delimiter(next)).then(|| &text[offset..])
        })
        .unwrap_or("")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptData {
    Data,
    Escaped,
    DoubleEscaped,
}

fn script_end(text: &str) -> &str {
    let mut state = ScriptData::Data;
    let mut cursor = 0;
    let mut dashes = 0;
    let bytes = text.as_bytes();
    while let Some(&byte) = bytes.get(cursor) {
        if byte == b'<' {
            let tail = &bytes[cursor..];
            if state == ScriptData::Data && tail.starts_with(b"<!--") {
                state = ScriptData::Escaped;
                dashes = 2;
                cursor += b"<!--".len();
                continue;
            }
            if let Some(width) = script_tag_width(tail, b"</script") {
                if state != ScriptData::DoubleEscaped {
                    return &text[cursor..];
                }
                // A double-escaped end tag changes state without emitting a tag.
                state = ScriptData::Escaped;
                dashes = 0;
                cursor += width;
                continue;
            }
            if state == ScriptData::Escaped {
                if let Some(width) = script_tag_width(tail, b"<script") {
                    state = ScriptData::DoubleEscaped;
                    dashes = 0;
                    cursor += width;
                    continue;
                }
            }
        }
        if byte == b'>' && dashes == 2 {
            state = ScriptData::Data;
        }
        dashes = if byte == b'-' { (dashes + 1).min(2) } else { 0 };
        cursor += 1;
    }
    ""
}

fn script_tag_width(text: &[u8], prefix: &[u8]) -> Option<usize> {
    let width = prefix.len();
    let next = *text.get(width)?;
    (text[..width].eq_ignore_ascii_case(prefix) && tag_delimiter(char::from(next)))
        .then_some(width + 1)
}

fn tag_attributes(mut text: &str, doc_len: usize) -> Option<(&str, Vec<Attribute<'_>>, bool)> {
    let mut attrs = Vec::new();
    let mut names = BTreeSet::new();
    loop {
        text = text.trim_start_matches(html_space);
        if let Some(rest) = text.strip_prefix('>') {
            return Some((rest, attrs, false));
        }
        if let Some(rest) = text.strip_prefix("/>") {
            return Some((rest, attrs, true));
        }
        if let Some(rest) = text.strip_prefix('/') {
            text = rest;
            continue;
        }
        let name_start = doc_len - text.len();
        let name_end = text
            .find(|c| html_space(c) || matches!(c, '/' | '>' | '='))
            .unwrap_or(text.len());
        let (name, rest) = text.split_at(name_end);
        let rest = rest.trim_start_matches(html_space);
        let first = names.insert(name.to_ascii_lowercase());
        let (value, rest, quoted) = if let Some(value) = rest.strip_prefix('=') {
            let value = value.trim_start_matches(html_space);
            match value.as_bytes().first()? {
                b'\'' | b'"' => {
                    let (value, rest) = value[1..].split_once(char::from(value.as_bytes()[0]))?;
                    (value, rest, true)
                }
                _ => {
                    let end = value
                        .find(|c| html_space(c) || c == '>')
                        .unwrap_or(value.len());
                    let (value, rest) = value.split_at(end);
                    (value, rest, false)
                }
            }
        } else {
            if name.is_empty() {
                return None;
            }
            ("", rest, false)
        };
        if first && !name.is_empty() {
            attrs.push(Attribute {
                name,
                value,
                name_start,
                value_start: doc_len - rest.len() - value.len() - usize::from(quoted),
                quoted,
            });
        }
        text = rest;
    }
}

fn tag_delimiter(c: char) -> bool {
    html_space(c) || matches!(c, '/' | '>')
}

fn html_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0c')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_encoding_compares_decoded_mime_types() {
        for encoding in [
            "text&#47;html",
            "text&#x2F;html",
            "text&#47html",
            "&#84;EXT&sol;HTML",
            "application/xhtml&#43;xml",
            "application/xhtml&plus;xml",
        ] {
            assert!(is_html_encoding(encoding), "{encoding}");
        }
        for encoding in [
            "text&#xno;html",
            "text&#0;html",
            "text&#999999999999;html",
            "text&amp;#47;html",
            "text/html;charset=utf-8",
        ] {
            assert!(!is_html_encoding(encoding), "{encoding}");
        }
    }
}
