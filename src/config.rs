use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
pub struct Config {
    pub project: ProjectConfig,
    #[serde(default)]
    pub codemap: CodemapConfig,
    #[serde(default)]
    pub frontend: FrontendConfig,
    #[serde(default)]
    pub doc_lint: DocLintConfig,
    #[serde(default)]
    pub arch_lint: ArchLintConfig,
    #[serde(default)]
    pub impact: ImpactConfig,
    #[serde(default)]
    pub doctor: DoctorConfig,
}

#[derive(Debug, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    #[serde(default)]
    pub summary: String,
}

#[derive(Debug, Deserialize)]
pub struct CodemapConfig {
    #[serde(default = "default_output")]
    pub output: String,
    #[serde(default = "default_max_symbols")]
    pub max_symbols_per_module: usize,
    #[serde(default)]
    pub include_dirs: Vec<String>,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    #[serde(default)]
    pub openapi: Option<String>,
    #[serde(default)]
    pub extra_routes_dirs: Vec<String>,
    #[serde(default)]
    pub migrations_dir: Option<String>,
    #[serde(default)]
    pub adrs_dir: Option<String>,
    #[serde(default)]
    pub adrs_min_id: Option<u32>,
    #[serde(default)]
    pub adrs_archive_note: Option<String>,
    #[serde(default)]
    pub env_file: Option<String>,
    #[serde(default)]
    pub package_json: Option<String>,
    #[serde(default = "default_true")]
    pub show_module_deps: bool,
    #[serde(default = "default_true")]
    pub strip_dead_doc_refs: bool,
    #[serde(default)]
    pub module_notes: BTreeMap<String, String>,
    #[serde(default)]
    pub domain_docs: Vec<DomainDoc>,
}

