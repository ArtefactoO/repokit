use crate::config::Config;
use crate::deps::DepGraph;
use crate::frontend::extract_api_consumers;
use globset::{Glob, GlobSetBuilder};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

pub fn run_impact(
    root: &Path,
    cfg: &Config,
    known_modules: &BTreeSet<String>,
    deps: &DepGraph,
    base_ref: Option<&str>,
) -> Result<(), String> {
    let changed_files = collect_changed_files(root, base_ref)?;
    if changed_files.is_empty() {
        println!("impact: no changed files detected");
        return Ok(());
    }

    let mut changed_modules = BTreeSet::new();
    for f in &changed_files {
        let is_code = matches!(
            Path::new(f).extension().and_then(|s| s.to_str()),
            Some("go" | "ts" | "tsx" | "mts" | "py" | "rs")
        );
        if !is_code {
            continue;
        }
        if let Some(parent) = Path::new(f).parent() {
            let dir = parent.to_string_lossy().replace('\\', "/");
            if !dir.is_empty() && known_modules.contains(&dir) {
                changed_modules.insert(dir);
            }
        }
    }

    let downstream = deps.transitive_dependents(&changed_modules);

    // Match doc owners + domain AGENTS.md
    let mut docs_to_check = BTreeSet::new();
    for owner in &cfg.impact.doc_owners {
        let mut b = GlobSetBuilder::new();
        for p in &owner.paths {
            if let Ok(g) = Glob::new(p) {
                b.add(g);
            }
        }
        if let Ok(gs) = b.build() {
            if changed_files.iter().any(|f| gs.is_match(f)) {
                for d in &owner.docs {
                    docs_to_check.insert(d.clone());
                }
            }
        }
    }
    for m in changed_modules.iter().chain(downstream.iter()) {
        let candidate = format!("{m}/AGENTS.md");
        if root.join(&candidate).is_file() {
            docs_to_check.insert(candidate);
        }
    }

    // Cross-stack check: if backend API code or OpenAPI changed, surface frontend API consumers
    let api_touched = changed_files.iter().any(|f| {
        (f.starts_with("internal/api/") && f.ends_with(".go"))
            || cfg.codemap.openapi.as_deref() == Some(f.as_str())
    });
    let mut frontend_consumers = BTreeSet::new();
    if api_touched && !cfg.frontend.api_scan_dirs.is_empty() {
        let by_group = extract_api_consumers(
            root,
            &cfg.frontend.api_scan_dirs,
            &cfg.codemap.exclude_patterns,
        )?;
        for files in by_group.values() {
            for f in files {
                frontend_consumers.insert(f.clone());
            }
        }
    }

    println!("Changed files ({}):", changed_files.len());
    for f in changed_files.iter().take(20) {
        println!("  - {f}");
    }
    if changed_files.len() > 20 {
        println!("  ... +{} more", changed_files.len() - 20);
    }

    if !changed_modules.is_empty() {
        println!("\nChanged modules ({}):", changed_modules.len());
        for m in &changed_modules {
            println!("  - {m}");
        }
    }

    if !downstream.is_empty() {
        println!(
            "\nDownstream blast radius ({} module(s)):",
            downstream.len()
        );
        for m in &downstream {
            println!("  - {m}");
        }
    }

    if !frontend_consumers.is_empty() {
        println!(
            "\nFrontend API consumers to check ({} file(s)):",
            frontend_consumers.len()
        );
        for f in &frontend_consumers {
            println!("  - {f}");
        }
    }

    if !docs_to_check.is_empty() {
        println!("\nDocs / AGENTS.md to review ({}):", docs_to_check.len());
        for d in &docs_to_check {
            println!("  - {d}");
        }
    }

    Ok(())
}

fn collect_changed_files(root: &Path, base_ref: Option<&str>) -> Result<BTreeSet<String>, String> {
    let mut files = BTreeSet::new();

    if let Some(base) = base_ref {
        let out = Command::new("git")
            .args(["diff", "--name-only", &format!("{base}...HEAD")])
            .current_dir(root)
            .output()
            .map_err(|e| format!("failed to run git diff: {e}"))?;
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let t = line.trim();
                if !t.is_empty() {
                    files.insert(t.to_string());
                }
            }
        }
    }

    // Always include working tree modifications (staged + unstaged + untracked)
    let st = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to run git status: {e}"))?;
    if st.status.success() {
        for line in String::from_utf8_lossy(&st.stdout).lines() {
            if line.len() >= 4 {
                let raw = line[3..].trim();
                let path = raw.rsplit(" -> ").next().unwrap_or(raw).trim_matches('"');
                if !path.is_empty() {
                    files.insert(path.to_string());
                }
            }
        }
    }

    Ok(files)
}
