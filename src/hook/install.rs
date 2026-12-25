use crate::atomicfile::write_report;
use crate::gitdiff::{git, git_at_checkout};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const HOOKS_PATH: &str = ".githooks";
const HOOKS_KEY: &str = "core.hooksPath";

const SHARED_PATH: &[&str] = &["--local", "--includes", "--null", "--get"];
const EFFECTIVE_PATH: &[&str] = &["--null", "--get"];

fn config_value(root: &Path, options: &[&str], key: &str) -> Result<Option<Vec<u8>>, String> {
    let mut git = std::process::Command::new("git");
    git.current_dir(root);
    config_value_from(git, options, key)
}

fn config_value_from(
    mut git: std::process::Command,
    options: &[&str],
    key: &str,
) -> Result<Option<Vec<u8>>, String> {
    let result = git
        .arg("config")
        .args(options)
        .arg(key)
        .output()
        .map_err(|err| format!("cannot run git config: {err}"))?;
    if result.status.success() {
        Ok(Some(result.stdout))
    } else if result.status.code() == Some(1) && result.stderr.is_empty() {
        Ok(None)
    } else {
        Err(format!(
            "cannot read {key}: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ))
    }
}

fn protect_shared_paths(root: &Path) -> Result<(), String> {
    let worktrees = git(root, &["worktree", "list", "--porcelain", "-z"])?;
    let mut fields = worktrees.split(|byte| *byte == 0);
    while let Some(field) = fields.next() {
        let Some(path) = field.strip_prefix(b"worktree ") else {
            continue;
        };
        let mut bare = false;
        for property in fields.by_ref().take_while(|field| !field.is_empty()) {
            bare |= property == b"bare";
        }
        let checkout = crate::gitdiff::git_path(path)?;
        if bare {
            continue;
        }
        match fs::metadata(checkout) {
            Ok(info) if info.is_dir() => {}
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(format!(
                    "cannot inspect worktree {}: {err}",
                    checkout.display()
                ))
            }
        }
        for options in [SHARED_PATH, EFFECTIVE_PATH] {
            let value = config_value_from(git_at_checkout(checkout), options, HOOKS_KEY)?;
            if value.as_deref().is_some_and(|path| path != b".githooks\0") {
                return Err(format!(
                    "core.hooksPath already points elsewhere in worktree {}; use --force to replace it",
                    checkout.display()
                ));
            }
        }
    }
    Ok(())
}

fn needs_worktree_override_removal(
    root: &Path,
    force: bool,
    local: Option<&[u8]>,
) -> Result<bool, String> {
    let effective = config_value(root, &["--show-scope", "--null", "--get"], HOOKS_KEY)?;
    let (scope, value) = match effective.as_deref() {
        Some(config) => {
            let end = config
                .iter()
                .position(|byte| *byte == 0)
                .ok_or("cannot read the scope of core.hooksPath")?;
            (&config[..end], Some(&config[end + 1..]))
        }
        None => (&b""[..], None),
    };
    let worktree_config = config_value(
        root,
        &["--local", "--includes", "--bool", "--get"],
        "extensions.worktreeConfig",
    )?;
    let (direct, included) = if worktree_config.as_deref() == Some(b"true\n") {
        (
            config_value(root, &["--worktree", "--null", "--get-all"], HOOKS_KEY)?,
            config_value(
                root,
                &["--worktree", "--includes", "--null", "--get-all"],
                HOOKS_KEY,
            )?,
        )
    } else {
        (None, None)
    };
    let worktree_override = last_value(included.as_deref());
    if !force
        && [
            last_value(local),
            worktree_override,
            value.and_then(|path| path.strip_suffix(b"\0")),
        ]
        .into_iter()
        .flatten()
        .any(|path| path != HOOKS_PATH.as_bytes())
    {
        return Err("core.hooksPath already points elsewhere; use --force to replace it".into());
    }
    if !force {
        protect_shared_paths(root)?;
    }
    if scope == b"command" && value != Some(b".githooks\0") {
        return Err("cannot replace core.hooksPath set by the Git command environment".into());
    }
    if worktree_override.is_none_or(|path| path == HOOKS_PATH.as_bytes()) {
        return Ok(false);
    }
    if direct != included {
        return Err("cannot replace core.hooksPath from an included worktree configuration".into());
    }
    Ok(true)
}

fn last_value(values: Option<&[u8]>) -> Option<&[u8]> {
    values?
        .strip_suffix(b"\0")?
        .rsplit(|byte| *byte == 0)
        .next()
}

pub fn install(root: &Path, config: Option<&str>, sync: bool, force: bool) -> Result<(), String> {
    use crate::atomicfile::{read_project, write_executable_project, WriteMode};
    let mut local = ConfigEdit::snapshot(root, "config")?;
    let local_values = config_value(root, &["--local", "--null", "--get-all"], HOOKS_KEY)?;
    let clear_override = needs_worktree_override_removal(root, force, local_values.as_deref())?;
    let mut worktree = clear_override
        .then(|| ConfigEdit::snapshot(root, "config.worktree"))
        .transpose()?;
    let path = Path::new(".githooks/pre-commit");
    let previous = match read_project(root, path) {
        Ok(content) => Some(content),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    const MARKER: &str = "# generated by repokit";
    if !force
        && previous.as_ref().is_some_and(|content| {
            !content
                .split(|byte| *byte == b'\n')
                .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == MARKER.as_bytes())
        })
    {
        return Err(
            "handwritten .githooks/pre-commit already exists; use --force to replace it".into(),
        );
    }

    let config = config.map_or_else(String::new, |path| {
        let quoted = path.replace('\'', "'\\''");
        format!(" --config './{quoted}'")
    });
    let (guard, command) = if sync {
        ("", "hook-pre-commit --sync")
    } else if config.is_empty() {
        (
            "if [ ! -f \"$root/.repokit.toml\" ] || [ -L \"$root/.repokit.toml\" ]; then\n    echo \"repokit pre-commit: .repokit.toml not found in $root\" >&2\n    exit 1\nfi\n",
            "--config \"$root/.repokit.toml\" check",
        )
    } else {
        ("", "hook-pre-commit")
    };

    let script = format!(
        r#"#!/bin/sh
set -eu
{MARKER}
root=$(git rev-parse --show-toplevel)
cd "$root"
if [ -x "$root/scripts/repokit" ]; then
    repokit_bin="$root/scripts/repokit"
elif ! repokit_bin=$(command -v repokit); then
    echo "repokit pre-commit: repokit not found in scripts/repokit or PATH" >&2
    exit 1
fi
{guard}exec "$repokit_bin"{config} {command}
"#
    );
    let mode = previous
        .as_deref()
        .map_or(WriteMode::IfAbsent, WriteMode::IfMatches);
    local.apply(root, &["--replace-all", HOOKS_KEY, HOOKS_PATH])?;
    let installed = (|| {
        if config_value(root, SHARED_PATH, HOOKS_KEY)?.as_deref() != Some(b".githooks\0") {
            return Err(
                "shared core.hooksPath is still overridden by an included configuration".into(),
            );
        }
        if let Some(config) = &mut worktree {
            config.apply(root, &["--unset-all", HOOKS_KEY])?;
        }
        if config_value(root, EFFECTIVE_PATH, HOOKS_KEY)?.as_deref() != Some(b".githooks\0") {
            return Err("expected core.hooksPath to be .githooks in the current worktree".into());
        }
        write_executable_project(root, path, script.as_bytes(), mode)
            .map_err(|err| format!("cannot write {}: {err}", path.display()))
    })();
    if let Err(mut error) = installed {
        for config in worktree.iter().chain(std::iter::once(&local)) {
            if let Err(err) = config.rollback() {
                error.push_str(&format!(
                    "; rollback of {} failed: {err}",
                    config.path.display()
                ));
            }
        }
        return Err(error);
    }
    println!("install-hooks: installed {}", path.display());
    Ok(())
}

// Retain key positions as well as their values, since includes are evaluated in file order.
struct ConfigEdit {
    path: PathBuf,
    original: Vec<u8>,
    installed: Option<Vec<u8>>,
    lock: Option<PathBuf>,
}

impl ConfigEdit {
    fn snapshot(root: &Path, name: &str) -> Result<Self, String> {
        let path = git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        )?;
        let path = super::canonical_git_path(&path)?;
        let original =
            fs::read(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
        Ok(Self {
            path,
            original,
            installed: None,
            lock: None,
        })
    }

    fn apply(&mut self, root: &Path, args: &[&str]) -> Result<(), String> {
        let mut lock_name = self.path.clone().into_os_string();
        lock_name.push(".lock");
        let lock = PathBuf::from(lock_name);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
            .map_err(|err| format!("could not lock config file {}: {err}", self.path.display()))?;
        self.lock = Some(lock.clone());
        if fs::read(&self.path).map_err(|err| err.to_string())? != self.original {
            return Err(format!(
                "{} changed during installation",
                self.path.display()
            ));
        }
        let permissions = fs::metadata(&self.path)
            .map_err(|err| err.to_string())?
            .permissions();
        file.set_permissions(permissions)
            .map_err(|err| err.to_string())?;
        file.write_all(&self.original)
            .map_err(|err| err.to_string())?;
        drop(file);

        let result = std::process::Command::new("git")
            .current_dir(root)
            .args(["config", "--file"])
            .arg(&lock)
            .args(args)
            .output()
            .map_err(|err| format!("cannot run git config: {err}"))?;
        if !result.status.success() {
            return Err(format!(
                "git config: {}",
                String::from_utf8_lossy(&result.stderr).trim()
            ));
        }
        let updated = fs::read(lock).map_err(|err| err.to_string())?;
        // Keep Git's lock in place until the hook is published or both edits have rolled back.
        write_report(&self.path, &updated)
            .map_err(|err| format!("cannot update {}: {err}", self.path.display()))?;
        self.installed = Some(updated);
        Ok(())
    }

    fn rollback(&self) -> Result<(), String> {
        if let Some(installed) = &self.installed {
            if fs::read(&self.path).map_err(|err| err.to_string())? != *installed {
                return Err("configuration changed during installation".into());
            }
            write_report(&self.path, &self.original).map_err(|err| err.to_string())?;
        }
        Ok(())
    }
}

impl Drop for ConfigEdit {
    fn drop(&mut self) {
        if let Some(lock) = &self.lock {
            let _ = fs::remove_file(lock);
        }
    }
}
