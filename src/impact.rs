use crate::config::Config;
use crate::docrefs::DocRefs;
use crate::frontend::extract_api_consumers;
use crate::gitdiff::Changes;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Clone, Copy, Default, clap::ValueEnum)]
pub enum AffectedFormat {
    #[default]
    Raw,
    Go,
    Vitest,
    Pytest,
}

pub fn run_affected(
    root: &Path,
    cfg: &Config,
    base: Option<&str>,
    format: AffectedFormat,
) -> Result<(), String> {
    let changes = Changes::collect(root, base)?;
    if changes.files.is_empty() {
        return Ok(());
    }
    let Impact {
        modules,
        seeds,
        downstream,
    } = analyze(root, cfg, &changes)?;
    for module in seeds.union(&downstream) {
        let Some(langs) = modules.get(module) else {
            continue;
        };
        match format {
            AffectedFormat::Raw => println!("{module}"),
            AffectedFormat::Go if langs.contains("go") => {
                if module == "." {
                    println!(".");
                } else {
                    println!("./{module}");
                }
            }
            AffectedFormat::Vitest if langs.contains("ts") => println!("{module}"),
            AffectedFormat::Pytest if langs.contains("py") => println!("{module}"),
            _ => {}
        }
    }
    Ok(())
}

struct Impact {
    modules: BTreeMap<String, BTreeSet<&'static str>>,
    seeds: BTreeSet<String>,
    downstream: BTreeSet<String>,
}

fn analyze(root: &Path, cfg: &Config, changes: &Changes) -> Result<Impact, String> {
    let files: BTreeSet<_> = crate::sources::files(root, &cfg.codemap.include_dirs)
        .into_iter()
        .filter(|file| affected_language(file).is_some())
        .collect();
    let mut modules = BTreeMap::<String, BTreeSet<&str>>::new();
    for file in &files {
        modules
            .entry(crate::deps::module_dir(file).into())
            .or_default()
            .insert(affected_language(file).unwrap());
    }
    let mut deps = crate::deps::affected_graph(root, &files, &cfg.codemap, |file| {
        std::fs::read_to_string(root.join(file)).ok()
    })?;
    let dirs = crate::sources::include_paths(root, &cfg.codemap.include_dirs);
    let in_scope = |file: &str| {
        let path = Path::new(file);
        affected_language(file).is_some() && crate::sources::includes_file(&dirs, path)
    };
    let mut original_files = BTreeSet::new();
    let mut original_go_manifests = BTreeSet::new();
    if let Some(baseline) = changes.baseline.as_deref().filter(|_| {
        changes
            .files
            .iter()
            .any(|file| in_scope(file) || manifest_language(file, cfg).is_some())
    }) {
        let entries = baseline_blobs(root, baseline, in_scope)?;
        original_files.extend(
            entries
                .keys()
                .filter(|file| affected_language(file).is_some())
                .cloned(),
        );
        original_go_manifests.extend(
            entries
                .keys()
                .filter(|file| file.rsplit('/').next() == Some("go.mod"))
                .cloned(),
        );
        let blobs =
            crate::gitdiff::read_blobs(root, &entries.values().map(String::as_str).collect())?;
        let original = crate::deps::affected_graph(root, &original_files, &cfg.codemap, |file| {
            entries.get(file).and_then(|oid| blobs.get(oid)).cloned()
        })?;
        for (target, dependents) in original.reverse_deps {
            deps.reverse_deps
                .entry(target)
                .or_default()
                .extend(dependents);
        }
    }
    let mut seeds = BTreeSet::new();
    for file in &changes.files {
        let dir = crate::deps::module_dir(file);
        if files.contains(file) || original_files.contains(file) {
            seeds.insert(dir.to_owned());
        }
        let Some(language) = manifest_language(file, cfg) else {
            continue;
        };
        let in_module = |module: &str| dir == "." || Path::new(module).starts_with(dir);
        for (module, languages) in &modules {
            if !languages.contains(language) || !in_module(module) {
                continue;
            }
            let nested_go = language == "go"
                && Path::new(module)
                    .ancestors()
                    .map(|dir| crate::gitdiff::normalized_path(&dir.to_string_lossy()))
                    .take_while(|ancestor| ancestor != dir)
                    .any(|ancestor| {
                        let manifest = format!("{ancestor}/go.mod");
                        root.join(&manifest).is_file() || original_go_manifests.contains(&manifest)
                    });
            if !nested_go {
                seeds.insert(module.clone());
            }
        }
        if language == "ts"
            && (file.ends_with("/package.json")
                || file == "package.json"
                || cfg.codemap.package_json.as_deref() == Some(file))
        {
            seeds.insert(dir.into());
            if root.join(file).is_file() {
                modules.entry(dir.into()).or_default().insert(language);
            }
        }
    }
    let downstream = deps.transitive_dependents(&seeds);
    Ok(Impact {
        modules,
        seeds,
        downstream,
    })
}

