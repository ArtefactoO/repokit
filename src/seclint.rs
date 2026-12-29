use crate::archlint::{build_globset, ArchViolation};
use crate::config::{default_true, CodemapConfig};
use crate::gitdiff::Changes;
use crate::sources::{self, arguments, closing, extension, Source};
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::Path;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_true")]
    pub forbid_secrets: bool,
    #[serde(default = "default_true")]
    pub forbid_insecure_tls: bool,
    #[serde(default = "default_true")]
    pub forbid_default_http_client: bool,
    #[serde(default = "default_true")]
    pub forbid_unsafe_dom: bool,
    #[serde(default = "default_true")]
    pub forbid_unsafe_python: bool,
    #[serde(default = "default_true")]
    pub forbid_sql_concat: bool,
    #[serde(default)]
    pub forbid_sql_without_ctx: bool,
    #[serde(default)]
    pub forbid_hardcoded_dsn: bool,
    #[serde(default)]
    pub forbid_hardcoded_hosts: bool,
    #[serde(default)]
    pub forbid_hardcoded_urls: bool,
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub allow_files: Vec<String>,
    #[serde(default)]
    pub only_changed: bool,
}

fn secret_pattern() -> &'static Regex {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?:gh[psruo]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{16,}|AKIA[0-9A-Z]{16}|sk-(?:(?:proj|ant|svcacct)-)?[A-Za-z0-9_-]{20,}|xox[baprs]-[A-Za-z0-9-]{10,})|-----BEGIN (?:(?:RSA|EC|DSA|OPENSSH|ENCRYPTED) PRIVATE KEY|PGP PRIVATE KEY BLOCK|PRIVATE KEY)-----").unwrap()
    });
    &PATTERN
}

fn has_secret_left_boundary(text: &str, start: usize) -> bool {
    if start == 0 {
        return true;
    }
    let bytes = text.as_bytes();
    let prev = bytes[start - 1];
    if !(prev.is_ascii_alphanumeric() || prev == b'_') {
        return true;
    }
    // Allow string-literal escape delimiters such as `\n`, `\r`, `\t` immediately before a token.
    if matches!(prev, b'n' | b'r' | b't') && start >= 2 {
        let mut backslashes = 0usize;
        let mut idx = start - 1;
        while idx > 0 && bytes[idx - 1] == b'\\' {
            backslashes += 1;
            idx -= 1;
        }
        return backslashes % 2 == 1;
    }
    false
}

fn token_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for token in secret_pattern().find_iter(text) {
        if ranges.last().is_some_and(|range| token.start() < range.end) {
            continue;
        }
        let is_pem = token.as_str().starts_with("-----BEGIN ");
        if !is_pem && !has_secret_left_boundary(text, token.start()) {
            continue;
        }
        let end = match token
            .as_str()
            .strip_prefix("-----BEGIN ")
            .and_then(|label| label.strip_suffix("-----"))
        {
            Some(label) => {
                let footer = format!("-----END {label}-----");
                text[token.end()..]
                    .find(&footer)
                    .map_or(text.len(), |offset| token.end() + offset + footer.len())
            }
            None => token.end(),
        };
        ranges.push(token.start()..end);
    }
    ranges
}

pub fn secret_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = token_ranges(text);
    for (_, target) in addresses(text) {
        let start = target.start();
        let masked = mask_url_placeholders(target.as_str());
        let authority = authority(&masked);
        if let Some(at) = authority.rfind('@').filter(|&at| at > 0) {
            ranges.push(start..start + at);
        }
        let suffix = &masked[authority.len()..];
        if let Some(delimiter) = suffix.find(['?', '#']) {
            let from = start + authority.len() + delimiter + 1;
            if from < target.end() {
                ranges.push(from..target.end());
            }
        }
    }
    merge_ranges(ranges)
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(previous) = merged
            .last_mut()
            .filter(|previous| range.start < previous.end)
        {
            previous.end = previous.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

pub fn redact_tokens(text: &str) -> std::borrow::Cow<'_, str> {
    let ranges = token_ranges(text);
    if ranges.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(redact_slice(text, 0, &ranges))
}

pub fn redact(text: &str) -> std::borrow::Cow<'_, str> {
    let ranges = secret_ranges(text);
    if ranges.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(redact_slice(text, 0, &ranges))
}

pub fn redact_slice(text: &str, offset: usize, ranges: &[Range<usize>]) -> String {
    let mut redacted = String::new();
    let mut cursor = 0;
    for range in &ranges[ranges.partition_point(|range| range.end <= offset)..] {
        if range.start >= offset + text.len() {
            break;
        }
        let start = range.start.saturating_sub(offset);
        let end = (range.end - offset).min(text.len());
        redacted.push_str(&text[cursor..start]);
        redacted.push_str("[REDACTED_SECRET]");
        cursor = end;
    }
    redacted.push_str(&text[cursor..]);
    redacted
}

struct Rule {
    name: &'static str,
    reason: &'static str,
    matcher: Regex,
    scope: Scope,
}

