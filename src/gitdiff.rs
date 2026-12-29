use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::ops::Range;
use std::path::Path;
use std::process::{Command, Stdio};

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
            args.iter()
                .find(|arg| !arg.starts_with("--"))
                .unwrap_or(&"command"),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

pub fn is_worktree(root: &Path) -> Result<bool, String> {
    let probe = || {
        git(root, &["rev-parse", "--is-inside-work-tree"]).map(|output| output.starts_with(b"true"))
    };
    if std::env::var_os("GIT_DIR").is_some() {
        return probe();
    }
    for dir in root.ancestors() {
        let marker = dir.join(".git");
        match marker.symlink_metadata() {
            Ok(_) => return probe(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cannot inspect {}: {err}", marker.display())),
        }
    }
    Ok(false)
}

pub fn git_at_checkout(root: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(root);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_IMPLICIT_WORK_TREE",
    ] {
        git.env_remove(key);
    }
    git
}

pub fn git_path(bytes: &[u8]) -> Result<&Path, String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(Path::new(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes)
            .map(Path::new)
            .map_err(|err| err.to_string())
    }
}

pub fn reject_case_collision(root: &Path, path: &str) -> Result<(), String> {
    let files = git(root, &["ls-files", "-z"])?;
    let folded = path.to_lowercase();
    for existing in files
        .split(|byte| *byte == 0)
        .filter_map(|entry| std::str::from_utf8(entry).ok())
    {
        if existing != path && existing.to_lowercase() == folded {
            return Err(format!(
                "cannot stage {path}: it conflicts with tracked path {existing} by case; rename it with git mv"
            ));
        }
    }
    Ok(())
}

