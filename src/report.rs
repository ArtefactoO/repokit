use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    #[default]
    Error,
    Warn,
}

pub fn warning_suffix(warnings: usize) -> String {
    if warnings == 0 {
        String::new()
    } else {
        format!("; {warnings} warning(s)")
    }
}

#[derive(Clone, Copy, Default, ValueEnum)]
pub enum Format {
    #[default]
    Text,
    Json,
    Github,
    Gitlab,
}

#[derive(Args, Default)]
pub struct Options {
    /// Diagnostic report format
    #[arg(long, value_enum, default_value = "text")]
    format: Format,
    /// Atomically write the report to this path and print a summary
    #[arg(long)]
    report_out: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReportIssue {
    pub source: &'static str,
    pub severity: Severity,
    pub rule: String,
    pub file: String,
    pub line: usize,
    pub detail: String,
    pub reason: String,
}

impl From<crate::archlint::ArchViolation> for ReportIssue {
    fn from(issue: crate::archlint::ArchViolation) -> Self {
        Self {
            source: "arch",
            severity: issue.severity,
            rule: issue.rule,
            file: issue.file,
            line: issue.line,
            detail: issue.detail,
            reason: issue.reason,
        }
    }
}

impl ReportIssue {
    fn message(&self) -> String {
        if self.reason.is_empty() {
            self.detail.clone()
        } else {
            format!("{} ({})", self.detail, self.reason)
        }
    }

    pub fn text(&self) -> String {
        match self.source {
            "doc" => format!("  [{}] {}: {}", self.rule, self.file, self.detail),
            "codemap" => format!("repokit: {}", self.detail),
            source => format!(
                "  {}[{}:{}] {}:{}: {}",
                if self.severity == Severity::Warn {
                    "[warn]"
                } else {
                    ""
                },
                source,
                self.rule,
                self.file,
                self.line,
                self.message()
            ),
        }
    }
}

impl Options {
    pub fn is_text(&self) -> bool {
        matches!(self.format, Format::Text)
    }

    pub fn legacy(&self) -> bool {
        self.is_text() && self.report_out.is_none()
    }

