mod archlint;
mod atomicfile;
mod audit;
mod codemap;
mod commentlint;
mod config;
mod contractdiff;
mod deps;
mod doclint;
mod docrefs;
mod doctor;
mod duplint;
mod enumsync;
mod envsync;
mod extractors;
mod frontend;
mod gitdiff;
mod gitignore;
mod gobindings;
mod hook;
mod impact;
mod indexer;
mod init;
mod onboarding;
mod openapidiff;
mod querykeys;
mod ratchet;
mod releasenotes;
mod report;
mod routeguards;
mod seclint;
mod sources;
mod sql;
mod sqlsafety;
mod testhygiene;

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "repokit",
    version,
    about = "Universal polyglot codemap, doc-lint, arch-lint, audit, init, impact, symbol search, and dev doctor"
)]
struct Cli {
    /// Path to .repokit.toml (defaults to searching current and parent dirs)
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Args)]
struct ChangedBase {
    /// Git base for checks configured with only_changed
    #[arg(long, visible_alias = "changed-base")]
    base: Option<String>,
}

#[derive(Args)]
struct CheckOptions {
    #[command(flatten)]
    changed: ChangedBase,
    #[command(flatten)]
    report: report::Options,
}

#[derive(Subcommand)]
enum Commands {
    /// Auto-detect stack and bootstrap .repokit.toml, AGENTS.md, hooks, and CODEMAP.md
    Init {
        /// Overwrite existing .repokit.toml
        #[arg(long)]
        force: bool,
    },
    /// Generate or verify the repository CODEMAP.md
    Codemap {
        /// Fail with non-zero exit if the file on disk differs from generated output
        #[arg(long)]
        check: bool,
        /// Override output path relative to repo root
        #[arg(long)]
        output: Option<String>,
    },
    /// Validate documentation links, line-ref rules, AGENTS.md budgets, and live code anchors
    DocLint(report::Options),
    /// Enforce architectural import boundaries, forbidden patterns, and god-file size budgets
    ArchLint(CheckOptions),
    /// Run all CI checks in one shot: codemap --check + doc-lint + arch-lint
    Check {
        #[command(flatten)]
        options: CheckOptions,
        /// Regenerate CODEMAP.md before running the checks
        #[arg(long)]
        fix: bool,
    },
    /// Regenerate CODEMAP.md and immediately run doc-lint + arch-lint
    Sync {
        #[command(flatten)]
        options: CheckOptions,
        /// Tighten per-file size allowances after writing CODEMAP.md
        #[arg(long)]
        ratchet: bool,
    },
    /// Tighten per-file size allowances in the configuration
    Ratchet {
        /// Check for possible reductions without writing
        #[arg(long)]
        check: bool,
    },
    /// Git merge driver for generated CODEMAP.md
    MergeCodemap {
        /// Git's temporary file for the common ancestor (%O)
        base: PathBuf,
        /// Git's temporary file for the current side (%A)
        ours: PathBuf,
        /// Git's temporary file for the incoming side (%B)
        theirs: PathBuf,
        /// Regenerate from the current source tree into this file (standalone mode)
        output: Option<PathBuf>,
    },
    /// Install a Git pre-commit hook in the current worktree
    InstallHooks {
        /// Regenerate and stage CODEMAP.md after a successful check
        #[arg(long)]
        sync: bool,
        /// Replace existing hooksPath or a handwritten pre-commit hook
        #[arg(long)]
        force: bool,
    },
    #[command(hide = true)]
    HookPreCommit {
        #[arg(long)]
        sync: bool,
    },
    /// Run Stop-hook handler for Antigravity, Claude Code, or Codex
    HookStop {
        /// Hook protocol format: agy, claude, or codex
        #[arg(long, default_value = "agy")]
        format: String,
        /// Auto-regenerate CODEMAP.md instead of failing on stale map
        #[arg(long)]
        sync: bool,
    },
    /// Non-blocking checklist of missing repo hygiene, AGENTS.md coverage, hooks, and CI
    Audit,
    /// Show changed modules, downstream blast radius, frontend consumers, and docs to review
    Impact {
        /// Git base ref for diff (e.g. origin/main)
        #[arg(long)]
        base: Option<String>,
        /// Render a Markdown review brief with contract changes
        #[arg(long)]
        brief: bool,
        /// Print only affected test target paths
        #[arg(long, conflicts_with = "brief")]
        affected: bool,
        /// Select the language and path syntax for affected test targets
        #[arg(long, value_enum, requires = "affected")]
        affected_format: Option<impact::AffectedFormat>,
    },
    /// Search exported and top-level symbols in the live tree-sitter index
    Symbols {
        /// Case-insensitive substring or exact symbol name
        query: String,
        /// Maximum number of matches to print
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Check required and optional developer/agent tools on this machine
    Doctor,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(err) = run(cli) {
        eprintln!("repokit: {}", seclint::redact(&err));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(cli: Cli) -> Result<(), String> {
    if let Commands::Init { force } = cli.command {
        let root = std::env::current_dir().map_err(|e| format!("cannot get cwd: {e}"))?;
        init::run_init(&root, force)?;
        let cfg_path = root.join(".repokit.toml");
        if cfg_path.is_file() {
            let cfg = config::load_config(&cfg_path)?;
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            let output = atomicfile::project_path(&root, std::path::Path::new(&cfg.codemap.output))
                .map_err(|err| format!("failed to write {}: {err}", cfg.codemap.output))?;
            let preserve = !force
                && match std::fs::read_to_string(&output) {
                    Ok(content) => !codemap::is_generated(&content),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                    Err(err) => return Err(format!("cannot read {}: {err}", output.display())),
                };
            if preserve {
                println!("init: preserved existing {}", cfg.codemap.output);
            } else {
                codemap::run_codemap(&root, &cfg, &index, &dep_graph, None, false)?;
            }
            println!();
            audit::run_audit(&root, &cfg, &index, &dep_graph)?;
        }
        return Ok(());
    }

    if let Commands::MergeCodemap {
        ours,
        theirs,
        output: None,
        ..
    } = &cli.command
    {
        return codemap::merge_driver(ours, theirs);
    }

    if let Commands::HookStop { format, sync } = &cli.command {
        let format = hook::HookFormat::parse(format)?;
        return hook::run_hook_stop(cli.config.as_deref(), format, *sync);
    }

    if let Commands::InstallHooks { sync, force } = cli.command {
        let git_root = hook::worktree_root()?;
        let (project_root, cfg, explicit) =
            hook::pre_commit_config(&git_root, cli.config.as_deref())?;
        hook::map_path(&git_root, &project_root, &cfg.codemap.output)?;
        return hook::install(&git_root, explicit.as_deref(), sync, force);
    }

    if let Commands::HookPreCommit { sync } = cli.command {
        let git_root = hook::worktree_root()?;
        let (project_root, cfg, _) = hook::pre_commit_config(&git_root, cli.config.as_deref())?;
        let map = hook::map_path(&git_root, &project_root, &cfg.codemap.output)?;
        if sync {
            gitdiff::reject_case_collision(&git_root, &map)?;
        }
        let options = CheckOptions {
            changed: ChangedBase { base: None },
            report: report::Options::default(),
        };
        let rendered = run_checks(&project_root, &cfg, &options, !sync, None)?;
        if sync {
            hook::stage_map(&git_root, &map, rendered.as_bytes())?;
        }
        return Ok(());
    }

    let (root, cfg_path) = config::find_repo_root(cli.config.as_deref())?;
    let cfg = config::load_config(&cfg_path)?;

    match cli.command {
        Commands::Init { .. } => unreachable!(),
        Commands::Codemap { check, output } => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            codemap::run_codemap(&root, &cfg, &index, &dep_graph, output.as_deref(), check)
        }
        Commands::DocLint(options) => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            if options.legacy() {
                doclint::run_doc_lint(&root, &cfg, &index)
            } else {
                let (count, issues) = doclint::collect_doc_lint_issues(&root, &cfg, &index)?;
                let status = format!(
                    "doc-lint: {count} doc(s) checked (symbols indexed: {})",
                    index.symbol_names.len()
                );
                options.emit(&root, "doc-lint", &issues, &[status])
            }
        }
        Commands::ArchLint(options) => {
            if options.report.is_text() {
                archlint::print_ratchet_hints(&root, cfg.arch_lint.file_size.as_ref())?;
            }
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            let base = options.changed.base.as_deref();
            if options.report.legacy() {
                archlint::run_arch_lint(
                    &root,
                    &cfg.arch_lint,
                    &cfg.codemap,
                    &dep_graph,
                    base,
                    &cfg.frontend.api_scan_dirs,
                )
            } else {
                let issues = arch_issues(&root, &cfg, &dep_graph, base)?;
                let status = arch_status(&issues);
                options.report.emit(&root, "arch-lint", &issues, &[status])
            }
        }
        Commands::Check { options, fix } => run_checks(&root, &cfg, &options, !fix, None).map(drop),
        Commands::Sync { options, ratchet } => {
            run_checks(&root, &cfg, &options, false, ratchet.then_some(&cfg_path)).map(drop)
        }
        Commands::Ratchet { check } => ratchet::run(&root, &cfg_path, &cfg, check, false),
        Commands::MergeCodemap {
            base: _,
            ours: _,
            theirs: _,
            output,
        } => codemap::merge_codemap(&root, &cfg, &output.expect("driver mode handled above")),
        Commands::Audit => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            audit::run_audit(&root, &cfg, &index, &dep_graph)
        }
        Commands::Impact {
            base,
            brief,
            affected,
            affected_format,
        } => {
            if affected {
                return impact::run_affected(
                    &root,
                    &cfg,
                    base.as_deref(),
                    affected_format.unwrap_or_default(),
                );
            }
            impact::run_impact(&root, &cfg, base.as_deref(), brief)
        }
        Commands::Symbols { query, limit } => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let q = query.to_lowercase();
            let mut matches: Vec<_> = index
                .all_symbols
                .iter()
                .filter(|s| s.name.to_lowercase().contains(&q))
                .collect();
            matches.sort_by(|a, b| {
                let a_exact = a.name.to_lowercase() == q;
                let b_exact = b.name.to_lowercase() == q;
                b_exact
                    .cmp(&a_exact)
                    .then_with(|| b.exported.cmp(&a.exported))
                    .then_with(|| a.name.cmp(&b.name))
            });
            if matches.is_empty() {
                println!("no symbols matching `{query}`");
                return Ok(());
            }
            for sym in matches.iter().take(limit) {
                let vis = if sym.exported { "pub" } else { "priv" };
                println!(
                    "{:<6} {:<4} {:<36} {}:{}",
                    sym.kind.short_label(),
                    vis,
                    sym.name,
                    sym.file,
                    sym.line
                );
            }
            if matches.len() > limit {
                println!(
                    "... and {} more (pass --limit to see more)",
                    matches.len() - limit
                );
            }
            Ok(())
        }
        Commands::Doctor => doctor::run_doctor(&cfg.doctor),
        Commands::HookStop { .. }
        | Commands::InstallHooks { .. }
        | Commands::HookPreCommit { .. } => unreachable!(),
    }
}