impl Default for CodemapConfig {
    fn default() -> Self {
        Self {
            output: default_output(),
            max_symbols_per_module: default_max_symbols(),
            include_dirs: Vec::new(),
            exclude_patterns: Vec::new(),
            openapi: None,
            extra_routes_dirs: Vec::new(),
            migrations_dir: None,
            adrs_dir: None,
            adrs_min_id: None,
            adrs_archive_note: None,
            env_file: None,
            package_json: None,
            show_module_deps: true,
            strip_dead_doc_refs: true,
            module_notes: BTreeMap::new(),
            domain_docs: Vec::new(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct FrontendConfig {
    #[serde(default)]
    pub routes_file: Option<String>,
    #[serde(default)]
    pub primitives_files: Vec<String>,
    #[serde(default)]
    pub token_files: Vec<String>,
    #[serde(default)]
    pub api_scan_dirs: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct DomainDoc {
    pub path: String,
    pub role: String,
}

#[derive(Debug, Deserialize)]
pub struct DocLintConfig {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default = "default_true")]
    pub forbid_line_refs: bool,
    #[serde(default = "default_true")]
    pub check_relative_links: bool,
    #[serde(default = "default_true")]
    pub check_anchors: bool,
    #[serde(default = "default_true")]
    pub check_backtick_paths: bool,
    #[serde(default)]
    pub max_agents_lines: Option<usize>,
    #[serde(default)]
    pub max_domain_agents_lines: Option<usize>,
}

impl Default for DocLintConfig {
    fn default() -> Self {
        Self {
            include: Vec::new(),
            forbid_line_refs: true,
            check_relative_links: true,
            check_anchors: true,
            check_backtick_paths: true,
            max_agents_lines: None,
            max_domain_agents_lines: None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ArchLintConfig {
    #[serde(default)]
    pub rules: Vec<ArchRule>,
    #[serde(default)]
    pub file_size: Option<FileSizeConfig>,
    #[serde(default)]
    pub comments: Option<CommentLintConfig>,
    #[serde(default)]
    pub forbid_cycles: bool,
    #[serde(default)]
    pub allow_cycle_modules: Vec<String>,
    #[serde(default)]
    pub allow_cycle_edges: Vec<String>,
    #[serde(default)]
    pub sql_safety: Option<SqlSafetyConfig>,
    #[serde(default)]
    pub env_sync: Option<EnvSyncConfig>,
    #[serde(default)]
    pub duplicates: Option<DuplicateLintConfig>,
    #[serde(default)]
    pub test_hygiene: Option<crate::testhygiene::Config>,
    #[serde(default)]
    pub security: Option<crate::seclint::Config>,
    #[serde(default)]
    pub query_keys: Option<crate::querykeys::Config>,
    #[serde(default)]
    pub enum_sync: Vec<crate::enumsync::EnumSyncRule>,
    #[serde(default)]
    pub route_guards: Vec<crate::routeguards::RouteGuardRule>,
}

#[derive(Debug, Deserialize)]
pub struct SqlSafetyConfig {
    #[serde(default)]
    pub migrations_dir: Option<String>,
    #[serde(default = "default_true")]
    pub forbid_not_null_without_default: bool,
    #[serde(default = "default_true")]
    pub forbid_drop_table: bool,
    #[serde(default = "default_true")]
    pub forbid_drop_column: bool,
    #[serde(default = "default_true")]
    pub forbid_index_without_concurrently: bool,
    #[serde(default = "default_true")]
    pub forbid_alter_column_type: bool,
    #[serde(default)]
    pub allow_files: Vec<String>,
    #[serde(default)]
    pub only_changed: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct EnvSyncConfig {
    #[serde(default)]
    pub env_file: Option<String>,
    #[serde(default)]
    pub ignore: Vec<String>,
    #[serde(default)]
    pub allow_files: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct DuplicateLintConfig {
    #[serde(default = "default_dup_min_lines")]
    pub min_lines: usize,
    #[serde(default)]
    pub normalize_literals: bool,
    #[serde(default = "default_one_f64")]
    pub similarity: f64,
    #[serde(default)]
    pub allow_files: Vec<String>,
}

impl Default for DuplicateLintConfig {
    fn default() -> Self {
        Self {
            min_lines: default_dup_min_lines(),
            normalize_literals: false,
            similarity: default_one_f64(),
            allow_files: Vec::new(),
        }
    }
}

fn default_one_f64() -> f64 {
    1.0
}

fn default_dup_min_lines() -> usize {
    18
}

#[derive(Debug, Default, Deserialize)]
pub struct CommentLintConfig {
    #[serde(default)]
    pub max_block_lines: Option<usize>,
    #[serde(default)]
    pub forbid_banners: bool,
    #[serde(default)]
    pub check_doc_refs: bool,
    #[serde(default)]
    pub forbid_commented_code: bool,
    #[serde(default)]
    pub only_changed: bool,
    #[serde(default)]
    pub only_changed_base: Option<String>,
    #[serde(default)]
    pub require_inline_tags: Vec<String>,
    #[serde(default)]
    pub allow_files: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct FileSizeConfig {
    pub max_lines: usize,
    #[serde(default = "default_true")]
    pub strict_ratchet: bool,
    #[serde(default)]
    pub exclude_patterns: Vec<String>,
    #[serde(default)]
    pub allow_max: BTreeMap<String, usize>,
}

#[derive(Debug, Deserialize)]
pub struct ArchRule {
    pub name: String,
    pub from: Vec<String>,
    #[serde(default)]
    pub forbid_imports: Vec<String>,
    #[serde(default)]
    pub forbid_pattern: Option<String>,
    #[serde(default)]
    pub allow_files: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct ImpactConfig {
    #[serde(default)]
    pub doc_owners: Vec<DocOwner>,
    #[serde(default)]
    pub security_paths: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct DocOwner {
    pub paths: Vec<String>,
    pub docs: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct DoctorConfig {
    #[serde(default)]
    pub tools: Vec<ToolCheck>,
}

#[derive(Debug, Deserialize)]
pub struct ToolCheck {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub version_args: Vec<String>,
    #[serde(default)]
    pub hint: String,
}

fn default_output() -> String {
    "docs/CODEMAP.md".to_string()
}

fn default_max_symbols() -> usize {
    10
}

pub(crate) fn default_true() -> bool {
    true
}

pub fn find_repo_root(explicit_config: Option<&Path>) -> Result<(PathBuf, PathBuf), String> {
    if let Some(cfg) = explicit_config {
        let abs = fs::canonicalize(cfg)
            .map_err(|e| format!("cannot open config {}: {e}", cfg.display()))?;
        let root = abs
            .parent()
            .ok_or_else(|| format!("config path has no parent: {}", abs.display()))?
            .to_path_buf();
        return Ok((root, abs));
    }

    let mut dir = std::env::current_dir().map_err(|e| format!("cannot get cwd: {e}"))?;
    loop {
        let candidate = dir.join(".repokit.toml");
        if candidate.is_file() {
            return Ok((dir, candidate));
        }
        if !dir.pop() {
            return Err(
                "could not find .repokit.toml in current or parent directories".to_string(),
            );
        }
    }
}

pub fn load_config(path: &Path) -> Result<Config, String> {
    let raw =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let mut config: Config =
        toml::from_str(&raw).map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    let normalize = |path: &mut Option<String>| {
        if let Some(path) = path {
            *path = crate::gitdiff::repo_path(path).to_owned();
        }
    };
    normalize(&mut config.codemap.openapi);
    normalize(&mut config.codemap.package_json);
    normalize(&mut config.codemap.env_file);
    normalize(&mut config.codemap.migrations_dir);
    if let Some(sql) = &mut config.arch_lint.sql_safety {
        normalize(&mut sql.migrations_dir);
    }
    Ok(config)
}
