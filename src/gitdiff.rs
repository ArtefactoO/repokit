use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;
use std::process::Command;

pub fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

#[derive(Default)]
pub struct Changes {
    pub files: BTreeSet<String>,
    untracked: BTreeSet<String>,
    committed: BTreeMap<String, Patch>,
    dirty: BTreeMap<String, Patch>,
}

#[derive(Default)]
struct Patch {
    old_path: String,
    hunks: Vec<(Range<usize>, Range<usize>)>,
}

impl Changes {
    pub fn collect(root: &Path, base: Option<&str>) -> Result<Self, String> {
        let untracked = git(root, &["ls-files", "-z", "--others", "--exclude-standard"])?;
        let untracked: BTreeSet<_> = String::from_utf8_lossy(&untracked)
            .split_terminator('\0')
            .map(str::to_owned)
            .collect();
        let head = git(root, &["rev-parse", "--verify", "HEAD"]);
        let dirty = if let Ok(head) = head {
            patch(root, String::from_utf8_lossy(&head).trim())?
        } else {
            // The empty tree can be compared to the index and worktree before the first commit.
            let empty = git(root, &["hash-object", "-t", "tree", "/dev/null"])?;
            patch(root, String::from_utf8_lossy(&empty).trim())?
        };
        let committed = if let Some(base) = base {
            let base = git(
                root,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{base}^{{commit}}"),
                ],
            )?;
            patch(
                root,
                &format!("{}...HEAD", String::from_utf8_lossy(&base).trim()),
            )?
        } else {
            BTreeMap::new()
        };
        let mut files = untracked.clone();
        files.extend(committed.keys().cloned());
        files.extend(dirty.keys().cloned());
        Ok(Self {
            files,
            untracked,
            committed,
            dirty,
        })
    }

    pub fn line_changed(&self, file: &str, line: usize) -> bool {
        if self.untracked.contains(file) {
            return true;
        }

        // Translate working tree coordinates back to HEAD through the untouched
        // intervals between hunks. Lines added by dirty hunks already qualify.
        let (mut old_end, mut new_end) = (1, 1);
        let mut head_path = file;
        if let Some(patch) = self.dirty.get(file) {
            head_path = &patch.old_path;
            for (old, new) in &patch.hunks {
                if line < new.start {
                    break;
                }
                if new.contains(&line) {
                    return true;
                }
                (old_end, new_end) = (old.end, new.end);
            }
        }
        let head_line = old_end + (line - new_end);
        self.committed
            .get(head_path)
            .is_some_and(|patch| patch.hunks.iter().any(|(_, new)| new.contains(&head_line)))
    }
}

fn patch(root: &Path, revision: &str) -> Result<BTreeMap<String, Patch>, String> {
    let bytes = git(
        root,
        &[
            "diff",
            "--relative",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--submodule=short",
            "--inter-hunk-context=0",
            "--numstat",
            "-z",
            "--unified=0",
            revision,
            "--",
        ],
    )?;
    let raw = String::from_utf8_lossy(&bytes);
    let mut records = raw.split('\0');
    let mut paths = Vec::new();
    let mut result = BTreeMap::new();
    // NUL-delimited numstat records precede patch sections in the same order.
    while let Some(record) = records.next() {
        if record.is_empty() {
            break;
        }
        let (_, path) = record
            .split_once('\t')
            .and_then(|(_, rest)| rest.split_once('\t'))
            .ok_or("invalid git numstat record")?;
        let (old, new) = if path.is_empty() {
            (
                records.next().ok_or("missing old path in git diff")?,
                records.next().ok_or("missing new path in git diff")?,
            )
        } else {
            (path, path)
        };
        paths.push(new.to_owned());
        result.insert(
            new.to_owned(),
            Patch {
                old_path: old.to_owned(),
                hunks: Vec::new(),
            },
        );
        if old != new {
            result.entry(old.to_owned()).or_default();
        }
    }
    let body = records.next().unwrap_or_default();
    let mut sections = body.split("\ndiff --git ");
    if body.starts_with("diff --git ") {
        for (path, section) in paths.iter().zip(&mut sections) {
            let entry = result.get_mut(path).expect("path read from numstat");
            for line in section.lines().filter(|line| line.starts_with("@@ ")) {
                let mut fields = line.split_whitespace().skip(1);
                let old = parse_range(fields.next().and_then(|s| s.strip_prefix('-')))?;
                let new = parse_range(fields.next().and_then(|s| s.strip_prefix('+')))?;
                entry.hunks.push((old, new));
            }
        }
    }
    Ok(result)
}

fn parse_range(field: Option<&str>) -> Result<Range<usize>, String> {
    let field = field.ok_or("missing git diff range")?;
    let (start, count) = field.split_once(',').unwrap_or((field, "1"));
    let start: usize = start.parse().map_err(|_| "invalid git diff range")?;
    let count: usize = count.parse().map_err(|_| "invalid git diff count")?;
    // A zero-length range names the line before the insertion/deletion.
    let start = start + usize::from(count == 0);
    Ok(start..start + count)
}
