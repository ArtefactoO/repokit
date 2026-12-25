use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

type Cache = Mutex<BTreeMap<PathBuf, Arc<GitIgnore>>>;
static CACHE: OnceLock<Cache> = OnceLock::new();

#[derive(Debug, Default)]
pub struct GitIgnore {
    dirs: BTreeSet<String>,
    files: BTreeSet<String>,
}

impl GitIgnore {
    pub fn load(root: &Path) -> Self {
        let Ok(stdout) = crate::gitdiff::git(
            root,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
                "--",
                ".",
            ],
        ) else {
            return Self::default();
        };

        let mut dirs = BTreeSet::new();
        let mut files = BTreeSet::new();
        for raw in stdout.split(|byte| *byte == 0) {
            if raw.is_empty() {
                continue;
            }
            let entry = String::from_utf8_lossy(raw);
            let is_dir = entry.ends_with('/');
            let normalized = normalize_rel(entry.trim_end_matches('/'));
            if normalized.is_empty() {
                continue;
            }
            if is_dir {
                dirs.insert(normalized);
            } else {
                files.insert(normalized);
            }
        }

        Self { dirs, files }
    }

    pub fn for_root(root: &Path) -> Arc<Self> {
        let key = Self::cache_key(root);
        let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
        match cache.lock() {
            Ok(mut guard) => Arc::clone(
                guard
                    .entry(key)
                    .or_insert_with(|| Arc::new(Self::load(root))),
            ),
            Err(_) => Arc::new(Self::load(root)),
        }
    }

    pub fn invalidate(root: &Path) {
        if let Some(cache) = CACHE.get() {
            if let Ok(mut guard) = cache.lock() {
                guard.remove(&Self::cache_key(root));
            }
        }
    }

    fn cache_key(root: &Path) -> PathBuf {
        root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
    }

    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && self.files.is_empty()
    }

    pub fn is_ignored(&self, rel: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        let norm = normalize_rel(rel);
        if norm.is_empty() {
            return false;
        }
        if self.files.contains(&norm) || self.dirs.contains(&norm) {
            return true;
        }
        let mut current = norm.as_str();
        while let Some((parent, _)) = current.rsplit_once('/') {
            if self.dirs.contains(parent) {
                return true;
            }
            current = parent;
        }
        false
    }

    pub fn is_ignored_path(&self, root: &Path, path: &Path) -> bool {
        if self.is_empty() {
            return false;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            return false;
        };
        if rel.as_os_str().is_empty() {
            return false;
        }
        self.is_ignored(&rel.to_string_lossy())
    }
}

fn normalize_rel(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_owned();
    }
    let trimmed = s.trim_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn run_git(root: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .expect("git must run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn non_git_directory_returns_empty_ignore() {
        let dir = std::env::temp_dir().join(format!(
            "repokit-gitignore-nongit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        let ignore = GitIgnore::load(&dir);
        assert!(ignore.is_empty());
        assert!(!ignore.is_ignored("ignored/file.ts"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn managed_write_invalidates_the_cached_ignore_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "repokit-gitignore-invalidate-{}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        run_git(&dir, &["init"]);
        fs::write(dir.join("sample.ts"), "export const demo = 1;").unwrap();
        assert!(!GitIgnore::for_root(&dir).is_ignored("sample.ts"));
        crate::atomicfile::write_project(
            &dir,
            Path::new(".gitignore"),
            b"sample.ts\n",
            crate::atomicfile::WriteMode::Unconditional,
        )
        .unwrap();
        assert!(GitIgnore::for_root(&dir).is_ignored("sample.ts"));
        GitIgnore::invalidate(&dir);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn respects_gitignore_negation_and_tracked_files() {
        let dir = std::env::temp_dir().join(format!(
            "repokit-gitignore-repo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("e2e/tests/flows")).unwrap();
        fs::create_dir_all(dir.join("generated")).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();

        run_git(&dir, &["init"]);
        run_git(&dir, &["config", "user.email", "test@example.com"]);
        run_git(&dir, &["config", "user.name", "Test"]);

        fs::write(
            dir.join(".gitignore"),
            "e2e/tests/flows/\ngenerated/*\n!generated/keep.ts\n*.local.ts\n",
        )
        .unwrap();
        fs::write(dir.join("src/tracked.local.ts"), "export const a = 1;\n").unwrap();
        run_git(&dir, &["add", "-f", "src/tracked.local.ts", ".gitignore"]);
        run_git(&dir, &["commit", "-m", "init"]);

        fs::write(
            dir.join("e2e/tests/flows/old.spec.ts"),
            "export const old = 1;\n",
        )
        .unwrap();
        fs::write(dir.join("generated/skip.ts"), "export const s = 1;\n").unwrap();
        fs::write(dir.join("generated/keep.ts"), "export const k = 1;\n").unwrap();
        fs::write(dir.join("src/untracked.local.ts"), "export const u = 1;\n").unwrap();

        let ignore = GitIgnore::load(&dir);
        assert!(ignore.is_ignored("e2e/tests/flows"));
        assert!(ignore.is_ignored("e2e/tests/flows/old.spec.ts"));
        assert!(ignore.is_ignored("./e2e/tests/flows/old.spec.ts"));
        assert!(ignore.is_ignored("generated/skip.ts"));
        assert!(!ignore.is_ignored("generated/keep.ts"));
        assert!(ignore.is_ignored("src/untracked.local.ts"));
        assert!(!ignore.is_ignored("src/tracked.local.ts"));
        assert!(!ignore.is_ignored(""));
        assert!(!ignore.is_ignored("."));

        let _ = fs::remove_dir_all(&dir);
    }
}