enum Scope {
    Code,
    Argument(Regex),
    GoSql(Regex),
    GoSqlWithoutContext,
    PythonSql(Regex),
    JsTls,
    YamlLoader(Regex),
}

struct Finding {
    position: usize,
    expression: Range<usize>,
}

impl Rule {
    fn hits(
        &self,
        text: &str,
        source: &Source,
        package_consts: Option<&BTreeSet<String>>,
    ) -> Vec<Finding> {
        if matches!(self.scope, Scope::JsTls) {
            return sources::descendants(source.tree.root_node())
                .filter_map(|node| {
                    if node.kind() != "pair" {
                        return None;
                    }
                    let key = node.child_by_field_name("key")?;
                    let value = node.child_by_field_name("value")?;
                    let name = text[key.byte_range()].trim_matches(['\'', '"']);
                    (name == "rejectUnauthorized" && value.kind() == "false").then(|| Finding {
                        position: key.start_byte(),
                        expression: sources::enclosing_call(source, node.byte_range())
                            .map_or_else(|| node.byte_range(), |call| call.byte_range()),
                    })
                })
                .collect();
        }
        let search = &source.code;
        self.matcher
            .find_iter(search)
            .filter_map(|hit| {
                let call = sources::enclosing_call(source, hit.range());
                let location = match &self.scope {
                    Scope::Code => Some(hit.range()),
                    Scope::JsTls => unreachable!(),
                    Scope::Argument(matcher) => {
                        let opening = hit.end() - 1;
                        let end = closing(search, opening)?;
                        arguments(search, opening, end)
                            .into_iter()
                            .find(|arg| matcher.is_match(&search[arg.clone()]))
                    }
                    Scope::GoSql(formatted) => {
                        let call = call?;
                        let args = sources::children(call.child_by_field_name("arguments")?);
                        let first = *args.first()?;
                        let context = hit.as_str().contains("Context")
                            || go_context(call, first, &source.uncommented);
                        let query = sources::unparenthesized(*args.get(usize::from(context))?);
                        let range = query.byte_range();
                        (formatted.is_match(&search[range.clone()])
                            || concatenated_sql(query, text, package_consts, true))
                        .then_some(range)
                    }
                    Scope::GoSqlWithoutContext => {
                        let call = call?;
                        let args = call.child_by_field_name("arguments")?;
                        let query = *sources::children(args).first()?;
                        let receiver = call
                            .child_by_field_name("function")?
                            .child_by_field_name("operand")?;
                        let code = &source.uncommented;
                        let sql_receiver = crate::gobindings::binding_type(
                            call,
                            &code[receiver.byte_range()],
                            code,
                        )
                        .flatten()
                        .is_some_and(|ty| {
                            matches!(ty, "sql.DB" | "sql.Tx" | "sql.Stmt" | "sql.Conn")
                        });
                        let sql_argument =
                            sources::descendants(query).any(|node| sql_literal(node, text, "go"));
                        (sql_receiver || sql_argument && !go_context(call, query, code))
                            .then(|| query.byte_range())
                    }
                    Scope::PythonSql(sql) => {
                        let call = call?;
                        let args = call.child_by_field_name("arguments")?;
                        let query = sources::children(args).first().copied()?;
                        let range = query.byte_range();
                        let interpolation = query.kind() == "string"
                            && sql.is_match(&text[range.clone()])
                            && sources::children(query)
                                .iter()
                                .any(|child| child.kind() == "interpolation");
                        let format = query.kind() == "call"
                            && query
                                .child_by_field_name("function")
                                .filter(|func| func.kind() == "attribute")
                                .is_some_and(|func| {
                                    func.child_by_field_name("attribute")
                                        .is_some_and(|name| &text[name.byte_range()] == "format")
                                        && func
                                            .child_by_field_name("object")
                                            .is_some_and(|obj| sql_literal(obj, text, "py"))
                                });
                        (interpolation || format || concatenated_sql(query, text, None, false))
                            .then_some(range)
                    }
                    Scope::YamlLoader(allowed) => {
                        let opening = hit.end() - 1;
                        let end = closing(search, opening)?;
                        let safe = arguments(search, opening, end).into_iter().enumerate().any(
                            |(index, arg)| {
                                let arg = search[arg].trim();
                                let loader = arg
                                    .split_once('=')
                                    .filter(|(name, _)| name.trim() == "Loader")
                                    .map(|(_, value)| value.trim());
                                loader
                                    .or_else(|| (index == 1).then_some(arg))
                                    .is_some_and(|loader| allowed.is_match(loader))
                            },
                        );
                        (!safe).then(|| hit.range())
                    }
                }?;
                // Anchor diagnostics at the argument, but honor suppression on the outer call.
                let position = location.start + search[location.clone()].len()
                    - search[location.clone()].trim_start().len();
                let expression = call.map_or(location, |node| node.byte_range());
                Some(Finding {
                    position,
                    expression,
                })
            })
            .collect()
    }
}

