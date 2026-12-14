//! Accelerated `gcloud` read-only subset (Issue 017).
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
//!    - `gcloud storage buckets list --format=json`
//!
//!    Supports `RUSH_GCLOUD_API_BASE` in the daemon for localhost mock-server testing.
//!
//! Any unrecognized flag, non-JSON format on API commands, TTY stdout, write command,
//! or `RUSH_EXTERNAL=1` falls back transparently to real `gcloud`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::ipc::{self, Json};
use crate::shell::Var;
use crate::sys;

pub struct GcloudExecResult {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub route: &'static str,
}

// ---------------------------------------------------------------------------
// Environment & Config Resolution Helpers
// ---------------------------------------------------------------------------

fn env_lookup(vars: &HashMap<String, Var>, temp: &[(String, String)], key: &str) -> Option<String> {
    if let Some((_, v)) = temp.iter().rev().find(|(k, _)| k == key) {
        return Some(v.clone());
    }
    if let Some(v) = vars.get(key) {
        if v.exported {
            return Some(v.val.clone());
        }
        return None;
    }
    std::env::var(key).ok()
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
            return Some(c.to_string());
        }
    }
    if let Some(c) = env_lookup(vars, temp, "CLOUDSDK_ACTIVE_CONFIG_NAME") {
        if !c.is_empty() {
            return Some(c);
        }
    }
    let active_path = config_dir.join("active_config");
    match std::fs::read_to_string(&active_path) {
        Ok(content) => {
            if content.is_empty() {
                Some("default".to_string())
            } else if is_valid_config_name(&content) {
                Some(content)
            } else {
                // Corrupt or trailing-newline active_config: let real gcloud handle it
                None
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("default".to_string()),
        Err(_) => None,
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

fn parse_ini_into(content: &str, map: &mut BTreeMap<String, BTreeMap<String, String>>) {
    let mut current_section: Option<String> = None;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
            let sec = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if !sec.is_empty() {
                current_section = Some(sec);
            }
            continue;
        }
        let Some(ref sec) = current_section else {
            continue;
        };
        let split_pos = match (line.find('='), line.find(':')) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some(pos) = split_pos {
            let key = line[..pos].trim().to_ascii_lowercase();
            let val = line[pos + 1..].trim().to_string();
            if !key.is_empty() {
                map.entry(sec.clone()).or_default().insert(key, val);
            }
        }
    }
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
struct GlobalFlags {
    project: Option<String>,
    account: Option<String>,
    billing_project: Option<String>,
    configuration: Option<String>,
    format: Option<String>,
    quiet: bool,
}

struct LoadedConfig {
    config_dir: PathBuf,
    active_name: String,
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
    let config_dir = resolve_config_dir(vars, temp)?;
    let active_name =
        resolve_active_config_name(flags.configuration.as_deref(), vars, temp, &config_dir)?;

    let mut props: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    // Layer 1: installation properties
    if let Some(inst_path) = find_installation_properties(argv0, vars, temp) {
        if let Ok(content) = std::fs::read_to_string(&inst_path) {
            parse_ini_into(&content, &mut props);
        }
    }

    // Layer 2: active configuration INI file
    if active_name != "NONE" {
        let cfg_file = config_dir
            .join("configurations")
            .join(format!("config_{active_name}"));
        if let Ok(content) = std::fs::read_to_string(&cfg_file) {
            parse_ini_into(&content, &mut props);
        }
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

/// Compute a lightweight change-detection signature of active_config + config_<name>
/// (mtime secs/nanos + size) so daemon token cache invalidates immediately on config edits.
fn config_file_signature(config_dir: &Path, active_name: &str) -> String {
    use std::os::unix::fs::MetadataExt;
    let mut sig = String::new();
    for p in [
        config_dir.join("active_config"),
        config_dir
            .join("configurations")
            .join(format!("config_{active_name}")),
    ] {
        if let Ok(m) = std::fs::metadata(&p) {
            use std::fmt::Write;
            let _ = write!(sig, "{}:{}:{};", m.mtime(), m.mtime_nsec(), m.size());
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

/// Attempt to run a proven read-only `gcloud` command in-process or via `rush --daemon`.
/// Returns `None` to fall back transparently to real `gcloud`.
pub fn try_run_gcloud(
    argv: &[String],
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GcloudExecResult> {
    if argv.len() < 2 {
        return None;
    }
    let prog = argv[0].rsplit('/').next().unwrap_or("");
    if prog != "gcloud" {
        return None;
    }
    if env_lookup(vars, temp, "RUSH_EXTERNAL").as_deref() == Some("1") {
        return None;
    }

    // Parse common global flags and collect remaining positional/command-specific args.
    // Note: gcloud accepts global flags anywhere on the command line.
    let mut flags = GlobalFlags::default();
    let mut rest: Vec<String> = Vec::with_capacity(argv.len() - 1);
    let mut i = 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        match a {
            "--project" => {
                i += 1;
                flags.project = Some(argv.get(i)?.clone());
            }
            "--account" => {
                i += 1;
                flags.account = Some(argv.get(i)?.clone());
            }
            "--billing-project" => {
                i += 1;
                flags.billing_project = Some(argv.get(i)?.clone());
            }
            "--configuration" => {
                i += 1;
                flags.configuration = Some(argv.get(i)?.clone());
            }
            "--format" => {
                i += 1;
                flags.format = Some(argv.get(i)?.clone());
            }
            "--quiet" | "-q" => {
                flags.quiet = true;
            }
            s if s.starts_with("--project=") => {
                flags.project = Some(s["--project=".len()..].to_string());
            }
            s if s.starts_with("--account=") => {
                flags.account = Some(s["--account=".len()..].to_string());
            }
            s if s.starts_with("--billing-project=") => {
                flags.billing_project = Some(s["--billing-project=".len()..].to_string());
            }
            s if s.starts_with("--configuration=") => {
                flags.configuration = Some(s["--configuration=".len()..].to_string());
            }
            s if s.starts_with("--format=") => {
                flags.format = Some(s["--format=".len()..].to_string());
            }
            _ => rest.push(argv[i].clone()),
        }
        i += 1;
    }

    if rest.is_empty() {
        return None;
    }

    match rest[0].as_str() {
        "config" => match rest.get(1).map(|s| s.as_str()) {
            Some("get-value") | Some("get") => {
                run_config_get_value(&argv[0], &rest[2..], &flags, vars, temp)
            }
            Some("list") => run_config_list(&argv[0], &rest[2..], &flags, vars, temp),
            _ => None,
        },
        "auth" => match rest.get(1).map(|s| s.as_str()) {
            Some("print-access-token") => {
                run_auth_print_access_token(&argv[0], &rest[2..], &flags, vars, temp)
            }
            _ => None,
        },
        "container" => match (
            rest.get(1).map(|s| s.as_str()),
            rest.get(2).map(|s| s.as_str()),
        ) {
            (Some("clusters"), Some("list")) => {
                run_container_clusters_list(&argv[0], &rest[3..], &flags, vars, temp)
            }
            (Some("node-pools"), Some("list")) => {
                run_container_node_pools_list(&argv[0], &rest[3..], &flags, vars, temp)
            }
            _ => None,
        },
        "storage" => match (
            rest.get(1).map(|s| s.as_str()),
            rest.get(2).map(|s| s.as_str()),
        ) {
            (Some("buckets"), Some("list")) => {
                run_storage_buckets_list(&argv[0], &rest[3..], &flags, vars, temp)
            }
            _ => None,
        },
        _ => None,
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
        if sec.is_empty() || prop.is_empty() {
            return None;
        }
        Some((sec.to_ascii_lowercase(), prop.to_ascii_lowercase()))
    } else {
        Some(("core".to_string(), raw.to_ascii_lowercase()))
    }
}

fn run_config_get_value(
    argv0: &str,
    rest: &[String],
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GcloudExecResult> {
    // Reject any remaining flags or != 1 positional argument
    if rest.len() != 1 || rest[0].starts_with('-') {
        return None;
    }
    // Supported formats for get-value: default (None) or "json"
    let json_format = match flags.format.as_deref() {
        None => false,
        Some("json") => true,
        Some(_) => return None,
    };

    let (section, prop) = parse_property_string(&rest[0])?;
    let cfg = load_effective_config(argv0, flags, vars, temp)?;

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

    Some(GcloudExecResult {
        status: 0,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
        route: "rush_inproc",
    })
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
    argv0: &str,
    rest: &[String],
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GcloudExecResult> {
    // Reject unrecognized flags (including `--all`) or >1 positional arg
    if rest.len() > 1 || rest.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let fmt = parse_config_list_format(flags.format.as_deref())?;
    let cfg = load_effective_config(argv0, flags, vars, temp)?;

    // Build filtered display structure: BTreeMap<section, BTreeMap<prop, Option<val>>>
    // `None` value represents an explicitly requested unset property (`prop (unset)`).
    let mut display: BTreeMap<String, BTreeMap<String, Option<String>>> = BTreeMap::new();

    if let Some(arg) = rest.first() {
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

    Some(GcloudExecResult {
        status: 0,
        stdout: stdout.into_bytes(),
        stderr: stderr.into_bytes(),
        route: "rush_inproc",
    })
}

// ---------------------------------------------------------------------------
// 3. Daemon-Accelerated Path: `gcloud auth print-access-token`
// ---------------------------------------------------------------------------

fn send_gcloud_daemon_rpc(req_fields: Vec<(String, Json)>) -> Option<GcloudExecResult> {
    let req = Json::Object(req_fields);
    let dir = ipc::daemon_dir(None);
    let resp = ipc::rpc_call(&dir, &req, 35_000).ok()?;
    if resp.get_bool("ok") != Some(true) || resp.get_bool("fallback") == Some(true) {
        return None;
    }
    let status = resp.get_i64("exit_code").unwrap_or(1) as i32;
    let stdout = resp.get_str("stdout").unwrap_or("").as_bytes().to_vec();
    let stderr = resp.get_str("stderr").unwrap_or("").as_bytes().to_vec();
    Some(GcloudExecResult {
        status,
        stdout,
        stderr,
        route: "rush_daemon",
    })
}

fn run_auth_print_access_token(
    argv0: &str,
    rest: &[String],
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GcloudExecResult> {
    if sys::isatty(1) {
        return None;
    }
    // Reject --format or any extra flags (e.g. --lifetime, --scopes, --impersonate-service-account)
    if flags.format.is_some() || rest.len() > 1 || rest.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let cfg = load_effective_config(argv0, flags, vars, temp)?;
    let explicit_account = rest.first().cloned().or_else(|| flags.account.clone());
    let effective_account = explicit_account
        .clone()
        .or_else(|| {
            cfg.props
                .get("core")
                .and_then(|s| s.get("account"))
                .cloned()
        })
        .unwrap_or_default();

    let env_token = env_lookup(vars, temp, "CLOUDSDK_AUTH_ACCESS_TOKEN").filter(|s| !s.is_empty());

    let sig = config_file_signature(&cfg.config_dir, &cfg.active_name);
    let mut fields = vec![
        ("op".into(), Json::Str("gcloud_read".into())),
        ("kind".into(), Json::Str("auth_token".into())),
        (
            "config_dir".into(),
            Json::Str(cfg.config_dir.to_string_lossy().into_owned()),
        ),
        ("config_name".into(), Json::Str(cfg.active_name)),
        ("account".into(), Json::Str(effective_account)),
        ("config_sig".into(), Json::Str(sig)),
    ];
    if let Some(acct) = explicit_account {
        fields.push(("explicit_account".into(), Json::Str(acct)));
    }
    if let Some(tok) = env_token {
        fields.push(("env_token".into(), Json::Str(tok)));
    }

    send_gcloud_daemon_rpc(fields)
}

// ---------------------------------------------------------------------------
// 4. Daemon-Accelerated Read-Only API Commands (`--format=json`)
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
}

fn run_container_clusters_list(
    argv0: &str,
    rest: &[String],
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GcloudExecResult> {
    if sys::isatty(1) || flags.format.as_deref() != Some("json") {
        return None;
    }
    let mut location: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--location" | "--region" | "--zone" => {
                i += 1;
                location = Some(rest.get(i)?.clone());
            }
            s if s.starts_with("--location=") => {
                location = Some(s["--location=".len()..].to_string());
            }
            s if s.starts_with("--region=") => {
                location = Some(s["--region=".len()..].to_string());
            }
            s if s.starts_with("--zone=") => {
                location = Some(s["--zone=".len()..].to_string());
            }
            _ => return None,
        }
        i += 1;
    }

    let cfg = load_effective_config(argv0, flags, vars, temp)?;
    let project = cfg
        .props
        .get("core")
        .and_then(|s| s.get("project"))
        .filter(|s| !s.is_empty())?
        .clone();
    let loc = location
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_string());

    let mut fields = vec![
        ("kind".into(), Json::Str("container_clusters_list".into())),
        ("project".into(), Json::Str(project)),
        ("location".into(), Json::Str(loc)),
    ];
    push_common_api_fields(&mut fields, &cfg, flags, vars, temp);
    send_gcloud_daemon_rpc(fields)
}

fn run_container_node_pools_list(
    argv0: &str,
    rest: &[String],
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GcloudExecResult> {
    if sys::isatty(1) || flags.format.as_deref() != Some("json") {
        return None;
    }
    let mut cluster: Option<String> = None;
    let mut location: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--cluster" => {
                i += 1;
                cluster = Some(rest.get(i)?.clone());
            }
            "--location" | "--region" | "--zone" => {
                i += 1;
                location = Some(rest.get(i)?.clone());
            }
            s if s.starts_with("--cluster=") => {
                cluster = Some(s["--cluster=".len()..].to_string());
            }
            s if s.starts_with("--location=") => {
                location = Some(s["--location=".len()..].to_string());
            }
            s if s.starts_with("--region=") => {
                location = Some(s["--region=".len()..].to_string());
            }
            s if s.starts_with("--zone=") => {
                location = Some(s["--zone=".len()..].to_string());
            }
            _ => return None,
        }
        i += 1;
    }

    let cfg = load_effective_config(argv0, flags, vars, temp)?;
    let project = cfg
        .props
        .get("core")
        .and_then(|s| s.get("project"))
        .filter(|s| !s.is_empty())?
        .clone();
    let cluster = cluster.filter(|s| !s.is_empty()).or_else(|| {
        cfg.props
            .get("container")
            .and_then(|s| s.get("cluster"))
            .filter(|s| !s.is_empty())
            .cloned()
    })?;
    let location = location
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cfg.props
                .get("compute")
                .and_then(|s| s.get("zone"))
                .filter(|s| !s.is_empty())
                .cloned()
        })
        .or_else(|| {
            cfg.props
                .get("compute")
                .and_then(|s| s.get("region"))
                .filter(|s| !s.is_empty())
                .cloned()
        })?;

    let mut fields = vec![
        ("kind".into(), Json::Str("container_node_pools_list".into())),
        ("project".into(), Json::Str(project)),
        ("location".into(), Json::Str(location)),
        ("cluster".into(), Json::Str(cluster)),
    ];
    push_common_api_fields(&mut fields, &cfg, flags, vars, temp);
    send_gcloud_daemon_rpc(fields)
}

fn run_storage_buckets_list(
    argv0: &str,
    rest: &[String],
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<GcloudExecResult> {
    if sys::isatty(1) || flags.format.as_deref() != Some("json") {
        return None;
    }
    // Only handle plain `gcloud storage buckets list --format=json` (optional `--raw`)
    for a in rest {
        if a != "--raw" {
            return None;
        }
    }
    let cfg = load_effective_config(argv0, flags, vars, temp)?;
    let project = cfg
        .props
        .get("core")
        .and_then(|s| s.get("project"))
        .filter(|s| !s.is_empty())?
        .clone();

    let mut fields = vec![
        ("kind".into(), Json::Str("storage_buckets_list".into())),
        ("project".into(), Json::Str(project)),
    ];
    push_common_api_fields(&mut fields, &cfg, flags, vars, temp);
    send_gcloud_daemon_rpc(fields)
}

// ---------------------------------------------------------------------------
// Daemon-side Execution (RAM-only Token Cache + Pooled `libcurl` HTTP/2)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub use daemon_side::{handle_gcloud_read, GcloudTokenEntry};

#[cfg(target_os = "macos")]
mod daemon_side {
    use std::collections::HashMap;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::write_json_pretty;
    use crate::curl_ffi::CurlClient;
    use crate::ipc::{self, Json};

    /// Conservative RAM-only token cache TTL (15 minutes; Google access tokens live 60 minutes).
    const TOKEN_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

    pub struct GcloudTokenEntry {
        token: String,
        fetched_at: Instant,
    }

    pub fn handle_gcloud_read(
        req: &Json,
        client: Option<&mut CurlClient>,
        token_cache: &Mutex<HashMap<String, GcloudTokenEntry>>,
    ) -> Json {
        let kind = req.get_str("kind").unwrap_or("");
        if kind == "auth_token" {
            return exec_auth_token(req, token_cache);
        }

        let Some(client) = client else {
            return fallback_json();
        };

        let custom_base = std::env::var("RUSH_GCLOUD_API_BASE")
            .ok()
            .filter(|s| !s.is_empty());

        let (token, from_cache) = resolve_request_token(req, token_cache, custom_base.is_some());
        if token.is_none() && custom_base.is_none() {
            return fallback_json();
        }

        let resp = dispatch_api_kind(kind, req, custom_base.as_deref(), token.as_deref(), client);

        // If a cached token was rejected with HTTP 401, evict and retry once with a fresh token.
        if from_cache && resp.get_bool("auth_retry") == Some(true) {
            let key = cache_key(req);
            if let Ok(mut guard) = token_cache.lock() {
                guard.remove(&key);
            }
            let fresh = fetch_and_cache_token(req, token_cache);
            if let Some(tok) = fresh {
                return strip_internal_flags(dispatch_api_kind(
                    kind,
                    req,
                    custom_base.as_deref(),
                    Some(&tok),
                    client,
                ));
            }
            return fallback_json();
        }

        strip_internal_flags(resp)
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
            "storage_buckets_list" => exec_storage_buckets_list(req, custom_base, token, client),
            _ => fallback_json(),
        }
    }

    fn strip_internal_flags(resp: Json) -> Json {
        match resp {
            Json::Object(entries) => Json::Object(
                entries
                    .into_iter()
                    .filter(|(k, _)| k != "auth_retry")
                    .collect(),
            ),
            other => other,
        }
    }

    fn cache_key(req: &Json) -> String {
        let dir = req.get_str("config_dir").unwrap_or("");
        let cfg = req.get_str("config_name").unwrap_or("default");
        let acct = req.get_str("account").unwrap_or("");
        let sig = req.get_str("config_sig").unwrap_or("");
        format!("{dir}\0{cfg}\0{acct}\0{sig}")
    }

    /// Resolve token strictly in RAM:
    /// 1. Caller's `CLOUDSDK_AUTH_ACCESS_TOKEN` (`env_token`), never cached globally.
    /// 2. Daemon RAM cache hit (within 15-min TTL, keyed by config_dir/config_name/account/sig).
    /// 3. Spawn real `gcloud auth print-access-token` once and cache in daemon RAM.
    fn resolve_request_token(
        req: &Json,
        cache: &Mutex<HashMap<String, GcloudTokenEntry>>,
        allow_anonymous_mock: bool,
    ) -> (Option<String>, bool) {
        if let Some(t) = req.get_str("env_token").filter(|s| !s.is_empty()) {
            return (Some(t.to_string()), false);
        }
        let key = cache_key(req);
        if let Ok(mut guard) = cache.lock() {
            if let Some(entry) = guard.get(&key) {
                if entry.fetched_at.elapsed() < TOKEN_CACHE_TTL {
                    return (Some(entry.token.clone()), true);
                }
                guard.remove(&key);
            }
        }
        if allow_anonymous_mock {
            // Localhost mock server tests don't require real GCP credentials
            return (None, false);
        }
        (fetch_and_cache_token(req, cache), false)
    }

    fn fetch_and_cache_token(
        req: &Json,
        cache: &Mutex<HashMap<String, GcloudTokenEntry>>,
    ) -> Option<String> {
        let mut cmd = Command::new("gcloud");
        cmd.args(["auth", "print-access-token"]);
        if let Some(acct) = req.get_str("explicit_account").filter(|s| !s.is_empty()) {
            cmd.arg(acct);
        }
        if let Some(dir) = req.get_str("config_dir").filter(|s| !s.is_empty()) {
            cmd.env("CLOUDSDK_CONFIG", dir);
        }
        if let Some(cfg) = req.get_str("config_name").filter(|s| !s.is_empty()) {
            cmd.env("CLOUDSDK_ACTIVE_CONFIG_NAME", cfg);
        }
        cmd.stdin(Stdio::null()).stderr(Stdio::null());
        let out = cmd.output().ok()?;
        if !out.status.success() {
            return None;
        }
        let tok = String::from_utf8(out.stdout).ok()?.trim().to_string();
        if tok.is_empty() {
            return None;
        }
        let key = cache_key(req);
        if let Ok(mut guard) = cache.lock() {
            guard.insert(
                key,
                GcloudTokenEntry {
                    token: tok.clone(),
                    fetched_at: Instant::now(),
                },
            );
        }
        Some(tok)
    }

    fn exec_auth_token(req: &Json, cache: &Mutex<HashMap<String, GcloudTokenEntry>>) -> Json {
        // Respect CLOUDSDK_AUTH_ACCESS_TOKEN directly (never cached, logged, or persisted)
        if let Some(t) = req.get_str("env_token").filter(|s| !s.is_empty()) {
            return ok_result(0, format!("{t}\n"), String::new());
        }
        let key = cache_key(req);
        if let Ok(mut guard) = cache.lock() {
            if let Some(entry) = guard.get(&key) {
                if entry.fetched_at.elapsed() < TOKEN_CACHE_TTL {
                    return ok_result(0, format!("{}\n", entry.token), String::new());
                }
                guard.remove(&key);
            }
        }
        match fetch_and_cache_token(req, cache) {
            Some(tok) => ok_result(0, format!("{tok}\n"), String::new()),
            None => fallback_json(),
        }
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

    fn fallback_json() -> Json {
        Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("fallback".into(), Json::Bool(true)),
        ])
    }

    fn ok_result(exit_code: i32, stdout: String, stderr: String) -> Json {
        Json::Object(vec![
            ("ok".into(), Json::Bool(true)),
            ("fallback".into(), Json::Bool(false)),
            ("exit_code".into(), Json::Int(exit_code as i64)),
            ("stdout".into(), Json::Str(stdout)),
            ("stderr".into(), Json::Str(ipc::redact_secrets(&stderr))),
        ])
    }

    fn http_error_result(cmd_name: &str, status: u16, body: &[u8]) -> Json {
        let msg = Json::parse(&String::from_utf8_lossy(body))
            .ok()
            .and_then(|j| {
                j.get("error")
                    .and_then(|e| e.get_str("message"))
                    .map(|s| s.to_string())
                    .or_else(|| j.get_str("message").map(|s| s.to_string()))
            })
            .unwrap_or_else(|| format!("HTTP {status}"));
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

    fn pct_encode(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                use std::fmt::Write;
                let _ = write!(out, "%{b:02X}");
            }
        }
        out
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
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => {
                return ok_result(
                    1,
                    String::new(),
                    format!("ERROR: (gcloud.container.clusters.list) {e}\n"),
                )
            }
        };
        if resp.status >= 400 {
            return http_error_result("container.clusters.list", resp.status, &resp.body);
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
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

        let mut out = String::new();
        write_json_pretty(&Json::Array(clusters), 0, &mut out);
        out.push('\n');
        ok_result(0, out, stderr)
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
        let resp = match client.request("GET", &url, &hdrs, None) {
            Ok(r) => r,
            Err(e) => {
                return ok_result(
                    1,
                    String::new(),
                    format!("ERROR: (gcloud.container.node-pools.list) {e}\n"),
                )
            }
        };
        if resp.status >= 400 {
            return http_error_result("container.node-pools.list", resp.status, &resp.body);
        }
        let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
            return fallback_json();
        };
        let pools: Vec<Json> = raw
            .get("nodePools")
            .and_then(|v| v.as_array())
            .map(|a| a.to_vec())
            .unwrap_or_default();

        let mut out = String::new();
        write_json_pretty(&Json::Array(pools), 0, &mut out);
        out.push('\n');
        ok_result(0, out, String::new())
    }

    fn exec_storage_buckets_list(
        req: &Json,
        custom_base: Option<&str>,
        token: Option<&str>,
        client: &mut CurlClient,
    ) -> Json {
        let project = req.get_str("project").unwrap_or("");
        if project.is_empty() {
            return fallback_json();
        }
        let base = custom_base
            .map(|b| b.trim_end_matches('/'))
            .unwrap_or("https://storage.googleapis.com");
        let hdrs = api_headers(req, token);

        let mut all_items: Vec<Json> = Vec::new();
        let mut page_token: Option<String> = None;

        for _page in 0..50 {
            let mut url = format!(
                "{base}/storage/v1/b?project={}&projection=full",
                pct_encode(project)
            );
            if let Some(ref pt) = page_token {
                url.push_str("&pageToken=");
                url.push_str(&pct_encode(pt));
            }
            let resp = match client.request("GET", &url, &hdrs, None) {
                Ok(r) => r,
                Err(e) => {
                    return ok_result(
                        1,
                        String::new(),
                        format!("ERROR: (gcloud.storage.buckets.list) {e}\n"),
                    )
                }
            };
            if resp.status >= 400 {
                return http_error_result("storage.buckets.list", resp.status, &resp.body);
            }
            let Ok(raw) = Json::parse(&String::from_utf8_lossy(&resp.body)) else {
                return fallback_json();
            };
            if let Some(items) = raw.get("items").and_then(|v| v.as_array()) {
                all_items.extend(items.iter().cloned());
            }
            match raw.get_str("nextPageToken").filter(|s| !s.is_empty()) {
                Some(next) => page_token = Some(next.to_string()),
                None => break,
            }
        }

        let mut out = String::new();
        write_json_pretty(&Json::Array(all_items), 0, &mut out);
        out.push('\n');
        ok_result(0, out, String::new())
    }
}
