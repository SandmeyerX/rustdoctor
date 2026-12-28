use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Args, Parser, Subcommand};
use doctor_core::archive::catalog::read_catalog;
use doctor_core::archive::site::{SiteBuildOptions, build_site};
use doctor_core::archive::{
    AddRootOptions, ArchiveRootSyncReport, ArchiveSyncOptions, ArchiveTranslateOptions,
    ArchiveUpdateOptions, add_root, archive_status, map_archive_root, project_dir_for_root,
    sync_archive, translate_archive_with, update_archive,
};
use doctor_core::map::TranslationRecord;
use doctor_core::project::map::{ProjectMapOptions, map_project};
use doctor_core::project::review::{
    ReviewClearOptions, ReviewEntry, ReviewListOptions, ReviewSetOptions, ReviewState,
    ReviewTranslationInput, review_clear, review_list, review_set,
};
use doctor_core::project::sync::{SyncReport, TargetOverrides, init_project, sync_project};
use doctor_core::project::translate::{
    ProjectTranslateOptions, TranslateProgress, translate_project_with,
};
use doctor_core::project::{
    DepMode, DepsConfig, absolute_path, path_to_stored, preview_text, project_status,
};
use doctor_core::translate::{HyMT2Translator, MockTranslator, OpenAiTranslator, Translator};
use doctor_core::{bench, builtin_docs, extract, html, map, md, translate};
use indicatif::{ProgressBar, ProgressStyle};

const DEFAULT_BACKEND: &str = "mock";
const DEFAULT_EDITION: &str = "2021";
const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:8080/v1/chat/completions";
const DEFAULT_MODEL: &str = "local";
const DEFAULT_TEMPERATURE: &str = "0.2";
const DEFAULT_MAX_TOKENS: &str = "4096";
const DEFAULT_MAX_CHARS: &str = "6000";
const DEFAULT_PREFIX: &str = "【译】";

const TOP_LEVEL_AFTER_HELP: &str = "\
Backends:
  mock       prefix each prose line with 【译】
  openai     POST to an OpenAI-compatible /v1/chat/completions endpoint
  hy2-mt     POST to a Hy-MT compatible /v1/chat/completions endpoint

Interrupt:
  Ctrl+C finishes the current item, saves completed translations, and exits with code 130.
  Press Ctrl+C again to exit immediately.";

const PROJECT_USAGE: &str = "\
rustdoctor project <init|sync|translate|status|map|review> [options]

project init --manifest-path <Cargo.toml> --package <package-spec> --out <project-dir>
  [--deps none|auto|all|list] [--no-deps | --all-deps] [--dep <name[@version]>]...
  [--features <a,b>] [--all-features] [--no-default-features]
  [--target <triple>] [--toolchain <toolchain>] [--rustdoc <path>] [--target-dir <dir>]

project sync --project <project-dir>
  [--manifest-path ...] [--package ...] [--deps ...] [--dep ...] [--no-deps | --all-deps]
  [--features ...] [--all-features] [--no-default-features]
  [--target ...] [--toolchain ...] [--rustdoc ...] [--target-dir ...] [--force]

project translate --project <project-dir> --backend mock|openai|hy2-mt
  [--crate <name[@version]|crate_key>]... [--force] [--limit N] [--max-chars 6000]
  [--endpoint <url>] [--model <name>] [--api-key <key>]
  [--temperature <f>] [--max-tokens <n>] [--prefix <text>]

project status --project <project-dir> [--json] [--all-crates]

project map --project <project-dir> [--out <map.json>] [--strict]

project review list --project <project-dir> [--crate <spec>]
  [--state active|stale|obsolete|conflict|pending|error|all] [--json]
project review set --project <project-dir> --crate <spec> --item <path-or-item_id>
  [--kind <kind>] (--translation <text> | --translation-file <file> | --stdin | --accept-auto)
  [--note <text>]
project review clear --project <project-dir> --crate <spec> --item <path-or-item_id>
  [--kind <kind>] [--source-hash <hash>]";

const REVIEW_USAGE: &str = "\
rustdoctor project review <list|set|clear> [options]

project review list --project <project-dir> [--crate <spec>]
  [--state active|stale|obsolete|conflict|pending|error|all] [--json]

project review set --project <project-dir> --crate <spec> --item <path-or-item_id>
  [--kind <kind>]
  (--translation <text> | --translation-file <file> | --stdin | --accept-auto)
  [--note <text>]

project review clear --project <project-dir> --crate <spec> --item <path-or-item_id>
  [--kind <kind>] [--source-hash <hash>]";

const ARCHIVE_USAGE: &str = "\
rustdoctor archive <add|update|sync|translate|status|review|map|site> [options]

archive add <crate>[@version] [--features <a,b>]... [--all-features] [--no-default-features]
  [--deps auto|none|all|list] [--dep <name[@version]>]... [--publish | --no-publish]
archive update [--crate <name[@version]>]... [--dry-run]
archive sync [--crate <name[@version]>]... [--force]
archive translate [--root <root>]... [--crate <name[@version]|crate_key>]...
  [--backend mock|openai|hy2-mt] [--force] [--limit N] [--max-chars 6000]
  [--endpoint <url>] [--model <name>] [--api-key <key>] [--temperature <f>]
  [--max-tokens <n>] [--prefix <text>]
archive status [--json] [--all-crates]
archive review list|set|clear [same options as `project review`, with --root <root>]
archive map --root <root> --out <map.json> [--strict]
archive site build --out <site-dir> [--root <root>]... [--versions latest|all|...]
  [--base-path <path>] [--rustdoc <path>]

All archive subcommands accept --archive <dir> (defaults to the current directory).";

const ARCHIVE_REVIEW_USAGE: &str = "\
rustdoctor archive review <list|set|clear> [options]

archive review list [--archive <dir>] [--root <root>] [--crate <spec>]
  [--state active|stale|obsolete|conflict|pending|error|all] [--json]

archive review set [--archive <dir>] [--root <root>] --crate <spec> --item <path-or-item_id>
  [--kind <kind>]
  (--translation <text> | --translation-file <file> | --stdin | --accept-auto)
  [--note <text>]

archive review clear [--archive <dir>] [--root <root>] --crate <spec> --item <path-or-item_id>
  [--kind <kind>] [--source-hash <hash>]";

const ARCHIVE_SITE_USAGE: &str = "\
rustdoctor archive site build --out <site-dir> [--root <root>]...
  [--versions latest|all|<version>[,<version>...]] [--base-path <path>] [--rustdoc <path>]
  [--archive <dir>]";

#[derive(Debug, Parser)]
#[command(
    name = "rustdoctor",
    bin_name = "rustdoctor",
    about = "Extract, translate, and validate Rust rustdoc documentation",
    args_override_self = true,
    disable_version_flag = true,
    after_help = TOP_LEVEL_AFTER_HELP
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Extract translation units from rustdoc JSON
    Extract(ExtractArgs),
    /// Translate extracted translation units
    Translate(TranslateArgs),
    /// Evaluate translation quality
    Eval(EvalArgs),
    /// Build the rustdoc translation map
    Map(MapArgs),
    /// Validate generated rustdoc HTML
    CheckHtml(CheckHtmlArgs),
    /// Run extraction, translation, mapping, and HTML generation
    Run(RunArgs),
    /// Manage a dependency translation project
    Project(ProjectCli),
    /// Manage an archive repository of translated documentation
    Archive(ArchiveCli),
    /// Inspect extracted translation units
    Debug(DebugArgs),
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Debug, Args)]
struct ExtractArgs {
    /// Rustdoc JSON file
    #[arg(long, value_name = "rustdoc.json")]
    json: Option<String>,
    /// Directory containing *.json rustdoc files (non-recursive)
    #[arg(long, value_name = "dir")]
    json_dir: Option<String>,
    /// Output units JSONL file
    #[arg(long, value_name = "units.jsonl")]
    out: Option<String>,
    /// Rust core source directory whose keywords and attributes are parsed
    #[arg(long, value_name = "core/src")]
    builtin_docs: Option<String>,
}

#[derive(Debug, Args)]
struct TranslateArgs {
    /// Input units JSONL file
    #[arg(long, value_name = "units.jsonl")]
    units: Option<String>,
    /// Output translations JSONL file
    #[arg(long, value_name = "translations.jsonl")]
    out: Option<String>,
    /// Existing translations JSONL file whose ok records are reused by source
    #[arg(long, value_name = "translations.jsonl")]
    existing: Option<String>,
    /// Translation backend
    #[arg(
        long,
        default_value = DEFAULT_BACKEND,
        value_name = "mock|openai|hy2-mt"
    )]
    backend: String,
    /// OpenAI-compatible endpoint URL
    #[arg(long, default_value = DEFAULT_ENDPOINT, value_name = "URL")]
    endpoint: String,
    /// Model name used by the openai backend
    #[arg(long, default_value = DEFAULT_MODEL, value_name = "NAME")]
    model: String,
    /// API key (falls back to OPENAI_API_KEY)
    #[arg(long = "api-key", value_name = "KEY")]
    api_key: Option<String>,
    /// Sampling temperature used by the openai backend
    #[arg(long, default_value = DEFAULT_TEMPERATURE, value_name = "F")]
    temperature: String,
    /// Maximum tokens used by the openai backend
    #[arg(long = "max-tokens", default_value = DEFAULT_MAX_TOKENS, value_name = "N")]
    max_tokens: String,
    /// Maximum characters per translation request
    #[arg(long = "max-chars", default_value = DEFAULT_MAX_CHARS, value_name = "N")]
    max_chars: String,
    /// Prefix added by the mock backend
    #[arg(long, default_value = DEFAULT_PREFIX, value_name = "TEXT")]
    prefix: String,
    /// Translate at most N units
    #[arg(long, value_name = "N")]
    limit: Option<String>,
}

#[derive(Debug, Args)]
struct EvalArgs {
    /// Translations JSONL file to evaluate
    #[arg(long, value_name = "translations.jsonl")]
    translations: Option<String>,
    /// Write the JSON report to this file
    #[arg(long, value_name = "report.json")]
    out: Option<String>,
    /// Write the Markdown report to this file
    #[arg(long, value_name = "report.md")]
    markdown: Option<String>,
}

#[derive(Debug, Args)]
struct MapArgs {
    /// Translations JSONL file
    #[arg(long, value_name = "translations.jsonl")]
    translations: Option<String>,
    /// Output source-to-translation map JSON file
    #[arg(long, value_name = "map.json")]
    out: Option<String>,
}

#[derive(Debug, Args)]
struct CheckHtmlArgs {
    /// HTML directory generated by rustdoc
    #[arg(long, value_name = "html-dir")]
    html: Option<String>,
    /// GitHub Pages project base path such as /repo/
    #[arg(long = "base-path", value_name = "path")]
    base_path: Option<String>,
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Path to the rustdoc binary
    #[arg(long, value_name = "rustdoc")]
    rustdoc: Option<String>,
    /// Root source file passed to rustdoc
    #[arg(long, value_name = "lib.rs")]
    source: Option<String>,
    /// Crate name passed to rustdoc
    #[arg(long = "crate-name", value_name = "name")]
    crate_name: Option<String>,
    /// Output directory for generated artifacts
    #[arg(long = "out-dir", value_name = "dir")]
    out_dir: Option<String>,
    /// Rust edition passed to rustdoc
    #[arg(long, default_value = DEFAULT_EDITION, value_name = "EDITION")]
    edition: String,
    /// Translation backend
    #[arg(
        long,
        default_value = DEFAULT_BACKEND,
        value_name = "mock|openai|hy2-mt"
    )]
    backend: String,
    /// OpenAI-compatible endpoint URL
    #[arg(long, default_value = DEFAULT_ENDPOINT, value_name = "URL")]
    endpoint: String,
    /// Model name used by the openai backend
    #[arg(long, default_value = DEFAULT_MODEL, value_name = "NAME")]
    model: String,
    /// API key (falls back to OPENAI_API_KEY)
    #[arg(long = "api-key", value_name = "KEY")]
    api_key: Option<String>,
    /// Sampling temperature used by the openai backend
    #[arg(long, default_value = DEFAULT_TEMPERATURE, value_name = "F")]
    temperature: String,
    /// Maximum tokens used by the openai backend
    #[arg(long = "max-tokens", default_value = DEFAULT_MAX_TOKENS, value_name = "N")]
    max_tokens: String,
    /// Maximum characters per translation request
    #[arg(long = "max-chars", default_value = DEFAULT_MAX_CHARS, value_name = "N")]
    max_chars: String,
    /// Prefix added by the mock backend
    #[arg(long, default_value = DEFAULT_PREFIX, value_name = "TEXT")]
    prefix: String,
    /// Translate at most N units
    #[arg(long, value_name = "N")]
    limit: Option<String>,
    /// Additional arguments passed to both rustdoc invocations
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "RUSTDOC_ARGS"
    )]
    rest: Vec<String>,
}