pub fn stage_blob(root: &Path, path: &str, contents: &[u8]) -> Result<(), String> {
    let list = git(
        root,
        &[
            "--literal-pathspecs",
            "ls-files",
            "--stage",
            "-z",
            "--",
            path,
        ],
    )?;
    let suffix = format!("\t{path}");
    let mut mode = None;
    for entry in list.split(|byte| *byte == 0) {
        let Some(metadata) = entry.strip_suffix(suffix.as_bytes()) else {
            continue;
        };
        let metadata = std::str::from_utf8(metadata).map_err(|err| err.to_string())?;
        let mut fields = metadata.split_ascii_whitespace();
        match (fields.next(), fields.nth(1)) {
            (Some(current @ ("100644" | "100755")), Some("0")) => mode = Some(current),
            _ => {
                return Err(format!(
                    "cannot stage {path}: existing index entry is not a resolved regular file"
                ))
            }
        }
    }
    if mode.is_none() {
        let ignored = git(
            root,
            &[
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
                path,
            ],
        )?;
        if ignored
            .split(|byte| *byte == 0)
            .any(|entry| entry == path.as_bytes())
        {
            return Err(format!("cannot stage {path}: ignored by Git"));
        }
    }

    // Hash the checked bytes so a later working-copy write cannot affect the index.
    let mut child = Command::new("git")
        .args(["hash-object", "-w", "--stdin", "--no-filters"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot run git hash-object: {err}"))?;
    let written = child.stdin.take().unwrap().write_all(contents);
    let output = child
        .wait_with_output()
        .map_err(|err| format!("git hash-object: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "git hash-object: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    written.map_err(|err| format!("git hash-object input: {err}"))?;
    let object = std::str::from_utf8(&output.stdout)
        .map_err(|err| err.to_string())?
        .trim();
    let cacheinfo = format!("{},{object},{path}", mode.unwrap_or("100644"));
    reject_case_collision(root, path)?;
    git(root, &["update-index", "--add", "--cacheinfo", &cacheinfo])?;
    Ok(())
}

pub fn read_blobs(root: &Path, ids: &BTreeSet<&str>) -> Result<BTreeMap<String, String>, String> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot run git cat-file: {err}"))?;
    let mut stdin = child.stdin.take().unwrap();
    // Drain stdout while supplying requests so neither pipe can block the other.
    let output = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            for id in ids {
                writeln!(stdin, "{id}")?;
            }
            Ok::<_, std::io::Error>(())
        });
        let result = child.wait_with_output();
        let write_result = writer
            .join()
            .map_err(|_| "git cat-file input writer failed")?;
        let output = result.map_err(|err| format!("cannot read git cat-file: {err}"))?;
        if !output.status.success() {
            return Err(format!(
                "git cat-file: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        write_result.map_err(|err| format!("cannot send batch to git cat-file: {err}"))?;
        Ok::<_, String>(output)
    })?;
    let mut rest = output.stdout.as_slice();
    let mut blobs = BTreeMap::new();
    for id in ids {
        let end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or("missing git cat-file header")?;
        let header =
            std::str::from_utf8(&rest[..end]).map_err(|_| "invalid git cat-file header")?;
        let mut fields = header.split_whitespace();
        if fields.next() != Some(id) || fields.next() != Some("blob") {
            return Err(format!("git cat-file did not return blob {id}"));
        }
        let size = fields
            .next()
            .and_then(|size| size.parse::<usize>().ok())
            .ok_or("invalid git cat-file blob size")?;
        rest = &rest[end + 1..];
        if rest.get(size) != Some(&b'\n') {
            return Err("truncated git cat-file blob".into());
        }
        if let Ok(text) = std::str::from_utf8(&rest[..size]) {
            blobs.insert((*id).to_owned(), text.to_owned());
        }
        rest = &rest[size + 1..];
    }
    Ok(blobs)
}

pub fn repo_path(mut path: &str) -> &str {
    while let Some(relative) = path.strip_prefix("./") {
        path = relative;
    }
    if path.is_empty() {
        "."
    } else {
        path
    }
}

pub fn normalized_path(path: &str) -> String {
    repo_path(&path.replace('\\', "/")).to_owned()
}

pub fn resolve_commit(root: &Path, base: &str) -> Result<String, String> {
    let commit = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )
    .map_err(|err| format!("cannot resolve base ref {base}: {err}"))?;
    Ok(String::from_utf8_lossy(&commit).trim().to_owned())
}

pub fn read_at_commit(root: &Path, commit: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    let entries = git(
        root,
        &["--literal-pathspecs", "ls-tree", "-z", commit, "--", path],
    )?;
    if entries.is_empty() {
        return Ok(None);
    }
    git(root, &["show", &format!("{commit}:./{path}"), "--"]).map(Some)
}

pub fn merge_base(root: &Path, base: &str) -> Result<String, String> {
    let commit = resolve_commit(root, base)?;
    let common = git(root, &["merge-base", &commit, "HEAD"])?;
    Ok(String::from_utf8_lossy(&common).trim().to_owned())
}

#[derive(Default)]
pub struct Changes {
    pub files: BTreeSet<String>,
    pub baseline: Option<String>,
    untracked: BTreeSet<String>,
    committed: BTreeMap<String, Patch>,
    dirty: BTreeMap<String, Patch>,
}

#[derive(Default)]
struct Patch {
    old_path: String,
    hunks: Vec<Hunk>,
}

struct Hunk {
    old: Range<usize>,
    new: Range<usize>,
}

impl Changes {
    pub fn collect(root: &Path, base: Option<&str>) -> Result<Self, String> {
        let untracked = git(root, &["ls-files", "-z", "--others", "--exclude-standard"])?;
        let untracked: BTreeSet<_> = String::from_utf8_lossy(&untracked)
            .split_terminator('\0')
            .map(|path| repo_path(path).to_owned())
            .collect();
        let head = git(root, &["rev-parse", "--verify", "HEAD"])
            .ok()
            .map(|head| String::from_utf8_lossy(&head).trim().to_owned());
        let dirty = if let Some(head) = &head {
            patch(root, head)?
        } else {
            // The empty tree can be compared to the index and worktree before the first commit.
            let empty = git(root, &["hash-object", "-t", "tree", "--stdin"])?;
            patch(root, String::from_utf8_lossy(&empty).trim())?
        };
        let (committed, baseline) = if let Some(base) = base {
            let common = merge_base(root, base)?;
            let revision = format!("{common}..{}", head.as_deref().ok_or("missing HEAD")?);
            (patch(root, &revision)?, Some(common))
        } else {
            (BTreeMap::new(), head)
        };
        let mut files = untracked.clone();
        files.extend(committed.keys().cloned());
        files.extend(dirty.keys().cloned());
        Ok(Self {
            files,
            baseline,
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
            for Hunk { old, new } in &patch.hunks {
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
            .is_some_and(|patch| patch.hunks.iter().any(|hunk| hunk.new.contains(&head_line)))
    }
}

fn patch(root: &Path, revision: &str) -> Result<BTreeMap<String, Patch>, String> {
    let mut args = vec![
        "--literal-pathspecs",
        "diff",
        "--relative",
        "--find-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--submodule=short",
        "--inter-hunk-context=0",
        "--raw",
        "-z",
        "--unified=0",
        revision,
        "--",
    ];
    let bytes = git(root, &args)?;
    let raw = String::from_utf8_lossy(&bytes);
    let mut records = raw.split('\0');
    let mut paths = Vec::new();
    let mut result = BTreeMap::new();
    while let Some(record) = records.next() {
        if record.is_empty() {
            break;
        }
        let status = record
            .split_whitespace()
            .last()
            .ok_or("missing git diff status")?;
        let old = repo_path(records.next().ok_or("missing path in git diff")?);
        let new = if status.starts_with(['R', 'C']) {
            repo_path(records.next().ok_or("missing destination in git diff")?)
        } else {
            old
        };
        // Git emits separate deletion and creation patch sections for a type change.
        paths.push((old, new, if status == "T" { 2 } else { 1 }));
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
    let sections = split_sections(body);
    if paths.iter().map(|(_, _, n)| n).sum::<usize>() == sections.len() {
        let mut offset = 0;
        for (_, new, count) in paths {
            offset += count;
            result.get_mut(new).unwrap().hunks = parse_hunks(sections[offset - 1])?;
        }
    } else {
        // Combined and driver-specific patches can omit or add sections.
        args.retain(|arg| *arg != "--raw" && *arg != "-z");
        for (old, new, count) in paths {
            let mut selected = args.clone();
            selected.push(new);
            if old != new {
                selected.push(old);
            }
            let bytes = git(root, &selected)?;
            let raw = String::from_utf8_lossy(&bytes);
            let section = if count == 2 {
                split_sections(&raw).last().copied().unwrap_or("")
            } else {
                &raw
            };
            result.get_mut(new).unwrap().hunks = parse_hunks(section)?;
        }
    }
    Ok(result)
}

fn split_sections(patch: &str) -> Vec<&str> {
    if patch.starts_with("diff --git ") {
        patch.split("\ndiff --git ").collect()
    } else {
        Vec::new()
    }
}

fn parse_hunks(section: &str) -> Result<Vec<Hunk>, String> {
    section
        .lines()
        .filter(|line| line.starts_with("@@ "))
        .map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            let old = parse_range(fields.next().and_then(|s| s.strip_prefix('-')))?;
            let new = parse_range(fields.next().and_then(|s| s.strip_prefix('+')))?;
            Ok(Hunk { old, new })
        })
        .collect()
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