fn run_checks(
    root: &std::path::Path,
    cfg: &config::Config,
    options: &CheckOptions,
    check: bool,
    ratchet_path: Option<&std::path::Path>,
) -> Result<String, String> {
    if check && options.report.is_text() {
        archlint::print_ratchet_hints(root, cfg.arch_lint.file_size.as_ref())?;
    }
    let index = indexer::build_index(root, &cfg.codemap)?;
    let deps = deps::build_dep_graph(root, &cfg.codemap, &index)?;
    let base = options.changed.base.as_deref();
    let command = if check { "check" } else { "sync" };
    let mode = if check {
        codemap::Mode::Check
    } else {
        codemap::Mode::Sync
    };
    let codemap = codemap::codemap_status(root, cfg, &index, &deps, None, mode);
    let ratcheted;
    let cfg = if let Some(path) = ratchet_path {
        if let Err(error) = codemap {
            return Err(error);
        }
        ratchet::run(root, path, cfg, false, !options.report.legacy())?;
        ratcheted = config::load_config(path)?;
        &ratcheted
    } else {
        cfg
    };
    if !options.report.legacy() {
        let mut issues = Vec::new();
        let mut statuses = Vec::new();
        let rendered = match codemap? {
            Ok(map) => {
                statuses.push(map.status);
                map.rendered
            }
            Err(issue) => {
                issues.push(issue);
                String::new()
            }
        };
        let (count, docs) = doclint::collect_doc_lint_issues(root, cfg, &index)?;
        statuses.push(format!(
            "doc-lint: {count} doc(s) checked (symbols indexed: {})",
            index.symbol_names.len()
        ));
        issues.extend(docs);
        let arch = arch_issues(root, cfg, &deps, base)?;
        statuses.push(arch_status(&arch));
        issues.extend(arch);
        issues.extend(releasenotes::check(root, cfg, base)?);
        let tours = onboarding::check(root, &cfg.onboarding_tours)?;
        statuses.extend(tours.status);
        issues.extend(tours.issues);
        options.report.emit(root, command, &issues, &statuses)?;
        return Ok(rendered);
    }
    let mut failed = Vec::new();
    let rendered = match codemap.and_then(|status| status.map_err(|issue| issue.detail)) {
        Ok(map) => {
            println!("{}", map.status);
            map.rendered
        }
        Err(error) if !check => return Err(error),
        Err(error) => {
            eprintln!("repokit: {}", seclint::redact(&error));
            failed.push("codemap");
            String::new()
        }
    };
    if let Err(error) = doclint::run_doc_lint(root, cfg, &index) {
        eprintln!("repokit: {}", seclint::redact(&error));
        failed.push("doc-lint");
    }
    if let Err(error) = archlint::run_arch_lint(
        root,
        &cfg.arch_lint,
        &cfg.codemap,
        &deps,
        base,
        &cfg.frontend.api_scan_dirs,
    ) {
        eprintln!("repokit: {}", seclint::redact(&error));
        failed.push("arch-lint");
    }
    if let Some(issue) = releasenotes::check(root, cfg, base)? {
        eprintln!("{}", seclint::redact(&issue.text()));
        if issue.severity == report::Severity::Error {
            failed.push("release-notes");
        }
    }
    let tours = onboarding::check(root, &cfg.onboarding_tours)?;
    if let Some(status) = tours.status {
        println!("{status}");
    }
    for issue in &tours.issues {
        eprintln!("{}", seclint::redact(&issue.text()));
    }
    if tours
        .issues
        .iter()
        .any(|issue| issue.severity == report::Severity::Error)
    {
        failed.push("onboarding-tours");
    }
    if failed.is_empty() {
        return Ok(rendered);
    }
    Err(format!("{command} failed: {}", failed.join(", ")))
}

fn arch_status(issues: &[report::ReportIssue]) -> String {
    let warnings = report::warning_count(issues);
    format!(
        "arch-lint: {} violation(s){}",
        issues.len() - warnings,
        report::warning_suffix(warnings)
    )
}

fn arch_issues(
    root: &std::path::Path,
    cfg: &config::Config,
    deps: &deps::DepGraph,
    base: Option<&str>,
) -> Result<Vec<report::ReportIssue>, String> {
    Ok(archlint::collect_arch_violations(
        root,
        &cfg.arch_lint,
        &cfg.codemap,
        deps,
        base,
        &cfg.frontend.api_scan_dirs,
    )?
    .into_iter()
    .map(report::ReportIssue::from)
    .collect())
}
