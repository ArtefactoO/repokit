use std::borrow::Cow;

pub(super) struct Literal<'a> {
    pub start: usize,
    pub value: Cow<'a, str>,
    offsets: Offsets,
}

enum Offsets {
    Direct,
    Fixed,
    Decoded(Vec<usize>),
}

impl<'a> Literal<'a> {
    pub fn raw(start: usize, value: &'a str) -> Self {
        Self {
            start,
            value: Cow::Borrowed(value),
            offsets: Offsets::Direct,
        }
    }

    pub fn json(start: usize, value: String) -> Self {
        Self {
            start,
            value: Cow::Owned(value),
            offsets: Offsets::Fixed,
        }
    }

    pub fn javascript(start: usize, raw: &'a str) -> Self {
        if !raw.contains('\\') {
            return Self::raw(start, raw);
        }
        let mut value = String::new();
        let mut offsets = Vec::new();
        let mut cursor = 0;
        while let Some(slash) = raw[cursor..].find('\\') {
            let slash = cursor + slash;
            value.push_str(&raw[cursor..slash]);
            offsets.extend(cursor..slash);
            let tail = &raw[slash + 1..];
            let Some((character, length)) = escape(tail) else {
                cursor = slash;
                break;
            };
            if let Some(character) = character {
                value.push(character);
                offsets.extend(std::iter::repeat_n(slash, character.len_utf8()));
            }
            cursor = slash + 1 + length;
        }
        value.push_str(&raw[cursor..]);
        offsets.extend(cursor..raw.len());
        Self {
            start,
            value: Cow::Owned(value),
            offsets: Offsets::Decoded(offsets),
        }
    }

    pub fn source_byte(&self, decoded: usize) -> usize {
        self.start
            + match &self.offsets {
                Offsets::Direct => decoded,
                // JSON cannot contain physical line breaks inside a string token.
                Offsets::Fixed => 0,
                Offsets::Decoded(offsets) => offsets[decoded],
            }
    }
}

fn escape(text: &str) -> Option<(Option<char>, usize)> {
    let first = text.chars().next()?;
    let tail = &text[first.len_utf8()..];
    let (value, len) = match first {
        'n' => ('\n', 1),
        'r' => ('\r', 1),
        't' => ('\t', 1),
        'b' => ('\u{8}', 1),
        'f' => ('\u{c}', 1),
        'v' => ('\u{b}', 1),
        '\n' | '\u{2028}' | '\u{2029}' => return Some((None, first.len_utf8())),
        '\r' => return Some((None, 1 + usize::from(tail.starts_with('\n')))),
        'x' => match hex(tail, 2) {
            Some(code) => (char::from_u32(code)?, 3),
            None => ('x', 1),
        },
        'u' => match unicode(tail) {
            Some((code, len)) => (
                char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER),
                len + 1,
            ),
            None => ('u', 1),
        },
        '0'..='7' => {
            let digits = text
                .bytes()
                .take(if first <= '3' { 3 } else { 2 })
                .take_while(|digit| matches!(digit, b'0'..=b'7'))
                .count();
            let code = u32::from_str_radix(&text[..digits], 8).ok()?;
            (char::from_u32(code)?, digits)
        }
        _ => (first, first.len_utf8()),
    };
    Some((Some(value), len))
}

fn hex(text: &str, len: usize) -> Option<u32> {
    let digits = text.get(..len)?;
    if !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

fn unicode(text: &str) -> Option<(u32, usize)> {
    if let Some((digits, _)) = text.strip_prefix('{').and_then(|code| code.split_once('}')) {
        return hex(digits, digits.len()).map(|code| (code, digits.len() + 2));
    }
    let code = hex(text, 4)?;
    if (0xd800..=0xdbff).contains(&code) {
        if let Some(low) = text[4..].strip_prefix(r"\u").and_then(|tail| hex(tail, 4)) {
            if (0xdc00..=0xdfff).contains(&low) {
                return Some((0x10000 + ((code - 0xd800) << 10) + low - 0xdc00, 10));
            }
        }
    }
    Some((code, 4))
}
