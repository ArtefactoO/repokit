use std::collections::BTreeSet;
use std::path::Path;

pub fn is_migration(path: &str, dir: &str) -> bool {
    let path = Path::new(path);
    path.starts_with(dir)
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
}

#[derive(Debug)]
pub struct Statement {
    pub tokens: Vec<String>,
    pub line: usize,
    end_line: usize,
    pub allowed: bool,
}

pub fn up_statements(src: &str) -> Vec<Statement> {
    let mut statements: Vec<Statement> = Vec::new();
    let mut tokens = Vec::new();
    let mut line = 1;
    let mut start_line = 1;
    let mut end_line = 1;
    let mut escape_lines = BTreeSet::new();
    let mut pos = 0;
    let bytes = src.as_bytes();
    while pos < bytes.len() {
        let start = pos;
        let token_line = line;
        let rest = &src[pos..];
        if rest.starts_with("--") {
            let end = rest.find('\n').unwrap_or(rest.len());
            let comment = rest[2..end].trim();
            if comment.eq_ignore_ascii_case("+goose Down") {
                break;
            }
            if comment.strip_prefix("sql-ok").is_some_and(|tail| {
                tail.is_empty() || tail.starts_with(|c: char| c.is_whitespace() || c == ':')
            }) {
                if !tokens.is_empty() && end_line == line {
                    escape_lines.insert(start_line);
                } else if let Some(last) =
                    statements.last_mut().filter(|last| last.end_line == line)
                {
                    last.allowed = true;
                } else {
                    escape_lines.insert(line);
                }
            }
            pos += end;
            continue;
        }
        if rest.starts_with("/*") {
            pos = block_comment_end(src, pos);
            line += src[start..pos].bytes().filter(|&b| b == b'\n').count();
            continue;
        }
        match bytes[pos] {
            b'\n' => {
                line += 1;
                pos += 1;
                continue;
            }
            b if b.is_ascii_whitespace() => {
                pos += 1;
                continue;
            }
            b';' => {
                if !tokens.is_empty() {
                    statements.push(Statement {
                        tokens: std::mem::take(&mut tokens),
                        line: start_line,
                        end_line: line,
                        allowed: escape_lines.remove(&start_line)
                            || escape_lines.remove(&start_line.saturating_sub(1)),
                    });
                }
                pos += 1;
                continue;
            }
            b'"' | b'\'' => {
                let escape =
                    bytes[pos] == b'\'' && pos > 0 && matches!(bytes[pos - 1], b'e' | b'E');
                pos = quoted_end(bytes, pos, escape);
            }
            b'$' => {
                let tag = rest[1..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count()
                    + 1;
                pos += if rest.as_bytes().get(tag) == Some(&b'$') {
                    let marker = &rest[..=tag];
                    let body = &rest[marker.len()..];
                    marker.len()
                        + body
                            .find(marker)
                            .map_or(body.len(), |end| end + marker.len())
                } else {
                    1
                };
            }
            b if is_word(b) => {
                pos += 1;
                while pos < bytes.len() && (is_word(bytes[pos]) || bytes[pos] == b'$') {
                    pos += 1;
                }
            }
            _ => pos += 1,
        }
        if tokens.is_empty() {
            start_line = token_line;
        }
        let raw = &src[start..pos];
        line += raw.bytes().filter(|&b| b == b'\n').count();
        end_line = line;
        tokens.push(if raw.starts_with(['"', '\'', '$']) {
            raw.to_owned()
        } else {
            raw.to_ascii_lowercase()
        });
    }
    if !tokens.is_empty() {
        statements.push(Statement {
            tokens,
            line: start_line,
            end_line,
            allowed: escape_lines.contains(&start_line)
                || escape_lines.contains(&start_line.saturating_sub(1)),
        });
    }
    statements
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

fn quoted_end(bytes: &[u8], mut pos: usize, escape: bool) -> usize {
    let quote = bytes[pos];
    pos += 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' if escape && pos + 1 < bytes.len() => pos += 2,
            b if b == quote && bytes.get(pos + 1) == Some(&quote) => pos += 2,
            b if b == quote => return pos + 1,
            _ => pos += 1,
        }
    }
    pos
}