fn manifest_language(file: &str, cfg: &Config) -> Option<&'static str> {
    if cfg.codemap.package_json.as_deref() == Some(file) {
        return Some("ts");
    }
    let name = file.rsplit('/').next()?;
    match name {
        "go.mod" | "go.sum" => Some("go"),
        "Cargo.toml" | "Cargo.lock" => Some("rs"),
        "package.json" | "pnpm-lock.yaml" | "package-lock.json" => Some("ts"),
        "pyproject.toml" => Some("py"),
        name if name.starts_with("requirements") && name.ends_with(".txt") => Some("py"),
        _ => None,
    }
}

fn baseline_blobs(
    root: &Path,
    baseline: &str,
    in_scope: impl Fn(&str) -> bool,
) -> Result<BTreeMap<String, String>, String> {
    let tree = crate::gitdiff::git(root, &["ls-tree", "-r", "-z", baseline])?;
    let mut entries = BTreeMap::new();
    for record in tree
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let record = String::from_utf8_lossy(record);
        let (meta, file) = record.split_once('\t').ok_or("invalid git ls-tree entry")?;
        if file.rsplit('/').next() != Some("go.mod") && !in_scope(file) {
            continue;
        }
        let mut fields = meta.split_whitespace();
        let mode = fields.next();
        let kind = fields.next();
        if matches!(mode, Some("100644" | "100755")) && kind == Some("blob") {
            let id = fields.next().ok_or("missing git ls-tree blob ID")?;
            entries.insert(file.to_owned(), id.to_owned());
        }
    }
    Ok(entries)
}

fn affected_language(file: &str) -> Option<&'static str> {
    match crate::sources::extension(file) {
        "go" => Some("go"),
        "ts" | "tsx" | "mts" | "js" | "jsx" | "mjs" | "cjs" => Some("ts"),
        "py" => Some("py"),
        "rs" => Some("rs"),
        _ => None,
    }
}

pub fn is_test_path(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    crate::testhygiene::is_test(file)
        || name.contains(".test.")
        || name.contains(".spec.")
        || file
            .split('/')
            .any(|part| matches!(part, "tests" | "__tests__" | "e2e"))
}

fn coverage_signal(cfg: &Config, files: &BTreeSet<String>) -> Result<bool, String> {
    if files.iter().any(|file| is_test_path(file)) {
        return Ok(false);
    }
    let extra = crate::archlint::build_globset(&cfg.impact.security_paths)?;
    Ok(files.iter().any(|file| {
        cfg.codemap.openapi.as_deref() == Some(file)
            || cfg
                .codemap
                .migrations_dir
                .iter()
                .chain(
                    cfg.arch_lint
                        .sql_safety
                        .iter()
                        .filter_map(|sql| sql.migrations_dir.as_ref()),
                )
                .any(|dir| crate::sql::is_migration(file, dir))
            || extra.is_match(file)
            || security_path(file)
    }))
}

fn security_path(file: &str) -> bool {
    file.split('/').any(|part| {
        let stem = part.split('.').next().unwrap_or(part);
        part == ".env"
            || part.starts_with(".env.")
            || matches!(part, "CODEOWNERS" | "SECURITY.md")
            || stem.split(['-', '_']).any(|token| {
                matches!(
                    token.to_ascii_lowercase().as_str(),
                    "auth"
                        | "authz"
                        | "authn"
                        | "security"
                        | "secrets"
                        | "credentials"
                        | "rbac"
                        | "tls"
                )
            })
    })
}