#[derive(Debug, Args)]
struct DebugArgs {
    /// Rustdoc JSON file
    #[arg(long, value_name = "rustdoc.json")]
    json: Option<String>,
    /// Number of units to print
    #[arg(long, value_name = "N")]
    limit: Option<String>,
}

#[derive(Debug, Args)]
#[command(after_help = PROJECT_USAGE, after_long_help = PROJECT_USAGE)]
struct ProjectCli {
    #[command(subcommand)]
    command: Option<ProjectCommands>,
}

#[derive(Debug, Subcommand)]
enum ProjectCommands {
    /// Initialize a project and generate rustdoc JSON for selected crates
    Init(ProjectInitArgs),
    /// Incrementally sync project crates with the current dependency graph
    Sync(ProjectSyncArgs),
    /// Translate pending project documentation
    Translate(ProjectTranslateArgs),
    /// Show project translation status
    Status(ProjectStatusArgs),
    /// Build the project translation map
    Map(ProjectMapArgs),
    /// Review manual overrides and shared manual records
    Review(ProjectReviewArgs),
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Debug, Args)]
struct ProjectTargetArgs {
    /// Path to Cargo.toml
    #[arg(long, value_name = "Cargo.toml")]
    manifest_path: Option<String>,
    /// Cargo package spec
    #[arg(long, value_name = "package-spec")]
    package: Option<String>,
    /// Dependency selection mode
    #[arg(long, value_name = "none|auto|all|list")]
    deps: Option<String>,
    /// Explicit dependency crate spec (repeatable; requires --deps list)
    #[arg(long, value_name = "name[@version]")]
    dep: Vec<String>,
    /// Cargo features (repeatable)
    #[arg(long, value_name = "a,b")]
    features: Vec<String>,
    /// Enable all Cargo features
    #[arg(long = "all-features")]
    all_features: bool,
    /// Disable default Cargo features
    #[arg(long = "no-default-features")]
    no_default_features: bool,
    /// Target triple
    #[arg(long, value_name = "triple")]
    target: Option<String>,
    /// Cargo toolchain passed as +toolchain
    #[arg(long, value_name = "toolchain")]
    toolchain: Option<String>,
    /// Rustdoc binary path
    #[arg(long, value_name = "path")]
    rustdoc: Option<String>,
    /// Cargo target directory
    #[arg(long = "target-dir", value_name = "dir")]
    target_dir: Option<String>,
    /// Select no dependencies (same as --deps none)
    #[arg(long = "no-deps")]
    no_deps: bool,
    /// Select all reachable dependencies (same as --deps all)
    #[arg(long = "all-deps")]
    all_deps: bool,
}

#[derive(Debug, Args)]
struct ProjectInitArgs {
    #[command(flatten)]
    target: ProjectTargetArgs,
    /// Project output directory
    #[arg(long, value_name = "project-dir")]
    out: Option<String>,
}

#[derive(Debug, Args)]
struct ProjectSyncArgs {
    /// Existing project directory
    #[arg(long, value_name = "project-dir")]
    project: Option<String>,
    #[command(flatten)]
    target: ProjectTargetArgs,
    /// Regenerate rustdoc JSON even when the fingerprint is unchanged
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct ProjectTranslateArgs {
    /// Existing project directory
    #[arg(long, value_name = "project-dir")]
    project: Option<String>,
    /// Translation backend
    #[arg(long, value_name = "mock|openai|hy2-mt")]
    backend: Option<String>,
    /// Select crate by name[@version] or crate_key (repeatable)
    #[arg(long = "crate", value_name = "name[@version]|crate_key")]
    crate_specs: Vec<String>,
    /// Regenerate auto translations even for current source hashes
    #[arg(long)]
    force: bool,
    /// Limit new model calls to N units
    #[arg(long, value_name = "N")]
    limit: Option<String>,
    /// Maximum characters per translation request
    #[arg(long = "max-chars", default_value = DEFAULT_MAX_CHARS, value_name = "N")]
    max_chars: String,
    /// OpenAI-compatible endpoint URL
    #[arg(long, default_value = DEFAULT_ENDPOINT, value_name = "URL")]
    endpoint: String,
    /// Model name used by the openai backend
    #[arg(long, default_value = DEFAULT_MODEL, value_name = "NAME")]
    model: String,
    /// API key (falls back to OPENAI_API_KEY)
    #[arg(long = "api-key", value_name = "KEY")]
    api_key: Option<String>,
    /// Sampling temperature used by the openai backend
    #[arg(long, default_value = DEFAULT_TEMPERATURE, value_name = "F")]
    temperature: String,
    /// Maximum tokens used by the openai backend
    #[arg(long = "max-tokens", default_value = DEFAULT_MAX_TOKENS, value_name = "N")]
    max_tokens: String,
    /// Prefix added by the mock backend
    #[arg(long, default_value = DEFAULT_PREFIX, value_name = "TEXT")]
    prefix: String,
}

#[derive(Debug, Args)]
struct ProjectStatusArgs {
    /// Existing project directory
    #[arg(long, value_name = "project-dir")]
    project: Option<String>,
    /// Output a machine-readable JSON snapshot
    #[arg(long)]
    json: bool,
    /// Include inactive historical crates
    #[arg(long = "all-crates")]
    all_crates: bool,
}

#[derive(Debug, Args)]
struct ProjectMapArgs {
    /// Existing project directory
    #[arg(long, value_name = "project-dir")]
    project: Option<String>,
    /// Output map path (defaults to <project>/translations.map.json)
    #[arg(long, value_name = "map.json")]
    out: Option<String>,
    /// Fail on unresolved conflicts or stale manual records
    #[arg(long)]
    strict: bool,
}

#[derive(Debug, Args)]
#[command(after_help = REVIEW_USAGE, after_long_help = REVIEW_USAGE)]
struct ProjectReviewArgs {
    #[command(subcommand)]
    command: Option<ProjectReviewCommands>,
}

#[derive(Debug, Subcommand)]
enum ProjectReviewCommands {
    /// List review states derived from units, auto records, and shared manual records
    List(ProjectReviewListArgs),
    /// Add or update a shared manual translation
    Set(ProjectReviewSetArgs),
    /// Remove a shared manual translation
    Clear(ProjectReviewClearArgs),
}

#[derive(Debug, Args)]
struct ProjectReviewListArgs {
    /// Existing project directory
    #[arg(long, value_name = "project-dir")]
    project: Option<String>,
    /// Active crate selector (name[@version] or crate_key)
    #[arg(long = "crate", value_name = "spec")]
    crate_spec: Option<String>,
    /// Filter entries by state
    #[arg(
        long,
        default_value = "all",
        value_name = "active|stale|obsolete|conflict|pending|error|all"
    )]
    state: String,
    /// Output a machine-readable JSON report
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ProjectReviewSetArgs {
    /// Existing project directory
    #[arg(long, value_name = "project-dir")]
    project: Option<String>,
    /// Active crate selector (name[@version] or crate_key)
    #[arg(long = "crate", value_name = "spec")]
    crate_spec: Option<String>,
    /// Current unit path or item_id
    #[arg(long, value_name = "path-or-item_id")]
    item: Option<String>,
    /// Disambiguate a path matching multiple item kinds
    #[arg(long, value_name = "kind")]
    kind: Option<String>,
    /// Manual translation text
    #[arg(long, value_name = "text")]
    translation: Option<String>,
    /// Read the manual translation from a UTF-8 file (strips one trailing newline)
    #[arg(long = "translation-file", value_name = "file")]
    translation_file: Option<String>,
    /// Read the manual translation from standard input (strips one trailing newline)
    #[arg(long)]
    stdin: bool,
    /// Copy the matching status=ok auto translation into the shared manual file
    #[arg(long = "accept-auto")]
    accept_auto: bool,
    /// Optional note stored with the manual record
    #[arg(long, value_name = "text")]
    note: Option<String>,
}

#[derive(Debug, Args)]
struct ProjectReviewClearArgs {
    /// Existing project directory
    #[arg(long, value_name = "project-dir")]
    project: Option<String>,
    /// Active crate selector (name[@version] or crate_key)
    #[arg(long = "crate", value_name = "spec")]
    crate_spec: Option<String>,
    /// Current unit path or item_id
    #[arg(long, value_name = "path-or-item_id")]
    item: Option<String>,
    /// Disambiguate a path matching multiple item kinds
    #[arg(long, value_name = "kind")]
    kind: Option<String>,
    /// Historical source_hash to remove (defaults to the unit's current source_hash)
    #[arg(long = "source-hash", value_name = "sha256:...")]
    source_hash: Option<String>,
}

#[derive(Debug, Args)]
#[command(after_help = ARCHIVE_USAGE, after_long_help = ARCHIVE_USAGE)]
struct ArchiveCli {
    /// Archive repository directory (defaults to the current directory)
    #[arg(long, global = true, value_name = "dir")]
    archive: Option<String>,
    #[command(subcommand)]
    command: Option<ArchiveCommands>,
}

#[derive(Debug, Subcommand)]
enum ArchiveCommands {
    /// Add a root crate to the catalog and synchronize its project
    Add(ArchiveAddArgs),
    /// Update latest-version roots whose resolved version changed
    Update(ArchiveUpdateArgs),
    /// Synchronize catalog roots from cached or downloaded crate sources
    Sync(ArchiveSyncArgs),
    /// Translate pending documentation across archive roots
    Translate(ArchiveTranslateArgs),
    /// Show archive root and crate translation status
    Status(ArchiveStatusArgs),
    /// Review manual overrides in an archive root project
    Review(ArchiveReviewArgs),
    /// Build a root project translation map
    Map(ArchiveMapArgs),
    /// Build the static documentation site
    Site(ArchiveSiteArgs),
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Debug, Args)]
struct ArchiveAddArgs {
    /// Crate name with optional exact version (name[@version])
    #[arg(value_name = "crate[@version]")]
    crate_spec: Option<String>,
    /// Cargo features to enable for the root crate (repeatable)
    #[arg(long, value_name = "a,b")]
    features: Vec<String>,
    /// Enable all Cargo features for the root crate
    #[arg(long = "all-features")]
    all_features: bool,
    /// Disable default Cargo features for the root crate
    #[arg(long = "no-default-features")]
    no_default_features: bool,
    /// Dependency selection mode
    #[arg(long, value_name = "auto|none|all|list")]
    deps: Option<String>,
    /// Explicit dependency crate spec (repeatable; requires --deps list)
    #[arg(long, value_name = "name[@version]")]
    dep: Vec<String>,
    /// Publish this root on the generated site
    #[arg(long)]
    publish: bool,
    /// Exclude this root from generated sites by default
    #[arg(long = "no-publish")]
    no_publish: bool,
}

#[derive(Debug, Args)]
struct ArchiveUpdateArgs {
    /// Catalog root selector (name or name@version; repeatable)
    #[arg(long = "crate", value_name = "name[@version]")]
    crate_specs: Vec<String>,
    /// Report planned updates without changing the archive
    #[arg(long = "dry-run")]
    dry_run: bool,
}

#[derive(Debug, Args)]
struct ArchiveSyncArgs {
    /// Catalog root selector (name or name@version; repeatable)
    #[arg(long = "crate", value_name = "name[@version]")]
    crate_specs: Vec<String>,
    /// Regenerate rustdoc JSON even when fingerprints are unchanged
    #[arg(long)]
    force: bool,
}

#[derive(Debug, Args)]
struct ArchiveTranslateArgs {
    /// Limit translation to these catalog roots (repeatable)
    #[arg(long = "root", value_name = "root")]
    roots: Vec<String>,
    /// Select crate by name[@version] or crate_key (repeatable)
    #[arg(long = "crate", value_name = "name[@version]|crate_key")]
    crate_specs: Vec<String>,
    /// Translation backend
    #[arg(long, default_value = DEFAULT_BACKEND, value_name = "mock|openai|hy2-mt")]
    backend: String,
    /// Regenerate auto translations even for current source hashes
    #[arg(long)]
    force: bool,
    /// Limit new model calls to N units across all roots
    #[arg(long, value_name = "N")]
    limit: Option<String>,
    /// Maximum characters per translation request
    #[arg(long = "max-chars", default_value = DEFAULT_MAX_CHARS, value_name = "N")]
    max_chars: String,
    /// OpenAI-compatible endpoint URL
    #[arg(long, default_value = DEFAULT_ENDPOINT, value_name = "URL")]
    endpoint: String,
    /// Model name used by the openai backend
    #[arg(long, default_value = DEFAULT_MODEL, value_name = "NAME")]
    model: String,
    /// API key (falls back to OPENAI_API_KEY)
    #[arg(long = "api-key", value_name = "KEY")]
    api_key: Option<String>,
    /// Sampling temperature used by the openai backend
    #[arg(long, default_value = DEFAULT_TEMPERATURE, value_name = "F")]
    temperature: String,
    /// Maximum tokens used by the openai backend
    #[arg(long = "max-tokens", default_value = DEFAULT_MAX_TOKENS, value_name = "N")]
    max_tokens: String,
    /// Prefix added by the mock backend
    #[arg(long, default_value = DEFAULT_PREFIX, value_name = "TEXT")]
    prefix: String,
}