fn sql_literal(node: tree_sitter::Node<'_>, text: &str, lang: &str) -> bool {
    static SQL: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(?:SELECT|INSERT|UPDATE|DELETE|WITH)\b").unwrap()
    });
    let node = sources::unparenthesized(node);
    let literal = match lang {
        "go" => matches!(
            node.kind(),
            "interpreted_string_literal" | "raw_string_literal"
        ),
        _ => node.kind() == "string",
    };
    literal && SQL.is_match(text[node.byte_range()].trim_start_matches(['\'', '"', '`']))
}

fn concatenated_sql(
    node: tree_sitter::Node<'_>,
    text: &str,
    package_consts: Option<&BTreeSet<String>>,
    go: bool,
) -> bool {
    let kind = if go {
        "binary_expression"
    } else {
        "binary_operator"
    };
    let mut pending = vec![node];
    let mut sql = false;
    let mut dynamic = false;
    while let Some(node) = pending.pop() {
        let node = sources::unparenthesized(node);
        let mut cursor = node.walk();
        let concat = node.kind() == kind
            && node
                .children(&mut cursor)
                .any(|child| child.kind() == "+" || !go && child.kind() == "%");
        if concat {
            pending.extend(sources::children(node));
        } else {
            sql |= sql_literal(node, text, if go { "go" } else { "py" });
            let literal = matches!(
                node.kind(),
                "interpreted_string_literal"
                    | "raw_string_literal"
                    | "string"
                    | "int_literal"
                    | "rune_literal"
            );
            let constant = go && node.kind() == "identifier" && {
                let name = &text[node.byte_range()];
                crate::gobindings::binding_is_const(node, name, text).unwrap_or_else(|| {
                    package_consts.is_some_and(|constants| constants.contains(name))
                })
            };
            dynamic |= !(literal || constant);
        }
    }
    sql && dynamic
}

fn go_context(call: tree_sitter::Node<'_>, argument: tree_sitter::Node<'_>, text: &str) -> bool {
    static TYPE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^context\s*\.\s*Context$").unwrap());
    static FALLBACK: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^(?:(?:\w+\s*\.\s*)*(?:ctx|context|\w+Ctx|\w+Context)$|context\s*\.\s*\w+\s*\(|.*\.\s*Context\s*\()").unwrap()
    });
    let argument = sources::unparenthesized(argument);
    let name = &text[argument.byte_range()];
    if argument.kind() == "identifier" {
        if let Some(binding) = crate::gobindings::binding_type(call, name, text) {
            if let Some(ty) = binding {
                return TYPE.is_match(ty);
            }
            return FALLBACK.is_match(name);
        }
    }
    FALLBACK.is_match(name)
}

fn rules(cfg: &Config, lang: &str) -> Vec<Rule> {
    use Scope::{Argument, Code, GoSql, JsTls, PythonSql, YamlLoader};
    let mut rules = Vec::new();
    let mut add = |name, reason, pattern, scope| {
        rules.push(Rule {
            name,
            reason,
            matcher: Regex::new(pattern).unwrap(),
            scope,
        })
    };
    if cfg.forbid_insecure_tls {
        let pattern = match lang {
            "go" => Some(r"\bInsecureSkipVerify\s*:\s*true\b"),
            "rs" => Some(r"\bdanger_accept_invalid_(?:certs|hostnames)\s*\(\s*true\s*\)"),
            _ => None,
        };
        if let Some(pattern) = pattern {
            add(
                "insecure-tls",
                "keep TLS certificate verification enabled",
                pattern,
                Code,
            );
        }
        if lang == "js" {
            add(
                "insecure-tls",
                "keep TLS certificate verification enabled",
                "",
                JsTls,
            );
        }
        if lang == "py" {
            add(
                "insecure-tls",
                "keep TLS certificate verification enabled",
                r"\b(?:requests|httpx)(?:\s*\.\s*(?:Session|Client|AsyncClient)\s*\(\s*\))?(?:\s*\.\s*\w+)+\s*\(",
                Argument(Regex::new(r"^\s*verify\s*=\s*False\s*$").unwrap()),
            );
        }
    }
    if cfg.forbid_default_http_client && lang == "go" {
        add(
            "default-http-client",
            "use an HTTP client with an explicit timeout",
            r"\bhttp\s*\.\s*(?:DefaultClient\b|(?:Get|Post|PostForm|Head)\s*\()",
            Code,
        );
    }
    if cfg.forbid_unsafe_dom && lang == "js" {
        add(
            "unsafe-dom",
            "use safe DOM APIs and avoid executing strings",
            r"\bdangerouslySetInnerHTML\b|\.\s*innerHTML\s*=[^=>]|\beval\s*\(|\bnew\s+Function\s*\(",
            Code,
        );
    }
    if cfg.forbid_unsafe_python && lang == "py" {
        add(
            "unsafe-python",
            "avoid shell interpretation and unsafe deserialization",
            r"\bshell\s*=\s*True\b|\bpickle\s*\.\s*loads?\s*\(",
            Code,
        );
        add(
            "unsafe-python",
            "use safe_load or an explicit safe loader",
            r"\byaml\s*\.\s*load\s*\(",
            YamlLoader(Regex::new(r"^(?:yaml\s*\.\s*)?(?:SafeLoader|CSafeLoader)$").unwrap()),
        );
    }
    if cfg.forbid_sql_without_ctx && lang == "go" {
        add(
            "sql-without-ctx",
            "use a context-aware SQL method",
            r"\.\s*(?:Exec|Query|QueryRow|Prepare)\s*\(",
            Scope::GoSqlWithoutContext,
        );
    }
    if cfg.forbid_sql_concat {
        match lang {
            "go" => add(
                "sql-concat",
                "use parameterized queries",
                r"\.\s*(?:Exec|Query|QueryRow)(?:Context)?\s*\(",
                GoSql(Regex::new(r"^\s*fmt\s*\.\s*Sprintf\s*\(").unwrap()),
            ),
            "py" => add(
                "sql-concat",
                "use parameterized queries",
                r"\.\s*execute\s*\(",
                PythonSql(
                    Regex::new(
                        r#"(?i)^(?:fr?|rf)(?:'{1,3}|"{1,3})\s*(?:SELECT|INSERT|UPDATE|DELETE|WITH)\b"#,
                    )
                    .unwrap(),
                ),
            ),
            _ => {}
        }
    }
    rules
}