    pub fn emit(
        &self,
        root: &Path,
        command: &str,
        issues: &[ReportIssue],
        statuses: &[String],
    ) -> Result<(), String> {
        let prefix = if matches!(self.format, Format::Github | Format::Gitlab) {
            crate::gitdiff::git(root, &["rev-parse", "--show-prefix"])
                .ok()
                .map_or_else(String::new, |raw| {
                    String::from_utf8_lossy(&raw)
                        .trim_end_matches(['\r', '\n'])
                        .to_owned()
                })
        } else {
            String::new()
        };
        let issues: Vec<_> = issues
            .iter()
            .cloned()
            .map(|mut issue| {
                let path = Path::new(&issue.file);
                let path = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
                let path = crate::gitdiff::repo_path(&path);
                issue.file = if Path::new(path).is_absolute() {
                    path.to_owned()
                } else {
                    format!("{prefix}{path}")
                };
                for field in [
                    &mut issue.rule,
                    &mut issue.file,
                    &mut issue.detail,
                    &mut issue.reason,
                ] {
                    *field = crate::seclint::redact(field).into_owned();
                }
                issue
            })
            .collect();
        let warnings = warning_count(&issues);
        let errors = issues.len() - warnings;
        let counts = if warnings == 0 {
            format!("{errors} issue(s)")
        } else {
            format!("{errors} error(s){}", warning_suffix(warnings))
        };
        let report = render(self.format, &issues, statuses)?;
        if let Some(path) = &self.report_out {
            crate::atomicfile::write_report(path, report.as_bytes())
                .map_err(|e| format!("cannot write report {}: {e}", path.display()))?;
            let status = format!("{command}: {counts}; report written to {}", path.display());
            println!("{}", crate::seclint::redact(&status));
        } else {
            print!("{report}");
        }
        if errors == 0 {
            Ok(())
        } else {
            Err(format!("{command} found {counts}"))
        }
    }
}

pub fn warning_count(issues: &[ReportIssue]) -> usize {
    issues
        .iter()
        .filter(|issue| issue.severity == Severity::Warn)
        .count()
}

fn render(format: Format, issues: &[ReportIssue], statuses: &[String]) -> Result<String, String> {
    let mut output = String::new();
    match format {
        Format::Text => {
            for line in statuses
                .iter()
                .cloned()
                .chain(issues.iter().map(ReportIssue::text))
            {
                writeln!(output, "{}", crate::seclint::redact(&line)).unwrap();
            }
        }
        Format::Json => {
            let warnings = warning_count(issues);
            output = json(&serde_json::json!({
                "ok": issues.len() == warnings,
                "count": issues.len(),
                "warnings": warnings,
                "issues": issues
            }))?;
        }
        Format::Github => {
            for issue in issues {
                let title = format!("{}:{}", issue.source, issue.rule);
                writeln!(
                    output,
                    "::{} file={},line={},title={}::{}",
                    if issue.severity == Severity::Warn {
                        "warning"
                    } else {
                        "error"
                    },
                    escape(&issue.file, true),
                    issue.line.max(1),
                    escape(&title, true),
                    escape(&issue.message(), false)
                )
                .unwrap();
            }
        }
        Format::Gitlab => {
            let mut fingerprints = std::collections::BTreeMap::new();
            let entries: Vec<_> = issues.iter().map(|issue| {
                let name = format!("repokit/{}/{}", issue.source, issue.rule);
                let mut key = format!("{name}|{}|{}|{}", issue.file, issue.line, issue.detail);
                let count = fingerprints.entry(key.clone()).or_insert(0);
                if *count > 0 {
                    key.push_str(&format!("|{count}"));
                }
                *count += 1;
                serde_json::json!({
                    "description": format!("[{}:{}] {}", issue.source, issue.rule, issue.message()),
                    "check_name": name,
                    "fingerprint": fingerprint(&key),
                    "severity": if issue.severity == Severity::Warn { "minor" } else { "major" },
                    "location": { "path": issue.file, "lines": { "begin": issue.line.max(1) } }
                })
            }).collect();
            output = json(&entries)?;
        }
    }
    Ok(output)
}

fn json(value: &impl Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(value)
        .map(|report| report + "\n")
        .map_err(|err| err.to_string())
}

fn escape(value: &str, property: bool) -> String {
    let value = value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A");
    if property {
        value.replace(':', "%3A").replace(',', "%2C")
    } else {
        value
    }
}

fn fingerprint(value: &str) -> String {
    let hash = value.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_encodes_all_formats() {
        let issue = ReportIssue {
            source: "arch",
            severity: Severity::Error,
            rule: "rule:,\n".into(),
            file: "a%,:\r\nb.ts".into(),
            line: 0,
            detail: "detail%\r\n,:".into(),
            reason: "reason".into(),
        };
        let render = |format| super::render(format, std::slice::from_ref(&issue), &[]).unwrap();
        assert_eq!(render(Format::Github), "::error file=a%25%2C%3A%0D%0Ab.ts,line=1,title=arch%3Arule%3A%2C%0A::detail%25%0D%0A,: (reason)\n");
        assert!(render(Format::Text).contains("[arch:rule:,\n]"));
        let parse = |format| serde_json::from_str::<serde_json::Value>(&render(format)).unwrap();
        let json = parse(Format::Json);
        assert_eq!(json["ok"], false);
        assert_eq!(json["count"], 1);
        assert_eq!(json["warnings"], 0);
        assert_eq!(json["issues"][0]["severity"], "error");
        assert_eq!(json["issues"][0]["line"], 0);
        let gitlab = parse(Format::Gitlab);
        assert_eq!(gitlab[0]["location"]["path"], issue.file);
        assert_eq!(gitlab[0]["location"]["lines"]["begin"], 1);
        assert_eq!(gitlab[0]["check_name"], "repokit/arch/rule:,\n");
        assert_eq!(gitlab[0]["severity"], "major");
        assert_eq!(gitlab[0]["fingerprint"].as_str().unwrap().len(), 16);
        assert_eq!(gitlab, parse(Format::Gitlab));
        assert_eq!(fingerprint("hello"), "a430d84680aabd0b");
        assert_eq!(super::render(Format::Gitlab, &[], &[]).unwrap(), "[]\n");
    }
}