#[derive(Debug, Args)]
struct ArchiveStatusArgs {
    /// Output a machine-readable JSON snapshot
    #[arg(long)]
    json: bool,
    /// Include inactive historical crates
    #[arg(long = "all-crates")]
    all_crates: bool,
}

#[derive(Debug, Args)]
#[command(after_help = ARCHIVE_REVIEW_USAGE, after_long_help = ARCHIVE_REVIEW_USAGE)]
struct ArchiveReviewArgs {
    #[command(subcommand)]
    command: Option<ArchiveReviewCommands>,
}

#[derive(Debug, Subcommand)]
enum ArchiveReviewCommands {
    /// List review states for an archive root
    List(ArchiveReviewListArgs),
    /// Add or update a shared manual translation
    Set(ArchiveReviewSetArgs),
    /// Remove a shared manual translation
    Clear(ArchiveReviewClearArgs),
}

#[derive(Debug, Args)]
struct ArchiveReviewListArgs {
    /// Catalog root name (defaults to the only root)
    #[arg(long, value_name = "root")]
    root: Option<String>,
    /// Active crate selector (name[@version] or crate_key)
    #[arg(long = "crate", value_name = "spec")]
    crate_spec: Option<String>,
    /// Filter entries by state
    #[arg(
        long,
        default_value = "all",
        value_name = "active|stale|obsolete|conflict|pending|error|all"
    )]
    state: String,
    /// Output a machine-readable JSON report
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ArchiveReviewSetArgs {
    /// Catalog root name (defaults to the only root)
    #[arg(long, value_name = "root")]
    root: Option<String>,
    /// Active crate selector (name[@version] or crate_key)
    #[arg(long = "crate", value_name = "spec")]
    crate_spec: Option<String>,
    /// Current unit path or item_id
    #[arg(long, value_name = "path-or-item_id")]
    item: Option<String>,
    /// Disambiguate a path matching multiple item kinds
    #[arg(long, value_name = "kind")]
    kind: Option<String>,
    /// Manual translation text
    #[arg(long, value_name = "text")]
    translation: Option<String>,
    /// Read the manual translation from a UTF-8 file (strips one trailing newline)
    #[arg(long = "translation-file", value_name = "file")]
    translation_file: Option<String>,
    /// Read the manual translation from standard input (strips one trailing newline)
    #[arg(long)]
    stdin: bool,
    /// Copy the matching status=ok auto translation into the shared manual file
    #[arg(long = "accept-auto")]
    accept_auto: bool,
    /// Optional note stored with the manual record
    #[arg(long, value_name = "text")]
    note: Option<String>,
}

#[derive(Debug, Args)]
struct ArchiveReviewClearArgs {
    /// Catalog root name (defaults to the only root)
    #[arg(long, value_name = "root")]
    root: Option<String>,
    /// Active crate selector (name[@version] or crate_key)
    #[arg(long = "crate", value_name = "spec")]
    crate_spec: Option<String>,
    /// Current unit path or item_id
    #[arg(long, value_name = "path-or-item_id")]
    item: Option<String>,
    /// Disambiguate a path matching multiple item kinds
    #[arg(long, value_name = "kind")]
    kind: Option<String>,
    /// Historical source_hash to remove (defaults to the unit's current source_hash)
    #[arg(long = "source-hash", value_name = "sha256:...")]
    source_hash: Option<String>,
}

#[derive(Debug, Args)]
struct ArchiveMapArgs {
    /// Catalog root name
    #[arg(long, value_name = "root")]
    root: Option<String>,
    /// Output map JSON path
    #[arg(long, value_name = "map.json")]
    out: Option<String>,
    /// Fail on unresolved conflicts or stale manual records
    #[arg(long)]
    strict: bool,
}

#[derive(Debug, Args)]
#[command(after_help = ARCHIVE_SITE_USAGE, after_long_help = ARCHIVE_SITE_USAGE)]
struct ArchiveSiteArgs {
    #[command(subcommand)]
    command: Option<ArchiveSiteCommands>,
}

#[derive(Debug, Subcommand)]
enum ArchiveSiteCommands {
    /// Build the documentation site for published archive roots
    Build(ArchiveSiteBuildArgs),
}

#[derive(Debug, Args)]
struct ArchiveSiteBuildArgs {
    /// Output site directory
    #[arg(long, value_name = "site-dir")]
    out: Option<String>,
    /// Build only these catalog roots (repeatable)
    #[arg(long = "root", value_name = "root")]
    roots: Vec<String>,
    /// Versions to publish: latest, all, or comma-separated semver versions
    #[arg(long, default_value = "latest", value_name = "latest|all|...")]
    versions: String,
    /// GitHub Pages project base path such as /repo/
    #[arg(long = "base-path", value_name = "path")]
    base_path: Option<String>,
    /// Patched rustdoc binary path
    #[arg(long, value_name = "path")]
    rustdoc: Option<String>,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let cli = match Cli::try_parse_from(env::args_os()) {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp
                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                    | ErrorKind::DisplayVersion
            ) =>
        {
            error
                .print()
                .map_err(|error| format!("failed to print help: {error}"))?;
            return Ok(ExitCode::SUCCESS);
        }
        Err(error) => return Err(format_clap_error(error)),
    };
    let Some(command) = cli.command else {
        print_usage();
        return Ok(ExitCode::SUCCESS);
    };
    let mut exit = ExitCode::SUCCESS;
    let interrupted = match command {
        Commands::Extract(args) => {
            cmd_extract(args)?;
            false
        }
        Commands::Translate(args) => cmd_translate(args)?,
        Commands::Eval(args) => {
            if !cmd_eval(args)? {
                exit = ExitCode::FAILURE;
            }
            false
        }
        Commands::Map(args) => {
            cmd_map(args)?;
            false
        }
        Commands::CheckHtml(args) => {
            if !cmd_check_html(args)? {
                exit = ExitCode::FAILURE;
            }
            false
        }
        Commands::Run(args) => cmd_run(args)?,
        Commands::Project(args) => cmd_project(args)?,
        Commands::Archive(args) => cmd_archive(args)?,
        Commands::Debug(args) => {
            cmd_debug(args)?;
            false
        }
        Commands::External(args) => {
            let name = args
                .first()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Err(format!("unknown command: {name}"));
        }
    };
    Ok(if interrupted {
        ExitCode::from(130)
    } else {
        exit
    })
}

fn format_clap_error(error: clap::Error) -> String {
    let invalid_arg = match error.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(value)) => Some(value.as_str()),
        _ => None,
    };
    let invalid_value = match error.get(ContextKind::InvalidValue) {
        Some(ContextValue::String(value)) => Some(value.as_str()),
        _ => None,
    };
    match error.kind() {
        ErrorKind::UnknownArgument => match invalid_arg {
            Some(arg) if arg.starts_with("--") => {
                format!("unknown option {}", arg.split('=').next().unwrap_or(arg))
            }
            Some(arg) if arg.starts_with('-') => format!("unknown option {arg}"),
            Some(arg) => format!("unexpected argument: {arg}"),
            None => "unknown argument".to_string(),
        },
        ErrorKind::InvalidValue if invalid_value == Some("") => {
            let name = invalid_arg
                .and_then(|arg| arg.split_whitespace().next())
                .unwrap_or("argument");
            format!("missing value for {name}")
        }
        ErrorKind::TooManyValues => {
            let name = invalid_arg
                .and_then(|arg| arg.split_whitespace().next())
                .unwrap_or("argument");
            format!("{name} does not take a value")
        }
        ErrorKind::InvalidSubcommand => match error.get(ContextKind::InvalidSubcommand) {
            Some(ContextValue::String(name)) => format!("unknown command: {name}"),
            _ => "unknown command".to_string(),
        },
        _ => error
            .render()
            .to_string()
            .trim_start_matches("error: ")
            .trim()
            .to_string(),
    }
}

fn require_arg(value: Option<String>, name: &str) -> Result<String, String> {
    value.ok_or_else(|| format!("missing --{name}"))
}

fn cmd_extract(args: ExtractArgs) -> Result<(), String> {
    let out_path = require_arg(args.out, "out")?;
    let mut units = match (args.json, args.json_dir) {
        (Some(_), Some(_)) => return Err("use either --json or --json-dir".to_string()),
        (None, None) => return Err("missing --json or --json-dir".to_string()),
        (Some(json), None) => extract::extract(&load_json(&json)?),
        (None, Some(dir)) => extract_dir(Path::new(&dir))?,
    };
    let mut builtin = 0;
    if let Some(dir) = args.builtin_docs {
        let extra = builtin_docs::extract(Path::new(&dir))?;
        builtin = extra.len();
        merge_units(&mut units, extra);
    }
    map::write_units(Path::new(&out_path), &units)?;
    if builtin > 0 {
        println!(
            "extracted {} translation units ({builtin} builtin docs) -> {out_path}",
            units.len()
        );
    } else {
        println!("extracted {} translation units -> {out_path}", units.len());
    }
    Ok(())
}

fn merge_units(units: &mut Vec<extract::Unit>, extra: Vec<extract::Unit>) {
    let mut seen: HashSet<String> = units.iter().map(|unit| unit.id.clone()).collect();
    for unit in extra {
        if seen.insert(unit.id.clone()) {
            units.push(unit);
        }
    }
    units.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
}

fn extract_dir(dir: &Path) -> Result<Vec<extract::Unit>, String> {
    let mut json_paths = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))? {
        let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            json_paths.push(path);
        }
    }
    json_paths.sort();
    if json_paths.is_empty() {
        return Err(format!("no *.json files in {}", dir.display()));
    }

    let mut units = Vec::new();
    let mut seen = HashSet::new();
    for path in &json_paths {
        let krate = load_json(&path.display().to_string())?;
        for unit in extract::extract(&krate) {
            if seen.insert(unit.id.clone()) {
                units.push(unit);
            }
        }
    }
    units.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    println!(
        "merged {} JSON files, {} unique units",
        json_paths.len(),
        units.len()
    );
    Ok(units)
}

