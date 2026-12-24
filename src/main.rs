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
mod envsync;
mod extractors;
mod frontend;
mod gitdiff;
mod hook;
mod impact;
mod indexer;
mod init;
mod openapidiff;
mod ratchet;
mod sql;
mod sqlsafety;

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
    DocLint,
    /// Enforce architectural import boundaries, forbidden patterns, and god-file size budgets
    ArchLint(ChangedBase),
    /// Run all CI checks in one shot: codemap --check + doc-lint + arch-lint
    Check(ChangedBase),
    /// Regenerate CODEMAP.md and immediately run doc-lint + arch-lint
    Sync {
        #[command(flatten)]
        changed: ChangedBase,
        /// Tighten per-file size allowances before regenerating CODEMAP.md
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
        eprintln!("repokit: {err}");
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
            codemap::run_codemap(&root, &cfg, &index, &dep_graph, None, false)?;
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

    let (root, cfg_path) = config::find_repo_root(cli.config.as_deref())?;
    let cfg = config::load_config(&cfg_path)?;

    match cli.command {
        Commands::Init { .. } => unreachable!(),
        Commands::Codemap { check, output } => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            codemap::run_codemap(&root, &cfg, &index, &dep_graph, output.as_deref(), check)
        }
        Commands::DocLint => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            doclint::run_doc_lint(&root, &cfg, &index)
        }
        Commands::ArchLint(changed) => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            archlint::run_arch_lint(
                &root,
                &cfg.arch_lint,
                &cfg.codemap,
                &dep_graph,
                changed.base.as_deref(),
            )
        }
        Commands::Check(changed) => run_checks(&root, &cfg, changed.base.as_deref(), true),
        Commands::Sync { changed, ratchet } => {
            if ratchet {
                ratchet::run(&root, &cfg_path, &cfg, false)?;
            }
            let cfg = if ratchet {
                config::load_config(&cfg_path)?
            } else {
                cfg
            };
            run_checks(&root, &cfg, changed.base.as_deref(), false)
        }
        Commands::Ratchet { check } => ratchet::run(&root, &cfg_path, &cfg, check),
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
        Commands::Impact { base, brief } => {
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            let known: std::collections::BTreeSet<String> = index.modules.keys().cloned().collect();
            impact::run_impact(&root, &cfg, &known, &dep_graph, base.as_deref(), brief)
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
        Commands::HookStop { format, sync } => {
            let fmt = hook::HookFormat::parse(&format)?;
            let index = indexer::build_index(&root, &cfg.codemap)?;
            let dep_graph = deps::build_dep_graph(&root, &cfg.codemap, &index)?;
            let ok = hook::run_hook_stop(&root, &cfg, &index, &dep_graph, fmt, sync)?;
            if !ok {
                return Err("hook-stop failed".to_string());
            }
            Ok(())
        }
    }
}

fn run_checks(
    root: &std::path::Path,
    cfg: &config::Config,
    base: Option<&str>,
    check: bool,
) -> Result<(), String> {
    let index = indexer::build_index(root, &cfg.codemap)?;
    let deps = deps::build_dep_graph(root, &cfg.codemap, &index)?;
    let codemap = codemap::run_codemap(root, cfg, &index, &deps, None, check);
    if !check && codemap.is_err() {
        return codemap;
    } else if let Err(error) = &codemap {
        eprintln!("repokit: {error}");
    }
    let mut failed = Vec::new();
    if check && codemap.is_err() {
        failed.push("codemap");
    }
    if let Err(error) = doclint::run_doc_lint(root, cfg, &index) {
        eprintln!("repokit: {error}");
        failed.push("doc-lint");
    }
    if let Err(error) = archlint::run_arch_lint(root, &cfg.arch_lint, &cfg.codemap, &deps, base) {
        eprintln!("repokit: {error}");
        failed.push("arch-lint");
    }
    if failed.is_empty() {
        return Ok(());
    }
    let command = if check { "check" } else { "sync" };
    Err(format!("{command} failed: {}", failed.join(", ")))
}