pub fn run_impact(
    root: &Path,
    cfg: &Config,
    base_ref: Option<&str>,
    brief: bool,
) -> Result<(), String> {
    let changes = Changes::collect(root, base_ref)?;
    let changed_files = &changes.files;
    if changed_files.is_empty() {
        if brief {
            println!("# Impact brief\n\nNo changed files detected.");
        } else {
            println!("impact: no changed files detected");
        }
        return Ok(());
    }

    let Impact {
        seeds: changed_modules,
        downstream,
        ..
    } = analyze(root, cfg, &changes)?;

    // Match doc owners + domain AGENTS.md
    let mut docs_to_check = BTreeSet::new();
    for owner in &cfg.impact.doc_owners {
        let paths = crate::archlint::build_globset(&owner.paths)
            .map_err(|err| format!("impact.doc_owners: {err}"))?;
        if changed_files.iter().any(|file| paths.is_match(file)) {
            docs_to_check.extend(owner.docs.iter().cloned());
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

    let contracts = crate::contractdiff::collect(
        root,
        &cfg.codemap,
        changed_files,
        changes.baseline.as_deref(),
        brief,
    )?;
    if brief {
        for file in changed_files.iter().chain(downstream.iter()) {
            let mut dir = Path::new(file).parent();
            while let Some(parent) = dir {
                let candidate = parent.join("AGENTS.md");
                if root.join(&candidate).is_file() {
                    docs_to_check.insert(crate::gitdiff::normalized_path(
                        &candidate.to_string_lossy(),
                    ));
                }
                dir = parent.parent();
            }
        }
        let refs = DocRefs::new(root, &cfg.codemap);
        for file in changed_files.iter().chain(docs_to_check.clone().iter()) {
            if let Ok(content) = std::fs::read_to_string(root.join(file)) {
                docs_to_check.extend(refs.referenced_adrs(&content).cloned());
            }
        }
        println!("# Impact brief\n\n## Summary\n\n{} changed file(s), {} changed module(s), {} downstream module(s).",
            changed_files.len(), changed_modules.len(), downstream.len());
        list("Changed files", changed_files, 20);
        list("Changed modules", &changed_modules, 20);
        list("Transitive blast radius", &downstream, 20);
        print_contracts(&contracts, true);
        if coverage_signal(cfg, changed_files)? {
            println!("\n### Test Coverage Signal\n\nContract or security-sensitive files changed with no test files in the diff.");
        }
        let mut critical = BTreeSet::new();
        if let Some(size) = &cfg.arch_lint.file_size {
            for file in changed_files {
                let allowed = size.allow_max.get(file);
                let Some(limit) = crate::archlint::file_size_budget(file, &cfg.codemap, size, true)
                else {
                    continue;
                };
                if let Ok(src) = std::fs::read_to_string(root.join(file)) {
                    let lines = src.lines().count();
                    if allowed.is_some() || lines as f64 >= limit as f64 * 0.85 {
                        critical.insert(format!("{file} ({lines}/{limit} lines)"));
                    }
                }
            }
        }
        list("Size-critical files in diff", &critical, 20);
        if api_touched {
            list("Frontend API consumers", &frontend_consumers, 20);
        }
        list("Required Reading", &docs_to_check, 20);
        return Ok(());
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

    if !contracts.is_empty() {
        print_contracts(&contracts, false);
    }
    Ok(())
}

fn list(title: &str, values: &BTreeSet<String>, limit: usize) {
    println!("\n### {title}\n");
    if values.is_empty() {
        println!("None.");
    }
    for value in values.iter().take(limit) {
        println!("- {value}");
    }
    if values.len() > limit {
        println!("- … and {} more", values.len() - limit);
    }
}

fn print_contracts(contracts: &[(String, Vec<String>)], brief: bool) {
    if brief {
        println!("\n## Contract Changes\n");
    } else {
        println!("\nContract changes:");
    }
    if contracts.is_empty() {
        println!("None.");
    }
    for (title, items) in contracts {
        if brief {
            println!("\n### {title}\n");
        } else {
            println!("  {title}:");
        }
        if items.is_empty() {
            println!("  No tracked contract changes.");
        }
        let truncated = items
            .last()
            .is_some_and(|last| last == crate::openapidiff::TRUNCATED);
        let items = &items[..items.len() - usize::from(truncated)];
        let limit = if brief { items.len() } else { 6 };
        for item in items.iter().take(limit) {
            // Dependency specs are already URL-sanitized by contractdiff. Retain
            // nonsensitive query fields such as the release or mode selector.
            let safe = if title == crate::contractdiff::DEPENDENCIES {
                crate::seclint::redact_tokens(item)
            } else {
                crate::seclint::redact(item)
            };
            if brief {
                let prefix = if item.starts_with("  ") { "  " } else { "" };
                println!("{prefix}- {}", safe.trim());
            } else {
                println!("    {safe}");
            }
        }
        if items.len() > limit {
            println!("    ... +{} more", items.len() - limit);
        }
        if truncated {
            println!("    {}", crate::openapidiff::TRUNCATED);
        }
    }
}