fn cmd_translate(args: TranslateArgs) -> Result<bool, String> {
    let TranslateArgs {
        units,
        out,
        existing: existing_path,
        backend,
        endpoint,
        model,
        api_key,
        temperature,
        max_tokens,
        max_chars,
        prefix,
        limit,
    } = args;
    let units_path = require_arg(units, "units")?;
    let out_path = require_arg(out, "out")?;
    let units = map::read_units(Path::new(&units_path))?;

    let mut existing: HashMap<String, String> = HashMap::new();
    if let Some(path) = existing_path {
        for record in map::read_translations(Path::new(&path))? {
            if record.status == "ok" && !record.translation.trim().is_empty() {
                existing.insert(record.source, record.translation);
            }
        }
    }

    let translator: Box<dyn Translator> = match backend.as_str() {
        "mock" => Box::new(MockTranslator { prefix }),
        "openai" => Box::new(OpenAiTranslator {
            endpoint,
            model,
            api_key: api_key.or_else(|| env::var("OPENAI_API_KEY").ok()),
            temperature: temperature
                .parse()
                .map_err(|_| "invalid --temperature".to_string())?,
            max_tokens: max_tokens
                .parse()
                .map_err(|_| "invalid --max-tokens".to_string())?,
        }),
        "hy2-mt" => Box::new(HyMT2Translator {
            endpoint,
            api_key: api_key.or_else(|| env::var("OPENAI_API_KEY").ok()),
        }),
        other => return Err(format!("unknown backend: {other}")),
    };
    let max_chars: usize = max_chars
        .parse()
        .map_err(|_| "invalid --max-chars".to_string())?;
    let limit: Option<usize> = limit
        .map(|value| value.parse().map_err(|_| "invalid --limit".to_string()))
        .transpose()?;
    let total = limit.map_or(units.len(), |limit| limit.min(units.len()));

    let progress = ProgressBar::new(total as u64);
    progress.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} ({eta}) {wide_msg}",
        )
        .map_err(|error| format!("invalid progress template: {error}"))?
        .progress_chars("=>-"),
    );
    progress.enable_steady_tick(Duration::from_millis(200));

    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&interrupted);
        if let Err(error) = ctrlc::set_handler(move || {
            if flag.swap(true, Ordering::SeqCst) {
                // Second Ctrl+C: leave immediately. Completed records are flushed.
                std::process::exit(130);
            }
        }) {
            eprintln!("warning: failed to install Ctrl+C handler: {error}");
        }
    }

    let mut output = map::TranslationsWriter::create(Path::new(&out_path))?;
    let mut reused = 0;
    let mut translated = 0;
    let mut failed = 0;
    let mut written = 0;

    for unit in units.iter().take(total) {
        if interrupted.load(Ordering::SeqCst) {
            break;
        }
        progress.set_message(unit.path.clone());
        let record = if let Some(translation) = existing.get(&unit.source) {
            reused += 1;
            TranslationRecord {
                id: unit.id.clone(),
                path: unit.path.clone(),
                kind: unit.kind.clone(),
                source: unit.source.clone(),
                translation: translation.clone(),
                status: "ok".to_string(),
            }
        } else {
            match translate::translate_unit(translator.as_ref(), unit, max_chars) {
                Ok(translation) => {
                    translated += 1;
                    existing.insert(unit.source.clone(), translation.clone());
                    TranslationRecord {
                        id: unit.id.clone(),
                        path: unit.path.clone(),
                        kind: unit.kind.clone(),
                        source: unit.source.clone(),
                        translation,
                        status: "ok".to_string(),
                    }
                }
                Err(error) => {
                    failed += 1;
                    progress.suspend(|| eprintln!("warning: {}: {error}", unit.path));
                    TranslationRecord {
                        id: unit.id.clone(),
                        path: unit.path.clone(),
                        kind: unit.kind.clone(),
                        source: unit.source.clone(),
                        translation: unit.source.clone(),
                        status: "error".to_string(),
                    }
                }
            }
        };
        output.write(&record)?;
        output.flush()?;
        written += 1;
        progress.inc(1);
    }

    output.flush()?;

    if interrupted.load(Ordering::SeqCst) && written < total {
        progress.abandon_with_message(format!("interrupted ({written}/{total})"));
        println!("interrupted; saved {written} translation records -> {out_path}");
        return Ok(true);
    }

    progress.finish_with_message("done");
    println!("translated {translated}, reused {reused}, failed {failed} -> {out_path}");
    Ok(false)
}

fn cmd_eval(args: EvalArgs) -> Result<bool, String> {
    let translations_path = require_arg(args.translations, "translations")?;
    let records = map::read_translations(Path::new(&translations_path))?;
    let report = bench::evaluate(&records, &translations_path);

    if let Some(path) = args.out {
        bench::write_report(Path::new(&path), &report)?;
        println!("report -> {path}");
    }
    if let Some(path) = args.markdown {
        fs::write(&path, bench::render_markdown(&report))
            .map_err(|error| format!("{path}: {error}"))?;
        println!("markdown -> {path}");
    }

    let summary = &report.summary;
    println!(
        "eval: {} units, {} passed ({:.1}%), {} failed ({} not ok)",
        summary.units,
        summary.passed,
        summary.pass_rate * 100.0,
        summary.failed,
        summary.units - summary.ok
    );
    for (check, count) in &summary.error_counts {
        println!("  error   {check}: {count}");
    }
    for (check, count) in &summary.warning_counts {
        println!("  warning {check}: {count}");
    }

    Ok(summary.failed == 0)
}

fn cmd_map(args: MapArgs) -> Result<(), String> {
    let translations_path = require_arg(args.translations, "translations")?;
    let out_path = require_arg(args.out, "out")?;
    let records = map::read_translations(Path::new(&translations_path))?;
    let count = map::write_map(Path::new(&out_path), &records)?;
    println!("wrote {count} entries -> {out_path}");
    Ok(())
}

fn cmd_check_html(args: CheckHtmlArgs) -> Result<bool, String> {
    let html_dir = require_arg(args.html, "html")?;
    let report = html::check_site(Path::new(&html_dir), args.base_path.as_deref())?;
    for issue in &report.issues {
        println!(
            "error [{}] {}: {}",
            issue.check,
            issue.file.display(),
            issue.message
        );
    }
    println!(
        "check-html: checked {} files and {} links, {} issue(s)",
        report.files,
        report.links,
        report.issues.len()
    );
    Ok(report.passed())
}

fn cmd_run(args: RunArgs) -> Result<bool, String> {
    let RunArgs {
        rustdoc: rustdoc_arg,
        source: source_arg,
        crate_name: crate_name_arg,
        out_dir: out_dir_arg,
        edition,
        backend,
        endpoint,
        model,
        api_key,
        temperature,
        max_tokens,
        max_chars,
        prefix,
        limit,
        rest,
    } = args;
    let rustdoc = require_arg(rustdoc_arg, "rustdoc")?;
    let source = require_arg(source_arg, "source")?;
    let crate_name = require_arg(crate_name_arg, "crate-name")?;
    let out_dir = PathBuf::from(require_arg(out_dir_arg, "out-dir")?);
    let json_dir = out_dir.join("json");
    let html_dir = out_dir.join("html");
    let units_path = out_dir.join("units.jsonl");
    let translations_path = out_dir.join("translations.jsonl");
    let map_path = out_dir.join("translations.map.json");

    fs::create_dir_all(&json_dir).map_err(|error| format!("{}: {error}", json_dir.display()))?;

    let mut json_args = vec![
        "--crate-name".to_string(),
        crate_name.clone(),
        "--edition".to_string(),
        edition.clone(),
        "--crate-type".to_string(),
        "lib".to_string(),
        source.clone(),
        "-o".to_string(),
        json_dir.display().to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "-Z".to_string(),
        "unstable-options".to_string(),
    ];
    json_args.extend(rest.iter().cloned());
    run_command(&rustdoc, &json_args, None)?;

    let json_path = json_dir.join(format!("{crate_name}.json"));
    let krate = load_json(&json_path.display().to_string())?;
    let units = extract::extract(&krate);
    map::write_units(&units_path, &units)?;
    println!("extracted {} translation units", units.len());

    let translate_args = TranslateArgs {
        units: Some(units_path.display().to_string()),
        out: Some(translations_path.display().to_string()),
        existing: translations_path
            .exists()
            .then(|| translations_path.display().to_string()),
        backend,
        endpoint,
        model,
        api_key,
        temperature,
        max_tokens,
        max_chars,
        prefix,
        limit,
    };
    let interrupted = cmd_translate(translate_args)?;
    if interrupted {
        println!("interrupted; skipping map and html");
        return Ok(true);
    }
    cmd_map(MapArgs {
        translations: Some(translations_path.display().to_string()),
        out: Some(map_path.display().to_string()),
    })?;

    fs::create_dir_all(&html_dir).map_err(|error| format!("{}: {error}", html_dir.display()))?;
    let mut html_args = vec![
        "--crate-name".to_string(),
        crate_name.clone(),
        "--edition".to_string(),
        edition,
        "--crate-type".to_string(),
        "lib".to_string(),
        source.clone(),
        "-o".to_string(),
        html_dir.display().to_string(),
    ];
    html_args.extend(rest.iter().cloned());
    run_command(
        &rustdoc,
        &html_args,
        Some(("RUSTDOCTOR_TRANSLATIONS", &map_path.display().to_string())),
    )?;

    let index = html_dir.join(crate_name).join("index.html");
    println!("done: {}", index.display());
    Ok(false)
}

fn cmd_debug(args: DebugArgs) -> Result<(), String> {
    let json_path = require_arg(args.json, "json")?;
    let krate = load_json(&json_path)?;
    let units = extract::extract(&krate);
    for unit in units
        .iter()
        .take(args.limit.and_then(|v| v.parse().ok()).unwrap_or(10))
    {
        println!("{} [{}] {}", unit.path, unit.kind, unit.signature);
        println!("  span: {}", unit.span.as_deref().unwrap_or("-"));
        let masked = md::mask(&unit.source);
        println!("  slots: {}", masked.slots.len());
        println!("  masked: {}", masked.text.replace('\n', "\\n"));
    }
    Ok(())
}

fn cmd_project(args: ProjectCli) -> Result<bool, String> {
    let Some(command) = args.command else {
        print_project_usage();
        return Ok(false);
    };
    match command {
        ProjectCommands::Init(args) => {
            cmd_project_init(args)?;
            Ok(false)
        }
        ProjectCommands::Sync(args) => {
            cmd_project_sync(args)?;
            Ok(false)
        }
        ProjectCommands::Translate(args) => cmd_project_translate(args),
        ProjectCommands::Status(args) => {
            cmd_project_status(args)?;
            Ok(false)
        }
        ProjectCommands::Map(args) => {
            cmd_project_map(args)?;
            Ok(false)
        }
        ProjectCommands::Review(args) => {
            cmd_project_review(args)?;
            Ok(false)
        }
        ProjectCommands::External(args) => {
            let name = args
                .first()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            Err(format!("unknown project subcommand: {name}"))
        }
    }
}

fn build_target_overrides(
    target: &ProjectTargetArgs,
    manifest_path: Option<PathBuf>,
    package: Option<String>,
) -> Result<TargetOverrides, String> {
    let features = collect_features(target);
    let deps = parse_project_deps(target)?;
    let rustdoc = target
        .rustdoc
        .as_deref()
        .map(normalize_rustdoc_option)
        .transpose()?;
    let target_dir = target
        .target_dir
        .as_deref()
        .map(resolve_target_dir_option)
        .transpose()?;
    Ok(TargetOverrides {
        manifest_path,
        package,
        features,
        all_features: target.all_features.then_some(true),
        no_default_features: target.no_default_features.then_some(true),
        deps,
        target_triple: target.target.clone(),
        toolchain: target.toolchain.clone(),
        rustdoc,
        target_dir,
    })
}

fn cmd_project_init(args: ProjectInitArgs) -> Result<(), String> {
    let manifest_path = require_arg(args.target.manifest_path.clone(), "manifest-path")?;
    let package = require_arg(args.target.package.clone(), "package")?;
    let out = require_arg(args.out, "out")?;
    let manifest_abs = absolute_path(Path::new(&manifest_path))?;
    let overrides = build_target_overrides(&args.target, Some(manifest_abs), Some(package))?;
    let out_abs = absolute_path(Path::new(&out))?;
    let report = init_project(&out_abs, &overrides)?;
    print_sync_report("initialized", &out_abs, &report);
    Ok(())
}

fn cmd_project_sync(args: ProjectSyncArgs) -> Result<(), String> {
    let project = require_arg(args.project, "project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let manifest_path = args
        .target
        .manifest_path
        .as_deref()
        .map(|value| absolute_path(Path::new(value)))
        .transpose()?;
    let overrides =
        build_target_overrides(&args.target, manifest_path, args.target.package.clone())?;
    let report = sync_project(&project_abs, &overrides, args.force)?;
    print_sync_report("synced", &project_abs, &report);
    Ok(())
}

fn cmd_project_status(args: ProjectStatusArgs) -> Result<(), String> {
    let project = require_arg(args.project, "project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let status = project_status(&project_abs, args.all_crates)?;
    if args.json {
        let json = serde_json::to_string_pretty(&status)
            .map_err(|error| format!("failed to serialize project status: {error}"))?;
        println!("{json}");
        return Ok(());
    }
    for warning in &status.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "project {} (root={}, package={}, deps={})",
        status.project_dir,
        status.root_crate_key,
        status.target.package,
        status.target.deps.mode.as_str()
    );
    for crate_status in &status.crates {
        let counts = &crate_status.counts;
        let features = if crate_status.resolved_features.is_empty() {
            "-".to_string()
        } else {
            crate_status.resolved_features.join(",")
        };
        let state = if crate_status.active {
            "active"
        } else {
            "inactive"
        };
        println!(
            "  {} ({}@{}): {} units [active={state}, selected_by={}, version={}, features=[{features}], auto ok={}/error={}, manual active={}/stale={}/obsolete={}/conflict={}, pending={}, fingerprint={}]",
            crate_status.crate_key,
            crate_status.crate_name,
            crate_status.version,
            counts.units,
            crate_status.selected_by.as_str(),
            crate_status.version,
            counts.auto_ok,
            counts.auto_error,
            counts.manual_active,
            counts.manual_stale,
            counts.manual_obsolete,
            counts.manual_conflict,
            counts.pending,
            crate_status.fingerprint_status,
        );
    }
    Ok(())
}

fn install_interrupt_handler() -> Arc<AtomicBool> {
    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&interrupted);
    if let Err(error) = ctrlc::set_handler(move || {
        if flag.swap(true, Ordering::SeqCst) {
            // Second Ctrl+C: leave immediately. Completed records are in the journal.
            std::process::exit(130);
        }
    }) {
        eprintln!("warning: failed to install Ctrl+C handler: {error}");
    }
    interrupted
}