const NAMESPACE_HOSTS: &[&str] = &[
    "www.w3.org",
    "w3.org",
    "json-schema.org",
    "schemas.xmlsoap.org",
];

fn mask_url_placeholders(url: &str) -> std::borrow::Cow<'_, str> {
    static PLACEHOLDER: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\$?\{[^{}\r\n]*\}").unwrap());
    PLACEHOLDER.replace_all(url, |parts: &regex::Captures<'_>| {
        "~".repeat(parts[0].len())
    })
}

fn addresses(text: &str) -> impl Iterator<Item = (regex::Match<'_>, regex::Match<'_>)> {
    static URL: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)([a-z][a-z0-9+.-]*)://((?:\$?\{[^{}\r\n]*\}|[^\s"'`<>])+)"#).unwrap()
    });
    URL.captures_iter(text).filter_map(|capture| {
        let scheme = capture.get(1)?;
        has_secret_left_boundary(text, scheme.start()).then(|| (scheme, capture.get(2).unwrap()))
    })
}

fn authority(target: &str) -> &str {
    target.split(['/', '?', '#']).next().unwrap_or("")
}

fn url_host(host_port: &str) -> Option<&str> {
    let (host, port) = if let Some(ipv6) = host_port.strip_prefix('[') {
        let (address, suffix) = ipv6.split_once(']')?;
        address.parse::<std::net::Ipv6Addr>().ok()?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':')?)
        };
        (&host_port[..address.len() + 2], port)
    } else {
        let (host, port) = host_port
            .split_once(':')
            .map_or((host_port, None), |(host, port)| (host, Some(port)));
        let host = host.trim_end_matches('.');
        if host.is_empty()
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
        {
            return None;
        }
        (host, port)
    };
    (port.is_none_or(is_valid_or_dynamic_port)).then_some(host)
}

fn is_valid_or_dynamic_port(port: &str) -> bool {
    port.parse::<u16>().is_ok()
        || (!port.is_empty() && port.bytes().all(|byte| byte == b'~'))
        || port.starts_with('%')
}

fn is_local_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address == std::net::Ipv4Addr::LOCALHOST || address.is_private())
}

