use crate::archlint::ArchViolation;
use crate::config::{CodemapConfig, EnvSyncConfig};
use crate::extractors::extract_env_vars;
use globset::{Glob, GlobSetBuilder};
use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

const BUILTIN_IGNORE_ENVS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "TERM",
    "PWD",
    "OLDPWD",
    "TMPDIR",
    "TZ",
    "CI",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "NODE_ENV",
    "GOARCH",
    "GOOS",
    "RUST_LOG",
    "RUST_BACKTRACE",
];

pub fn check_env_sync(
    root: &Path,
    cfg: &EnvSyncConfig,
    codemap_cfg: &CodemapConfig,
) -> Result<Vec<ArchViolation>, String> {
    let env_file = cfg
        .env_file
        .as_deref()
        .or(codemap_cfg.env_file.as_deref())
        .unwrap_or(".env.example");
    if !root.join(env_file).is_file() {
        return Ok(Vec::new());
    }

    let declared: BTreeSet<String> = extract_env_vars(root, env_file)?.into_iter().collect();
    let mut ignored: BTreeSet<String> = BUILTIN_IGNORE_ENVS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for v in &cfg.ignore {
        ignored.insert(v.clone());
    }

    let mut allow_b = GlobSetBuilder::new();
    for p in &cfg.allow_files {
        let g =
            Glob::new(p).map_err(|e| format!("invalid env_sync allow_files glob `{p}`: {e}"))?;
        allow_b.add(g);
    }
    let allow_set = allow_b.build().map_err(|e| e.to_string())?;

    let patterns = [
        // Go: os.Getenv("FOO"), os.LookupEnv("FOO")
        Regex::new(r#"\bos\.(?:Getenv|LookupEnv)\(\s*"([A-Z][A-Z0-9_]{2,})"\s*\)"#)
            .map_err(|e| e.to_string())?,
        // TS/JS: process.env.FOO, process.env["FOO"], import.meta.env.FOO
        Regex::new(r#"\b(?:process|import\.meta)\.env\.([A-Z][A-Z0-9_]{2,})\b"#)
            .map_err(|e| e.to_string())?,
        Regex::new(r#"\bprocess\.env\[\s*['"]([A-Z][A-Z0-9_]{2,})['"]\s*\]"#)
            .map_err(|e| e.to_string())?,
        // Python: os.getenv("FOO"), os.environ.get("FOO"), os.environ["FOO"]
        Regex::new(r#"\bos\.(?:getenv|environ\.get)\(\s*['"]([A-Z][A-Z0-9_]{2,})['"]"#)
            .map_err(|e| e.to_string())?,
        Regex::new(r#"\bos\.environ\[\s*['"]([A-Z][A-Z0-9_]{2,})['"]\s*\]"#)
            .map_err(|e| e.to_string())?,
        // Rust: env::var("FOO"), env::var_os("FOO")
        Regex::new(r#"\benv::(?:var|var_os)\(\s*"([A-Z][A-Z0-9_]{2,})"\s*\)"#)
            .map_err(|e| e.to_string())?,
    ];

    let ignore = crate::gitignore::GitIgnore::for_root(root);
    let mut reported: BTreeSet<(String, String)> = BTreeSet::new();
    let mut violations = Vec::new();

    for inc in &codemap_cfg.include_dirs {
        let base = root.join(inc);
        if !base.exists() {
            continue;
        }
        for entry in WalkDir::new(&base)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                e.file_name().to_str() != Some(".git") && !ignore.is_ignored_path(root, e.path())
            })
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "go" | "ts" | "tsx" | "mts" | "py" | "rs") {
                continue;
            }
            let Ok(rel_path) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            if codemap_cfg
                .exclude_patterns
                .iter()
                .any(|p| rel.contains(p.as_str()))
                || allow_set.is_match(&rel)
            {
                continue;
            }
            let Ok(src) = fs::read_to_string(path) else {
                continue;
            };
            for (idx, line) in src.lines().enumerate() {
                if line.contains("arch-ok") || line.contains("env-ok") {
                    continue;
                }
                for re in &patterns {
                    for cap in re.captures_iter(line) {
                        let var = &cap[1];
                        if declared.contains(var) || ignored.contains(var) {
                            continue;
                        }
                        if reported.insert((rel.clone(), var.to_string())) {
                            violations.push(ArchViolation {
                                rule: "env-sync".to_string(),
                                file: rel.clone(),
                                line: idx + 1,
                                detail: format!("env var `{var}` is missing from `{env_file}`"),
                                reason: format!(
                                    "document `{var}` in `{env_file}` or add it to arch_lint.env_sync.ignore"
                                ),
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(violations)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_undocumented_env_vars() {
        let tmp = std::env::temp_dir().join(format!("repokit-env-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join(".env.example"), "DATABASE_URL=postgres://...\n").unwrap();
        fs::write(
            tmp.join("src/cfg.go"),
            "package s\nimport \"os\"\nfunc f(){ _ = os.Getenv(\"DATABASE_URL\"); _ = os.Getenv(\"SECRET_TOKEN\") }\n",
        )
        .unwrap();

        let cm = CodemapConfig {
            include_dirs: vec!["src".into()],
            env_file: Some(".env.example".into()),
            ..Default::default()
        };
        let cfg = EnvSyncConfig::default();
        let v = check_env_sync(&tmp, &cfg, &cm).unwrap();
        assert_eq!(v.len(), 1);
        assert!(v[0].detail.contains("SECRET_TOKEN"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