fn cmd_project_translate(args: ProjectTranslateArgs) -> Result<bool, String> {
    let ProjectTranslateArgs {
        project,
        backend,
        crate_specs,
        force,
        limit,
        max_chars,
        endpoint,
        model,
        api_key,
        temperature,
        max_tokens,
        prefix,
    } = args;
    let project = require_arg(project, "project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let backend = require_arg(backend, "backend")?;
    let translator = build_translator(
        &backend,
        endpoint,
        model,
        api_key,
        &temperature,
        &max_tokens,
        prefix,
    )?;
    let max_chars: usize = max_chars
        .parse()
        .map_err(|_| "invalid --max-chars".to_string())?;
    let limit: Option<usize> = limit
        .map(|value| value.parse().map_err(|_| "invalid --limit".to_string()))
        .transpose()?;
    let translate_options = ProjectTranslateOptions {
        crate_specs,
        force,
        limit,
        max_chars,
    };

    let progress = ProgressBar::new(0);
    progress.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} ({eta}) {wide_msg}",
        )
        .map_err(|error| format!("invalid progress template: {error}"))?
        .progress_chars("=>-"),
    );
    progress.enable_steady_tick(Duration::from_millis(200));
    let interrupted = install_interrupt_handler();
    let report = {
        let progress_ref = &progress;
        translate_project_with(
            &project_abs,
            &translate_options,
            &backend,
            translator.as_ref(),
            interrupted.as_ref(),
            &mut |state: &TranslateProgress| {
                progress_ref.set_length(state.total as u64);
                progress_ref.set_position(state.processed as u64);
                if !state.crate_key.is_empty() || !state.path.is_empty() {
                    progress_ref.set_message(format!("{} {}", state.crate_key, state.path));
                }
            },
        )?
    };

    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    for summary in &report.crates {
        println!(
            "  {} ({}@{}): {} units [translated={}, failed={}, reused existing={}, reused source={}, manual skipped={}, limit deferred={}, records={}]",
            summary.crate_key,
            summary.crate_name,
            summary.version,
            summary.units,
            summary.translated,
            summary.failed,
            summary.reused_existing,
            summary.reused_source,
            summary.skipped_manual,
            summary.deferred_limit,
            summary.updated_records,
        );
    }
    if report.interrupted {
        progress.abandon_with_message(format!("interrupted ({} saved)", report.written));
        println!(
            "interrupted; saved {} completed translation record(s) -> {}",
            report.written,
            project_abs.display()
        );
        return Ok(true);
    }
    progress.finish_with_message("done");
    println!(
        "translated {} crate(s): {} new ok, {} failed, {} model call(s), {} reused existing, {} reused source, {} skipped manual, {} deferred by limit; {} auto record(s) written",
        report.crates.len(),
        report.translated,
        report.failed,
        report.model_calls,
        report.reused_existing,
        report.reused_source,
        report.skipped_manual,
        report.deferred_limit,
        report.written,
    );
    Ok(false)
}

fn build_translator(
    backend: &str,
    endpoint: String,
    model: String,
    api_key: Option<String>,
    temperature: &str,
    max_tokens: &str,
    prefix: String,
) -> Result<Box<dyn Translator>, String> {
    let translator: Box<dyn Translator> = match backend {
        "mock" => Box::new(MockTranslator { prefix }),
        "openai" => Box::new(OpenAiTranslator {
            endpoint,
            model,
            api_key: api_key.or_else(|| env::var("OPENAI_API_KEY").ok()),
            temperature: temperature
                .parse()
                .map_err(|_| "invalid --temperature".to_string())?,
            max_tokens: max_tokens
                .parse()
                .map_err(|_| "invalid --max-tokens".to_string())?,
        }),
        "hy2-mt" => Box::new(HyMT2Translator {
            endpoint,
            api_key: api_key.or_else(|| env::var("OPENAI_API_KEY").ok()),
        }),
        other => {
            return Err(format!(
                "unknown backend: {other} (expected mock|openai|hy2-mt)"
            ));
        }
    };
    Ok(translator)
}

fn print_map_summary(label: &str, report: &doctor_core::project::map::ProjectMapReport) {
    println!(
        "{label}: {} entries, {} participating crate(s), {} active unit(s), manual coverage={} unit(s)/{} entry(ies), conflicts: {} manual override(s)/{} auto resolved, skipped={} unit(s), empty-source ignored={}, stale manual={}, obsolete manual={} -> {}",
        report.entries,
        report.crates,
        report.units,
        report.manual_units,
        report.manual_entries,
        report.manual_overrides,
        report.auto_conflicts,
        report.skipped_units,
        report.empty_source_units,
        report.stale_manual,
        report.obsolete_manual,
        report.out_path.display(),
    );
}

fn cmd_project_map(args: ProjectMapArgs) -> Result<(), String> {
    let project = require_arg(args.project, "project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let out = args
        .out
        .map(|value| absolute_path(Path::new(&value)))
        .transpose()?;
    let report = map_project(
        &project_abs,
        &ProjectMapOptions {
            out,
            strict: args.strict,
        },
    )?;
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    print_map_summary("project map", &report);
    Ok(())
}

fn collect_features(options: &ProjectTargetArgs) -> Option<Vec<String>> {
    if options.features.is_empty() {
        None
    } else {
        Some(options.features.clone())
    }
}

fn parse_project_deps(options: &ProjectTargetArgs) -> Result<Option<DepsConfig>, String> {
    let deps_value = options.deps.as_deref();
    let no_deps = options.no_deps;
    let all_deps = options.all_deps;
    let dep_specs = &options.dep;
    let mode_count =
        usize::from(deps_value.is_some()) + usize::from(no_deps) + usize::from(all_deps);
    if mode_count > 1 {
        return Err("use only one of --deps, --no-deps, or --all-deps".to_string());
    }
    let mode = if let Some(value) = deps_value {
        Some(DepMode::parse(value)?)
    } else if no_deps {
        Some(DepMode::None)
    } else if all_deps {
        Some(DepMode::All)
    } else if !dep_specs.is_empty() {
        Some(DepMode::List)
    } else {
        None
    };
    let Some(mode) = mode else {
        return Ok(None);
    };
    if mode == DepMode::List {
        if dep_specs.is_empty() {
            return Err("--deps list requires at least one --dep <name[@version]>".to_string());
        }
        return Ok(Some(DepsConfig {
            mode,
            explicit: dep_specs.clone(),
        }));
    }
    if !dep_specs.is_empty() {
        return Err(format!(
            "--dep can only be used with --deps list (mode is {})",
            mode.as_str()
        ));
    }
    Ok(Some(DepsConfig {
        mode,
        explicit: Vec::new(),
    }))
}

fn normalize_rustdoc_option(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("--rustdoc must not be empty".to_string());
    }
    let path = Path::new(trimmed);
    if path.is_absolute()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.starts_with('.')
        || path.exists()
    {
        let absolute = absolute_path(path)?;
        Ok(path_to_stored(&absolute))
    } else {
        Ok(trimmed.to_string())
    }
}

fn resolve_target_dir_option(value: &str) -> Result<PathBuf, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("--target-dir must not be empty".to_string());
    }
    absolute_path(Path::new(trimmed))
}

fn print_sync_report(action: &str, project_dir: &Path, report: &SyncReport) {
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    for crate_summary in &report.crates {
        let status = if crate_summary.generated {
            "generated"
        } else {
            "cached"
        };
        println!(
            "  {} ({}@{}): {} units [{status}, selected_by={}, diff +{} -{} ~{} ={}, auto ok={}/error={}, manual active={}/stale={}/obsolete={}/conflict={}, pending={}]",
            crate_summary.crate_key,
            crate_summary.crate_name,
            crate_summary.version,
            crate_summary.units,
            crate_summary.selected_by.as_str(),
            crate_summary.added,
            crate_summary.removed,
            crate_summary.changed,
            crate_summary.unchanged,
            crate_summary.auto_ok,
            crate_summary.auto_error,
            crate_summary.manual_active,
            crate_summary.manual_stale,
            crate_summary.manual_obsolete,
            crate_summary.manual_conflict,
            crate_summary.pending,
        );
    }
    let generated = report
        .crates
        .iter()
        .filter(|crate_summary| crate_summary.generated)
        .count();
    let cached = report.crates.len() - generated;
    let total_units: usize = report.crates.iter().map(|entry| entry.units).sum();
    println!(
        "{action} {} crate(s) ({generated} generated, {cached} cached), {total_units} units -> {}",
        report.crates.len(),
        project_dir.join("manifest.json").display()
    );
}

fn print_project_usage() {
    println!("{PROJECT_USAGE}");
}

fn print_review_usage() {
    println!("{REVIEW_USAGE}");
}

fn print_archive_usage() {
    println!("{ARCHIVE_USAGE}");
}

fn print_archive_review_usage() {
    println!("{ARCHIVE_REVIEW_USAGE}");
}

fn print_archive_site_usage() {
    println!("{ARCHIVE_SITE_USAGE}");
}

fn strip_single_trailing_newline(text: &str) -> String {
    if let Some(stripped) = text.strip_suffix("\r\n") {
        stripped.to_string()
    } else if let Some(stripped) = text.strip_suffix('\n') {
        stripped.to_string()
    } else {
        text.to_string()
    }
}

fn opt_preview(value: Option<&str>, max_chars: usize) -> String {
    value
        .map(|text| preview_text(text, max_chars))
        .unwrap_or_else(|| "-".to_string())
}

fn print_review_entry(entry: &ReviewEntry) {
    let mut header = format!(
        "  [{}] {} {} [{}] item_id={} source_hash={}",
        entry.state.as_str(),
        entry.crate_key,
        entry.path,
        entry.kind,
        entry.item_id,
        entry.source_hash
    );
    if let Some(manual_file) = &entry.manual_file {
        header.push_str(&format!(" file={manual_file}"));
    }
    println!("{header}");
    match entry.state {
        ReviewState::Pending => {
            println!(
                "    source={} (run `project translate`, or set a manual translation with `project review set`)",
                preview_text(&entry.source, 120)
            );
        }
        ReviewState::Error => {
            println!(
                "    source={} error={} backend={}",
                preview_text(&entry.source, 120),
                opt_preview(entry.error.as_deref(), 120),
                entry.backend.as_deref().unwrap_or("-")
            );
        }
        ReviewState::Conflict => {
            println!(
                "    line {} conflicts with line {}: accepted={} conflicting={} note={}",
                entry.line.unwrap_or(0),
                entry.accepted_line.unwrap_or(0),
                opt_preview(entry.accepted_translation.as_deref(), 80),
                opt_preview(entry.translation.as_deref(), 80),
                opt_preview(entry.note.as_deref(), 80)
            );
            println!(
                "    fix: remove the duplicate line or make both translations identical, then rerun `project map`"
            );
        }
        _ => {
            println!(
                "    source={} translation={} note={}",
                preview_text(&entry.source, 100),
                opt_preview(entry.translation.as_deref(), 100),
                opt_preview(entry.note.as_deref(), 100)
            );
        }
    }
}

fn cmd_project_review(args: ProjectReviewArgs) -> Result<(), String> {
    let Some(command) = args.command else {
        print_review_usage();
        return Ok(());
    };
    match command {
        ProjectReviewCommands::List(args) => cmd_project_review_list(args),
        ProjectReviewCommands::Set(args) => cmd_project_review_set(args),
        ProjectReviewCommands::Clear(args) => cmd_project_review_clear(args),
    }
}

fn cmd_project_review_list(args: ProjectReviewListArgs) -> Result<(), String> {
    let project = require_arg(args.project, "project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let state = ReviewState::parse(&args.state)?;
    let report = review_list(
        &project_abs,
        &ReviewListOptions {
            crate_spec: args.crate_spec,
            state,
        },
    )?;
    if args.json {
        let json = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize project review report: {error}"))?;
        println!("{json}");
        return Ok(());
    }
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "project review (state={}): {} matching entries of {} total (active={}, stale={}, obsolete={}, conflict={}, pending={}, error={}) in {} crate(s)",
        report.state.as_str(),
        report.matched_entries,
        report.counts.total,
        report.counts.active,
        report.counts.stale,
        report.counts.obsolete,
        report.counts.conflict,
        report.counts.pending,
        report.counts.error,
        report.crates.len()
    );
    for entry in &report.entries {
        print_review_entry(entry);
    }
    Ok(())
}

