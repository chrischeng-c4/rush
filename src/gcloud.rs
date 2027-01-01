//! Accelerated `gcloud` read-only subset (Issues 017 and 022).
//!
//! Two execution tiers:
//! 1. In-process fast path (`try_run_gcloud`):
//!    - `gcloud config get-value <section/property>` (and alias `config get`)
//!    - `gcloud config list [SECTION/ | SECTION/PROPERTY]` (default INI, `--format=json`,
//!      `--format=value(...)`)
//!
//!    Respects exact `gcloud` precedence: CLI flags (`--project`, `--account`,
//!    `--billing-project`, `--quiet`) > `CLOUDSDK_<SECTION>_<PROP>` env vars >
//!    active configuration (`--configuration` > `CLOUDSDK_ACTIVE_CONFIG_NAME` >
//!    `$CLOUDSDK_CONFIG/active_config` > `default`) INI file >
//!    `<sdk_root>/properties` installation defaults.
//!
//! 2. Daemon-accelerated path (`op: "gcloud_read"` in `rush --daemon`, sharing
//!    `GhPool` / `CurlClient` HTTP/2 connection pool):
//!    - `gcloud auth print-access-token`: RAM-only cached token with 15-minute TTL
//!      (respects `CLOUDSDK_AUTH_ACCESS_TOKEN`, invalidated on account/config change,
//!      never logged or persisted).
//!    - `gcloud container clusters list --format=json`
//!    - `gcloud container node-pools list --cluster <c> --format=json`
//!    - projects, Run services, GKE cluster descriptions and Storage JSON
//!    - Storage and gsutil listings, including text output and metadata
//!
//!    Supports `RUSH_GCLOUD_API_BASE` in the daemon for localhost mock-server testing.
//!
//! Any unrecognized flag, unsupported output format, TTY stdout, write command,
//! or `RUSH_EXTERNAL=1` falls back transparently to real `gcloud`.

#[cfg(target_os = "macos")]
pub(crate) mod auth;
#[cfg(target_os = "macos")]
pub(crate) mod errors;
mod output;
mod reads;
pub(crate) mod store;
#[cfg(target_os = "macos")]
pub(crate) mod token;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::ipc::{self, Json};
use crate::shell::Var;
use crate::sys;

use crate::google::{field, storage, Args, CliOutput, Env};

// ---------------------------------------------------------------------------
// Environment & Config Resolution Helpers
// ---------------------------------------------------------------------------

fn env_lookup(vars: &HashMap<String, Var>, temp: &[(String, String)], key: &str) -> Option<String> {
    Env { vars, temp }.get(key).map(str::to_string)
}

fn collect_exported_env(
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(vars.len() + temp.len());
    for (k, v) in vars {
        if v.exported {
            map.insert(k.clone(), v.val.clone());
        }
    }
    for (k, v) in temp {
        map.insert(k.clone(), v.clone());
    }
    map
}

fn resolve_config_dir(vars: &HashMap<String, Var>, temp: &[(String, String)]) -> Option<PathBuf> {
    if let Some(d) = env_lookup(vars, temp, "CLOUDSDK_CONFIG") {
        if !d.is_empty() {
            return Some(PathBuf::from(d));
        }
    }
    let home = env_lookup(vars, temp, "HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".config").join("gcloud"))
}

fn is_valid_config_name(name: &str) -> bool {
    if name == "NONE" {
        return true;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A missing profile is valid. An unreadable, malformed or non-regular
/// profile must never silently select another account or stall the shell.
fn optional_config(path: &Path, limit: u64) -> Option<String> {
    crate::google::read_text(path, limit).or_else(|| (!path.try_exists().ok()?).then(String::new))
}

/// Resolve active configuration name using exact `gcloud` precedence:
/// `--configuration` > `CLOUDSDK_ACTIVE_CONFIG_NAME` > `$CLOUDSDK_CONFIG/active_config` > `"default"`.
/// Returns `None` to fall back if `active_config` has corrupt/unusual content.
fn resolve_active_config_name(
    flag_configuration: Option<&str>,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    config_dir: &Path,
) -> Option<String> {
    if let Some(c) = flag_configuration {
        if !c.is_empty() {
            return is_valid_config_name(c).then(|| c.to_string());
        }
    }
    if let Some(c) = env_lookup(vars, temp, "CLOUDSDK_ACTIVE_CONFIG_NAME") {
        if !c.is_empty() {
            return is_valid_config_name(&c).then_some(c);
        }
    }
    let content = optional_config(&config_dir.join("active_config"), 4096)?;
    if content.is_empty() {
        Some("default".to_string())
    } else {
        is_valid_config_name(&content).then_some(content)
    }
}

/// Locate `<sdk_root>/properties` by resolving the `gcloud` executable on `PATH`
/// (or `argv0` if it contains `/`) and following symlinks.
fn find_installation_properties(
    argv0: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<PathBuf> {
    let bin_path = if argv0.contains('/') {
        PathBuf::from(argv0)
    } else {
        let path_env = env_lookup(vars, temp, "PATH")?;
        let mut found = None;
        for dir in path_env.split(':') {
            let cand = if dir.is_empty() {
                PathBuf::from(argv0)
            } else {
                Path::new(dir).join(argv0)
            };
            if cand.is_file() {
                found = Some(cand);
                break;
            }
        }
        found?
    };
    let canonical = std::fs::canonicalize(bin_path).ok()?;
    let sdk_root = canonical.parent()?.parent()?;
    let props = sdk_root.join("properties");
    if props.is_file() {
        Some(props)
    } else {
        None
    }
}

fn parse_ini_into(
    content: &str,
    map: &mut BTreeMap<String, BTreeMap<String, String>>,
) -> Option<()> {
    // Duplicate keys are forbidden within a file. The profile may, however,
    // intentionally override an installation-level property.
    let mut file: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut section = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
            continue;
        }
        // Indented continuations and nonstandard section syntax require
        // the full SDK config parser.
        if line.starts_with(char::is_whitespace) {
            return None;
        }
        if let Some(name) = trimmed.strip_prefix('[') {
            let name = name.strip_suffix(']')?.to_ascii_lowercase();
            if name.is_empty() || name.trim() != name || file.contains_key(&name) {
                return None;
            }
            section = Some(file.entry(name).or_default());
            continue;
        }
        let (key, value) = trimmed.split_once(['=', ':'])?;
        let key = key.trim_end().to_ascii_lowercase();
        if key.is_empty()
            || section
                .as_mut()?
                .insert(key, value.trim_start().to_owned())
                .is_some()
        {
            return None;
        }
    }
    for (name, values) in file {
        if !values.is_empty() {
            map.entry(name).or_default().extend(values);
        }
    }
    Some(())
}

/// Non-property `CLOUDSDK_*` environment variables that must NOT be injected as config properties.
const SPECIAL_CLOUDSDK_ENVS: &[&str] = &[
    "CLOUDSDK_CONFIG",
    "CLOUDSDK_ACTIVE_CONFIG_NAME",
    "CLOUDSDK_PYTHON",
    "CLOUDSDK_PYTHON_SITEPACKAGES",
    "CLOUDSDK_PYTHON_ARGS",
    "CLOUDSDK_GSUTIL_PYTHON",
    "CLOUDSDK_BQ_PYTHON",
    "CLOUDSDK_AUTH_ACCESS_TOKEN",
    "CLOUDSDK_ROOT_DIR",
    "CLOUDSDK_ENCODING",
    "CLOUDSDK_COMPONENT_MANAGER_SNAPSHOT_URL",
    "CLOUDSDK_METRICS_ENVIRONMENT",
    "CLOUDSDK_METRICS_ENVIRONMENT_VERSION",
];

/// Known gcloud property sections (sorted longest-prefix-first for unambiguous env var splitting).
const KNOWN_SECTIONS_UPPER: &[&str] = &[
    "API_ENDPOINT_OVERRIDES",
    "API_CLIENT_OVERRIDES",
    "NETWORK_CONNECTIVITY",
    "DEPLOYMENT_MANAGER",
    "COMPONENT_MANAGER",
    "CONFIG_DELIVERY",
    "CONTEXT_AWARE",
    "ACCESSIBILITY",
    "DIAGNOSTICS",
    "WORKSTATIONS",
    "AI_PLATFORM",
    "LIFESCIENCES",
    "MEDIA_ASSET",
    "EDGE_CLOUD",
    "HEALTHCARE",
    "TRANSCODER",
    "CLOUD_RUN",
    "ARTIFACTS",
    "CONTAINER",
    "DATASTORE",
    "EMULATORS",
    "FILESTORE",
    "FUNCTIONS",
    "METASTORE",
    "ML_ENGINE",
    "NOTEBOOKS",
    "SCHEDULER",
    "WORKFLOWS",
    "COMPOSER",
    "DATAFLOW",
    "DATAPLEX",
    "DATAPROC",
    "EVENTARC",
    "MEMCACHE",
    "TRANSFER",
    "ALLOYDB",
    "BILLING",
    "COMPUTE",
    "LOGGING",
    "METRICS",
    "SECRETS",
    "SPANNER",
    "STORAGE",
    "ANTHOS",
    "BUILDS",
    "DEPLOY",
    "GKEHUB",
    "PUBSUB",
    "SURVEY",
    "VMWARE",
    "BATCH",
    "PROXY",
    "REDIS",
    "TASKS",
    "TRACE",
    "AUTH",
    "CORE",
    "APP",
    "IAM",
    "IAP",
    "KMS",
    "RUN",
    "SCC",
    "SQL",
    "AI",
];

fn split_cloudsdk_env_key(env_key: &str) -> Option<(String, String)> {
    if SPECIAL_CLOUDSDK_ENVS.contains(&env_key) {
        return None;
    }
    let rest = env_key.strip_prefix("CLOUDSDK_")?;
    for &sec in KNOWN_SECTIONS_UPPER {
        if let Some(prop) = rest.strip_prefix(sec).and_then(|s| s.strip_prefix('_')) {
            if !prop.is_empty() {
                return Some((sec.to_ascii_lowercase(), prop.to_ascii_lowercase()));
            }
        }
    }
    None
}

fn builtin_default_property(section: &str, prop: &str) -> Option<&'static str> {
    match (section, prop) {
        ("billing", "quota_project") => Some("CURRENT_PROJECT"),
        ("core", "universe_domain") => Some("googleapis.com"),
        ("core", "verbosity") => Some("warning"),
        ("core", "disable_color") => Some("False"),
        ("core", "show_structured_logs") => Some("never"),
        _ => None,
    }
}

fn is_known_property(section: &str, prop: &str) -> bool {
    if builtin_default_property(section, prop).is_some() {
        return true;
    }
    match section {
        "core" => matches!(
            prop,
            "project"
                | "account"
                | "pass_credentials_to_gsutil"
                | "disable_prompts"
                | "disable_usage_reporting"
                | "disable_file_logging"
                | "log_http"
                | "max_log_days"
                | "custom_ca_certs_file"
                | "default_regional_backend_service"
                | "trace_token"
                | "user_output_enabled"
                | "console_log_format"
        ),
        "compute" => matches!(
            prop,
            "region" | "zone" | "image_family_scope" | "use_new_list_usable_subnets_api"
        ),
        "container" => matches!(
            prop,
            "cluster"
                | "build_timeout"
                | "use_client_certificate"
                | "use_application_default_credentials"
                | "use_v1_api_client"
        ),
        "run" => matches!(prop, "region" | "platform" | "cluster" | "cluster_location"),
        "artifacts" => matches!(prop, "location" | "repository"),
        "builds" => matches!(prop, "use_kaniko" | "kaniko_cache_ttl" | "timeout"),
        "functions" => matches!(prop, "region" | "gen2"),
        "dataproc" => matches!(prop, "region"),
        "storage" => matches!(
            prop,
            "parallel_composite_upload_enabled" | "check_hashes" | "process_count" | "thread_count"
        ),
        "auth" => matches!(
            prop,
            "impersonate_service_account"
                | "credential_file_override"
                | "disable_credentials"
                | "token_host"
        ),
        "proxy" => matches!(
            prop,
            "type" | "address" | "port" | "username" | "password" | "rdns"
        ),
        "sql" | "ai" => matches!(prop, "region"),
        "deploy" => matches!(prop, "region" | "delivery_pipeline"),
        "pubsub" => matches!(prop, "endpoint"),
        "secrets" => matches!(prop, "locations" | "replication-policy"),
        "accessibility" => matches!(prop, "screen_reader"),
        "component_manager" => matches!(prop, "disable_update_check" | "additional_repositories"),
        _ => false,
    }
}

#[derive(Default)]
pub(in crate::gcloud) struct GlobalFlags {
    pub(in crate::gcloud) project: Option<String>,
    pub(in crate::gcloud) account: Option<String>,
    pub(in crate::gcloud) billing_project: Option<String>,
    pub(in crate::gcloud) configuration: Option<String>,
    pub(in crate::gcloud) format: Option<String>,
    pub(in crate::gcloud) quiet: bool,
    display: Option<output::Display>,
    projects_limit: Option<i64>,
    project_filter: Option<String>,
    compute_page_size: Option<i64>,
    compute_window: Option<(String, i64)>,
}

pub(in crate::gcloud) struct LoadedConfig {
    pub(in crate::gcloud) config_dir: PathBuf,
    pub(in crate::gcloud) active_name: String,
    props: BTreeMap<String, BTreeMap<String, String>>,
}

/// Load effective gcloud properties in exact precedence order:
/// 1. Installation properties (`<sdk_root>/properties`)
/// 2. Active configuration INI (`$CLOUDSDK_CONFIG/configurations/config_<name>`)
/// 3. `CLOUDSDK_<SECTION>_<PROP>` environment variables
/// 4. CLI flags (`--project`, `--account`, `--billing-project`, `--quiet`)
///
/// Returns `None` to fall back transparently to real `gcloud` on invalid/empty overrides
/// (e.g. `CLOUDSDK_CORE_PROJECT=""`) or unreadable `active_config`.
fn load_effective_config(
    argv0: &str,
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<LoadedConfig> {
    let config_dir = std::path::absolute(resolve_config_dir(vars, temp)?).ok()?;
    let active_name =
        resolve_active_config_name(flags.configuration.as_deref(), vars, temp, &config_dir)?;

    let mut props: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    // Layer 1: installation properties
    if let Some(inst_path) = find_installation_properties(argv0, vars, temp) {
        parse_ini_into(&optional_config(&inst_path, 1024 * 1024)?, &mut props)?;
    }

    // Layer 2: active configuration INI file
    if active_name != "NONE" {
        let cfg_file = config_dir
            .join("configurations")
            .join(format!("config_{active_name}"));
        parse_ini_into(&optional_config(&cfg_file, 1024 * 1024)?, &mut props)?;
    }

    // Layer 3: CLOUDSDK_<SECTION>_<PROP> environment variables
    let env_map = collect_exported_env(vars, temp);
    for (k, v) in &env_map {
        if !k.starts_with("CLOUDSDK_") {
            continue;
        }
        if let Some((sec, prop)) = split_cloudsdk_env_key(k) {
            if v.is_empty() {
                // Empty env var triggers gcloud validation errors (e.g. empty project);
                // fall back to real gcloud for exact error parity.
                return None;
            }
            props.entry(sec).or_default().insert(prop, v.clone());
        }
    }

    // Layer 4: CLI flags
    if let Some(ref p) = flags.project {
        if p.is_empty() {
            return None;
        }
        props
            .entry("core".to_string())
            .or_default()
            .insert("project".to_string(), p.clone());
    }
    if let Some(ref a) = flags.account {
        if a.is_empty() {
            return None;
        }
        props
            .entry("core".to_string())
            .or_default()
            .insert("account".to_string(), a.clone());
    }
    if let Some(ref bp) = flags.billing_project {
        if bp.is_empty() {
            return None;
        }
        props
            .entry("billing".to_string())
            .or_default()
            .insert("quota_project".to_string(), bp.clone());
    }
    if flags.quiet {
        props
            .entry("core".to_string())
            .or_default()
            .insert("disable_prompts".to_string(), "True".to_string());
    }

    // If core/project ended up empty string in INI, fall back to real gcloud validation
    if props
        .get("core")
        .and_then(|s| s.get("project"))
        .is_some_and(|v| v.is_empty())
    {
        return None;
    }

    Some(LoadedConfig {
        config_dir,
        active_name,
        props,
    })
}

/// Compute a lightweight change-detection signature of `active_config`,
/// `credentials.db`, `access_tokens.db`, and `config_<name>` (ino, mtime, size)
/// so daemon token cache invalidates immediately on config/credential/revoke edits.
fn config_file_signature(config_dir: &Path, active_name: &str) -> String {
    use std::os::unix::fs::MetadataExt;
    let mut sig = String::new();
    for p in [
        config_dir.join("active_config"),
        config_dir.join("credentials.db"),
        config_dir.join("access_tokens.db"),
        config_dir
            .join("configurations")
            .join(format!("config_{active_name}")),
    ] {
        if let Ok(m) = std::fs::metadata(&p) {
            use std::fmt::Write;
            let _ = write!(
                sig,
                "{}:{}:{}:{};",
                m.ino(),
                m.mtime(),
                m.mtime_nsec(),
                m.size()
            );
        } else {
            sig.push_str("none;");
        }
    }
    sig
}

// ---------------------------------------------------------------------------
// Pretty JSON Formatter (2-space indent, matching `gcloud --format=json`)
// ---------------------------------------------------------------------------

pub fn write_json_pretty(val: &Json, indent: usize, out: &mut String) {
    match val {
        Json::Null | Json::Bool(_) | Json::Int(_) | Json::Float(_) | Json::Str(_) => {
            val.write_to(out);
        }
        Json::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            let child_indent = indent + 2;
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..child_indent {
                    out.push(' ');
                }
                write_json_pretty(item, child_indent, out);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push(']');
        }
        Json::Object(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            let child_indent = indent + 2;
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                for _ in 0..child_indent {
                    out.push(' ');
                }
                ipc::write_json_str(k, out);
                out.push_str(": ");
                write_json_pretty(v, child_indent, out);
            }
            out.push('\n');
            for _ in 0..indent {
                out.push(' ');
            }
            out.push('}');
        }
    }
}