fn block_comment_end(src: &str, mut pos: usize) -> usize {
    let bytes = src.as_bytes();
    pos += 2;
    let mut depth = 1;
    while pos + 1 < bytes.len() {
        match &bytes[pos..pos + 2] {
            b"/*" => {
                depth += 1;
                pos += 2;
            }
            b"*/" => {
                depth -= 1;
                pos += 2;
                if depth == 0 {
                    return pos;
                }
            }
            _ => pos += 1,
        }
    }
    bytes.len()
}

pub fn starts(tokens: &[String], words: &[&str]) -> bool {
    tokens.len() >= words.len() && tokens.iter().zip(words).all(|(token, word)| token == word)
}

pub fn skip<'a>(tokens: &'a [String], words: &[&str]) -> &'a [String] {
    if starts(tokens, words) {
        &tokens[words.len()..]
    } else {
        tokens
    }
}

pub fn identifier(tokens: &[String]) -> Option<(String, &[String])> {
    fn ident(token: &str) -> bool {
        token.starts_with('"')
            || token
                .as_bytes()
                .first()
                .is_some_and(|&byte| is_word(byte) && !byte.is_ascii_digit())
    }
    let first = tokens.first().filter(|s| ident(s))?;
    let mut parts = vec![first.as_str()];
    let mut rest = &tokens[1..];
    while rest.len() >= 2 && rest[0] == "." && ident(&rest[1]) {
        parts.push(rest[1].as_str());
        rest = &rest[2..];
    }
    let name = parts
        .into_iter()
        .map(|part| {
            let unquoted = part.trim_matches('"');
            if unquoted
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'$'))
            {
                unquoted
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(".");
    Some((name, rest))
}

pub fn table<'a>(tokens: &'a [String], command: &str) -> Option<(String, &'a [String])> {
    if !starts(tokens, &[command]) {
        return None;
    }
    let mut tail = &tokens[1..];
    if command == "create" {
        for modifier in ["global", "local", "temporary", "temp", "unlogged"] {
            tail = skip(tail, &[modifier]);
        }
    }
    if !starts(tail, &["table"]) {
        return None;
    }
    let tail = skip(
        skip(&tail[1..], &["if", "not", "exists"]),
        &["if", "exists"],
    );
    identifier(skip(tail, &["only"]))
}

pub fn top_level<'a>(tokens: &'a [String], separator: &str) -> Vec<&'a [String]> {
    let mut depth = 0usize;
    let mut parts = Vec::new();
    let mut start = 0;
    for (index, token) in tokens.iter().enumerate() {
        match token.as_str() {
            "(" | "[" => depth += 1,
            ")" | "]" => depth = depth.saturating_sub(1),
            sep if sep == separator && depth == 0 => {
                parts.push(&tokens[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&tokens[start..]);
    parts
}

pub fn column_action<'a>(tokens: &'a [String], action: &str) -> Option<(String, &'a [String])> {
    if !starts(tokens, &[action]) || starts(&tokens[1..], &["constraint"]) {
        return None;
    }
    let tail = skip(&tokens[1..], &["column"]);
    if tail.first().is_some_and(|token| {
        matches!(
            token.as_str(),
            "check"
                | "unique"
                | "primary"
                | "foreign"
                | "exclude"
                | "constraint"
                | "table"
                | "partition"
                | "identity"
                | "generated"
                | "inherit"
        )
    }) {
        return None;
    }
    identifier(skip(
        skip(tail, &["if", "not", "exists"]),
        &["if", "exists"],
    ))
}

pub fn column_definition(tokens: &[String]) -> Option<(String, &[String])> {
    if tokens.first().is_some_and(|token| {
        matches!(
            token.as_str(),
            "check" | "unique" | "primary" | "foreign" | "exclude" | "constraint" | "like"
        )
    }) {
        return None;
    }
    identifier(tokens)
}

pub fn has_top_level(tokens: &[String], words: &[&str]) -> bool {
    let mut depth = 0usize;
    for (i, token) in tokens.iter().enumerate() {
        match token.as_str() {
            "(" | "[" => depth += 1,
            ")" | "]" => depth = depth.saturating_sub(1),
            _ if depth == 0 && starts(&tokens[i..], words) => return true,
            _ => {}
        }
    }
    false
}