fn cmd_project_review_set(args: ProjectReviewSetArgs) -> Result<(), String> {
    let project = require_arg(args.project, "project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let crate_spec = require_arg(args.crate_spec, "crate")?;
    let item = require_arg(args.item, "item")?;
    let source_count = usize::from(args.translation.is_some())
        + usize::from(args.translation_file.is_some())
        + usize::from(args.stdin)
        + usize::from(args.accept_auto);
    if source_count == 0 {
        return Err(
            "missing translation source: use one of --translation, --translation-file, --stdin, or --accept-auto"
                .to_string(),
        );
    }
    if source_count > 1 {
        return Err(
            "use only one of --translation, --translation-file, --stdin, or --accept-auto"
                .to_string(),
        );
    }
    let input = if args.accept_auto {
        ReviewTranslationInput::AcceptAuto
    } else if let Some(text) = args.translation {
        ReviewTranslationInput::Translation(text)
    } else if let Some(path) = args.translation_file {
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("failed to read --translation-file {path}: {error}"))?;
        ReviewTranslationInput::Translation(strip_single_trailing_newline(&text))
    } else {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|error| format!("failed to read --stdin: {error}"))?;
        ReviewTranslationInput::Translation(strip_single_trailing_newline(&text))
    };
    let report = review_set(
        &project_abs,
        &ReviewSetOptions {
            crate_spec,
            item,
            kind: args.kind,
            input,
            note: args.note,
        },
    )?;
    println!(
        "{} manual translation for {} [{}] in {} ({}) -> {}",
        if report.updated { "updated" } else { "added" },
        report.record.path,
        report.record.kind,
        report.crate_key,
        report.record.source_hash,
        report.manual_path.display()
    );
    Ok(())
}

fn cmd_project_review_clear(args: ProjectReviewClearArgs) -> Result<(), String> {
    let project = require_arg(args.project, "project")?;
    let project_abs = absolute_path(Path::new(&project))?;
    let crate_spec = require_arg(args.crate_spec, "crate")?;
    let item = require_arg(args.item, "item")?;
    let report = review_clear(
        &project_abs,
        &ReviewClearOptions {
            crate_spec,
            item,
            kind: args.kind,
            source_hash: args.source_hash,
        },
    )?;
    println!(
        "removed manual translation for {} [{}] item_id={} source_hash={} from {} ({} record(s) remain)",
        report.removed.path,
        report.removed.kind,
        report.removed.item_id,
        report.removed.source_hash,
        report.manual_path.display(),
        report.remaining
    );
    Ok(())
}

fn cmd_archive(args: ArchiveCli) -> Result<bool, String> {
    let archive_arg = args.archive.unwrap_or_else(|| ".".to_string());
    let archive_dir = absolute_path(Path::new(&archive_arg))?;
    let Some(command) = args.command else {
        print_archive_usage();
        return Ok(false);
    };
    match command {
        ArchiveCommands::Add(args) => {
            cmd_archive_add(&archive_dir, args)?;
            Ok(false)
        }
        ArchiveCommands::Update(args) => {
            cmd_archive_update(&archive_dir, args)?;
            Ok(false)
        }
        ArchiveCommands::Sync(args) => {
            cmd_archive_sync(&archive_dir, args)?;
            Ok(false)
        }
        ArchiveCommands::Translate(args) => cmd_archive_translate(&archive_dir, args),
        ArchiveCommands::Status(args) => {
            cmd_archive_status(&archive_dir, args)?;
            Ok(false)
        }
        ArchiveCommands::Review(args) => {
            cmd_archive_review(&archive_dir, args)?;
            Ok(false)
        }
        ArchiveCommands::Map(args) => {
            cmd_archive_map(&archive_dir, args)?;
            Ok(false)
        }
        ArchiveCommands::Site(args) => {
            cmd_archive_site(&archive_dir, args)?;
            Ok(false)
        }
        ArchiveCommands::External(args) => {
            let name = args
                .first()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            Err(format!("unknown archive subcommand: {name}"))
        }
    }
}

fn parse_archive_add_deps(
    deps: Option<&str>,
    dep_specs: &[String],
) -> Result<Option<DepsConfig>, String> {
    match deps {
        None => {
            if dep_specs.is_empty() {
                Ok(None)
            } else {
                Err("--dep requires --deps list".to_string())
            }
        }
        Some(value) => {
            let mode = DepMode::parse(value)?;
            if mode == DepMode::List {
                if dep_specs.is_empty() {
                    return Err(
                        "--deps list requires at least one --dep <name[@version]>".to_string()
                    );
                }
            } else if !dep_specs.is_empty() {
                return Err(format!(
                    "--dep can only be used with --deps list (mode is {})",
                    mode.as_str()
                ));
            }
            Ok(Some(DepsConfig {
                mode,
                explicit: dep_specs.to_vec(),
            }))
        }
    }
}

fn format_string_list(values: &[String]) -> String {
    if values.is_empty() {
        "-".to_string()
    } else {
        values.join(",")
    }
}

fn print_archive_root_summary(label: &str, report: &ArchiveRootSyncReport) {
    println!(
        "{label}: root {} ({}@{}): feature_source={}, features=[{}], all_features={}, no_default_features={}, resolved_features=[{}], rustdoc_args=[{}], lock={} (lock_updated={})",
        report.root,
        report.crate_name,
        report.version,
        report.feature_source,
        format_string_list(&report.features),
        report.all_features,
        report.no_default_features,
        format_string_list(&report.resolved_features),
        format_string_list(&report.rustdoc_args),
        report.lock_path.display(),
        report.lock_updated
    );
}

fn cmd_archive_add(archive_dir: &Path, args: ArchiveAddArgs) -> Result<(), String> {
    let crate_spec = args.crate_spec.ok_or_else(|| {
        "missing crate argument (usage: rustdoctor archive add <crate>[@version])".to_string()
    })?;
    if args.publish && args.no_publish {
        return Err("use only one of --publish or --no-publish".to_string());
    }
    let deps = parse_archive_add_deps(args.deps.as_deref(), &args.dep)?;
    let options = AddRootOptions {
        features: if args.features.is_empty() {
            None
        } else {
            Some(args.features)
        },
        all_features: args.all_features.then_some(true),
        no_default_features: args.no_default_features.then_some(true),
        deps: deps.as_ref().map(|config| config.mode.as_str().to_string()),
        deps_explicit: deps.map(|config| config.explicit).unwrap_or_default(),
        publish: if args.publish {
            Some(true)
        } else if args.no_publish {
            Some(false)
        } else {
            None
        },
    };
    let report = add_root(archive_dir, &crate_spec, &options)?;
    print_archive_root_summary("archive add", &report);
    let project_dir = project_dir_for_root(archive_dir, &report.root)?;
    print_sync_report("synced", &project_dir, &report.sync);
    Ok(())
}

fn cmd_archive_update(archive_dir: &Path, args: ArchiveUpdateArgs) -> Result<(), String> {
    let report = update_archive(
        archive_dir,
        &ArchiveUpdateOptions {
            crate_specs: args.crate_specs,
            dry_run: args.dry_run,
        },
    )?;
    let mut unchanged = 0usize;
    let mut planned = 0usize;
    let mut updated = 0usize;
    for root in &report.roots {
        let from = root.from_version.as_deref().unwrap_or("-");
        match root.action.as_str() {
            "unchanged" => {
                unchanged += 1;
                println!(
                    "  {} ({}): {} -> {} unchanged",
                    root.root, root.crate_name, from, root.to_version
                );
            }
            "initialize" => {
                planned += 1;
                println!(
                    "  {} ({}): {} -> {} would initialize",
                    root.root, root.crate_name, from, root.to_version
                );
            }
            "update" => {
                planned += 1;
                println!(
                    "  {} ({}): {} -> {} would update",
                    root.root, root.crate_name, from, root.to_version
                );
            }
            "initialized" => {
                updated += 1;
                println!(
                    "  {} ({}): {} -> {} initialized",
                    root.root, root.crate_name, from, root.to_version
                );
            }
            "updated" => {
                updated += 1;
                println!(
                    "  {} ({}): {} -> {} updated",
                    root.root, root.crate_name, from, root.to_version
                );
            }
            other => {
                println!(
                    "  {} ({}): {} -> {} {}",
                    root.root, root.crate_name, from, root.to_version, other
                );
            }
        }
    }
    for root_report in &report.synced {
        print_archive_root_summary("archive update", root_report);
        let project_dir = project_dir_for_root(archive_dir, &root_report.root)?;
        print_sync_report("synced", &project_dir, &root_report.sync);
    }
    if report.dry_run {
        println!(
            "archive update (dry-run): {} root(s) checked, {} would change, {} unchanged",
            report.roots.len(),
            planned,
            unchanged
        );
    } else {
        println!(
            "archive update: {} root(s) checked, {} updated, {} unchanged",
            report.roots.len(),
            updated,
            unchanged
        );
    }
    Ok(())
}

fn cmd_archive_sync(archive_dir: &Path, args: ArchiveSyncArgs) -> Result<(), String> {
    let report = sync_archive(
        archive_dir,
        &ArchiveSyncOptions {
            crate_specs: args.crate_specs,
            force: args.force,
        },
    )?;
    for root_report in &report.roots {
        print_archive_root_summary("archive sync", root_report);
        let project_dir = project_dir_for_root(archive_dir, &root_report.root)?;
        print_sync_report("synced", &project_dir, &root_report.sync);
    }
    println!(
        "archive sync: {} root(s) synchronized -> {}",
        report.roots.len(),
        archive_dir.display()
    );
    Ok(())
}

fn cmd_archive_translate(archive_dir: &Path, args: ArchiveTranslateArgs) -> Result<bool, String> {
    let ArchiveTranslateArgs {
        roots,
        crate_specs,
        backend,
        force,
        limit,
        max_chars,
        endpoint,
        model,
        api_key,
        temperature,
        max_tokens,
        prefix,
    } = args;
    let translator = build_translator(
        &backend,
        endpoint,
        model,
        api_key,
        &temperature,
        &max_tokens,
        prefix,
    )?;
    let max_chars: usize = max_chars
        .parse()
        .map_err(|_| "invalid --max-chars".to_string())?;
    let limit: Option<usize> = limit
        .map(|value| value.parse().map_err(|_| "invalid --limit".to_string()))
        .transpose()?;
    let options = ArchiveTranslateOptions {
        roots,
        crate_specs,
        force,
        limit,
        max_chars,
    };
    let progress = ProgressBar::new(0);
    progress.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{bar:40.cyan/blue}] {pos}/{len} ({eta}) {wide_msg}",
        )
        .map_err(|error| format!("invalid progress template: {error}"))?
        .progress_chars("=>-"),
    );
    progress.enable_steady_tick(Duration::from_millis(200));
    let interrupted = install_interrupt_handler();
    let report = {
        let progress_ref = &progress;
        translate_archive_with(
            archive_dir,
            &options,
            &backend,
            translator.as_ref(),
            interrupted.as_ref(),
            &mut |state: &TranslateProgress| {
                progress_ref.set_length(state.total as u64);
                progress_ref.set_position(state.processed as u64);
                if !state.crate_key.is_empty() || !state.path.is_empty() {
                    progress_ref.set_message(format!("{} {}", state.crate_key, state.path));
                }
            },
        )?
    };
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    for summary in &report.crates {
        println!(
            "  {} ({}@{}): {} units [translated={}, failed={}, reused existing={}, reused source={}, manual skipped={}, limit deferred={}, records={}]",
            summary.crate_key,
            summary.crate_name,
            summary.version,
            summary.units,
            summary.translated,
            summary.failed,
            summary.reused_existing,
            summary.reused_source,
            summary.skipped_manual,
            summary.deferred_limit,
            summary.updated_records,
        );
    }
    if report.interrupted {
        progress.abandon_with_message(format!("interrupted ({} saved)", report.written));
        println!(
            "interrupted; saved {} completed translation record(s) -> {}",
            report.written,
            archive_dir.display()
        );
        return Ok(true);
    }
    progress.finish_with_message("done");
    println!(
        "translated {} crate(s): {} new ok, {} failed, {} model call(s), {} reused existing, {} reused source, {} skipped manual, {} deferred by limit; {} auto record(s) written",
        report.crates.len(),
        report.translated,
        report.failed,
        report.model_calls,
        report.reused_existing,
        report.reused_source,
        report.skipped_manual,
        report.deferred_limit,
        report.written,
    );
    Ok(false)
}

