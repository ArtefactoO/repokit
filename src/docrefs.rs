use crate::config::CodemapConfig;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

static REFS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:docs/[a-zA-Z0-9_./-]+\.md\b|contracts/[a-zA-Z0-9_./-]+\.(?:ya?ml|json)\b|docs/(?P<doc>[0-9]{2,4})\b|ADR-(?P<adr>[0-9]{4})\b)").unwrap()
});
static URL_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhttps?://").unwrap());

fn url_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    URL_START
        .find_iter(text)
        .map(|start| {
            let mut parentheses = 0usize;
            let mut brackets = 0usize;
            let suffix = &text[start.end()..];
            let length = suffix
                .char_indices()
                .find_map(|(i, ch)| {
                    match ch {
                        '(' => parentheses += 1,
                        ')' if parentheses > 0 => parentheses -= 1,
                        '[' => brackets += 1,
                        ']' if brackets > 0 => brackets -= 1,
                        ')' | ']' | '<' | '>' | '\x60' | '\x22' | '\'' => return Some(i),
                        ch if ch.is_whitespace() => return Some(i),
                        _ => {}
                    }
                    None
                })
                .unwrap_or(suffix.len());
            start.start()..start.end() + length
        })
        .collect()
}

static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+)-").unwrap());
static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^()]*\)").unwrap());
static SECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s*§\s*[0-9]+(?:\.[0-9]+)*(?:(?:\s*[-–—]\s*§?\s*|\s*[,;]\s*§\s*)[0-9]+(?:\.[0-9]+)*)*",
    )
    .unwrap()
});
static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\[\]]+)\]\(([^()]+)\)").unwrap());
static ORPHANED_PUNCTUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[,;]\s*){2,}|[,;]\s*([.!?])").unwrap());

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
        self.missing_in(text, check_adrs, 0, url_ranges(text))
    }

    fn missing_in<'s>(
        &'s self,
        text: &'s str,
        check_adrs: bool,
        offset: usize,
        urls: impl AsRef<[std::ops::Range<usize>]> + 's,
    ) -> impl Iterator<Item = (regex::Match<'s>, bool)> + 's {
        REFS.captures_iter(text).filter_map(move |cap| {
            let found = cap.get(0)?;
            if urls
                .as_ref()
                .iter()
                .any(|url| url.contains(&(offset + found.start())))
            {
                return None;
            }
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
        let urls = url_ranges(text);
        REFS.captures_iter(text).filter_map(move |cap| {
            let adr = cap.name("adr")?;
            if urls.iter().any(|url| url.contains(&adr.start())) {
                return None;
            }
            self.adrs.get(&adr.as_str().parse().ok()?)
        })
    }

    pub fn summary_end(text: &str, limit: usize) -> usize {
        let end = text
            .char_indices()
            .nth(limit)
            .map_or(text.len(), |(offset, _)| offset);
        let end = REFS
            .find_iter(text)
            .find(|reference| reference.start() < end && end < reference.end())
            .map_or(end, |reference| {
                text[..reference.start()]
                    .trim_end_matches([' ', '\x60'])
                    .len()
            });
        let mut parentheses = Vec::new();
        let mut code = false;
        for (i, ch) in text[..end].char_indices() {
            match ch {
                '\x60' => code = !code,
                '(' if !code => parentheses.push(i),
                ')' if !code => {
                    parentheses.pop();
                }
                _ => {}
            }
        }
        let end = parentheses.first().copied().unwrap_or(end);
        text[..end].trim_end_matches([' ', ',', ';']).len()
    }

    pub fn strip_missing(&self, text: &str) -> String {
        let urls = url_ranges(text);
        let links = LINK.replace_all(text, |cap: &regex::Captures<'_>| {
            let target = cap.get(2).unwrap();
            if self
                .missing_in(target.as_str(), true, target.start(), &urls)
                .any(|(reference, _)| reference.start() == 0)
            {
                cap[1].to_owned()
            } else {
                cap[0].to_owned()
            }
        });
        // Link replacements can shift offsets. Recompute ranges on the whole
        // edited summary before passing any parenthetical substring to the linter.
        let urls = url_ranges(&links);
        let groups = GROUP.replace_all(&links, |cap: &regex::Captures<'_>| {
            let whole = cap.get(0).unwrap();
            let group = &whole.as_str()[1..whole.len() - 1];
            let cleaned = self.strip_refs(group, whole.start() + 1, &urls);
            if cleaned == group {
                return whole.as_str().to_owned();
            }
            let cleaned = clean_separators(&cleaned);
            if cleaned.is_empty() {
                String::new()
            } else {
                format!("({cleaned})")
            }
        });
        let result = self.strip_refs(&groups, 0, &url_ranges(&groups));
        if result == text {
            return result;
        }
        let result = result.split_whitespace().collect::<Vec<_>>().join(" ");
        clean_separators(&result)
    }

    fn strip_refs(&self, text: &str, offset: usize, urls: &[std::ops::Range<usize>]) -> String {
        let mut result = String::new();
        let mut end = 0;
        for (reference, _) in self.missing_in(text, true, offset, urls) {
            let mut start = reference.start();
            let after_ref = reference.end();
            let section_after = |pos| {
                SECTION
                    .find(&text[pos..])
                    .map_or(pos, |section| pos + section.end())
            };
            let mut after = section_after(after_ref);
            if start > end && text[..start].ends_with('\x60') {
                if text[after..].starts_with('\x60') {
                    start -= 1;
                    after += 1;
                } else if text[after_ref..].starts_with('\x60') {
                    start -= 1;
                    after = section_after(after_ref + 1);
                }
            }
            result.push_str(&text[end..start]);
            end = after;
        }
        result.push_str(&text[end..]);
        result
    }
}

