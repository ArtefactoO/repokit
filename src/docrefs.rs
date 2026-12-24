use crate::config::CodemapConfig;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

static REFS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:docs/[a-zA-Z0-9_./-]+\.md\b|contracts/[a-zA-Z0-9_./-]+\.(?:ya?ml|json)\b|docs/(?P<doc>[0-9]{2,4})\b|ADR-(?P<adr>[0-9]{4})\b)").unwrap()
});
static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+)-").unwrap());
static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^()]*\)").unwrap());
static SECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*§\s*[0-9]+(?:\.[0-9]+)*").unwrap());

pub struct DocRefs<'a> {
    root: &'a Path,
    docs: BTreeSet<String>,
    adrs: BTreeMap<u32, String>,
}

impl<'a> DocRefs<'a> {
    pub fn new(root: &'a Path, cfg: &CodemapConfig) -> Self {
        let docs = numbered_files(root, "docs")
            .filter(|(number, _)| (2..=4).contains(&number.len()))
            .map(|(number, _)| number)
            .collect();
        let adrs = numbered_files(root, cfg.adrs_dir.as_deref().unwrap_or("docs/adr"))
            .filter_map(|(number, path)| Some((number.parse().ok()?, path)))
            .collect();
        Self { root, docs, adrs }
    }

    pub fn missing<'s>(
        &'s self,
        text: &'s str,
        check_adrs: bool,
    ) -> impl Iterator<Item = (regex::Match<'s>, bool)> + 's {
        REFS.captures_iter(text).filter_map(move |cap| {
            let found = cap.get(0)?;
            if let Some(num) = cap.name("doc") {
                if text[found.end()..].starts_with(['-', '/', '_']) {
                    return None;
                }
                return (!self.docs.contains(num.as_str())).then_some((found, false));
            }
            if let Some(num) = cap.name("adr") {
                let exists = num
                    .as_str()
                    .parse::<u32>()
                    .is_ok_and(|id| self.adrs.contains_key(&id));
                return (check_adrs && !exists).then_some((found, true));
            }
            (!self.root.join(found.as_str()).is_file()).then_some((found, false))
        })
    }

    pub fn referenced_adrs<'s>(&'s self, text: &'s str) -> impl Iterator<Item = &'s String> {
        REFS.captures_iter(text)
            .filter_map(|cap| self.adrs.get(&cap.name("adr")?.as_str().parse().ok()?))
    }

    pub fn summary_end(text: &str, limit: usize) -> usize {
        let end = text
            .char_indices()
            .nth(limit)
            .map_or(text.len(), |(offset, _)| offset);
        REFS.find_iter(text)
            .find(|reference| reference.start() < end && end < reference.end())
            .map_or(end, |reference| {
                text[..reference.start()].trim_end_matches([' ', '`']).len()
            })
    }

    pub fn strip_missing(&self, text: &str) -> String {
        let groups = GROUP.replace_all(text, |cap: &regex::Captures<'_>| {
            let group = &cap[0][1..cap[0].len() - 1];
            if self.missing(group, true).next().is_none() {
                return cap[0].to_owned();
            }
            let remaining: Vec<_> = group
                .split_inclusive([',', ';'])
                .filter_map(|part| {
                    let cleaned = self.strip_refs(part);
                    (!cleaned.trim_matches([',', ';', ' ', '\t']).is_empty()).then_some(cleaned)
                })
                .collect();
            let remaining = remaining.concat();
            let remaining = remaining.trim().trim_end_matches([',', ';']).trim_end();
            if remaining.is_empty() {
                String::new()
            } else {
                format!("({remaining})")
            }
        });
        let result = self.strip_refs(&groups);
        if result == text {
            return result;
        }
        let result = result.split_whitespace().collect::<Vec<_>>().join(" ");
        result
            .trim_matches([',', ';', ' '])
            .replace(" .", ".")
            .replace(" ,", ",")
    }

    fn strip_refs(&self, text: &str) -> String {
        let mut result = String::new();
        let mut end = 0;
        for (reference, _) in self.missing(text, true) {
            let before = &text[end..reference.start()];
            let suffix = SECTION
                .find(&text[reference.end()..])
                .map_or(0, |m| m.end());
            end = reference.end() + suffix;
            if let Some(before) = before
                .strip_suffix('\x60')
                .filter(|_| text[end..].starts_with('\x60'))
            {
                result.push_str(before);
                end += 1;
            } else {
                result.push_str(before);
            }
        }
        result.push_str(&text[end..]);
        result
    }
}

fn numbered_files<'a>(root: &Path, dir: &'a str) -> impl Iterator<Item = (String, String)> + 'a {
    std::fs::read_dir(root.join(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(move |entry| {
            if !entry.path().is_file() {
                return None;
            }
            let name = entry.file_name().into_string().ok()?;
            let number = PREFIX.captures(&name)?.get(1)?.as_str().to_owned();
            Some((number, format!("{dir}/{name}")))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn removes_stale_references_before_summary_truncation() {
        let root = std::env::temp_dir().join(format!("repokit-docrefs-{}", std::process::id()));
        fs::create_dir_all(root.join("docs/adr")).unwrap();
        fs::write(root.join("docs/05-live.md"), "").unwrap();
        fs::write(root.join("docs/adr/0086-live.md"), "").unwrap();
        let refs = DocRefs::new(&root, &CodemapConfig::default());
        let stale = "Package syncs routes (docs/04 §10, docs/05 §11, ADR-0003; ADR-0086).";
        assert_eq!(
            refs.strip_missing(stale),
            "Package syncs routes (docs/05 §11, ADR-0086)."
        );
        assert_eq!(
            refs.strip_missing("Package syncs routes (docs/04 §10, ADR-0123)."),
            "Package syncs routes."
        );
        let missing: Vec<_> = refs
            .missing("docs/17 §2 and docs/19-dead.md and docs/05.", true)
            .map(|(m, _)| m.as_str())
            .collect();
        assert_eq!(missing, ["docs/17", "docs/19-dead.md"]);
        fs::remove_dir_all(root).unwrap();
    }
}