fn cmd_archive_status(archive_dir: &Path, args: ArchiveStatusArgs) -> Result<(), String> {
    let report = archive_status(archive_dir, args.all_crates)?;
    if args.json {
        let json = serde_json::to_string_pretty(&report)
            .map_err(|error| format!("failed to serialize archive status: {error}"))?;
        println!("{json}");
        return Ok(());
    }
    println!(
        "archive {}: {} root(s)",
        report.archive_dir,
        report.roots.len()
    );
    for root in &report.roots {
        let Some(status) = &root.status else {
            if let Some(error) = &root.error {
                eprintln!("warning: archive root {}: {error}", root.root);
                println!("  root {}: error: {error}", root.root);
            } else {
                println!(
                    "  root {}: not initialized ({})",
                    root.root, root.project_dir
                );
            }
            continue;
        };
        for warning in &status.warnings {
            eprintln!("warning: root {}: {warning}", root.root);
        }
        println!(
            "  root {}: project {} (root={}, package={}, deps={})",
            root.root,
            status.project_dir,
            status.root_crate_key,
            status.target.package,
            status.target.deps.mode.as_str()
        );
        for crate_status in &status.crates {
            let counts = &crate_status.counts;
            let features = if crate_status.resolved_features.is_empty() {
                "-".to_string()
            } else {
                crate_status.resolved_features.join(",")
            };
            let state = if crate_status.active {
                "active"
            } else {
                "inactive"
            };
            println!(
                "    {} ({}@{}): {} units [active={state}, selected_by={}, version={}, features=[{features}], auto ok={}/error={}, manual active={}/stale={}/obsolete={}/conflict={}, pending={}, fingerprint={}]",
                crate_status.crate_key,
                crate_status.crate_name,
                crate_status.version,
                counts.units,
                crate_status.selected_by.as_str(),
                crate_status.version,
                counts.auto_ok,
                counts.auto_error,
                counts.manual_active,
                counts.manual_stale,
                counts.manual_obsolete,
                counts.manual_conflict,
                counts.pending,
                crate_status.fingerprint_status,
            );
        }
    }
    Ok(())
}