// ---------------------------------------------------------------------------
// Client-side Entry Point & Parsing
// ---------------------------------------------------------------------------

enum Read<'a> {
    ConfigGet(String, String),
    ConfigList(Option<&'a str>, ConfigListFormat),
    Token(Option<&'a str>),
    Api {
        kind: &'static str,
        name: Option<&'a str>,
        location: Option<&'a str>,
    },
    Storage(storage::Read<'a>),
    Service(reads::Query<'a>),
}

fn parse(args: &[String]) -> Option<(GlobalFlags, Read<'_>)> {
    let mut a = Args::parse(
        args,
        &[
            "--project",
            "--account",
            "--configuration",
            "--format",
            "--billing-project",
            "--location",
            "--region",
            "--zone",
            "--cluster",
            "--zones",
            "--regions",
            "--limit",
            "--filter",
            "--flatten",
            "--sort-by",
            "--freshness",
            "--order",
        ],
        &[
            "--quiet",
            "-q",
            "--raw",
            "--enabled",
            "--available",
            "--v2",
            "--long",
            "-l",
            "--recursive",
            "-r",
            "--readable-sizes",
        ],
    )?;
    let mut flags = GlobalFlags {
        project: a.take(&["--project"]).map(str::to_owned),
        account: a.take(&["--account"]).map(str::to_owned),
        configuration: a.take(&["--configuration"]).map(str::to_owned),
        billing_project: a.take(&["--billing-project"]).map(str::to_owned),
        format: a.take(&["--format"]).map(str::to_owned),
        quiet: a.take(&["--quiet", "-q"]).is_some(),
        ..Default::default()
    };
    let fmt = flags.format.as_deref();
    let words = std::mem::take(&mut a.words);
    let op = match words.as_slice() {
        ["config", "get-value" | "get", key] if matches!(fmt, None | Some("json")) => {
            let (section, property) = parse_property_string(key)?;
            Read::ConfigGet(section, property)
        }
        ["config", "list", rest @ ..] if rest.len() <= 1 => {
            Read::ConfigList(rest.first().copied(), parse_config_list_format(fmt)?)
        }
        ["auth", "print-access-token", rest @ ..] if rest.len() <= 1 && fmt.is_none() => {
            Read::Token(rest.first().copied())
        }
        ["storage", "ls", rest @ ..] if fmt.is_none() && rest.len() <= 1 => {
            let long = a.take(&["-l", "--long"]).is_some();
            let recursive = a.take(&["-r", "--recursive"]).is_some();
            let human = long && a.take(&["--readable-sizes"]).is_some();
            let kind = match (rest.is_empty(), long, recursive, human) {
                (true, _, false, false) => "storage_ls_buckets",
                (false, false, false, false) => "storage_ls",
                (false, true, false, false) => "storage_ls_l",
                (false, false, true, false) => "storage_ls_r",
                (false, true, true, false) => "storage_ls_lr",
                (false, true, false, true) => "storage_ls_lh",
                (false, true, true, true) => "storage_ls_lrh",
                _ => return None,
            };
            Read::Storage(storage::parse(kind, rest.first().copied().unwrap_or(""))?)
        }
        ["storage", "objects", "describe", url] if fmt == Some("json") => {
            let kind = if a.take(&["--raw"]).is_some() {
                "storage_object_raw"
            } else {
                "storage_object"
            };
            Read::Storage(storage::parse(kind, url)?)
        }
        _ => {
            let raw_filter = a.get("--filter");
            let display = output::Display::parse(fmt.unwrap_or_default(), &words, &mut a)?;
            if words == ["compute", "instances", "list"] {
                // Explicit zones use SDK-specific server filter rewrites.
                if raw_filter.is_some() && a.get("--zones").is_some() {
                    return None;
                }
                flags.compute_page_size = display.compute_page_size();
                if let Some(limit) = display.compute_match_limit() {
                    flags.compute_window = Some((raw_filter?.into(), limit));
                }
            }
            if display.needed() {
                flags.display = Some(display);
            }
            if words == ["projects", "list"] {
                if let Some(raw) = a.take(&["--filter"]) {
                    output::project_filter(raw)?;
                    flags.project_filter = Some(raw.into());
                }
                if let Some(raw) = a.take(&["--limit"]) {
                    flags.projects_limit = Some(reads::limit(raw)?);
                }
            }
            let (kind, name, location) = match words.as_slice() {
                ["container", "clusters", "list"] => (
                    "container_clusters_list",
                    None,
                    a.take(&["--location", "--region", "--zone"]),
                ),
                ["container", "node-pools", "list"] => (
                    "container_node_pools_list",
                    a.take(&["--cluster"]),
                    a.take(&["--location", "--region", "--zone"]),
                ),
                ["container", "clusters", "describe", name] => (
                    "cluster_describe",
                    Some(*name),
                    a.take(&["--location", "--region", "--zone"]),
                ),
                ["storage", "buckets", "list"] => {
                    let kind = if a.take(&["--raw"]).is_some() {
                        "storage_buckets_raw"
                    } else {
                        "storage_buckets_list"
                    };
                    (kind, None, None)
                }
                ["projects", "list"] => ("projects_list", None, None),
                ["projects", "describe", id] => ("project_describe", Some(*id), None),
                ["run", "services", "list"] => ("services_list", None, a.take(&["--region"])),
                ["run", "services", "describe", name] => {
                    ("service_describe", Some(*name), a.take(&["--region"]))
                }
                _ => {
                    let service = reads::parse(&words, &mut a)?;
                    return a.done().then_some((flags, Read::Service(service)));
                }
            };
            if name.into_iter().chain(location).any(|s| !identifier(s)) {
                return None;
            }
            Read::Api {
                kind,
                name,
                location,
            }
        }
    };
    a.done().then_some((flags, op))
}

pub(in crate::gcloud) fn identifier(s: &str) -> bool {
    !s.is_empty()
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

pub fn classify(args: &[String]) -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    if let Some(kind) = auth::classify(args) {
        return Some(kind);
    }
    Some(match parse(args)?.1 {
        Read::ConfigGet(..) | Read::ConfigList(..) => "in-process",
        _ => "daemon",
    })
}

impl LoadedConfig {
    pub(in crate::gcloud) fn property(&self, section: &str, key: &str) -> Option<&str> {
        self.props
            .get(section)?
            .get(key)
            .filter(|v| !v.is_empty())
            .map(String::as_str)
    }

    fn standard_auth(&self) -> bool {
        let set = |s, k| {
            self.property(s, k)
                .is_some_and(|v| !matches!(v, "false" | "False" | "0"))
        };
        !set("auth", "impersonate_service_account")
            && !set("auth", "credential_file_override")
            && !set("auth", "access_token_file")
            && !set("auth", "disable_credentials")
            && !set("auth", "disable_ssl_validation")
            && !set("core", "custom_ca_certs_file")
            && !set("core", "format")
            && !set("core", "default_format")
            && !set("core", "log_http")
            && !set("core", "trace_token")
            && self
                .property("core", "user_output_enabled")
                .is_none_or(|s| matches!(s, "true" | "True" | "1"))
            && !set("proxy", "address")
            && !self.props.contains_key("api_endpoint_overrides")
            && self
                .property("core", "universe_domain")
                .is_none_or(|v| v == "googleapis.com")
    }
}

fn has_external_gcloud(
    argv0: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> bool {
    if argv0.contains('/') {
        return Path::new(argv0).is_file();
    }
    let Some(path_env) = env_lookup(vars, temp, "PATH") else {
        // When PATH is completely absent (e.g. minimal unit-test env maps),
        // assume an external gcloud may exist so missing-daemon fallback tests
        // preserve existing behavior; explicit `PATH=""` means no external CLI.
        return true;
    };
    for dir in path_env.split(':') {
        if dir.is_empty() {
            continue;
        }
        if Path::new(dir).join(argv0).is_file() {
            return true;
        }
    }
    false
}

pub fn try_run_gcloud(
    argv: &[String],
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<CliOutput> {
    let prog = argv.first()?;
    if prog.rsplit('/').next()? != "gcloud"
        || env_lookup(vars, temp, "RUSH_EXTERNAL").as_deref() == Some("1")
    {
        return None;
    }

    #[cfg(target_os = "macos")]
    if let Some((auth_flags, auth_action)) = auth::parse(&argv[1..]) {
        let is_plain_print_token = matches!(
            auth_action,
            auth::AuthAction::PrintAccessToken {
                scopes: None,
                lifetime: None,
                format: None,
                ..
            }
        );
        if !is_plain_print_token {
            let cfg = load_effective_config(prog, &auth_flags, vars, temp)?;
            return auth::run(&auth_action, &cfg, &auth_flags, vars, temp);
        }
    }

    let (mut flags, op) = parse(&argv[1..])?;
    if let Read::Token(Some(account)) = &op {
        flags.account = Some((*account).to_owned());
    }
    let cfg = load_effective_config(prog, &flags, vars, temp)?;
    let external_gcloud = has_external_gcloud(prog, vars, temp);
    let is_token_only = matches!(op, Read::Token(_));
    let mut fields = Vec::new();
    match op {
        Read::ConfigGet(section, prop) => {
            return run_config_get_value(&cfg, section, prop, flags.format.is_some())
        }
        Read::ConfigList(key, fmt) => return run_config_list(&cfg, key, fmt),
        _ if !cfg.standard_auth() || (sys::isatty(1) && external_gcloud) => return None,
        Read::Token(_) => field(&mut fields, "kind", "auth_token"),
        Read::Storage(read) => read.fields(
            &mut fields,
            cfg.property("core", "project").filter(|s| identifier(s)),
        )?,
        Read::Service(q) => {
            q.fields(&mut fields, &cfg)?;
            if let Some(n) = flags.compute_page_size {
                fields.push(("compute_page_size".into(), Json::Int(n)));
            }
            if let Some((expr, count)) = &flags.compute_window {
                field(&mut fields, "compute_filter", expr);
                fields.push(("compute_match_limit".into(), Json::Int(*count)));
            }
        }
        Read::Api {
            kind,
            name,
            location,
        } => {
            if let Some(expr) = &flags.project_filter {
                // A separate operation makes older daemons decline, instead
                // of returning an unfiltered projects list.
                field(&mut fields, "kind", "projects_filtered");
                field(&mut fields, "project_filter", expr);
            } else {
                field(&mut fields, "kind", kind);
            }
            if let Some(n) = flags.projects_limit {
                fields.push(("limit".into(), Json::Int(n)))
            }
            if !matches!(kind, "projects_list" | "project_describe") {
                let project = cfg.property("core", "project").filter(|s| identifier(s))?;
                field(&mut fields, "project", project);
            }
            let location = match kind {
                "container_clusters_list" | "services_list" => Some(location.unwrap_or("-")),
                "container_node_pools_list" | "cluster_describe" => Some(
                    location
                        .or_else(|| cfg.property("compute", "zone"))
                        .or_else(|| cfg.property("compute", "region"))?,
                ),
                "service_describe" => Some(location.or_else(|| cfg.property("run", "region"))?),
                _ => None,
            };
            if let Some(loc) = location {
                if !identifier(loc) {
                    return None;
                }
                field(&mut fields, "location", loc);
            }
            if kind == "container_node_pools_list" {
                let cluster = name
                    .or_else(|| cfg.property("container", "cluster"))
                    .filter(|s| identifier(s))?;
                field(&mut fields, "cluster", cluster);
            } else if let Some(n) = name {
                field(&mut fields, "name", n);
            }
        }
    }
    push_common_api_fields(&mut fields, &cfg, &flags, vars, temp);
    let env = Env { vars, temp };
    let mut result = match gcloud_rpc(&fields, &env) {
        GcloudRpc::Replied(res) => res,
        GcloudRpc::Fallback => return None,
        GcloudRpc::NoDaemon => {
            if is_token_only
                && env.get("RUSH_TOOL_STRICT") == Some("1")
                && !cfg.config_dir.join("credentials.db").is_file()
            {
                return None;
            }
            #[cfg(target_os = "macos")]
            {
                run_gcloud_read_inproc(&fields, &env, external_gcloud)?
            }
            #[cfg(not(target_os = "macos"))]
            {
                return None;
            }
        }
    };
    if let Some(display) = flags.display {
        if result.status != 0 && display.sorted() {
            // Sorting requires the entire result before the first row can print.
            result.stdout.clear();
        } else if !result.stdout.is_empty() {
            if result.status == 0 && result.stdout == b"[]\n" {
                if let Some(warning) = display.empty_warning() {
                    result.stderr.extend_from_slice(warning.as_bytes());
                }
            }
            result.stdout = display.render(&result.stdout)?;
            if result.status == 0 && result.stdout.is_empty() && display.default_table() {
                result.stderr.extend_from_slice(b"Listed 0 items.\n");
            }
        }
    }
    Some(result)
}

pub(crate) fn standard_boto(env: &Env<'_>) -> Option<()> {
    // Only SDK credential passthrough is interchangeable with gcloud.
    // A .boto file can change hosts, accounts, proxies or even providers.
    if sys::isatty(1)
        || env.nonempty("BOTO_CONFIG").is_some()
        || env.nonempty("BOTO_PATH").is_some()
        || Path::new("/etc/boto.cfg").try_exists().ok()?
        || Path::new(env.nonempty("HOME")?)
            .join(".boto")
            .try_exists()
            .ok()?
    {
        return None;
    }
    Some(())
}

pub(crate) fn run_gsutil(prog: &str, args: &[String], env: &Env<'_>) -> Option<CliOutput> {
    let cat = storage::cat::command(args);
    let read = if cat.is_none() {
        Some(storage::gsutil(args)?)
    } else {
        None
    };
    let flags = GlobalFlags::default();
    let cfg = load_effective_config(prog, &flags, env.vars, env.temp)?;
    if !cfg.standard_auth()
        || cfg
            .property("core", "pass_credentials_to_gsutil")
            .is_some_and(|s| !matches!(s, "true" | "True" | "1"))
    {
        return None;
    }
    let mut fields = Vec::new();
    push_common_api_fields(&mut fields, &cfg, &flags, env.vars, env.temp);
    if let Some(cat) = cat {
        return cat.run(fields, env);
    }
    read?.fields(
        &mut fields,
        cfg.property("core", "project").filter(|s| identifier(s)),
    )?;
    match gcloud_rpc(&fields, env) {
        GcloudRpc::Replied(res) => Some(res),
        GcloudRpc::Fallback => None,
        GcloudRpc::NoDaemon => {
            #[cfg(target_os = "macos")]
            {
                let external_gsutil = has_external_gcloud(prog, env.vars, env.temp);
                run_gcloud_read_inproc(&fields, env, external_gsutil)
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 1. In-Process Fast Path: `gcloud config get-value` / `config get`
// ---------------------------------------------------------------------------

fn parse_property_string(raw: &str) -> Option<(String, String)> {
    if raw.is_empty() {
        return None;
    }
    if let Some((sec, prop)) = raw.split_once('/') {
        if sec.is_empty() || prop.is_empty() || prop.contains('/') {
            return None;
        }
        Some((sec.to_ascii_lowercase(), prop.to_ascii_lowercase()))
    } else {
        Some(("core".to_string(), raw.to_ascii_lowercase()))
    }
}

fn run_config_get_value(
    cfg: &LoadedConfig,
    section: String,
    prop: String,
    json_format: bool,
) -> Option<CliOutput> {
    let found_val = cfg
        .props
        .get(&section)
        .and_then(|s| s.get(&prop))
        .filter(|v| !v.is_empty())
        .cloned()
        .or_else(|| builtin_default_property(&section, &prop).map(|s| s.to_string()));

    // If not set and not a known property, fall back to real gcloud for exact validation error
    if found_val.is_none() && !is_known_property(&section, &prop) {
        return None;
    }

    let mut stderr = String::new();
    if cfg.active_name != "default" {
        stderr.push_str(&format!(
            "Your active configuration is: [{}]\n",
            cfg.active_name
        ));
    }

    let mut stdout = String::new();
    match found_val {
        Some(v) => {
            if json_format {
                ipc::write_json_str(&v, &mut stdout);
                stdout.push('\n');
            } else {
                stdout.push_str(&v);
                stdout.push('\n');
            }
        }
        None => {
            stderr.push_str("(unset)\n");
        }
    }

    Some(crate::google::local(0, stdout, stderr))
}

// ---------------------------------------------------------------------------
// 2. In-Process Fast Path: `gcloud config list`
// ---------------------------------------------------------------------------

enum ConfigListFormat {
    Ini,
    Json,
    Value(Vec<String>),
}

fn parse_config_list_format(fmt: Option<&str>) -> Option<ConfigListFormat> {
    match fmt {
        None => Some(ConfigListFormat::Ini),
        Some("json") => Some(ConfigListFormat::Json),
        Some(s) => {
            let inner = s.strip_prefix("value(")?.strip_suffix(')')?;
            if inner.is_empty() {
                return None;
            }
            let fields: Vec<String> = inner.split(',').map(|f| f.trim().to_string()).collect();
            if fields.iter().any(|f| {
                f.is_empty()
                    || !f
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            }) {
                return None;
            }
            Some(ConfigListFormat::Value(fields))
        }
    }
}

fn run_config_list(
    cfg: &LoadedConfig,
    key: Option<&str>,
    fmt: ConfigListFormat,
) -> Option<CliOutput> {
    // Build filtered display structure: BTreeMap<section, BTreeMap<prop, Option<val>>>
    // `None` value represents an explicitly requested unset property (`prop (unset)`).
    let mut display: BTreeMap<String, BTreeMap<String, Option<String>>> = BTreeMap::new();

    if let Some(arg) = key {
        if let Some(sec_only) = arg.strip_suffix('/') {
            let sec = sec_only.to_ascii_lowercase();
            if sec.is_empty() || sec.contains('/') {
                return None;
            }
            if !KNOWN_SECTIONS_UPPER
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&sec))
                && !cfg.props.contains_key(&sec)
            {
                return None;
            }
            if let Some(entries) = cfg.props.get(&sec) {
                let mut m = BTreeMap::new();
                for (k, v) in entries {
                    if !v.is_empty() {
                        m.insert(k.clone(), Some(v.clone()));
                    }
                }
                if !m.is_empty() {
                    display.insert(sec, m);
                }
            }
        } else {
            let (sec, prop) = parse_property_string(arg)?;
            let val = cfg
                .props
                .get(&sec)
                .and_then(|s| s.get(&prop))
                .filter(|v| !v.is_empty())
                .cloned();
            if val.is_none() && !is_known_property(&sec, &prop) {
                return None;
            }
            let mut m = BTreeMap::new();
            m.insert(prop, val);
            display.insert(sec, m);
        }
    } else {
        for (sec, entries) in &cfg.props {
            let mut m = BTreeMap::new();
            for (k, v) in entries {
                if !v.is_empty() {
                    m.insert(k.clone(), Some(v.clone()));
                }
            }
            if !m.is_empty() {
                display.insert(sec.clone(), m);
            }
        }
    }

    let mut stdout = String::new();
    let mut stderr = String::new();

    match fmt {
        ConfigListFormat::Ini => {
            for (sec, entries) in &display {
                stdout.push('[');
                stdout.push_str(sec);
                stdout.push_str("]\n");
                for (k, v_opt) in entries {
                    match v_opt {
                        Some(v) => {
                            stdout.push_str(k);
                            stdout.push_str(" = ");
                            stdout.push_str(v);
                            stdout.push('\n');
                        }
                        None => {
                            stdout.push_str(k);
                            stdout.push_str(" (unset)\n");
                        }
                    }
                }
            }
            stderr.push_str(&format!(
                "\nYour active configuration is: [{}]\n",
                cfg.active_name
            ));
        }
        ConfigListFormat::Json => {
            let mut root_entries = Vec::with_capacity(display.len());
            for (sec, entries) in &display {
                let mut sec_entries = Vec::with_capacity(entries.len());
                for (k, v_opt) in entries {
                    let jv = match v_opt {
                        Some(v) => Json::Str(v.clone()),
                        None => Json::Null,
                    };
                    sec_entries.push((k.clone(), jv));
                }
                root_entries.push((sec.clone(), Json::Object(sec_entries)));
            }
            let root = Json::Object(root_entries);
            write_json_pretty(&root, 0, &mut stdout);
            stdout.push('\n');
        }
        ConfigListFormat::Value(fields) => {
            let mut vals: Vec<&str> = Vec::with_capacity(fields.len());
            for f in &fields {
                let val = if let Some((sec, prop)) = f.split_once('.') {
                    display
                        .get(sec)
                        .and_then(|s| s.get(prop))
                        .and_then(|o| o.as_deref())
                        .unwrap_or("")
                } else {
                    display
                        .get("core")
                        .and_then(|s| s.get(f.as_str()))
                        .and_then(|o| o.as_deref())
                        .unwrap_or("")
                };
                vals.push(val);
            }
            stdout.push_str(&vals.join("\t"));
            stdout.push('\n');
        }
    }

    Some(crate::google::local(0, stdout, stderr))
}

// ---------------------------------------------------------------------------
// Authentication and project metadata for all Cloud SDK read RPCs.
// ---------------------------------------------------------------------------

fn push_common_api_fields(
    fields: &mut Vec<(String, Json)>,
    cfg: &LoadedConfig,
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) {
    let account = cfg
        .props
        .get("core")
        .and_then(|s| s.get("account"))
        .cloned()
        .unwrap_or_default();
    let billing_project = cfg
        .props
        .get("billing")
        .and_then(|s| s.get("quota_project"))
        .filter(|v| !v.is_empty() && v.as_str() != "CURRENT_PROJECT")
        .cloned();
    let env_token = env_lookup(vars, temp, "CLOUDSDK_AUTH_ACCESS_TOKEN").filter(|s| !s.is_empty());
    let sig = config_file_signature(&cfg.config_dir, &cfg.active_name);

    fields.push(("op".into(), Json::Str("gcloud_read".into())));
    fields.push((
        "config_dir".into(),
        Json::Str(cfg.config_dir.to_string_lossy().into_owned()),
    ));
    fields.push(("config_name".into(), Json::Str(cfg.active_name.clone())));
    fields.push(("account".into(), Json::Str(account)));
    fields.push(("config_sig".into(), Json::Str(sig)));
    if let Some(ref acct) = flags.account {
        fields.push(("explicit_account".into(), Json::Str(acct.clone())));
    }
    if let Some(bp) = billing_project {
        fields.push(("billing_project".into(), Json::Str(bp)));
    }
    if let Some(tok) = env_token {
        fields.push(("env_token".into(), Json::Str(tok)));
    }
    #[cfg(target_os = "macos")]
    if cfg!(debug_assertions) {
        if let Some(base) = env_lookup(vars, temp, token::TEST_OAUTH_BASE_ENV)
            .filter(|s| !s.is_empty() && crate::google::http::loopback(s))
        {
            fields.push(("oauth_base".into(), Json::Str(base)));
        }
    }
}

enum GcloudRpc {
    Replied(CliOutput),
    Fallback,
    NoDaemon,
}

fn gcloud_rpc(req_fields: &[(String, Json)], env: &Env<'_>) -> GcloudRpc {
    if !cfg!(target_os = "macos") || !env.standard_transport() {
        return GcloudRpc::Fallback;
    }
    let req = Json::Object(req_fields.to_vec());
    let dir = env.daemon_dir();
    match ipc::rpc_once_detailed(&dir, &req, 45_000) {
        ipc::RpcOutcome::Replied(resp) => {
            let status = resp.get_i64("exit_code").unwrap_or(1) as i32;
            let stdout = resp.get_str("stdout").unwrap_or("").as_bytes().to_vec();
            let stderr = resp.get_str("stderr").unwrap_or("").as_bytes().to_vec();
            GcloudRpc::Replied(CliOutput {
                status,
                stdout,
                stderr,
                route: if resp.get_bool("auth_helper") == Some(true) {
                    "rush_daemon_auth"
                } else {
                    "rush_daemon"
                },
            })
        }
        ipc::RpcOutcome::Error(_) => GcloudRpc::Replied(CliOutput {
            status: 1,
            stdout: Vec::new(),
            stderr: b"rush: incomplete daemon reply\n".to_vec(),
            route: "rush_daemon",
        }),
        ipc::RpcOutcome::Fallback => GcloudRpc::Fallback,
        ipc::RpcOutcome::NoDaemon => GcloudRpc::NoDaemon,
    }
}

#[cfg(target_os = "macos")]
fn run_gcloud_read_inproc(
    fields: &[(String, Json)],
    env: &Env<'_>,
    external_gcloud: bool,
) -> Option<CliOutput> {
    if !env.standard_transport() {
        return None;
    }
    let req = Json::Object(fields.to_vec());
    let custom_base = env.nonempty("RUSH_GCLOUD_API_BASE").map(str::to_string);
    let cache = std::sync::Mutex::new(HashMap::new());
    let mut client = crate::curl_ffi::CurlClient::new().ok();
    let resp = daemon_side::handle_gcloud_read_with_base(
        &req,
        client.as_mut(),
        &cache,
        custom_base.as_deref(),
        !external_gcloud,
    );
    if resp.get_bool("fallback") == Some(true) {
        return None;
    }
    let status = resp.get_i64("exit_code").unwrap_or(1) as i32;
    let stdout = resp.get_str("stdout").unwrap_or("").to_string();
    let stderr = resp.get_str("stderr").unwrap_or("").to_string();
    Some(crate::google::local(status, stdout, stderr))
}

// ---------------------------------------------------------------------------
// Daemon-side Execution (RAM-only Token Cache + Pooled `libcurl` HTTP/2)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub use daemon_side::{handle_gcloud_read, GcloudTokenEntry};

#[cfg(target_os = "macos")]
mod daemon_side {
    use std::collections::HashMap;
    use std::process::Command;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use crate::curl_ffi::CurlClient;
    use crate::google::{
        http::{self, encode as pct_encode, fallback as fallback_json, result as ok_result, Api},
        storage,
    };
    use crate::ipc::{self, Json};

    /// Conservative RAM-only token cache TTL (15 minutes; Google access tokens live 60 minutes).
    const TOKEN_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

    pub struct GcloudTokenEntry {
        token: String,
        fetched_at: Instant,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Source {
        Inline,
        Cached,
        Native,
        Helper,
    }

    enum TokenResolution {
        Token(String, Source),
        AuthError(String),
        NoLogin,
    }

    fn fallback_login_json() -> Json {
        Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("fallback".into(), Json::Bool(true)),
            ("reason".into(), Json::Str("login".into())),
        ])
    }

    pub fn handle_gcloud_read(
        req: &Json,
        client: Option<&mut CurlClient>,
        token_cache: &Mutex<HashMap<String, GcloudTokenEntry>>,
    ) -> Json {
        let custom_base = std::env::var("RUSH_GCLOUD_API_BASE")
            .ok()
            .filter(|s| !s.is_empty());
        handle_gcloud_read_with_base(req, client, token_cache, custom_base.as_deref(), false)
    }

    pub(super) fn handle_gcloud_read_with_base(
        req: &Json,
        client: Option<&mut CurlClient>,
        token_cache: &Mutex<HashMap<String, GcloudTokenEntry>>,
        custom_base: Option<&str>,
        no_external_gcloud: bool,
    ) -> Json {
        let kind = req.get_str("kind").unwrap_or("");
        if kind == "auth_invalidate" {
            if let Some(dir) = req.get_str("config_dir").filter(|s| !s.is_empty()) {
                let prefix = format!("{dir}\0");
                if let Ok(mut entries) = token_cache.lock() {
                    entries.retain(|k, _| !k.starts_with(&prefix));
                }
            }
            return ok_result(0, String::new(), String::new());
        }
        if kind == "auth_token" {
            return match resolve_request_token(req, token_cache, false, None, no_external_gcloud) {
                TokenResolution::Token(value, source) => finish_response(
                    ok_result(0, format!("{value}\n"), String::new()),
                    source == Source::Helper,
                ),
                TokenResolution::AuthError(msg) => ok_result(
                    1,
                    String::new(),
                    format!("ERROR: (gcloud.auth.print-access-token) {msg}\n"),
                ),
                TokenResolution::NoLogin => {
                    if no_external_gcloud {
                        let msg = missing_account_message(req);
                        ok_result(
                            1,
                            String::new(),
                            format!("ERROR: (gcloud.auth.print-access-token) {msg}\n"),
                        )
                    } else {
                        fallback_login_json()
                    }
                }
            };
        }
        if !matches!(
            kind,
            "container_clusters_list"
                | "container_node_pools_list"
                | "storage_buckets_list"
                | "storage_buckets_raw"
                | "projects_list"
                | "projects_filtered"
                | "project_describe"
                | "services_list"
                | "service_describe"
                | "cluster_describe"
        ) && !super::reads::known(kind)
            && storage::from_request(kind, req).is_none()
        {
            return fallback_json();
        }

        if kind == "projects_filtered"
            && req
                .get_str("project_filter")
                .and_then(super::output::project_filter)
                .is_none()
        {
            return fallback_json();
        }
        let Some(client) = client else {
            return fallback_json();
        };

        if custom_base.is_some_and(|s| !http::loopback(s)) {
            return fallback_json();
        }
        let mock = custom_base.is_some();
        let auth = resolve_request_token(req, token_cache, mock, None, no_external_gcloud);
        let (token_owned, source) = match auth {
            TokenResolution::Token(value, src) => (Some(value), Some(src)),
            TokenResolution::AuthError(msg) => {
                return ok_result(1, String::new(), format!("ERROR: (gcloud) {msg}\n"));
            }
            TokenResolution::NoLogin => {
                if mock {
                    (None, None)
                } else if no_external_gcloud {
                    let msg = missing_account_message(req);
                    return ok_result(1, String::new(), format!("ERROR: (gcloud) {msg}\n"));
                } else {
                    return fallback_login_json();
                }
            }
        };
        let token = token_owned.as_deref();
        let mut resp = dispatch_api_kind(kind, req, custom_base, token, client);
        let mut helper = source == Some(Source::Helper);

        // Never replace a caller token. Evict the specific rejected cached
        // value, not a newer credential refreshed by a concurrent request.
        if matches!(source, Some(Source::Cached | Source::Native))
            && resp.get_bool("auth_retry") == Some(true)
        {
            if let TokenResolution::Token(fresh, src) =
                resolve_request_token(req, token_cache, mock, token, no_external_gcloud)
            {
                resp = dispatch_api_kind(kind, req, custom_base, Some(&fresh), client);
                helper = src == Source::Helper;
            }
        }
        finish_response(resp, helper)
    }

    fn missing_account_message(req: &Json) -> String {
        let acct = req
            .get_str("explicit_account")
            .filter(|s| !s.is_empty())
            .or_else(|| req.get_str("account").filter(|s| !s.is_empty()));
        match acct {
            Some(a) => super::token::TokenError::NoCredentials(a.to_string()).to_string(),
            None => super::token::TokenError::NoActiveAccount.to_string(),
        }
    }

    fn dispatch_api_kind(
        kind: &str,
        req: &Json,
        custom_base: Option<&str>,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        match kind {
            "container_clusters_list" => {
                exec_container_clusters_list(req, custom_base, token, client)
            }
            "container_node_pools_list" => {
                exec_container_node_pools_list(req, custom_base, token, client)
            }
            _ => {
                let mut api = Api::new(client, api_headers(req, token));
                if let Some(read) = storage::from_request(kind, req) {
                    return storage::request(read, req, custom_base, &mut api);
                }
                cloud_read(kind, req, custom_base, &mut api).unwrap_or_else(fallback_json)
            }
        }
    }

    fn finish_response(mut resp: Json, helper: bool) -> Json {
        if let Json::Object(fields) = &mut resp {
            fields.retain(|(key, _)| key != "auth_retry");
            if helper {
                fields.push(("auth_helper".into(), Json::Bool(true)));
            }
        }
        resp
    }

    fn cache_key(req: &Json) -> String {
        let dir = req.get_str("config_dir").unwrap_or("");
        let cfg = req.get_str("config_name").unwrap_or("default");
        let acct = req.get_str("account").unwrap_or("");
        let sig = req.get_str("config_sig").unwrap_or("");
        format!("{dir}\0{cfg}\0{acct}\0{sig}")
    }

    /// Resolve token:
    /// 1. Caller's `CLOUDSDK_AUTH_ACCESS_TOKEN` (`env_token`), never cached globally.
    /// 2. Daemon RAM cache hit (within 15-min TTL, keyed by config_dir/config_name/account/sig).
    /// 3. Native Rush credential store (`credentials.db` + `access_tokens.db` + OAuth refresh).
    /// 4. Legacy external `gcloud auth print-access-token` helper (only when no native
    ///    credential exists in `credentials.db` and not in mock mode).
    fn resolve_request_token(
        req: &Json,
        cache: &Mutex<HashMap<String, GcloudTokenEntry>>,
        mock: bool,
        rejected: Option<&str>,
        no_external_gcloud: bool,
    ) -> TokenResolution {
        use std::hash::{Hash, Hasher};
        if let Some(token) = req.get_str("env_token").filter(|v| !v.is_empty()) {
            return TokenResolution::Token(token.to_string(), Source::Inline);
        }
        let key = cache_key(req);
        // Coalesce cold starts without holding the cache lock over process
        // I/O. A fixed number of locks bounds memory for arbitrary profiles.
        static REFRESH: [Mutex<()>; 32] = [const { Mutex::new(()) }; 32];
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hash);
        let Ok(_refresh) = REFRESH[hash.finish() as usize % REFRESH.len()].lock() else {
            return TokenResolution::NoLogin;
        };
        {
            let Ok(mut entries) = cache.lock() else {
                return TokenResolution::NoLogin;
            };
            if let Some(entry) = entries.get(&key) {
                if entry.fetched_at.elapsed() < TOKEN_CACHE_TTL
                    && rejected != Some(entry.token.as_str())
                {
                    return TokenResolution::Token(entry.token.clone(), Source::Cached);
                }
                entries.remove(&key);
            }
        }

        // Step 3: Native Rush credential resolution (works without original `gcloud`
        // and when daemon PATH has only system directories, #345 / #393).
        let config_dir = req.get_str("config_dir").filter(|s| !s.is_empty());
        let target_account = req
            .get_str("explicit_account")
            .filter(|s| !s.is_empty())
            .or_else(|| req.get_str("account").filter(|s| !s.is_empty()));
        let oauth_base_owned = if cfg!(debug_assertions) {
            req.get_str("oauth_base")
                .filter(|s| !s.is_empty() && http::loopback(s))
                .map(str::to_string)
                .or_else(|| {
                    std::env::var(super::token::TEST_OAUTH_BASE_ENV)
                        .ok()
                        .filter(|s| !s.is_empty() && http::loopback(s))
                })
        } else {
            None
        };
        let oauth_base = oauth_base_owned.as_deref();

        if let Some(dir_str) = config_dir {
            let dir = std::path::Path::new(dir_str);
            if dir.join("credentials.db").is_file() {
                if let Some(acct) = target_account {
                    match super::token::get_cli_access_token(
                        dir,
                        Some(acct),
                        None,
                        oauth_base,
                        rejected,
                    ) {
                        Ok(cached) => {
                            let cfg_name = req.get_str("config_name").unwrap_or("default");
                            let acct_field = req.get_str("account").unwrap_or("");
                            let new_sig = super::config_file_signature(dir, cfg_name);
                            let new_key = format!("{dir_str}\0{cfg_name}\0{acct_field}\0{new_sig}");
                            if let Ok(mut entries) = cache.lock() {
                                entries.retain(|_, v| v.fetched_at.elapsed() < TOKEN_CACHE_TTL);
                                if entries.len() < 256 {
                                    entries.insert(
                                        key,
                                        GcloudTokenEntry {
                                            token: cached.token.clone(),
                                            fetched_at: Instant::now(),
                                        },
                                    );
                                    if entries.len() < 256 {
                                        entries.insert(
                                            new_key,
                                            GcloudTokenEntry {
                                                token: cached.token.clone(),
                                                fetched_at: Instant::now(),
                                            },
                                        );
                                    }
                                }
                            }
                            return TokenResolution::Token(cached.token, Source::Native);
                        }
                        Err(
                            super::token::TokenError::NoCredentials(_)
                            | super::token::TokenError::UnsupportedCredentialType(_),
                        ) => {}
                        Err(super::token::TokenError::Store(super::store::StoreError::Sqlite {
                            code: 26,
                            ..
                        })) if !no_external_gcloud => {}
                        Err(e) => {
                            return TokenResolution::AuthError(e.to_string());
                        }
                    }
                }
            }
        }

        // In mock mode with explicit OAuth test base and a real config dir (but no active
        // CLI account or credential), report the proper auth error instead of sending an
        // unauthenticated request.
        if mock && oauth_base.is_some() && config_dir.is_some() {
            return TokenResolution::AuthError(missing_account_message(req));
        }

        // A mock origin must never initiate a real external gcloud lookup.
        if mock || no_external_gcloud {
            return TokenResolution::NoLogin;
        }
        let Some(token) = fetch_token(req) else {
            return TokenResolution::NoLogin;
        };
        if let Ok(mut entries) = cache.lock() {
            entries.retain(|_, v| v.fetched_at.elapsed() < TOKEN_CACHE_TTL);
            if entries.len() < 256 {
                entries.insert(
                    key,
                    GcloudTokenEntry {
                        token: token.clone(),
                        fetched_at: Instant::now(),
                    },
                );
            }
        }
        TokenResolution::Token(token, Source::Helper)
    }

    fn fetch_token(req: &Json) -> Option<String> {
        let mut cmd = Command::new("gcloud");
        // Never inherit a different caller's identity from the long-lived daemon.
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"CLOUDSDK_") {
                cmd.env_remove(key);
            }
        }
        cmd.env_remove("GOOGLE_APPLICATION_CREDENTIALS");
        cmd.env("CLOUDSDK_CORE_DISABLE_PROMPTS", "true");
        if let Some(account) = req.get_str("account").filter(|s| !s.is_empty()) {
            cmd.env("CLOUDSDK_CORE_ACCOUNT", account);
        }
        cmd.args(["auth", "print-access-token"]);
        if let Some(acct) = req.get_str("explicit_account").filter(|s| !s.is_empty()) {
            if acct.starts_with('-') {
                return None;
            }
            cmd.arg(acct);
        }
        if let Some(dir) = req.get_str("config_dir").filter(|s| !s.is_empty()) {
            cmd.env("CLOUDSDK_CONFIG", dir);
        }
        if let Some(cfg) = req.get_str("config_name").filter(|s| !s.is_empty()) {
            cmd.env("CLOUDSDK_ACTIVE_CONFIG_NAME", cfg);
        }
        let tok = crate::google::credentials::output(&mut cmd, Duration::from_secs(10))?
            .trim()
            .to_string();
        if tok.is_empty() || tok.chars().any(char::is_whitespace) {
            return None;
        }
        Some(tok)
    }

    fn api_headers(req: &Json, token: Option<&str>) -> Vec<String> {
        let mut h = Vec::with_capacity(3);
        h.push("Accept: application/json".to_string());
        if let Some(t) = token {
            h.push(format!("Authorization: Bearer {t}"));
        }
        if let Some(bp) = req.get_str("billing_project").filter(|s| !s.is_empty()) {
            h.push(format!("X-Goog-User-Project: {bp}"));
        }
        h
    }

    fn http_error_result(
        req: &Json,
        cmd_name: &str,
        error: http::Error,
        rows: Option<Vec<Json>>,
    ) -> Json {
        if let Some(result) = super::errors::render(req, cmd_name, &error, rows) {
            return result;
        }
        let status = error.status;
        let msg = error.message();
        let err = ipc::redact_secrets(&format!(
            "ERROR: (gcloud.{cmd_name}) HTTPError {status}: {msg}\n"
        ));
        let mut entries = vec![
            ("ok".into(), Json::Bool(true)),
            ("fallback".into(), Json::Bool(false)),
            ("exit_code".into(), Json::Int(1)),
            ("stdout".into(), Json::Str(String::new())),
            ("stderr".into(), Json::Str(err)),
        ];
        if status == 401 {
            entries.push(("auth_retry".into(), Json::Bool(true)));
        }
        Json::Object(entries)
    }

    fn exec_container_clusters_list(
        req: &Json,
        custom_base: Option<&str>,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let project = req.get_str("project").unwrap_or("");
        let location = req.get_str("location").unwrap_or("-");
        if project.is_empty() {
            return fallback_json();
        }
        let base = custom_base
            .map(|b| b.trim_end_matches('/'))
            .unwrap_or("https://container.googleapis.com");
        let url = format!(
            "{base}/v1/projects/{}/locations/{}/clusters",
            pct_encode(project),
            pct_encode(location)
        );
        let hdrs = api_headers(req, token);
        let resp = match client.api_get(
            &url,
            &hdrs,
            crate::curl_ffi::ApiOptions {
                max_bytes: http::MAX_BYTES,
                timeout_ms: 30_000,
                ca_pem: None,
            },
        ) {
            Ok(r) => r,
            Err(e) => {
                return ok_result(
                    1,
                    String::new(),
                    format!("ERROR: (gcloud.container.clusters.list) {e}\n"),
                )
            }
        };
        if !(200..300).contains(&resp.status) {
            let body = std::str::from_utf8(&resp.body)
                .ok()
                .and_then(|s| Json::parse_exact(s).ok())
                .unwrap_or(Json::Null);
            return http_error_result(
                req,
                "container.clusters.list",
                http::Error::from_response(resp.status, body, token),
                None,
            );
        }
        let Some(raw) = std::str::from_utf8(&resp.body)
            .ok()
            .and_then(|s| Json::parse_exact(s).ok())
        else {
            return fallback_json();
        };
        let mut clusters: Vec<Json> = raw
            .get("clusters")
            .and_then(|v| v.as_array())
            .map(|a| a.to_vec())
            .unwrap_or_default();
        // Match `surface/container/clusters/list.py`: sort by (zone, name)
        clusters.sort_by(|a, b| {
            let za = a
                .get_str("zone")
                .or_else(|| a.get_str("location"))
                .unwrap_or("");
            let zb = b
                .get_str("zone")
                .or_else(|| b.get_str("location"))
                .unwrap_or("");
            let na = a.get_str("name").unwrap_or("");
            let nb = b.get_str("name").unwrap_or("");
            za.cmp(zb).then_with(|| na.cmp(nb))
        });

        let mut stderr = String::new();
        if let Some(missing) = raw.get("missingZones").and_then(|v| v.as_array()) {
            let zones: Vec<&str> = missing.iter().filter_map(|z| z.as_str()).collect();
            if !zones.is_empty() {
                stderr.push_str(&format!(
                    "WARNING: The following zones did not respond: {}. List results may be incomplete.\n",
                    zones.join(", ")
                ));
            }
        }

        for cluster in &mut clusters {
            if cluster.get_bool("enableKubernetesAlpha") != Some(true)
                && cluster
                    .get("nodePools")
                    .and_then(Json::as_array)
                    .is_none_or(|pools| pools.is_empty())
            {
                // The SDK hides the API version for clusters without nodes.
                if let Json::Object(m) = cluster {
                    m.retain(|(key, _)| key != "currentNodeVersion");
                    m.push(("currentNodeVersion".into(), Json::Str(String::new())));
                }
            }
        }
        ok_result(0, http::pretty(Json::Array(clusters)), stderr)
    }

    fn exec_container_node_pools_list(
        req: &Json,
        custom_base: Option<&str>,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let project = req.get_str("project").unwrap_or("");
        let location = req.get_str("location").unwrap_or("");
        let cluster = req.get_str("cluster").unwrap_or("");
        if project.is_empty() || location.is_empty() || cluster.is_empty() {
            return fallback_json();
        }
        let base = custom_base
            .map(|b| b.trim_end_matches('/'))
            .unwrap_or("https://container.googleapis.com");
        let url = format!(
            "{base}/v1/projects/{}/locations/{}/clusters/{}/nodePools",
            pct_encode(project),
            pct_encode(location),
            pct_encode(cluster)
        );
        let hdrs = api_headers(req, token);
        let resp = match client.api_get(
            &url,
            &hdrs,
            crate::curl_ffi::ApiOptions {
                max_bytes: http::MAX_BYTES,
                timeout_ms: 30_000,
                ca_pem: None,
            },
        ) {
            Ok(r) => r,
            Err(e) => {
                return ok_result(
                    1,
                    String::new(),
                    format!("ERROR: (gcloud.container.node-pools.list) {e}\n"),
                )
            }
        };
        if !(200..300).contains(&resp.status) {
            let body = std::str::from_utf8(&resp.body)
                .ok()
                .and_then(|s| Json::parse_exact(s).ok())
                .unwrap_or(Json::Null);
            return http_error_result(
                req,
                "container.node-pools.list",
                http::Error::from_response(resp.status, body, token),
                None,
            );
        }
        let Some(raw) = std::str::from_utf8(&resp.body)
            .ok()
            .and_then(|s| Json::parse_exact(s).ok())
        else {
            return fallback_json();
        };
        let pools: Vec<Json> = raw
            .get("nodePools")
            .and_then(|v| v.as_array())
            .map(|a| a.to_vec())
            .unwrap_or_default();

        ok_result(0, http::pretty(Json::Array(pools)), String::new())
    }

    fn cloud_read(kind: &str, req: &Json, base: Option<&str>, api: &mut Api<'_>) -> Option<Json> {
        let part = |key| {
            req.get_str(key)
                .filter(|s| super::identifier(s))
                .map(pct_encode)
        };
        let base = base.map(|b| b.trim_end_matches('/'));
        let crm = base.unwrap_or("https://cloudresourcemanager.googleapis.com");
        let mut stderr = String::new();
        let (command, data) = match kind {
            "storage_buckets_list" | "storage_buckets_raw" => {
                let url = format!(
                    "{}/storage/v1/b?project={}&projection=full",
                    base.unwrap_or("https://storage.googleapis.com"),
                    part("project")?
                );
                (
                    "storage.buckets.list",
                    api.list(&url, "items")
                        .and_then(|items| storage::buckets(items, kind == "storage_buckets_raw")),
                )
            }
            "projects_list" | "projects_filtered" => {
                let limit = match req.get("limit") {
                    Some(_) => usize::try_from(req.get_u64("limit").filter(|n| *n > 0)?).ok()?,
                    None => usize::MAX,
                };
                let filter = if kind == "projects_filtered" {
                    super::output::project_filter(req.get_str("project_filter")?)?
                } else {
                    "lifecycleState:ACTIVE".to_string()
                };
                let url = format!(
                    "{crm}/v1/projects?alt=json&filter={}",
                    pct_encode(&filter).replace("%20", "+")
                );
                (
                    "projects.list",
                    api.list_sized(&url, "projects", limit, 500)
                        .map(Json::Array),
                )
            }
            "project_describe" => (
                "projects.describe",
                api.get(&format!("{crm}/v1/projects/{}?alt=json", part("name")?)),
            ),
            "cluster_describe" => (
                "container.clusters.describe",
                api.get(&format!(
                    "{}/v1/projects/{}/locations/{}/clusters/{}?alt=json",
                    base.unwrap_or("https://container.googleapis.com"),
                    part("project")?,
                    part("location")?,
                    part("name")?
                )),
            ),
            "services_list" | "service_describe" => {
                let project = part("project")?;
                let region = part("location")?;
                let url = if region == "-" {
                    format!(
                        "{}/v1/projects/{project}/locations/-/services",
                        base.unwrap_or("https://run.googleapis.com")
                    )
                } else {
                    if !region
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    {
                        return None;
                    }
                    let host = base
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("https://{region}-run.googleapis.com"));
                    format!("{host}/apis/serving.knative.dev/v1/namespaces/{project}/services")
                };
                if kind == "services_list" {
                    (
                        "run.services.list",
                        // The Cloud SDK reads exactly one Knative ServiceList.
                        // Neither metadata.continue nor a Google nextPageToken
                        // is a continuation argument of this SDK command.
                        api.get(&format!("{url}?alt=json")).and_then(|list| {
                            if list
                                .get("unreachable")
                                .is_some_and(|v| v.as_array().is_none_or(|rows| !rows.is_empty()))
                            {
                                return Err(http::Error::invalid());
                            }
                            let mut rows = list
                                .get("items")
                                .map_or(Some(&[][..]), Json::as_array)
                                .ok_or_else(http::Error::invalid)?
                                .to_vec();
                            rows.sort_by(|a, b| {
                                a.get("metadata")
                                    .and_then(|v| v.get_str("name"))
                                    .cmp(&b.get("metadata").and_then(|v| v.get_str("name")))
                            });
                            Ok(Json::Array(rows))
                        }),
                    )
                } else {
                    (
                        "run.services.describe",
                        api.get(&format!("{url}/{}?alt=json", part("name")?)),
                    )
                }
            }
            _ => (
                kind,
                super::reads::execute(kind, req, base, api, &mut stderr)?,
            ),
        };
        Some(match data {
            Ok(mut v) => {
                // gcloud's Cloud Run describe formatter materializes an empty
                // annotations map, while the list formatter leaves it absent.
                if kind == "service_describe" {
                    if let Json::Object(top) = &mut v {
                        if let Some((_, Json::Object(meta))) =
                            top.iter_mut().find(|(k, _)| k == "metadata")
                        {
                            if !meta.iter().any(|(k, _)| k == "annotations") {
                                meta.push(("annotations".into(), Json::Object(Vec::new())));
                            }
                        }
                    }
                }
                ok_result(0, http::pretty(v), stderr)
            }
            Err(e) if e.status == 0 && e.body == Json::Null => return None,
            Err(e) if e.status == 0 => ok_result(
                1,
                String::new(),
                format!("ERROR: (gcloud.{command}) network request failed\n"),
            ),
            Err(e) => {
                if kind == "artifacts.repositories.list" && !stderr.is_empty() {
                    if let Some(result) = super::errors::repositories(req, &e, api, &stderr) {
                        return Some(result);
                    }
                }
                let lookup = kind == "cluster_describe" && e.status == 404;
                let mut rows = api.take_failed_rows();
                if e.status == 429 && matches!(command, "projects.list" | "projects.describe") {
                    if let Some(result) = super::errors::quota(req, command, &e, api, rows.take()) {
                        return Some(result);
                    }
                }
                if matches!(kind, "storage_buckets_list" | "storage_buckets_raw") {
                    if let Some(items) = rows {
                        let Json::Array(converted) =
                            storage::buckets(items, kind == "storage_buckets_raw").ok()?
                        else {
                            return None;
                        };
                        rows = Some(converted);
                    }
                }
                let mut result = http_error_result(req, command, e, rows);
                if let Some(text) = result.get_str_mut("stderr") {
                    text.insert_str(0, &stderr);
                    if lookup {
                        let list_url = format!(
                            "{}/v1/projects/{}/locations/-/clusters?alt=json",
                            base.unwrap_or("https://container.googleapis.com"),
                            part("project")?
                        );
                        if let Ok(list) = api.get(&list_url) {
                            text.push_str(&super::errors::cluster_hint(req, &list)?);
                        }
                    }
                }
                result
            }
        })
    }

    #[cfg(test)]
    pub(super) fn seed_token_for_test(
        cache: &Mutex<HashMap<String, GcloudTokenEntry>>,
        req: &Json,
        token: &str,
    ) -> String {
        let key = cache_key(req);
        cache.lock().unwrap().insert(
            key.clone(),
            GcloudTokenEntry {
                token: token.to_string(),
                fetched_at: Instant::now(),
            },
        );
        key
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use std::io::{Read, Write};
    #[cfg(target_os = "macos")]
    use std::net::TcpListener;
    #[cfg(target_os = "macos")]
    use std::sync::Mutex;
    #[cfg(target_os = "macos")]
    use std::thread;

    fn mk_vars(pairs: &[(&str, &str)]) -> HashMap<String, Var> {
        let mut m = HashMap::new();
        for (k, v) in pairs {
            m.insert(
                (*k).to_string(),
                Var {
                    val: (*v).to_string(),
                    exported: true,
                    readonly: false,
                },
            );
        }
        m
    }

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn sdk_profiles_precedence_and_unsupported_identity_overrides() {
        let home = std::env::temp_dir().join(format!("rush-gcloud-profile-{}", std::process::id()));
        let root = home.join("google-cloud-sdk");
        let bin = root.join("bin");
        let config = home.join(".config/gcloud");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(config.join("configurations")).unwrap();
        let cli = bin.join("gcloud");
        std::fs::write(&cli, "").unwrap();
        std::fs::write(
            root.join("properties"),
            "[core]\nproject: sdk\n; comment\n[compute]\nzone=local\n",
        )
        .unwrap();
        std::fs::write(config.join("active_config"), "").unwrap();
        let path = bin.display().to_string();
        let vars = mk_vars(&[("HOME", home.to_str().unwrap()), ("PATH", &path)]);
        let get = |args: &[&str], temp: &[(String, String)]| try_run_gcloud(&sv(args), &vars, temp);
        let get_project = ["gcloud", "config", "get", "project"];
        assert_eq!(get(&get_project, &[]).unwrap().stdout, b"sdk\n");
        assert_eq!(
            get(
                &[cli.to_str().unwrap(), "config", "get-value", "project"],
                &[]
            )
            .unwrap()
            .stdout,
            b"sdk\n"
        );
        assert_eq!(
            get(
                &[
                    "gcloud",
                    "config",
                    "list",
                    "--format=value(project,compute.zone)"
                ],
                &[]
            )
            .unwrap()
            .stdout,
            b"sdk\tlocal\n"
        );
        let active = config.join("configurations/config_default");
        std::fs::write(&active,"[core]\nproject=override\naccount=a@example.invalid\n[auth]\ntoken_host=https://example.invalid\n").unwrap();
        assert_eq!(get(&get_project, &[]).unwrap().stdout, b"override\n");
        let s = config_file_signature(&config, "default");
        std::fs::write(config.join("credentials.db"), b"changed").unwrap();
        assert_ne!(s, config_file_signature(&config, "default"));
        for invalid in ["../foo", "bad/name", "bad name", ".", "UPPER", "--account"] {
            assert!(get(
                &[
                    "gcloud",
                    "config",
                    "get",
                    "project",
                    "--configuration",
                    invalid
                ],
                &[]
            )
            .is_none());
            assert!(get(
                &get_project,
                &[("CLOUDSDK_ACTIVE_CONFIG_NAME".into(), invalid.into())]
            )
            .is_none());
        }
        for key in ["project/", "/", "/name", "", "section/prop/extra"] {
            assert!(get(&["gcloud", "config", "get-value", key], &[]).is_none());
        }
        for name in [
            "auth/credential_file_override",
            "proxy/address",
            "core/log_http",
        ] {
            let o = get(&["gcloud", "config", "list", name, "--format=json"], &[]).unwrap();
            assert!(String::from_utf8(o.stdout).unwrap().contains("null"));
        }
        for key in ["no_such_key", "no_such_section/", "/", "a/b/"] {
            assert!(get(&["gcloud", "config", "list", key], &[]).is_none());
        }
        for fmt in ["value()", "value(a,b!)", "value(a,,b)", "json(f)"] {
            assert!(get(&["gcloud", "config", "list", "--format", fmt], &[]).is_none());
        }
        assert!(get(
            &get_project,
            &[("CLOUDSDK_CORE_PROJECT".into(), String::new())]
        )
        .is_none());
        std::fs::write(&active, "[core]\nproject=\n").unwrap();
        assert!(get(&get_project, &[]).is_none());
        std::fs::write(&active, "[core]\nproject=p\n").unwrap();
        for (key, value) in [
            ("CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE", "custom"),
            ("CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE", "custom"),
            ("CLOUDSDK_AUTH_IMPERSONATE_SERVICE_ACCOUNT", "other"),
            ("CLOUDSDK_API_ENDPOINT_OVERRIDES_RUN", "http://localhost"),
            ("CLOUDSDK_AUTH_DISABLE_CREDENTIALS", "true"),
            ("CLOUDSDK_CORE_UNIVERSE_DOMAIN", "example.invalid"),
            ("CLOUDSDK_AUTH_DISABLE_SSL_VALIDATION", "1"),
            ("CLOUDSDK_AUTH_ACCESS_TOKEN_FILE", "file"),
            ("CLOUDSDK_PROXY_ADDRESS", "proxy.invalid"),
        ] {
            let cfg = load_effective_config(
                "gcloud",
                &GlobalFlags::default(),
                &vars,
                &[(key.into(), value.into())],
            )
            .unwrap();
            assert!(!cfg.standard_auth(), "{key}");
        }
        let mut cfg = load_effective_config("gcloud", &GlobalFlags::default(), &vars, &[]).unwrap();
        let mut fields = vec![];
        cfg.props
            .entry("billing".into())
            .or_default()
            .insert("quota_project".into(), "quota".into());
        push_common_api_fields(
            &mut fields,
            &cfg,
            &GlobalFlags {
                account: Some("explicit".into()),
                ..Default::default()
            },
            &vars,
            &[],
        );
        let req = Json::Object(fields);
        assert_eq!(req.get_str("billing_project"), Some("quota"));
        assert_eq!(req.get_str("explicit_account"), Some("explicit"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn gcloud_config_and_property_coverage() {
        let tmp = std::env::temp_dir().join(format!("rush-gcloud-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let cfg_dir = tmp.join("cfg");
        std::fs::create_dir_all(cfg_dir.join("configurations")).unwrap();
        std::fs::write(cfg_dir.join("active_config"), "staging").unwrap();
        std::fs::write(
            cfg_dir.join("configurations/config_staging"),
            "[core]\nproject = proj-staging\naccount = dev@example.com\n\n[compute]\nzone = us-central1-a\nregion = us-central1\n",
        )
        .unwrap();

        let vars = mk_vars(&[
            ("CLOUDSDK_CONFIG", cfg_dir.to_str().unwrap()),
            ("HOME", tmp.to_str().unwrap()),
        ]);

        // Basic fallbacks
        assert!(try_run_gcloud(&[], &vars, &[]).is_none());
        assert!(try_run_gcloud(&sv(&["other", "config", "list"]), &vars, &[]).is_none());
        assert!(try_run_gcloud(
            &sv(&["gcloud", "config", "list"]),
            &vars,
            &[("RUSH_EXTERNAL".into(), "1".into())]
        )
        .is_none());
        assert!(try_run_gcloud(&sv(&["gcloud"]), &vars, &[]).is_none());
        assert!(try_run_gcloud(&sv(&["gcloud", "unknown"]), &vars, &[]).is_none());
        assert!(try_run_gcloud(
            &sv(&["gcloud", "config", "set", "project", "x"]),
            &vars,
            &[]
        )
        .is_none());
        assert!(try_run_gcloud(&sv(&["gcloud", "auth", "login"]), &vars, &[]).is_none());
        assert!(try_run_gcloud(
            &sv(&["gcloud", "container", "clusters", "create"]),
            &vars,
            &[]
        )
        .is_none());
        assert!(try_run_gcloud(&sv(&["gcloud", "storage", "cp", "a", "b"]), &vars, &[]).is_none());

        // config get-value & config get with all global flag forms
        let r = try_run_gcloud(
            &sv(&[
                "gcloud",
                "config",
                "get-value",
                "project",
                "--project",
                "flag-proj",
                "--account",
                "a@b.c",
                "--billing-project",
                "bill-1",
                "--configuration",
                "staging",
                "--quiet",
                "--format",
                "json",
            ]),
            &vars,
            &[],
        )
        .expect("get-value json");
        assert_eq!(r.status, 0);
        assert_eq!(String::from_utf8_lossy(&r.stdout), "\"flag-proj\"\n");
        assert!(String::from_utf8_lossy(&r.stderr).contains("[staging]"));

        // =flag forms + unset known property + unknown property fallback
        let r = try_run_gcloud(
            &sv(&[
                "gcloud",
                "config",
                "get",
                "compute/zone",
                "--project=p2",
                "--account=x@y.z",
                "--billing-project=b2",
                "--configuration=staging",
                "-q",
            ]),
            &vars,
            &[],
        )
        .expect("get compute/zone");
        assert_eq!(String::from_utf8_lossy(&r.stdout), "us-central1-a\n");

        // Known unset property succeeds with empty output
        let r = try_run_gcloud(
            &sv(&["gcloud", "config", "get-value", "run/region"]),
            &vars,
            &[],
        )
        .expect("known unset");
        assert_eq!(r.status, 0);
        assert_eq!(String::from_utf8_lossy(&r.stdout), "");
        // Unknown property falls back
        assert!(try_run_gcloud(
            &sv(&["gcloud", "config", "get-value", "bogus/prop"]),
            &vars,
            &[]
        )
        .is_none());

        // Exercise is_known_property across sections
        for (sec, prop, expect) in [
            ("core", "project", true),
            ("core", "account", true),
            ("compute", "zone", true),
            ("container", "cluster", true),
            ("billing", "quota_project", true),
            ("run", "region", true),
            ("artifacts", "location", true),
            ("builds", "timeout", true),
            ("functions", "region", true),
            ("dataproc", "region", true),
            ("proxy", "address", true),
            ("accessibility", "screen_reader", true),
            ("component_manager", "disable_update_check", true),
            ("auth", "impersonate_service_account", true),
            ("core", "pass_credentials_to_gsutil", true),
            ("core", "disable_prompts", true),
            ("core", "disable_usage_reporting", true),
            ("core", "log_http", true),
            ("core", "console_log_format", true),
            ("container", "build_timeout", true),
            ("container", "use_client_certificate", true),
            ("container", "use_v1_api_client", true),
            ("auth", "credential_file_override", true),
            ("storage", "parallel_composite_upload_enabled", true),
            ("unknown_sec", "foo", false),
        ] {
            assert_eq!(is_known_property(sec, prop), expect, "{sec}/{prop}");
        }

        // config list in INI, JSON, and value(...) formats
        let r = try_run_gcloud(&sv(&["gcloud", "config", "list"]), &vars, &[]).expect("list ini");
        assert!(String::from_utf8_lossy(&r.stdout).contains("project = proj-staging"));
        let r = try_run_gcloud(&sv(&["gcloud", "config", "list", "core/"]), &vars, &[])
            .expect("list section");
        assert!(String::from_utf8_lossy(&r.stdout).contains("[core]"));
        let r = try_run_gcloud(&sv(&["gcloud", "config", "list", "--all"]), &vars, &[]);
        let _ = r;
        let r = try_run_gcloud(
            &sv(&["gcloud", "config", "list", "--format=json"]),
            &vars,
            &[],
        )
        .expect("list json");
        assert!(String::from_utf8_lossy(&r.stdout).contains("\"proj-staging\""));
        let r = try_run_gcloud(
            &sv(&[
                "gcloud",
                "config",
                "list",
                "core/project",
                "--format=value(core.project)",
            ]),
            &vars,
            &[],
        )
        .expect("list value");
        assert_eq!(String::from_utf8_lossy(&r.stdout), "proj-staging\n");

        // Exercise client-side API runners & flag parsing (will return None when daemon isn't running)
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--format=json",
                "--zone=us-central1-a",
            ]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--format=json",
                "--region",
                "us-central1",
            ]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--format=json",
                "--location=-",
            ]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--cluster=c1",
                "--zone=us-central1-a",
                "--format=json",
            ]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--cluster",
                "c1",
                "--region",
                "us-central1",
                "--format=json",
            ]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--cluster",
                "c1",
                "--location",
                "us-central1",
                "--format=json",
            ]),
            &vars,
            &[],
        );
        // Without --zone/--region/--location -> falls back to cfg.props compute/zone & container/cluster
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--cluster",
                "c1",
                "--format=json",
            ]),
            &vars,
            &[],
        );
        // resolve_config_dir fallback to $HOME/.config/gcloud
        let home_only = mk_vars(&[("HOME", tmp.to_str().unwrap())]);
        assert!(resolve_config_dir(&home_only, &[]).is_some());
        assert!(resolve_config_dir(&HashMap::new(), &[("HOME".into(), "".into())]).is_none());
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "storage",
                "buckets",
                "list",
                "--format=json",
                "--raw",
            ]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(&sv(&["gcloud", "auth", "print-access-token"]), &vars, &[]);
        let _ = try_run_gcloud(
            &sv(&["gcloud", "auth", "print-access-token", "dev@example.com"]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "auth",
                "print-access-token",
                "--impersonate-service-account=a@b",
            ]),
            &vars,
            &[],
        );

        // API arg validation fallbacks (missing --format=json or unknown flags)
        assert!(try_run_gcloud(
            &sv(&["gcloud", "container", "clusters", "list"]),
            &vars,
            &[]
        )
        .is_none());
        assert!(try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--format=json",
                "--bogus"
            ]),
            &vars,
            &[]
        )
        .is_none());
        assert!(try_run_gcloud(
            &sv(&["gcloud", "container", "node-pools", "list", "--format=json"]),
            &vars,
            &[]
        )
        .is_none());
        assert!(try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--cluster",
                "c1",
                "--format=json",
                "--bogus"
            ]),
            &vars,
            &[]
        )
        .is_none());
        assert!(try_run_gcloud(
            &sv(&[
                "gcloud",
                "storage",
                "buckets",
                "list",
                "--format=json",
                "--bogus"
            ]),
            &vars,
            &[]
        )
        .is_none());

        // push_common_api_fields directly
        let flags = GlobalFlags {
            billing_project: Some("bp-1".into()),
            ..GlobalFlags::default()
        };
        let cfg = load_effective_config("gcloud", &flags, &vars, &[]).unwrap();
        let mut fields = Vec::new();
        push_common_api_fields(
            &mut fields,
            &cfg,
            &flags,
            &vars,
            &[("CLOUDSDK_AUTH_ACCESS_TOKEN".into(), "tok-xyz".into())],
        );
        let obj = Json::Object(fields);
        assert_eq!(obj.get_str("billing_project"), Some("bp-1"));
        assert_eq!(obj.get_str("env_token"), Some("tok-xyz"));

        // write_json_pretty covers all Json variants
        let sample = Json::Object(vec![
            ("n".into(), Json::Null),
            ("b".into(), Json::Bool(true)),
            ("i".into(), Json::Int(42)),
            ("f".into(), Json::Float(1.5)),
            ("s".into(), Json::Str("hi".into())),
            ("ea".into(), Json::Array(vec![])),
            ("eo".into(), Json::Object(vec![])),
            (
                "arr".into(),
                Json::Array(vec![
                    Json::Int(1),
                    Json::Object(vec![("k".into(), Json::Str("v".into()))]),
                ]),
            ),
        ]);
        let mut pretty = String::new();
        write_json_pretty(&sample, 0, &mut pretty);
        assert!(pretty.contains("\"n\": null"));
        assert!(pretty.contains("\"f\": 1.5"));
        assert!(pretty.contains("\"ea\": []"));
        assert!(pretty.contains("\"eo\": {}"));

        // container node-pools list with = flags and config fallback (region without zone)
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--cluster=c1",
                "--location=us-central1",
                "--region=us-east1",
                "--zone=us-west1-a",
                "--format=json",
            ]),
            &vars,
            &[],
        );
        let region_cfg = tmp.join("cfg_region");
        std::fs::create_dir_all(region_cfg.join("configurations")).unwrap();
        std::fs::write(region_cfg.join("active_config"), "default\n").unwrap();
        std::fs::write(
            region_cfg.join("configurations/config_default"),
            "[core]\nproject = p1\n[container]\ncluster = c1\n[compute]\nregion = us-central1\n",
        )
        .unwrap();
        let region_vars = mk_vars(&[("CLOUDSDK_CONFIG", region_cfg.to_str().unwrap())]);
        let _ = try_run_gcloud(
            &sv(&["gcloud", "container", "node-pools", "list", "--format=json"]),
            &region_vars,
            &[],
        );

        assert!(classify(&sv(&[
            "container",
            "node-pools",
            "list",
            "--cluster=c1",
            "--zone=z",
            "--location=l",
            "--format=json"
        ]))
        .is_none());
        assert_eq!(
            classify(&sv(&[
                "container",
                "node-pools",
                "list",
                "--cluster",
                "c1",
                "--region",
                "local",
                "--format=json"
            ])),
            Some("daemon")
        );
        // config list with value(core.project) display format
        let _ = try_run_gcloud(
            &sv(&["gcloud", "config", "list", "--format=value(core.project)"]),
            &vars,
            &[],
        );
        // Table-driven fallback matrix for unsupported/malformed gcloud CLI forms
        let fallback_cases: &[&[&str]] = &[
            &["gcloud"],
            &["gcloud", "--help"],
            &["gcloud", "--version"],
            &[
                "gcloud",
                "compute",
                "instances",
                "list",
                "--format=unsupported",
            ],
            &["gcloud", "config"],
            &["gcloud", "config", "set", "core/project", "p1"],
            &["gcloud", "config", "get-value"],
            &["gcloud", "config", "get-value", "a", "b"],
            &["gcloud", "config", "get-value", "--unknown", "core/project"],
            &["gcloud", "config", "list", "--unknown"],
            &["gcloud", "config", "list", "--format=yaml"],
            &["gcloud", "config", "configurations"],
            &["gcloud", "config", "configurations", "activate", "default"],
            &["gcloud", "config", "configurations", "list", "--unknown"],
            &["gcloud", "container"],
            &["gcloud", "container", "clusters"],
            &["gcloud", "container", "clusters", "list"],
            &[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--format=json",
                "--unknown",
            ],
            &["gcloud", "container", "node-pools"],
            &[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--format=json",
                "--unknown",
            ],
            &["gcloud", "storage"],
            &["gcloud", "storage", "buckets", "list"],
            &[
                "gcloud",
                "storage",
                "buckets",
                "list",
                "--format=json",
                "--unknown",
            ],
            &["gcloud", "storage", "ls", "gs://bucket/path"],
            &["gcloud", "auth"],
            &["gcloud", "auth", "login"],
            &["gcloud", "auth", "print-access-token", "--unknown"],
        ];
        for case in fallback_cases {
            assert!(
                try_run_gcloud(&sv(case), &vars, &[]).is_none(),
                "expected fallback None for gcloud {case:?}"
            );
        }

        // Exercise token, GKE and storage read RPCs.
        let tok_vars = mk_vars(&[
            ("CLOUDSDK_CONFIG", cfg_dir.to_str().unwrap()),
            ("CLOUDSDK_AUTH_ACCESS_TOKEN", "ya29.env-tok"),
        ]);
        let _ = try_run_gcloud(
            &sv(&["gcloud", "auth", "print-access-token"]),
            &tok_vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&["gcloud", "auth", "print-access-token", "other@example.com"]),
            &tok_vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--zone=us-central1-a",
                "--format=json",
            ]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(
            &sv(&["gcloud", "storage", "buckets", "list", "--format=json"]),
            &vars,
            &[],
        );
        let _ = try_run_gcloud(&sv(&["gcloud", "storage", "ls"]), &vars, &[]);
        // config list on missing section returns None
        let _ = try_run_gcloud(
            &sv(&["gcloud", "config", "list", "nonexistent_sec/"]),
            &vars,
            &[],
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn gcloud_daemon_handlers_mock_http() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = std::sync::Arc::clone(&stop);
        let srv = thread::spawn(move || {
            while !stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_srv.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body) = match path {
                    "/v1/projects/p1/locations/-/clusters" => (
                        "200 OK",
                        r#"{"clusters":[{"name":"b-cluster","zone":"us-east1-b"},{"name":"a-cluster","zone":"us-central1-a"}],"missingZones":["europe-west1-b"]}"#,
                    ),
                    "/v1/projects/err403/locations/-/clusters" => (
                        "403 Forbidden",
                        r#"{"error":{"message":"permission denied"}}"#,
                    ),
                    "/v1/projects/err401/locations/-/clusters" => (
                        "401 Unauthorized",
                        r#"{"error":{"message":"invalid credentials"}}"#,
                    ),
                    "/v1/projects/badjson/locations/-/clusters" => ("200 OK", "not-json"),
                    "/v1/projects/p1/locations/us-central1-a/clusters/c1/nodePools" => (
                        "200 OK",
                        r#"{"nodePools":[{"name":"default-pool","initialNodeCount":3}]}"#,
                    ),
                    "/v1/projects/err404/locations/us-central1-a/clusters/c1/nodePools" => {
                        ("404 Not Found", r#"{"message":"cluster not found"}"#)
                    }
                    "/v1/projects/badjson/locations/us-central1-a/clusters/c1/nodePools" => {
                        ("200 OK", "bad")
                    }
                    "/storage/v1/b?project=p1&projection=full" => (
                        "200 OK",
                        r#"{"items":[{"name":"bucket-1"}],"nextPageToken":"page2"}"#,
                    ),
                    "/storage/v1/b?project=p1&projection=full&pageToken=page2" => {
                        ("200 OK", r#"{"items":[{"name":"bucket-2"}]}"#)
                    }
                    "/storage/v1/b?project=err500&projection=full" => {
                        ("500 Internal Server Error", "boom")
                    }
                    "/storage/v1/b?project=badjson&projection=full" => ("200 OK", "{"),
                    _ => ("404 Not Found", "{}"),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let prev_base = std::env::var("RUSH_GCLOUD_API_BASE").ok();
        std::env::set_var("RUSH_GCLOUD_API_BASE", &base);

        let cache: Mutex<HashMap<String, GcloudTokenEntry>> = Mutex::new(HashMap::new());
        let mut client = crate::curl_ffi::CurlClient::new().expect("curl");

        // 1. auth_token with env_token
        let req = Json::Object(vec![
            ("kind".into(), Json::Str("auth_token".into())),
            ("env_token".into(), Json::Str("ya29.test".into())),
        ]);
        let r = handle_gcloud_read(&req, None, &cache);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert_eq!(r.get_str("stdout"), Some("ya29.test\n"));

        // 2. None client fallback for API kind
        let req_missing_client = Json::Object(vec![
            ("kind".into(), Json::Str("container_clusters_list".into())),
            ("project".into(), Json::Str("p1".into())),
        ]);
        assert_eq!(
            handle_gcloud_read(&req_missing_client, None, &cache).get_bool("fallback"),
            Some(true)
        );

        // 3. Unknown kind -> fallback
        let req_unk = Json::Object(vec![("kind".into(), Json::Str("nope".into()))]);
        assert_eq!(
            handle_gcloud_read(&req_unk, Some(&mut client), &cache).get_bool("fallback"),
            Some(true)
        );

        // 4. container_clusters_list sorted + missingZones warning + billing_project
        let req = Json::Object(vec![
            ("kind".into(), Json::Str("container_clusters_list".into())),
            ("project".into(), Json::Str("p1".into())),
            ("location".into(), Json::Str("-".into())),
            ("billing_project".into(), Json::Str("bill-proj".into())),
            ("env_token".into(), Json::Str("ya29.test".into())),
        ]);
        let r = handle_gcloud_read(&req, Some(&mut client), &cache);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let out = r.get_str("stdout").unwrap();
        assert!(out.find("a-cluster").unwrap() < out.find("b-cluster").unwrap());
        assert!(r.get_str("stderr").unwrap().contains("europe-west1-b"));

        // 4b. Cached token hit + 401 eviction retry path
        let auth_req = Json::Object(vec![
            ("kind".into(), Json::Str("container_clusters_list".into())),
            ("project".into(), Json::Str("err401".into())),
            (
                "config_dir".into(),
                Json::Str("/nonexistent-gcloud-cfg".into()),
            ),
            ("config_name".into(), Json::Str("default".into())),
            ("account".into(), Json::Str("a@b.c".into())),
        ]);
        let r_401 = handle_gcloud_read(&auth_req, Some(&mut client), &cache);
        assert_eq!(r_401.get_i64("exit_code"), Some(1));

        // 5. container_clusters_list 403 error, bad json, empty project
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("container_clusters_list".into())),
                ("project".into(), Json::Str("err403".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_i64("exit_code"), Some(1));
        assert!(r.get_str("stderr").unwrap().contains("permission denied"));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("container_clusters_list".into())),
                ("project".into(), Json::Str("badjson".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_bool("fallback"), Some(true));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("container_clusters_list".into())),
                ("project".into(), Json::Str("".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_bool("fallback"), Some(true));

        // 6. container_node_pools_list success, 404, bad json, empty params
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("container_node_pools_list".into())),
                ("project".into(), Json::Str("p1".into())),
                ("location".into(), Json::Str("us-central1-a".into())),
                ("cluster".into(), Json::Str("c1".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert!(r.get_str("stdout").unwrap().contains("default-pool"));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("container_node_pools_list".into())),
                ("project".into(), Json::Str("err404".into())),
                ("location".into(), Json::Str("us-central1-a".into())),
                ("cluster".into(), Json::Str("c1".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_i64("exit_code"), Some(1));
        assert!(r.get_str("stderr").unwrap().contains("cluster not found"));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("container_node_pools_list".into())),
                ("project".into(), Json::Str("badjson".into())),
                ("location".into(), Json::Str("us-central1-a".into())),
                ("cluster".into(), Json::Str("c1".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_bool("fallback"), Some(true));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("container_node_pools_list".into())),
                ("project".into(), Json::Str("p1".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_bool("fallback"), Some(true));

        // 7. storage_buckets_list 2-page pagination, 500, bad json, empty project
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("storage_buckets_list".into())),
                ("project".into(), Json::Str("p1".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_i64("exit_code"), Some(0));
        let out = r.get_str("stdout").unwrap();
        assert!(out.contains("bucket-1") && out.contains("bucket-2"));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("storage_buckets_list".into())),
                ("project".into(), Json::Str("err500".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_i64("exit_code"), Some(1));
        assert!(r.get_str("stderr").unwrap().contains("HTTP 500"));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("storage_buckets_list".into())),
                ("project".into(), Json::Str("badjson".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_bool("fallback"), Some(true));
        let r = handle_gcloud_read(
            &Json::Object(vec![
                ("kind".into(), Json::Str("storage_buckets_list".into())),
                ("project".into(), Json::Str("".into())),
            ]),
            Some(&mut client),
            &cache,
        );
        assert_eq!(r.get_bool("fallback"), Some(true));

        // 7b. Cached token hit + 401 cache eviction path (omitting explicit "token" field) + auth_token handler
        let auth_req = Json::Object(vec![
            ("kind".into(), Json::Str("auth_token".into())),
            (
                "config_dir".into(),
                Json::Str("/tmp/nonexistent-gcloud".into()),
            ),
            ("config_name".into(), Json::Str("default".into())),
            ("account".into(), Json::Str("dev@example.com".into())),
            ("env_token".into(), Json::Str("ya29.direct-env".into())),
        ]);
        let r = handle_gcloud_read(&auth_req, Some(&mut client), &cache);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert_eq!(r.get_str("stdout"), Some("ya29.direct-env\n"));
        // auth_token cached hit (without env_token)
        let auth_cached_req = Json::Object(vec![
            ("kind".into(), Json::Str("auth_token".into())),
            (
                "config_dir".into(),
                Json::Str("/tmp/nonexistent-gcloud".into()),
            ),
            ("config_name".into(), Json::Str("default".into())),
            ("account".into(), Json::Str("cached@example.com".into())),
        ]);
        let _ = daemon_side::seed_token_for_test(&cache, &auth_cached_req, "ya29.from-ram-cache");
        let r = handle_gcloud_read(&auth_cached_req, Some(&mut client), &cache);
        assert_eq!(r.get_i64("exit_code"), Some(0));
        assert_eq!(r.get_str("stdout"), Some("ya29.from-ram-cache\n"));
        let key_req = Json::Object(vec![
            ("kind".into(), Json::Str("container_clusters_list".into())),
            ("project".into(), Json::Str("err401".into())),
            ("location".into(), Json::Str("-".into())),
            (
                "config_dir".into(),
                Json::Str("/tmp/nonexistent-gcloud".into()),
            ),
            ("config_name".into(), Json::Str("default".into())),
            ("account".into(), Json::Str("dev@example.com".into())),
        ]);
        let ck = daemon_side::seed_token_for_test(&cache, &key_req, "ya29.stale-cached-tok");
        let r = handle_gcloud_read(&key_req, Some(&mut client), &cache);
        // After 401 eviction, second lookup has no gcloud binary/creds so it falls back or errors cleanly
        let _ = r;
        assert!(!cache.lock().unwrap().contains_key(&ck));

        // 8. Transport-error (connection refused on 127.0.0.1:1) across gcloud API handlers
        std::env::set_var("RUSH_GCLOUD_API_BASE", "http://127.0.0.1:1");
        for req in [
            Json::Object(vec![
                ("kind".into(), Json::Str("container_clusters_list".into())),
                ("project".into(), Json::Str("p1".into())),
                ("location".into(), Json::Str("-".into())),
                ("env_token".into(), Json::Str("ya29.tok".into())),
            ]),
            Json::Object(vec![
                ("kind".into(), Json::Str("container_node_pools_list".into())),
                ("project".into(), Json::Str("p1".into())),
                ("location".into(), Json::Str("us-central1-a".into())),
                ("cluster".into(), Json::Str("c1".into())),
                ("env_token".into(), Json::Str("ya29.tok".into())),
            ]),
            Json::Object(vec![
                ("kind".into(), Json::Str("storage_buckets_list".into())),
                ("project".into(), Json::Str("p1".into())),
                ("env_token".into(), Json::Str("ya29.tok".into())),
            ]),
        ] {
            assert_eq!(
                handle_gcloud_read(&req, Some(&mut client), &cache).get_i64("exit_code"),
                Some(1)
            );
        }

        match prev_base {
            Some(v) => std::env::set_var("RUSH_GCLOUD_API_BASE", v),
            None => std::env::remove_var("RUSH_GCLOUD_API_BASE"),
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        srv.join().unwrap();
    }
}