fn literal_infrastructure(text: &str, cfg: &Config) -> Vec<(&'static str, usize, String)> {
    static TOKEN: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"[a-zA-Z0-9_.-]+").unwrap());
    let allowed = |host: &str| {
        cfg.allow_hosts.iter().any(|entry| {
            entry
                .trim_end_matches('.')
                .eq_ignore_ascii_case(host.trim_end_matches('.'))
        })
    };
    let mut findings = Vec::new();
    let mut urls = Vec::new();
    for (scheme, address) in addresses(text) {
        urls.push(scheme.start()..address.end());
        let kind = scheme.as_str().to_ascii_lowercase();
        let http = matches!(kind.as_str(), "http" | "https");
        let dsn = matches!(
            kind.as_str(),
            "postgres"
                | "postgresql"
                | "mysql"
                | "redis"
                | "rediss"
                | "mongodb"
                | "mongodb+srv"
                | "amqp"
                | "amqps"
        );
        let target = address.as_str().trim_end_matches([')', ',', ';', '}']);
        let host_ports = authority(target).rsplit('@').next().unwrap_or("");
        let mut hosts = BTreeSet::new();
        if dsn {
            hosts.extend(host_ports.split(',').filter_map(url_host));
        } else {
            hosts.extend(url_host(host_ports));
        }
        if cfg.forbid_hardcoded_dsn
            && dsn
            && (!hosts.is_empty() || target.starts_with('/') && authority_path_exists(target))
        {
            findings.push((
                "hardcoded-dsn",
                scheme.start(),
                format!("hardcoded {kind} DSN"),
            ));
        }
        for host in hosts.into_iter().filter(|host| !allowed(host)) {
            if cfg.forbid_hardcoded_urls
                && http
                && !NAMESPACE_HOSTS
                    .iter()
                    .any(|namespace| host.eq_ignore_ascii_case(namespace))
            {
                findings.push((
                    "hardcoded-url",
                    scheme.start(),
                    format!(
                        "hardcoded URL origin {kind}://{}",
                        host.to_ascii_lowercase()
                    ),
                ));
            }
            if cfg.forbid_hardcoded_hosts && is_local_host(host) {
                findings.push((
                    "hardcoded-host",
                    scheme.start(),
                    format!("hardcoded host {}", host.to_ascii_lowercase()),
                ));
            }
        }
    }
    if cfg.forbid_hardcoded_hosts {
        for token in TOKEN.find_iter(text) {
            let host = token.as_str().trim_end_matches('.');
            let next = urls.partition_point(|url| url.end <= token.start());
            if urls.get(next).is_some_and(|url| url.start < token.end())
                || text[..token.start()]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric)
                || text[token.end()..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric)
                || !is_local_host(host)
                || allowed(host)
            {
                continue;
            }
            findings.push((
                "hardcoded-host",
                token.start(),
                format!("hardcoded host {}", host.to_ascii_lowercase()),
            ));
        }
    }
    findings
}

fn authority_path_exists(target: &str) -> bool {
    target
        .split(['?', '#'])
        .next()
        .is_some_and(|path| !path.trim_matches('/').is_empty())
}

fn in_ranges(position: usize, ranges: &[Range<usize>]) -> bool {
    ranges
        .get(ranges.partition_point(|range| range.end <= position))
        .is_some_and(|range| range.contains(&position))
}