fn resolve_archive_review_project(
    archive_dir: &Path,
    root: Option<&str>,
) -> Result<PathBuf, String> {
    let catalog = read_catalog(archive_dir)?;
    let selected = match root {
        Some(raw) => raw.trim().to_string(),
        None => match catalog.roots.as_slice() {
            [only] => only.name.clone(),
            [] => {
                return Err(
                    "archive catalog has no roots; add one with `archive add <crate>`".to_string(),
                );
            }
            _ => {
                let names = catalog
                    .roots
                    .iter()
                    .map(|item| item.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!("missing --root (archive roots: {names})"));
            }
        },
    };
    if !catalog.roots.iter().any(|item| item.name == selected) {
        let names = if catalog.roots.is_empty() {
            "-".to_string()
        } else {
            catalog
                .roots
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(format!(
            "unknown catalog root {selected:?}; available roots: {names}"
        ));
    }
    let project_dir = project_dir_for_root(archive_dir, &selected)?;
    if !project_dir.join("manifest.json").is_file() {
        return Err(format!(
            "archive root {selected:?} has not been synchronized: {} is missing; run `archive sync` first",
            project_dir.join("manifest.json").display()
        ));
    }
    Ok(project_dir)
}

fn cmd_archive_review(archive_dir: &Path, args: ArchiveReviewArgs) -> Result<(), String> {
    let Some(command) = args.command else {
        print_archive_review_usage();
        return Ok(());
    };
    match command {
        ArchiveReviewCommands::List(args) => {
            let project = resolve_archive_review_project(archive_dir, args.root.as_deref())?;
            cmd_project_review_list(ProjectReviewListArgs {
                project: Some(project.to_string_lossy().into_owned()),
                crate_spec: args.crate_spec,
                state: args.state,
                json: args.json,
            })
        }
        ArchiveReviewCommands::Set(args) => {
            let project = resolve_archive_review_project(archive_dir, args.root.as_deref())?;
            cmd_project_review_set(ProjectReviewSetArgs {
                project: Some(project.to_string_lossy().into_owned()),
                crate_spec: args.crate_spec,
                item: args.item,
                kind: args.kind,
                translation: args.translation,
                translation_file: args.translation_file,
                stdin: args.stdin,
                accept_auto: args.accept_auto,
                note: args.note,
            })
        }
        ArchiveReviewCommands::Clear(args) => {
            let project = resolve_archive_review_project(archive_dir, args.root.as_deref())?;
            cmd_project_review_clear(ProjectReviewClearArgs {
                project: Some(project.to_string_lossy().into_owned()),
                crate_spec: args.crate_spec,
                item: args.item,
                kind: args.kind,
                source_hash: args.source_hash,
            })
        }
    }
}

fn cmd_archive_map(archive_dir: &Path, args: ArchiveMapArgs) -> Result<(), String> {
    let root = require_arg(args.root, "root")?;
    let out = require_arg(args.out, "out")?;
    let out_abs = absolute_path(Path::new(&out))?;
    let report = map_archive_root(archive_dir, &root, Some(&out_abs), args.strict)?;
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    print_map_summary(&format!("archive map (root={root})"), &report);
    Ok(())
}

fn cmd_archive_site(archive_dir: &Path, args: ArchiveSiteArgs) -> Result<(), String> {
    let Some(ArchiveSiteCommands::Build(args)) = args.command else {
        print_archive_site_usage();
        return Ok(());
    };
    let out = require_arg(args.out, "out")?;
    let report = build_site(
        archive_dir,
        &SiteBuildOptions {
            out: PathBuf::from(out),
            roots: args.roots,
            versions: args.versions,
            base_path: args.base_path,
            rustdoc: args.rustdoc,
        },
    )?;
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    for krate in &report.crates {
        println!(
            "  {} {} (versions=[{}], roots=[{}]) -> {}",
            krate.name,
            krate.latest,
            format_string_list(&krate.versions),
            format_string_list(&krate.roots),
            krate.path
        );
    }
    println!(
        "archive site: {} root(s), {} crate(s), {} generated, {} cached, {} html file(s), {} link(s), {} redirect(s), {} issue(s) -> {}",
        report.roots.len(),
        report.crates.len(),
        report.generated,
        report.cache_hits,
        report.html.files,
        report.html.links,
        report.html.redirects,
        report.html.issues.len(),
        report.out_dir.display()
    );
    Ok(())
}

fn load_json(path: &str) -> Result<rustdoc_types::Crate, String> {
    let data = fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    serde_json::from_slice(&data).map_err(|error| format!("{path}: {error}"))
}

fn run_command(program: &str, args: &[String], env: Option<(&str, &str)>) -> Result<(), String> {
    let mut command = Command::new(program);
    command.args(args);
    if let Some((key, value)) = env {
        command.env(key, value);
    }
    let status = command
        .status()
        .map_err(|error| format!("failed to run {program}: {error}"))?;
    if !status.success() {
        return Err(format!("{program} exited with {status}"));
    }
    Ok(())
}

fn print_usage() {
    println!(
        "rustdoctor <command> [options]\n\n\
Commands:\n\
  extract    (--json <rustdoc.json> | --json-dir <dir>) --out <units.jsonl> [--builtin-docs <core/src>]\n\
  translate  --units <units.jsonl> --out <translations.jsonl> [--backend mock|openai] [--existing <file>] [--limit N]\n\
  eval       --translations <translations.jsonl> [--out <report.json>] [--markdown <report.md>]\n\
  map        --translations <translations.jsonl> --out <map.json>\n\
  check-html --html <html-dir>                       Validate ids, fragments, and links\n\
  run        --rustdoc <rustdoc> --source <lib.rs> --crate-name <name> --out-dir <dir> [--backend mock|openai]\n\
  project    init|sync|translate|status|map|review ... (see `rustdoctor project --help`)\n\
  archive    add|update|sync|translate|status|review|map|site ... (see `rustdoctor archive --help`)\n\
  debug      --json <rustdoc.json> [--limit N]\n\n\
Backends:\n\
  mock       prefix each prose line with 【译】\n\
  openai     POST to an OpenAI-compatible /v1/chat/completions endpoint\n\n\
Interrupt:\n\
  Ctrl+C finishes the current item, saves completed translations, and exits with code 130.\n\
  Press Ctrl+C again to exit immediately.\n"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap()
    }

    #[test]
    fn clap_parses_project_options_with_equals_and_repeated_values() {
        let cli = parse(&[
            "rustdoctor",
            "project",
            "init",
            "--manifest-path",
            "old/Cargo.toml",
            "--manifest-path=new/Cargo.toml",
            "--package",
            "demo",
            "--out",
            "out-dir",
            "--deps=list",
            "--dep",
            "serde",
            "--dep=tokio@1.0",
            "--features",
            "f1",
            "--features=f2",
            "--all-features",
            "--no-default-features",
            "--target",
            "x86_64-unknown-linux-gnu",
            "--toolchain",
            "nightly",
            "--rustdoc",
            "rustdoc",
            "--target-dir",
            "target-dir",
        ]);
        let Some(Commands::Project(ProjectCli {
            command: Some(ProjectCommands::Init(args)),
        })) = cli.command
        else {
            panic!("expected project init");
        };
        assert_eq!(args.target.manifest_path.as_deref(), Some("new/Cargo.toml"));
        assert_eq!(args.target.package.as_deref(), Some("demo"));
        assert_eq!(args.out.as_deref(), Some("out-dir"));
        assert_eq!(args.target.deps.as_deref(), Some("list"));
        assert_eq!(args.target.dep, ["serde", "tokio@1.0"]);
        assert_eq!(args.target.features, ["f1", "f2"]);
        assert!(args.target.all_features);
        assert!(args.target.no_default_features);
        assert!(!args.target.no_deps);
        assert!(!args.target.all_deps);
        assert_eq!(
            args.target.target.as_deref(),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(args.target.toolchain.as_deref(), Some("nightly"));
        assert_eq!(args.target.rustdoc.as_deref(), Some("rustdoc"));
        assert_eq!(args.target.target_dir.as_deref(), Some("target-dir"));
    }

    #[test]
    fn clap_parses_repeated_project_subcommand_flags_and_crates() {
        let cli = parse(&[
            "rustdoctor",
            "project",
            "sync",
            "--project",
            "old",
            "--project=new",
            "--dep",
            "a",
            "--dep=b",
            "--features",
            "f1",
            "--features=f2",
            "--all-features",
            "--no-default-features",
            "--no-deps",
            "--force",
            "--force",
        ]);
        let Some(Commands::Project(ProjectCli {
            command: Some(ProjectCommands::Sync(args)),
        })) = cli.command
        else {
            panic!("expected project sync");
        };
        assert_eq!(args.project.as_deref(), Some("new"));
        assert_eq!(args.target.dep, ["a", "b"]);
        assert_eq!(args.target.features, ["f1", "f2"]);
        assert!(args.target.all_features);
        assert!(args.target.no_default_features);
        assert!(args.target.no_deps);
        assert!(!args.target.all_deps);
        assert!(args.force);

        let cli = parse(&[
            "rustdoctor",
            "project",
            "translate",
            "--project",
            "project-dir",
            "--backend=mock",
            "--crate",
            "demo",
            "--crate=serde@1.0.0",
            "--force",
            "--limit=5",
        ]);
        let Some(Commands::Project(ProjectCli {
            command: Some(ProjectCommands::Translate(args)),
        })) = cli.command
        else {
            panic!("expected project translate");
        };
        assert_eq!(args.project.as_deref(), Some("project-dir"));
        assert_eq!(args.backend.as_deref(), Some("mock"));
        assert_eq!(args.crate_specs, ["demo", "serde@1.0.0"]);
        assert!(args.force);
        assert_eq!(args.limit.as_deref(), Some("5"));
        assert_eq!(args.max_chars, DEFAULT_MAX_CHARS);
        assert_eq!(args.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(args.model, DEFAULT_MODEL);
        assert_eq!(args.temperature, DEFAULT_TEMPERATURE);
        assert_eq!(args.max_tokens, DEFAULT_MAX_TOKENS);
        assert_eq!(args.prefix, DEFAULT_PREFIX);

        let cli = parse(&[
            "rustdoctor",
            "project",
            "map",
            "--project",
            "old",
            "--project=new",
            "--out=map.json",
            "--strict",
            "--strict",
        ]);
        let Some(Commands::Project(ProjectCli {
            command: Some(ProjectCommands::Map(args)),
        })) = cli.command
        else {
            panic!("expected project map");
        };
        assert_eq!(args.project.as_deref(), Some("new"));
        assert_eq!(args.out.as_deref(), Some("map.json"));
        assert!(args.strict);
    }

    #[test]
    fn clap_parses_project_review_subcommands_and_flags() {
        let cli = parse(&[
            "rustdoctor",
            "project",
            "review",
            "list",
            "--project",
            "old",
            "--project=new",
            "--crate=demo@0.1.0",
            "--state",
            "stale",
            "--json",
        ]);
        let Some(Commands::Project(ProjectCli {
            command:
                Some(ProjectCommands::Review(ProjectReviewArgs {
                    command: Some(ProjectReviewCommands::List(args)),
                })),
        })) = cli.command
        else {
            panic!("expected project review list");
        };
        assert_eq!(args.project.as_deref(), Some("new"));
        assert_eq!(args.crate_spec.as_deref(), Some("demo@0.1.0"));
        assert_eq!(args.state, "stale");
        assert!(args.json);

        let cli = parse(&[
            "rustdoctor",
            "project",
            "review",
            "set",
            "--project",
            "proj",
            "--crate",
            "demo",
            "--item=demo::f",
            "--kind",
            "function",
            "--translation-file",
            "translation.txt",
            "--note=reviewed",
        ]);
        let Some(Commands::Project(ProjectCli {
            command:
                Some(ProjectCommands::Review(ProjectReviewArgs {
                    command: Some(ProjectReviewCommands::Set(args)),
                })),
        })) = cli.command
        else {
            panic!("expected project review set");
        };
        assert_eq!(args.project.as_deref(), Some("proj"));
        assert_eq!(args.crate_spec.as_deref(), Some("demo"));
        assert_eq!(args.item.as_deref(), Some("demo::f"));
        assert_eq!(args.kind.as_deref(), Some("function"));
        assert_eq!(args.translation, None);
        assert_eq!(args.translation_file.as_deref(), Some("translation.txt"));
        assert!(!args.stdin);
        assert!(!args.accept_auto);
        assert_eq!(args.note.as_deref(), Some("reviewed"));

        let cli = parse(&[
            "rustdoctor",
            "project",
            "review",
            "set",
            "--project",
            "proj",
            "--crate",
            "demo",
            "--item",
            "demo::f",
            "--accept-auto",
            "--stdin",
        ]);
        let Some(Commands::Project(ProjectCli {
            command:
                Some(ProjectCommands::Review(ProjectReviewArgs {
                    command: Some(ProjectReviewCommands::Set(args)),
                })),
        })) = cli.command
        else {
            panic!("expected project review set --accept-auto");
        };
        assert!(args.accept_auto);
        assert!(args.stdin);
        assert_eq!(args.translation, None);

        let cli = parse(&[
            "rustdoctor",
            "project",
            "review",
            "clear",
            "--project",
            "proj",
            "--crate",
            "demo",
            "--item",
            "u1",
            "--kind=function",
            "--source-hash=sha256:abc",
        ]);
        let Some(Commands::Project(ProjectCli {
            command:
                Some(ProjectCommands::Review(ProjectReviewArgs {
                    command: Some(ProjectReviewCommands::Clear(args)),
                })),
        })) = cli.command
        else {
            panic!("expected project review clear");
        };
        assert_eq!(args.project.as_deref(), Some("proj"));
        assert_eq!(args.crate_spec.as_deref(), Some("demo"));
        assert_eq!(args.item.as_deref(), Some("u1"));
        assert_eq!(args.kind.as_deref(), Some("function"));
        assert_eq!(args.source_hash.as_deref(), Some("sha256:abc"));
    }

    #[test]
    fn clap_parses_archive_add_update_sync_status_and_translate() {
        let cli = parse(&[
            "rustdoctor",
            "archive",
            "--archive",
            "arch",
            "add",
            "demo@1.2.3",
            "--features",
            "f1,f2",
            "--features=f3",
            "--all-features",
            "--no-default-features",
            "--deps",
            "list",
            "--dep",
            "serde@1.0",
            "--dep=tokio",
            "--publish",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive,
            command: Some(ArchiveCommands::Add(args)),
        })) = cli.command
        else {
            panic!("expected archive add");
        };
        assert_eq!(archive.as_deref(), Some("arch"));
        assert_eq!(args.crate_spec.as_deref(), Some("demo@1.2.3"));
        assert_eq!(args.features, ["f1,f2", "f3"]);
        assert!(args.all_features);
        assert!(args.no_default_features);
        assert_eq!(args.deps.as_deref(), Some("list"));
        assert_eq!(args.dep, ["serde@1.0", "tokio"]);
        assert!(args.publish);
        assert!(!args.no_publish);

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "add",
            "--archive=arch2",
            "demo",
            "--no-publish",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive,
            command: Some(ArchiveCommands::Add(args)),
        })) = cli.command
        else {
            panic!("expected archive add with trailing global --archive");
        };
        assert_eq!(archive.as_deref(), Some("arch2"));
        assert!(!args.publish);
        assert!(args.no_publish);

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "update",
            "--crate",
            "a",
            "--crate=b@2.0.0",
            "--dry-run",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command: Some(ArchiveCommands::Update(args)),
        })) = cli.command
        else {
            panic!("expected archive update");
        };
        assert_eq!(args.crate_specs, ["a", "b@2.0.0"]);
        assert!(args.dry_run);

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "sync",
            "--crate",
            "a",
            "--crate=b",
            "--force",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command: Some(ArchiveCommands::Sync(args)),
        })) = cli.command
        else {
            panic!("expected archive sync");
        };
        assert_eq!(args.crate_specs, ["a", "b"]);
        assert!(args.force);

        let cli = parse(&["rustdoctor", "archive", "status", "--json", "--all-crates"]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command: Some(ArchiveCommands::Status(args)),
        })) = cli.command
        else {
            panic!("expected archive status");
        };
        assert!(args.json);
        assert!(args.all_crates);

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "translate",
            "--root",
            "r1",
            "--root=r2",
            "--crate",
            "demo",
            "--crate=serde@1.0.0",
            "--backend=mock",
            "--force",
            "--limit=7",
            "--max-chars=900",
            "--prefix=ZH:",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command: Some(ArchiveCommands::Translate(args)),
        })) = cli.command
        else {
            panic!("expected archive translate");
        };
        assert_eq!(args.roots, ["r1", "r2"]);
        assert_eq!(args.crate_specs, ["demo", "serde@1.0.0"]);
        assert_eq!(args.backend, "mock");
        assert!(args.force);
        assert_eq!(args.limit.as_deref(), Some("7"));
        assert_eq!(args.max_chars, "900");
        assert_eq!(args.prefix, "ZH:");
        assert_eq!(args.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(args.model, DEFAULT_MODEL);
        assert_eq!(args.temperature, DEFAULT_TEMPERATURE);
        assert_eq!(args.max_tokens, DEFAULT_MAX_TOKENS);
    }

    #[test]
    fn clap_parses_archive_review_map_and_site_build() {
        let cli = parse(&[
            "rustdoctor",
            "archive",
            "review",
            "list",
            "--archive",
            "arch",
            "--root",
            "demo",
            "--crate=demo@0.1.0",
            "--state",
            "stale",
            "--json",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive,
            command:
                Some(ArchiveCommands::Review(ArchiveReviewArgs {
                    command: Some(ArchiveReviewCommands::List(args)),
                })),
        })) = cli.command
        else {
            panic!("expected archive review list");
        };
        assert_eq!(archive.as_deref(), Some("arch"));
        assert_eq!(args.root.as_deref(), Some("demo"));
        assert_eq!(args.crate_spec.as_deref(), Some("demo@0.1.0"));
        assert_eq!(args.state, "stale");
        assert!(args.json);

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "review",
            "set",
            "--root=demo",
            "--crate",
            "demo",
            "--item",
            "demo::f",
            "--kind=function",
            "--translation",
            "译文",
            "--note=ok",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command:
                Some(ArchiveCommands::Review(ArchiveReviewArgs {
                    command: Some(ArchiveReviewCommands::Set(args)),
                })),
        })) = cli.command
        else {
            panic!("expected archive review set");
        };
        assert_eq!(args.root.as_deref(), Some("demo"));
        assert_eq!(args.crate_spec.as_deref(), Some("demo"));
        assert_eq!(args.item.as_deref(), Some("demo::f"));
        assert_eq!(args.kind.as_deref(), Some("function"));
        assert_eq!(args.translation.as_deref(), Some("译文"));
        assert_eq!(args.note.as_deref(), Some("ok"));
        assert!(!args.stdin);
        assert!(!args.accept_auto);

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "review",
            "clear",
            "--crate",
            "demo",
            "--item=u1",
            "--source-hash=sha256:abc",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command:
                Some(ArchiveCommands::Review(ArchiveReviewArgs {
                    command: Some(ArchiveReviewCommands::Clear(args)),
                })),
        })) = cli.command
        else {
            panic!("expected archive review clear");
        };
        assert_eq!(args.root, None);
        assert_eq!(args.crate_spec.as_deref(), Some("demo"));
        assert_eq!(args.item.as_deref(), Some("u1"));
        assert_eq!(args.source_hash.as_deref(), Some("sha256:abc"));

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "map",
            "--root",
            "demo",
            "--out=map.json",
            "--strict",
            "--strict",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command: Some(ArchiveCommands::Map(args)),
        })) = cli.command
        else {
            panic!("expected archive map");
        };
        assert_eq!(args.root.as_deref(), Some("demo"));
        assert_eq!(args.out.as_deref(), Some("map.json"));
        assert!(args.strict);

        let cli = parse(&[
            "rustdoctor",
            "archive",
            "site",
            "build",
            "--out",
            "site-dir",
            "--root",
            "r1",
            "--root=r2",
            "--versions=all",
            "--base-path",
            "/repo/",
            "--rustdoc",
            "rustdoc-patched",
        ]);
        let Some(Commands::Archive(ArchiveCli {
            archive: None,
            command:
                Some(ArchiveCommands::Site(ArchiveSiteArgs {
                    command: Some(ArchiveSiteCommands::Build(args)),
                })),
        })) = cli.command
        else {
            panic!("expected archive site build");
        };
        assert_eq!(args.out.as_deref(), Some("site-dir"));
        assert_eq!(args.roots, ["r1", "r2"]);
        assert_eq!(args.versions, "all");
        assert_eq!(args.base_path.as_deref(), Some("/repo/"));
        assert_eq!(args.rustdoc.as_deref(), Some("rustdoc-patched"));

        let cli = parse(&["rustdoctor", "archive", "site", "build", "--out=x"]);
        let Some(Commands::Archive(ArchiveCli {
            command:
                Some(ArchiveCommands::Site(ArchiveSiteArgs {
                    command: Some(ArchiveSiteCommands::Build(args)),
                })),
            ..
        })) = cli.command
        else {
            panic!("expected default archive site build options");
        };
        assert_eq!(args.versions, "latest");
        assert!(args.roots.is_empty());
        assert_eq!(args.base_path, None);

        let cli = parse(&[
            "rustdoctor",
            "check-html",
            "--html",
            "site",
            "--base-path=/repo/",
        ]);
        let Some(Commands::CheckHtml(args)) = cli.command else {
            panic!("expected check-html");
        };
        assert_eq!(args.html.as_deref(), Some("site"));
        assert_eq!(args.base_path.as_deref(), Some("/repo/"));
    }

    #[test]
    fn clap_parses_run_trailing_rustdoc_arguments() {
        for args in [
            vec![
                "rustdoctor",
                "run",
                "--rustdoc",
                "rustdoc",
                "--source",
                "lib.rs",
                "--crate-name",
                "demo",
                "--out-dir",
                "out",
                "--",
                "--sysroot",
                "sysroot",
                "--extern",
                "dep=dep.rlib",
            ],
            vec![
                "rustdoctor",
                "run",
                "--rustdoc",
                "rustdoc",
                "--source",
                "lib.rs",
                "--crate-name",
                "demo",
                "--out-dir",
                "out",
                "--sysroot",
                "sysroot",
                "--extern",
                "dep=dep.rlib",
            ],
        ] {
            let cli = parse(&args);
            let Some(Commands::Run(args)) = cli.command else {
                panic!("expected run");
            };
            assert_eq!(args.rustdoc.as_deref(), Some("rustdoc"));
            assert_eq!(args.source.as_deref(), Some("lib.rs"));
            assert_eq!(args.crate_name.as_deref(), Some("demo"));
            assert_eq!(args.out_dir.as_deref(), Some("out"));
            assert_eq!(args.edition, DEFAULT_EDITION);
            assert_eq!(args.backend, DEFAULT_BACKEND);
            assert_eq!(
                args.rest,
                ["--sysroot", "sysroot", "--extern", "dep=dep.rlib"]
            );
        }
    }
}
