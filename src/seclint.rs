use crate::archlint::{build_globset, ArchViolation};
use crate::config::{default_true, CodemapConfig};
use crate::gitdiff::Changes;
use crate::sources::{self, arguments, closing, extension, Source};
use regex::Regex;
use serde::Deserialize;
use std::fs;
use std::ops::Range;
use std::path::Path;

#[derive(Debug, Deserialize)]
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
    pub allow_files: Vec<String>,
    #[serde(default)]
    pub only_changed: bool,
}

struct Rule {
    name: &'static str,
    reason: &'static str,
    matcher: Regex,
    scope: Scope,
}

enum Scope {
    Raw,
    Code,
    Argument { matcher: Regex, unmasked: bool },
    YamlLoader(Regex),
}

impl Rule {
    fn hits(&self, text: &str, source: &Source) -> Vec<Range<usize>> {
        let search = if matches!(self.scope, Scope::Raw) {
            text
        } else {
            &source.code
        };
        self.matcher
            .find_iter(search)
            .filter_map(|hit| match &self.scope {
                Scope::Raw | Scope::Code => Some(hit.range()),
                Scope::Argument { matcher, unmasked } => {
                    let opening = hit.end() - 1;
                    let end = closing(search, opening)?;
                    let args = arguments(search, opening, end);
                    let input = if *unmasked {
                        &source.uncommented
                    } else {
                        search
                    };
                    args.into_iter().find_map(|arg| {
                        let found = matcher.find(&input[arg.clone()])?;
                        Some(arg.start + found.start()..arg.start + found.end())
                    })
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
            })
            .map(|mut hit| {
                // Anchor argument findings at the first non-whitespace byte.
                let search = if matches!(self.scope, Scope::Raw) {
                    text
                } else {
                    &source.uncommented
                };
                hit.start += search[hit.clone()].len() - search[hit.clone()].trim_start().len();
                hit
            })
            .collect()
    }
}

fn rules(cfg: &Config, lang: &str) -> Vec<Rule> {
    use Scope::{Argument, Code, Raw, YamlLoader};
    let mut rules = Vec::new();
    let mut add = |name, reason, pattern, scope| {
        rules.push(Rule {
            name,
            reason,
            matcher: Regex::new(pattern).unwrap(),
            scope,
        })
    };
    let args = |pattern, unmasked| Argument {
        matcher: Regex::new(pattern).unwrap(),
        unmasked,
    };
    if cfg.forbid_secrets {
        add(
            "hardcoded-secret",
            "load credentials from a secret store",
            r"\b(?:ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{16,}|AKIA[0-9A-Z]{16}|sk-[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{10,})|-----BEGIN (?:RSA |EC |DSA |OPENSSH )?PRIVATE KEY-----",
            Raw,
        );
    }
    if cfg.forbid_insecure_tls {
        let pattern = match lang {
            "go" => Some(r"\bInsecureSkipVerify\s*:\s*true\b"),
            "js" => Some(r"\brejectUnauthorized\s*:\s*false\b"),
            "rs" => Some(r"\bdanger_accept_invalid_certs\s*\(\s*true\s*\)"),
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
        if lang == "py" {
            add(
                "insecure-tls",
                "keep TLS certificate verification enabled",
                r"\b(?:requests|httpx)(?:\s*\.\s*\w+)+\s*\(",
                args(r"^\s*verify\s*=\s*False\s*$", false),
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
    if cfg.forbid_sql_concat {
        match lang {
            "go" => add(
                "sql-concat",
                "use parameterized queries",
                r"\.\s*(?:Exec|Query|QueryRow)(?:Context)?\s*\(",
                args(r"^\s*fmt\s*\.\s*Sprintf\s*\(", false),
            ),
            "py" => add(
                "sql-concat",
                "use parameterized queries",
                r"\.\s*execute\s*\(",
                args(
                    r#"(?i)^\s*f(?:'{1,3}|"{1,3})\s*(?:SELECT|INSERT|UPDATE|DELETE)\b"#,
                    true,
                ),
            ),
            _ => {}
        }
    }
    rules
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
    for file in sources::files(root, &codemap.include_dirs) {
        let rules = match extension(&file) {
            "go" => &rule_sets[0],
            "ts" | "tsx" | "mts" | "js" | "jsx" => &rule_sets[1],
            "py" => &rule_sets[2],
            "rs" => &rule_sets[3],
            _ => continue,
        };
        if rules.is_empty()
            || crate::testhygiene::is_test(&file)
            || allowed.is_match(&file)
            || crate::impact::is_test_path(&file)
            || codemap
                .exclude_patterns
                .iter()
                .any(|pattern| file.contains(pattern))
            || changes.is_some_and(|changes| !changes.files.contains(&file))
        {
            continue;
        }
        let text =
            fs::read_to_string(root.join(&file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        let Some(source) = Source::parse(&file, &text) else {
            continue;
        };
        for rule in rules {
            for hit in rule.hits(&text, &source) {
                if source.escaped(&text, hit.clone(), &["sec-ok", "arch-ok"]) {
                    continue;
                }
                violations.push(ArchViolation {
                    rule: rule.name.into(),
                    file: file.clone(),
                    line: source.line(hit.start),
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
    fn recognizes_secret_shapes_in_literals_without_emitting_values() {
        let config = toml::from_str("").unwrap();
        let credential_rule = rules(&config, "go")
            .into_iter()
            .find(|rule| rule.name == "hardcoded-secret")
            .unwrap();
        for token in [
            format!("ghp_{}", "z".repeat(20)),
            format!("gho_{}", "z".repeat(20)),
            format!("github_pat_{}", "_z".repeat(10)),
            format!("glpat-{}", "-z".repeat(8)),
            format!("AKIA{}", "0".repeat(16)),
            format!("-----BEGIN {}-----", "PRIVATE KEY"),
            format!("sk-{}", "z".repeat(20)),
            format!("xoxb-{}", "1z".repeat(5)),
        ] {
            let code = format!("package p\nconst sample = {token:?}\n");
            let source = Source::parse("src/main.go", &code).unwrap();
            assert_eq!(credential_rule.hits(&code, &source).len(), 1);
        }
        let placeholders = "package p\nconst demo = \"glpat-example sk-replace AKIA0000\"";
        let source = Source::parse("src/main.go", placeholders).unwrap();
        assert!(credential_rule.hits(placeholders, &source).is_empty());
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
                    rule.hits(code, &source)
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