fn rust_attributes(node: tree_sitter::Node<'_>) -> impl Iterator<Item = tree_sitter::Node<'_>> {
    std::iter::successors(node.prev_named_sibling(), |node| node.prev_named_sibling())
        .take_while(|node| {
            matches!(
                node.kind(),
                "attribute_item" | "line_comment" | "block_comment"
            )
        })
        .filter(|node| node.kind() == "attribute_item")
}

fn rust_test_attribute(node: tree_sitter::Node<'_>, code: &str) -> bool {
    let attribute: String = code[node.byte_range()]
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    matches!(
        attribute.as_str(),
        "#[test]" | "#[cfg(test)]" | "#![cfg(test)]"
    )
}

fn rust_test_module(root: &Path, file: &str) -> bool {
    // Look up the conventional external tests module without classifying a
    // production module solely by its filename.
    let path = Path::new(file);
    if path.file_name().and_then(|name| name.to_str()) != Some("tests.rs") {
        return false;
    }
    let Some(dir) = path.parent() else {
        return false;
    };
    let parents = [
        dir.join("lib.rs"),
        dir.join("main.rs"),
        dir.join("mod.rs"),
        dir.with_extension("rs"),
    ];
    let mut test_only = false;
    for parent in parents {
        let Ok(raw) = fs::read_to_string(root.join(&parent)) else {
            continue;
        };
        let Some(source) = Source::parse(&parent.to_string_lossy(), &raw) else {
            continue;
        };
        let code = &source.uncommented;
        for node in sources::children(source.tree.root_node()) {
            if node.kind() != "mod_item"
                || node.child_by_field_name("body").is_some()
                || !node
                    .child_by_field_name("name")
                    .is_some_and(|name| &code[name.byte_range()] == "tests")
            {
                continue;
            }
            let attributes: Vec<_> = rust_attributes(node).collect();
            if attributes.iter().any(|attr| {
                code[attr.byte_range()]
                    .trim_start_matches('#')
                    .trim_start_matches('[')
                    .trim_start()
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    == Some("path")
            }) {
                continue;
            }
            if !attributes
                .into_iter()
                .any(|attr| rust_test_attribute(attr, code))
            {
                return false;
            }
            test_only = true;
        }
    }
    test_only
}

fn rust_test_ranges(source: &Source) -> Vec<Range<usize>> {
    let root = source.tree.root_node();
    let code = &source.uncommented;
    let mut ranges = Vec::new();
    for attribute in sources::descendants(root) {
        let item = match attribute.kind() {
            "attribute_item" => std::iter::successors(attribute.next_named_sibling(), |node| {
                node.next_named_sibling()
            })
            .find(|node| {
                !matches!(
                    node.kind(),
                    "attribute_item" | "line_comment" | "block_comment"
                )
            }),
            "inner_attribute_item" => attribute.parent(),
            _ => continue,
        };
        if let Some(item) = item.filter(|_| rust_test_attribute(attribute, code)) {
            ranges.push(item.byte_range());
        }
    }
    merge_ranges(ranges)
}

fn infrastructure_violations(
    file: &str,
    text: &str,
    source: &Source,
    cfg: &Config,
    excluded: &[Range<usize>],
) -> Vec<ArchViolation> {
    if !cfg.forbid_hardcoded_dsn && !cfg.forbid_hardcoded_hosts && !cfg.forbid_hardcoded_urls {
        return Vec::new();
    }
    let mut violations = Vec::new();
    for node in sources::descendants(source.tree.root_node()).filter(|node| {
        matches!(
            node.kind(),
            "string"
                | "string_literal"
                | "interpreted_string_literal"
                | "raw_string_literal"
                | "template_string"
        )
    }) {
        let range = node.byte_range();
        if in_ranges(range.start, excluded) {
            continue;
        }
        let mut literal = std::borrow::Cow::Borrowed(&text[range.clone()]);
        for child in sources::children(node)
            .into_iter()
            .filter(|child| matches!(child.kind(), "interpolation" | "template_substitution"))
        {
            // Keep byte positions and URI separators from literal text only.
            let relative = child.start_byte() - range.start..child.end_byte() - range.start;
            literal
                .to_mut()
                .replace_range(relative.clone(), &"~".repeat(relative.len()));
        }
        for (rule, offset, detail) in literal_infrastructure(&literal, cfg) {
            let position = range.start + offset;
            if !source.escaped_at(text, position, range.clone(), &["sec-ok", "arch-ok"]) {
                violations.push(ArchViolation {
                    severity: crate::report::Severity::Error,
                    rule: rule.into(),
                    file: file.into(),
                    line: source.line(position),
                    detail,
                    reason: "read infrastructure addresses from configuration".into(),
                });
            }
        }
    }
    violations
}

fn secret_config(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    if matches!(
        name,
        "pnpm-lock.yaml"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "Cargo.lock"
            | "go.sum"
            | "yarn.lock"
            | "bun.lock"
            | "uv.lock"
            | "poetry.lock"
            | "deno.lock"
            | "composer.lock"
    ) {
        return false;
    }
    name.starts_with(".env")
        || name.starts_with("Dockerfile")
        || matches!(extension(name), "yaml" | "yml" | "json" | "toml" | "sh")
}

fn go_package<'a>(root: tree_sitter::Node<'_>, text: &'a str) -> Option<&'a str> {
    let package = sources::children(root)
        .into_iter()
        .find(|node| node.kind() == "package_clause")?;
    let name = *sources::children(package).first()?;
    Some(&text[name.byte_range()])
}

fn go_package_constants(root: &Path, files: &[&str]) -> BTreeMap<String, BTreeSet<String>> {
    let mut constants = BTreeMap::<_, BTreeSet<_>>::new();
    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .is_err()
    {
        return constants;
    }
    for file in files {
        let Ok(text) = fs::read_to_string(root.join(file)) else {
            continue;
        };
        let Some(tree) = parser.parse(&text, None) else {
            continue;
        };
        let Some(package) = go_package(tree.root_node(), &text) else {
            continue;
        };
        let names = constants.entry(package.to_owned()).or_default();
        for decl in sources::children(tree.root_node())
            .into_iter()
            .filter(|node| node.kind() == "const_declaration")
        {
            for spec in sources::children(decl)
                .into_iter()
                .filter(|node| node.kind() == "const_spec")
            {
                names.extend(
                    spec.children_by_field_name("name", &mut spec.walk())
                        .map(|name| text[name.byte_range()].to_owned()),
                );
            }
        }
    }
    constants
}

pub fn check(
    root: &Path,
    codemap: &CodemapConfig,
    cfg: &Config,
    changes: Option<&Changes>,
) -> Result<Vec<ArchViolation>, String> {
    let allowed = build_globset(&cfg.allow_files)?;
    let rule_sets = ["go", "js", "py", "rs"].map(|lang| rules(cfg, lang));
    let mut violations = Vec::new();
    let code = sources::files(root, &codemap.include_dirs);
    let mut go_files = BTreeMap::<_, Vec<_>>::new();
    if cfg.forbid_sql_concat {
        for file in code
            .iter()
            .filter(|file| extension(file) == "go" && !crate::impact::is_test_path(file))
        {
            go_files
                .entry(crate::deps::module_dir(file))
                .or_default()
                .push(file.as_str());
        }
    }
    let mut go_constants = BTreeMap::new();
    let mut files = code.clone();
    if cfg.forbid_secrets {
        files.extend(
            sources::files(root, &[".".into()])
                .into_iter()
                .filter(|file| secret_config(file)),
        );
    }
    for file in files {
        if allowed.is_match(&file) || changes.is_some_and(|changes| !changes.files.contains(&file))
        {
            continue;
        }
        let rules: &[_] = match extension(&file) {
            "go" => &rule_sets[0],
            "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs" => &rule_sets[1],
            "py" => &rule_sets[2],
            "rs" => &rule_sets[3],
            _ => &[],
        };
        let scan_code = code.contains(&file)
            && matches!(
                extension(&file),
                "go" | "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs" | "py" | "rs"
            )
            && !crate::impact::is_test_path(&file)
            && !codemap
                .exclude_patterns
                .iter()
                .any(|pattern| file.contains(pattern));
        let scan_secrets = cfg.forbid_secrets && (scan_code || secret_config(&file));
        let scan_infra =
            cfg.forbid_hardcoded_dsn || cfg.forbid_hardcoded_hosts || cfg.forbid_hardcoded_urls;
        if !scan_secrets && (!scan_code || rules.is_empty() && !scan_infra) {
            continue;
        }
        let bytes = fs::read(root.join(&file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let source = if scan_code {
            Source::parse(&file, text)
        } else {
            None
        };
        let excluded = if extension(&file) == "rs" && rust_test_module(root, &file) {
            std::iter::once(0..text.len()).collect()
        } else if extension(&file) == "rs" {
            source.as_ref().map_or_else(Vec::new, rust_test_ranges)
        } else {
            Vec::new()
        };
        if scan_secrets {
            let starts = sources::line_starts(text);
            for range in token_ranges(text) {
                if in_ranges(range.start, &excluded)
                    || source.as_ref().is_some_and(|source| {
                        source.escaped(text, range.clone(), &["sec-ok", "arch-ok"])
                    })
                {
                    continue;
                }
                violations.push(ArchViolation {
                    severity: crate::report::Severity::Error,
                    rule: "hardcoded-secret".into(),
                    file: file.clone(),
                    line: starts.partition_point(|start| *start <= range.start),
                    detail: "hardcoded secret detected".into(),
                    reason: "load credentials from a secret store".into(),
                });
            }
        }
        let Some(source) = source else { continue };
        violations.extend(infrastructure_violations(
            &file, text, &source, cfg, &excluded,
        ));
        let package_consts = if cfg.forbid_sql_concat && extension(&file) == "go" {
            let dir = crate::deps::module_dir(&file);
            let packages = go_constants
                .entry(dir.to_owned())
                .or_insert_with(|| go_package_constants(root, &go_files[dir]));
            go_package(source.tree.root_node(), text).and_then(|package| packages.get(package))
        } else {
            None
        };
        for rule in rules {
            for hit in rule.hits(text, &source, package_consts) {
                if in_ranges(hit.position, &excluded)
                    || source.escaped_at(text, hit.position, hit.expression, &["sec-ok", "arch-ok"])
                {
                    continue;
                }
                violations.push(ArchViolation {
                    severity: crate::report::Severity::Error,
                    rule: rule.name.into(),
                    file: file.clone(),
                    line: source.line(hit.position),
                    detail: format!("{} detected", rule.name.replace('-', " ")),
                    reason: rule.reason.into(),
                });
            }
        }
    }
    Ok(violations)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infrastructure_literals_validate_ip_ranges_schemes_and_host_allowlist() {
        let config: Config = toml::from_str(
            r#"
forbid_hardcoded_dsn = true
forbid_hardcoded_hosts = true
forbid_hardcoded_urls = true
allow_hosts = ["LOCALHOST", "172.20.1.1", "ALLOWED.EXAMPLE"]
"#,
        )
        .unwrap();
        for scheme in [
            "postgres",
            "postgresql",
            "mysql",
            "redis",
            "rediss",
            "mongodb",
            "mongodb+srv",
            "amqp",
            "amqps",
        ] {
            let findings =
                literal_infrastructure(&format!("{scheme}://user:marker@host.example/db"), &config);
            assert_eq!(
                findings,
                [("hardcoded-dsn", 0, format!("hardcoded {scheme} DSN"))]
            );
        }
        for host in [
            "127.0.0.1",
            "10.0.255.1",
            "192.168.10.1",
            "172.16.0.0",
            "172.31.255.255",
        ] {
            assert_eq!(
                literal_infrastructure(host, &config),
                [("hardcoded-host", 0, format!("hardcoded host {host}"))]
            );
        }
        for safe in [
            "postgres://",
            "postgres:///?sslmode=require",
            "127.0.0.2",
            "10.0.256.1",
            "v10.0.0.1",
            "private-10.0.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "172.20.1.1",
            "localhost",
            "https://allowed.example/path",
            "http://www.w3.org/2001/XMLSchema",
            "https://w3.org/ns",
            "http://json-schema.org/draft",
            "http://schemas.xmlsoap.org/wsdl",
            "custom-http://api.example/foo",
        ] {
            assert!(literal_infrastructure(safe, &config).is_empty(), "{safe}");
        }
        assert_eq!(
            literal_infrastructure("ftp://127.0.0.1/payload", &config),
            [("hardcoded-host", 0, "hardcoded host 127.0.0.1".into())]
        );
        let http = "https://user:private-marker@www.example.org:443/a?secret=query-marker#fragment";
        assert_eq!(
            literal_infrastructure(http, &config),
            [(
                "hardcoded-url",
                0,
                "hardcoded URL origin https://www.example.org".into()
            )]
        );
    }

    #[test]
    fn recognizes_secret_shapes_in_literals_without_emitting_values() {
        for token in [
            format!("ghp_{}", "z".repeat(20)),
            format!("gho_{}", "z".repeat(20)),
            format!("ghs_{}", "z".repeat(20)),
            format!("ghr_{}", "z".repeat(20)),
            format!("ghu_{}", "z".repeat(20)),
            format!("sk-proj-{}", "_z-".repeat(9)),
            format!("sk-svcacct-{}", "_z-".repeat(9)),
            format!("sk-ant-{}", "_z-".repeat(9)),
            format!("github_pat_{}", "_z".repeat(10)),
            format!("glpat-{}", "-z".repeat(8)),
            format!("AKIA{}", "0".repeat(16)),
            format!("-----BEGIN {}-----", "PRIVATE KEY"),
            format!("sk-{}", "z".repeat(20)),
            format!("xoxb-{}", "1z".repeat(5)),
        ] {
            let code = format!("package p\nconst sample = {token:?}\n");
            assert_eq!(secret_ranges(&code).len(), 1);
            assert!(!redact(&code).contains(&token));
        }
        let placeholders = "package p\nconst demo = \"glpat-example sk-replace AKIA0000\"";
        assert!(secret_ranges(placeholders).is_empty());
    }

    #[test]
    fn each_code_rule_ignores_comments_literals_and_safe_alternatives() {
        let config = toml::from_str("").unwrap();
        for (file, lang, code, expected) in [
            (
                "p.go",
                "go",
                r#"package p
func p() {
    a := tls.Config{InsecureSkipVerify: true}
    b := tls.Config{InsecureSkipVerify: false}
    // InsecureSkipVerify: true
    _ = http.DefaultClient
    _ = "http.DefaultClient"
    http.Get(url)
    /* http.Post(url) */
    ownClient.Get(url)
    db.QueryRow(fmt.Sprintf("SELECT * FROM %s", table))
    db.Exec("SELECT * FROM t WHERE id = $1", id)
    // db.Query(fmt.Sprintf("SELECT ...", table))
}
"#,
                vec![
                    "insecure-tls",
                    "default-http-client",
                    "default-http-client",
                    "sql-concat",
                ],
            ),
            (
                "p.ts",
                "js",
                r#"
const tls = { rejectUnauthorized: false };
const safe = { rejectUnauthorized: true };
const ignored = "rejectUnauthorized: false";
target.innerHTML = html;
target.innerHTML === html;
target.textContent = text;
const js = new Function(code);
const dangerous = `${eval(code)}`;
const boring = `new Function(code)`;
/* target.innerHTML = text; eval(code); */
"#,
                vec!["insecure-tls", "unsafe-dom", "unsafe-dom", "unsafe-dom"],
            ),
            (
                "p.py",
                "py",
                r#"
requests.get(url, verify=False)
httpx.get(url, verify=True)
other(verify=False)
# requests.get(url, verify=False)
call(cmd, shell=True)
call(cmd, shell=False)
pickle.load(data)
"pickle.loads(data)"
yaml.load(data, Loader=yaml.CSafeLoader)
yaml.load(data, yaml.SafeLoader)
yaml.load(data, Loader=other(SafeLoader))
yaml.safe_load(data)
db.execute(f"DELETE FROM {table}")
db.execute("DELETE FROM fixed WHERE id = %s", (key,))
# db.execute(f"DELETE FROM {table}")
"#,
                vec![
                    "insecure-tls",
                    "unsafe-python",
                    "unsafe-python",
                    "unsafe-python",
                    "sql-concat",
                ],
            ),
            (
                "p.rs",
                "rs",
                r#"fn p() {
    client.danger_accept_invalid_certs(true);
    client.danger_accept_invalid_certs(false);
    let note = "danger_accept_invalid_certs(true)";
    // client.danger_accept_invalid_certs(true);
}"#,
                vec!["insecure-tls"],
            ),
        ] {
            let source = Source::parse(file, code).unwrap();
            let found: Vec<_> = rules(&config, lang)
                .into_iter()
                .flat_map(|rule| {
                    rule.hits(code, &source, None)
                        .iter()
                        .map(|_| rule.name)
                        .collect::<Vec<_>>()
                })
                .collect();
            assert_eq!(found, expected, "{file}");
        }
    }

    #[test]
    fn each_security_rule_can_be_disabled() {
        let config = toml::from_str(
            r#"
forbid_secrets = false
forbid_insecure_tls = false
forbid_default_http_client = false
forbid_unsafe_dom = false
forbid_unsafe_python = false
forbid_sql_concat = false
"#,
        )
        .unwrap();
        for lang in ["go", "js", "py", "rs"] {
            assert!(rules(&config, lang).is_empty());
        }
    }
}