fn clean_separators(text: &str) -> String {
    let mut result = String::new();
    let mut end = 0;
    for url in url_ranges(text) {
        if url.start < end {
            continue;
        }
        let before = &text[end..url.start];
        let before = if end == 0 {
            before.trim_start_matches([',', ';', ' ', '\t'])
        } else {
            before
        };
        result.push_str(&clean_punctuation(before));
        result.push_str(&text[url.clone()]);
        end = url.end;
    }
    let tail = &text[end..];
    let tail = if end == 0 {
        tail.trim_matches([',', ';', ' ', '\t'])
    } else {
        tail.trim_end_matches([',', ';', ' ', '\t'])
    };
    result.push_str(&clean_punctuation(tail));
    result
}

fn clean_punctuation(text: &str) -> String {
    let stripped = ORPHANED_PUNCTUATION.replace_all(text, |caps: &regex::Captures<'_>| {
        caps.get(1).map_or_else(
            || format!("{} ", caps[0].chars().next().unwrap()),
            |punctuation| punctuation.as_str().to_owned(),
        )
    });
    stripped
        .replace(" .", ".")
        .replace(" ,", ",")
        .replace(" ;", ";")
}

fn numbered_files<'a>(root: &Path, dir: &'a str) -> impl Iterator<Item = (String, String)> + 'a {
    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let root = root.to_path_buf();
    std::fs::read_dir(root.join(dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(move |entry| {
            let path = entry.path();
            if !path.is_file() || ignore.is_ignored_path(&root, &path) {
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
    #[test]
    fn absolute_urls_are_preserved_while_local_references_are_removed() {
        let root = std::env::temp_dir().join(format!("repokit-url-test-{}", std::process::id()));
        let config = CodemapConfig::default();
        let refs = DocRefs::new(&root, &config);
        let sample = "See https://example.test/a_(b)/docs/05 and http://[::1]/docs/dead.md (docs/05 §12–§13, ADR-0003).";
        let missing: Vec<_> = refs
            .missing(sample, true)
            .map(|(r, _)| r.as_str())
            .collect();
        assert_eq!(missing, ["docs/05", "ADR-0003"]);
        assert_eq!(
            refs.strip_missing(sample),
            "See https://example.test/a_(b)/docs/05 and http://[::1]/docs/dead.md."
        );
    }

    #[test]
    fn removes_section_ranges_and_link_markup_and_truncates_closed_groups() {
        let config = CodemapConfig::default();
        let root =
            std::env::temp_dir().join(format!("repokit-summary-test-{}", std::process::id()));
        let refs = DocRefs::new(&root, &config);
        assert_eq!(
            refs.strip_missing(
                "Package (docs/05 §4–§6, docs/06 §7, §12; ADR-0003). See [the guide](docs/08.md)."
            ),
            "Package. See the guide."
        );
        assert_eq!(
            refs.strip_missing("Package (AGT-005; `docs/05 §6–§8`, ADR-0002)."),
            "Package (AGT-005)."
        );
        let text = "Package telemetry (AGT-005; longer note starts here).";
        let end = DocRefs::summary_end(text, 32);
        assert_eq!(&text[..end], "Package telemetry");
    }
    #[test]
    fn keeps_parentheses_inside_absolute_urls_through_markup_cleanup() {
        let config = CodemapConfig::default();
        let root = std::env::temp_dir().join(format!("repokit-url-group-{}", std::process::id()));
        let refs = DocRefs::new(&root, &config);
        let url = "https://example.com/guide_(docs/05)/photo";
        let text = format!(
            "Package reads {url} and [remote]({url}). See [guide](docs/08.md) (docs/05 §12)."
        );
        assert_eq!(
            refs.strip_missing(&text),
            format!("Package reads {url} and [remote]({url}). See guide.")
        );
    }
}
