//! Accelerated `gcloud` read-only subset (Issues 017 and 022).
//!
//! Ported in part from Google Cloud SDK 594.0.1 (Apache-2.0, Copyright Google LLC):
//! property precedence, config/configurations command dispatch, and CLI messages.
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
pub(crate) mod config_write;
#[cfg(target_os = "macos")]
pub(crate) mod errors;
#[cfg(target_os = "macos")]
pub(crate) mod login;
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
fn optional_config_checked(path: &Path, limit: u64) -> Result<String, String> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e.to_string()),
    };
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    crate::google::read_text(path, limit).ok_or_else(|| "unable to read file".into())
}

/// Resolve active configuration name using exact `gcloud` precedence:
/// `--configuration` > `CLOUDSDK_ACTIVE_CONFIG_NAME` > `$CLOUDSDK_CONFIG/active_config` > `"default"`.
fn resolve_active_config_name_checked(
    flag_configuration: Option<&str>,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    config_dir: &Path,
) -> Result<(String, bool), (Option<PathBuf>, String)> {
    if let Some(c) = flag_configuration {
        if !c.is_empty() {
            return if is_valid_config_name(c) {
                Ok((c.to_string(), false))
            } else {
                Err((None, format!("invalid configuration name '{c}'")))
            };
        }
    }
    if let Some(c) = env_lookup(vars, temp, "CLOUDSDK_ACTIVE_CONFIG_NAME") {
        if !c.is_empty() {
            return if is_valid_config_name(&c) {
                Ok((c, false))
            } else {
                Err((None, format!("invalid configuration name '{c}'")))
            };
        }
    }
    let active_path = config_dir.join("active_config");
    let content = optional_config_checked(&active_path, 4096)
        .map_err(|reason| (Some(active_path.clone()), reason))?;
    if content.is_empty() {
        Ok(("default".to_string(), false))
    } else if is_valid_config_name(&content) {
        Ok((content, true))
    } else {
        Err((
            Some(active_path),
            format!("invalid active configuration name '{content}'"),
        ))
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
                .insert(key, config_write::unescape_ini_value(value.trim_start()))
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

#[cfg(test)]
fn is_known_property(section: &str, prop: &str) -> bool {
    config_write::find_property(section, prop).is_ok()
        || builtin_default_property(section, prop).is_some()
        || matches!(
            (section, prop),
            ("container", "use_v1_api_client") | ("sql", "region") | ("pubsub", "endpoint")
        )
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
    #[cfg(target_os = "macos")]
    pub(in crate::gcloud) has_active_config_file: bool,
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
#[cfg(test)]
fn load_effective_config(
    argv0: &str,
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<LoadedConfig> {
    load_effective_config_with(argv0, flags, vars, temp, false, |_| ()).ok()
}

fn load_effective_config_with<E>(
    argv0: &str,
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    allow_empty_ini_project: bool,
    on_err: impl FnOnce(Option<(&Path, &str, bool)>) -> E,
) -> Result<LoadedConfig, E> {
    let Some(raw_dir) = resolve_config_dir(vars, temp) else {
        return Err(on_err(None));
    };
    let Ok(config_dir) = std::path::absolute(raw_dir) else {
        return Err(on_err(None));
    };
    match std::fs::metadata(&config_dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(on_err(Some((&config_dir, "not a directory", true))));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            let reason = e.to_string();
            return Err(on_err(Some((&config_dir, &reason, true))));
        }
    }
    let (active_name, has_active_config_file) = match resolve_active_config_name_checked(
        flags.configuration.as_deref(),
        vars,
        temp,
        &config_dir,
    ) {
        Ok(v) => v,
        Err((Some(path), reason)) => {
            return Err(on_err(Some((&path, &reason, false))));
        }
        Err((None, reason)) => {
            return Err(on_err(Some((&config_dir, &reason, true))));
        }
    };

    let mut props: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    // Layer 1: installation properties
    if let Some(inst_path) = find_installation_properties(argv0, vars, temp) {
        let content = match optional_config_checked(&inst_path, 1024 * 1024) {
            Ok(c) => c,
            Err(reason) => {
                return Err(on_err(Some((&inst_path, &reason, false))));
            }
        };
        if parse_ini_into(&content, &mut props).is_none() {
            return Err(on_err(Some((
                &inst_path,
                "malformed INI configuration file",
                false,
            ))));
        }
    }

    // Layer 2: active configuration INI file
    if active_name != "NONE" {
        let cfg_file = config_dir
            .join("configurations")
            .join(format!("config_{active_name}"));
        let content = match optional_config_checked(&cfg_file, 1024 * 1024) {
            Ok(c) => c,
            Err(reason) => {
                return Err(on_err(Some((&cfg_file, &reason, false))));
            }
        };
        if parse_ini_into(&content, &mut props).is_none() {
            return Err(on_err(Some((
                &cfg_file,
                "malformed INI configuration file",
                false,
            ))));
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
                return Err(on_err(None));
            }
            props.entry(sec).or_default().insert(prop, v.clone());
        }
    }

    // Layer 4: CLI flags
    if let Some(ref p) = flags.project {
        if p.is_empty() {
            return Err(on_err(None));
        }
        props
            .entry("core".to_string())
            .or_default()
            .insert("project".to_string(), p.clone());
    }
    if let Some(ref a) = flags.account {
        if a.is_empty() {
            return Err(on_err(None));
        }
        props
            .entry("core".to_string())
            .or_default()
            .insert("account".to_string(), a.clone());
    }
    if let Some(ref bp) = flags.billing_project {
        if bp.is_empty() {
            return Err(on_err(None));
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
    // unless caller validates effective values in step 0.
    if !allow_empty_ini_project
        && props
            .get("core")
            .and_then(|s| s.get("project"))
            .is_some_and(|v| v.is_empty())
    {
        return Err(on_err(None));
    }

    let _ = has_active_config_file;
    Ok(LoadedConfig {
        config_dir,
        active_name,
        #[cfg(target_os = "macos")]
        has_active_config_file,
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
        ["auth", "print-access-token", rest @ ..]
            if rest.len() <= 1 && fmt.is_none() && flags.billing_project.is_none() =>
        {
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
    if login::is_login_command(args) {
        return Some("in-process");
    }
    if is_supported_config_command(args) {
        return Some("in-process");
    }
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

    #[cfg(target_os = "macos")]
    fn has_empty_core_project(&self) -> bool {
        self.props
            .get("core")
            .and_then(|s| s.get("project"))
            .is_some_and(String::is_empty)
    }

    fn nonstandard_auth_reason(&self) -> Option<&'static str> {
        let set = |s, k| {
            self.property(s, k)
                .is_some_and(|v| !matches!(v, "false" | "False" | "0"))
        };
        for (sec, prop, label) in [
            (
                "auth",
                "impersonate_service_account",
                "property 'auth/impersonate_service_account'",
            ),
            (
                "auth",
                "credential_file_override",
                "property 'auth/credential_file_override'",
            ),
            (
                "auth",
                "access_token_file",
                "property 'auth/access_token_file'",
            ),
            (
                "auth",
                "disable_credentials",
                "property 'auth/disable_credentials'",
            ),
            (
                "auth",
                "disable_ssl_validation",
                "property 'auth/disable_ssl_validation'",
            ),
            (
                "core",
                "custom_ca_certs_file",
                "property 'core/custom_ca_certs_file'",
            ),
            ("core", "format", "property 'core/format'"),
            ("core", "default_format", "property 'core/default_format'"),
            ("core", "log_http", "property 'core/log_http'"),
            ("core", "trace_token", "property 'core/trace_token'"),
            ("proxy", "address", "property 'proxy/address'"),
        ] {
            if set(sec, prop) {
                return Some(label);
            }
        }
        if self
            .property("core", "user_output_enabled")
            .is_some_and(|s| !matches!(s, "true" | "True" | "1"))
        {
            return Some("property 'core/user_output_enabled'");
        }
        if self.props.contains_key("api_endpoint_overrides") {
            return Some("section 'api_endpoint_overrides'");
        }
        if self
            .property("core", "universe_domain")
            .is_some_and(|v| v != "googleapis.com")
        {
            return Some("property 'core/universe_domain'");
        }
        None
    }

    fn standard_auth(&self) -> bool {
        self.nonstandard_auth_reason().is_none()
    }
}

fn path_value<'a>(env: &'a Env<'_>) -> &'a str {
    env.temp
        .iter()
        .rev()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .or_else(|| env.vars.get("PATH").map(|v| v.val.as_str()))
        .unwrap_or("/usr/bin:/bin")
}

/// Whether an executable original `gcloud` can run in place of Rush.
fn original_installed(arg0: &str, env: &Env<'_>) -> bool {
    if arg0.contains('/') {
        use std::os::unix::fs::PermissionsExt;
        return Path::new(arg0)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    }
    crate::shell::Shell::search_path(path_value(env), "gcloud").is_some()
}

/// Hand an unsupported form to the original `gcloud` when installed (or under
/// `RUSH_TOOL_STRICT=1`); otherwise report why it is unsupported and exit 3
/// instead of falling through to exit 127 (`command not found`).
fn hand_over(arg0: &str, env: &Env<'_>, reason: &str) -> Option<CliOutput> {
    if env.get("RUSH_TOOL_STRICT") == Some("1") || original_installed(arg0, env) {
        return None;
    }
    Some(crate::google::local(
        3,
        String::new(),
        format!(
            "rush: gcloud: {reason} is not supported natively and requires the original gcloud\n"
        ),
    ))
}

fn transport_override_var(env: &Env<'_>) -> Option<&'static str> {
    [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "REQUESTS_CA_BUNDLE",
        "CURL_CA_BUNDLE",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "SSLKEYLOGFILE",
    ]
    .into_iter()
    .find(|key| env.nonempty(key).is_some())
}

#[cfg(target_os = "macos")]
pub(in crate::gcloud) fn nonstandard_login_transport_reason(
    prog: &str,
    configuration: Option<&str>,
    env: &Env<'_>,
) -> Option<&'static str> {
    if transport_override_var(env).is_some() {
        return Some("custom proxy/CA transport configuration");
    }
    for key in [
        "CLOUDSDK_PROXY_ADDRESS",
        "CLOUDSDK_PROXY_TYPE",
        "CLOUDSDK_PROXY_PORT",
        "CLOUDSDK_PROXY_USERNAME",
        "CLOUDSDK_PROXY_PASSWORD",
        "CLOUDSDK_PROXY_RDNS",
        "CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE",
        "CLOUDSDK_AUTH_DISABLE_SSL_VALIDATION",
        "CLOUDSDK_CORE_UNIVERSE_DOMAIN",
    ] {
        if let Some(val) = env.nonempty(key) {
            if key == "CLOUDSDK_AUTH_DISABLE_SSL_VALIDATION"
                && matches!(val, "false" | "False" | "0")
            {
                continue;
            }
            if key == "CLOUDSDK_CORE_UNIVERSE_DOMAIN" && val == "googleapis.com" {
                continue;
            }
            return Some("custom proxy/CA transport configuration");
        }
    }
    let flags = GlobalFlags {
        configuration: configuration.map(str::to_owned),
        ..Default::default()
    };
    let Ok(cfg) = load_effective_config_with(prog, &flags, env.vars, env.temp, true, |_| ()) else {
        return None;
    };
    let is_set = |sec: &str, prop: &str| {
        cfg.property(sec, prop)
            .is_some_and(|v| !matches!(v, "false" | "False" | "0"))
    };
    for (sec, prop) in [
        ("proxy", "address"),
        ("proxy", "type"),
        ("proxy", "port"),
        ("proxy", "username"),
        ("proxy", "password"),
        ("proxy", "rdns"),
        ("core", "custom_ca_certs_file"),
        ("auth", "disable_ssl_validation"),
    ] {
        if is_set(sec, prop) {
            return Some("custom proxy/CA transport configuration");
        }
    }
    if cfg.props.contains_key("api_endpoint_overrides") {
        return Some("custom API endpoint overrides");
    }
    if cfg
        .property("core", "universe_domain")
        .is_some_and(|v| v != "googleapis.com")
    {
        return Some("custom universe domain");
    }
    None
}

/// Hook point for Work B (`src/gcloud/auth.rs`) and Work C (`src/gcloud/login.rs`).
///
/// Return `Some(output)` when handled natively (including real auth/refresh/network
/// errors, which must never be reported as "unsupported"). Return `None` to fall
/// through to existing daemon reads (`auth print-access-token`) or unsupported hand-over.
fn dispatch_auth(prog: &str, args: &[String], env: &Env<'_>) -> Option<CliOutput> {
    if args.iter().any(|a| {
        a == "--impersonate-service-account" || a.starts_with("--impersonate-service-account=")
    }) {
        return hand_over(prog, env, "flag '--impersonate-service-account'");
    }
    #[cfg(target_os = "macos")]
    if let Some(res) = login::try_run(prog, args, env) {
        return Some(res);
    }
    #[cfg(target_os = "macos")]
    if let Some((auth_flags, auth_action)) = auth::parse(args) {
        let is_plain_print_token = matches!(
            auth_action,
            auth::AuthAction::PrintAccessToken { format: None, .. }
        );
        if !is_plain_print_token {
            let cmd_name = auth_action.cmd_name();
            let cfg = match load_effective_config_with(
                prog,
                &auth_flags,
                env.vars,
                env.temp,
                true,
                |failure| match failure {
                    None => None,
                    Some((path, reason, true)) => {
                        let msg = match auth_action {
                            auth::AuthAction::List { .. } | auth::AuthAction::Revoke { .. } => {
                                format!(
                                    "cannot inspect {}: {reason}",
                                    path.join("credentials.db").display()
                                )
                            }
                            auth::AuthAction::AdcRevoke => format!(
                                "cannot inspect {}: {reason}",
                                path.join("application_default_credentials.json").display()
                            ),
                            _ => format!(
                                "cannot inspect configuration directory {}: {reason}",
                                path.display()
                            ),
                        };
                        Some(auth::err_out(cmd_name, &msg))
                    }
                    Some((path, reason, false)) => Some(auth::err_out(
                        cmd_name,
                        &format!("cannot read {}: {reason}", path.display()),
                    )),
                },
            ) {
                Ok(c) => c,
                Err(out) => return out,
            };
            if matches!(
                auth_action,
                auth::AuthAction::Revoke { .. } | auth::AuthAction::AdcRevoke
            ) && cfg.has_empty_core_project()
            {
                let cfg_file = cfg
                    .config_dir
                    .join("configurations")
                    .join(format!("config_{}", cfg.active_name));
                return Some(auth::err_out(
                    cmd_name,
                    &format!(
                        "The project property in [{}] is set to the empty string, which is invalid.",
                        cfg_file.display()
                    ),
                ));
            }
            return auth::run(&auth_action, &cfg, &auth_flags, env.vars, env.temp);
        }
    }
    None
}

fn try_run_version(
    prog: &str,
    args: &[String],
    env: &Env<'_>,
) -> Option<Result<CliOutput, String>> {
    let mut format: Option<&str> = None;
    let mut saw_version = false;
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        match arg {
            "--version" | "-v" | "version" if !saw_version => saw_version = true,
            "--format" => {
                let Some(v) = iter.next() else {
                    return Some(Err("flag '--format' for 'gcloud version'".into()));
                };
                if format.is_some() {
                    return Some(Err("duplicate '--format' for 'gcloud version'".into()));
                }
                format = Some(v);
            }
            s if s.starts_with("--format=") => {
                if format.is_some() {
                    return Some(Err("duplicate '--format' for 'gcloud version'".into()));
                }
                format = Some(&s["--format=".len()..]);
            }
            "--quiet" | "-q" => {}
            other => {
                if saw_version {
                    let flag = other.split_once('=').map_or(other, |(k, _)| k);
                    return Some(Err(format!("argument '{flag}' for 'gcloud version'")));
                }
                return None;
            }
        }
    }
    if !saw_version {
        return None;
    }
    if original_installed(prog, env) {
        return Some(Err("command 'gcloud --version'".into()));
    }
    let rush_ver = env!("CARGO_PKG_VERSION");
    match format {
        None => Some(Ok(crate::google::local(
            0,
            format!("Google Cloud SDK 594.0.1\nrush {rush_ver}\n"),
            String::new(),
        ))),
        Some("json") => {
            let doc = Json::Object(vec![
                ("Google Cloud SDK".into(), Json::Str("594.0.1".into())),
                ("rush".into(), Json::Str(rush_ver.into())),
            ]);
            let mut out = String::new();
            write_json_pretty(&doc, 0, &mut out);
            out.push('\n');
            Some(Ok(crate::google::local(0, out, String::new())))
        }
        Some(other) => {
            let safe = sanitize_token(other);
            Some(Err(format!(
                "format '--format={safe}' for 'gcloud version'"
            )))
        }
    }
}

fn sanitize_token(s: &str) -> String {
    if !s.is_empty()
        && s.len() <= 48
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b',' | b'(' | b')' | b'[' | b']' | b':'
                )
        })
    {
        s.to_string()
    } else {
        "<value>".to_string()
    }
}

fn describe_unsupported(args: &[String]) -> String {
    if args.is_empty() {
        return "command 'gcloud'".into();
    }
    if matches!(args[0].as_str(), "--help" | "-h") {
        return format!("flag '{}'", args[0]);
    }
    let mut words: Vec<&str> = Vec::new();
    let mut flags: Vec<(&str, Option<&str>)> = Vec::new();
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if let Some((k, v)) = arg.split_once('=') {
            if k.starts_with('-') {
                flags.push((k, Some(v)));
                continue;
            }
        }
        if arg.starts_with('-') {
            flags.push((arg.as_str(), None));
            if matches!(
                arg.as_str(),
                "--project"
                    | "--account"
                    | "--configuration"
                    | "--format"
                    | "--billing-project"
                    | "--location"
                    | "--region"
                    | "--zone"
                    | "--zones"
                    | "--regions"
                    | "--cluster"
                    | "--limit"
                    | "--filter"
                    | "--flatten"
                    | "--sort-by"
                    | "--freshness"
                    | "--order"
                    | "--new-name"
            ) {
                skip_next = true;
            }
        } else if words.len() < 3
            && arg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && arg.len() <= 40
        {
            words.push(arg.as_str());
        }
    }
    if let Some(&(f, _)) = flags.iter().find(|(k, _)| matches!(*k, "--help" | "-h")) {
        return format!("flag '{f}'");
    }
    let known_cmd = matches!(
        words.as_slice(),
        ["config", "get" | "get-value" | "list" | "set" | "unset", ..]
            | [
                "config",
                "configurations",
                "list" | "create" | "activate" | "describe" | "rename" | "delete"
            ]
            | ["container", "clusters", "list" | "describe"]
            | ["container", "node-pools", "list"]
            | ["storage", "buckets", "list"]
            | ["storage", "objects", "describe"]
            | ["storage", "ls", ..]
            | ["projects", "list" | "describe"]
            | ["run", "services", "list" | "describe"]
            | ["compute", "instances", "list" | "describe"]
            | ["iam", "service-accounts", "list"]
            | ["logging", "read", ..]
            | ["builds", "list" | "describe"]
            | ["artifacts", "repositories", "list"]
            | ["services", "list"]
            | ["auth", "print-access-token"]
    );
    let cmd_label = if words.is_empty() {
        "gcloud".to_string()
    } else {
        format!("gcloud {}", words.join(" "))
    };
    if known_cmd {
        // Point out the first unrecognized flag before checking `--format`.
        for &(flag, _) in &flags {
            let known_global = matches!(
                flag,
                "--project"
                    | "--account"
                    | "--configuration"
                    | "--billing-project"
                    | "--format"
                    | "--quiet"
                    | "-q"
                    | "--location"
                    | "--region"
                    | "--zone"
                    | "--zones"
                    | "--regions"
                    | "--cluster"
                    | "--limit"
                    | "--filter"
                    | "--flatten"
                    | "--sort-by"
                    | "--freshness"
                    | "--order"
                    | "--raw"
                    | "--enabled"
                    | "--available"
                    | "--v2"
                    | "--long"
                    | "-l"
                    | "--recursive"
                    | "-r"
                    | "--readable-sizes"
                    | "--all"
                    | "--activate"
                    | "--no-activate"
                    | "--new-name"
            );
            if !known_global {
                let safe = sanitize_token(flag);
                return format!("flag '{safe}' for '{cmd_label}'");
            }
        }
        for &(flag, val) in &flags {
            if flag == "--format" {
                if let Some(v) = val {
                    let safe = sanitize_token(v);
                    return format!("format '--format={safe}' for '{cmd_label}'");
                }
            }
        }
        if let Some(pos) = args.iter().position(|a| a == "--format") {
            if let Some(v) = args.get(pos + 1) {
                let safe = sanitize_token(v);
                return format!("format '--format={safe}' for '{cmd_label}'");
            }
        }
    }
    if words.is_empty() {
        let safe = sanitize_token(&args[0]);
        format!("flag '{safe}'")
    } else {
        format!("command '{cmd_label}'")
    }
}

#[cfg(target_os = "macos")]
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
    let args = &argv[1..];
    let env = Env { vars, temp };

    // 1. `--version` / `-v` / `version`
    if let Some(ver) = try_run_version(prog, args, &env) {
        return match ver {
            Ok(out) => Some(out),
            Err(reason) => hand_over(prog, &env, &reason),
        };
    }

    // 2. `config` and `config configurations` (all in-process)
    match try_run_config(prog, args, vars, temp, &env) {
        ConfigDispatch::Handled(out) => return Some(out),
        ConfigDispatch::Unsupported(reason) => return hand_over(prog, &env, &reason),
        ConfigDispatch::NotConfig => {}
    }

    // 3. `auth` hook point for Work B (credentials/auth) and Work C (browser login)
    if let Some(out) = dispatch_auth(prog, args, &env) {
        return Some(out);
    }

    // 4. Existing read commands (daemon-accelerated)
    let Some((mut flags, op)) = parse(args) else {
        return hand_over(prog, &env, &describe_unsupported(args));
    };
    if let Read::Token(Some(account)) = &op {
        flags.account = Some((*account).to_owned());
    }
    let allow_empty_ini_project = matches!(
        op,
        Read::Token(_) | Read::ConfigGet(..) | Read::ConfigList(..)
    ) || flags.project.is_some();
    let Ok(cfg) =
        load_effective_config_with(prog, &flags, vars, temp, allow_empty_ini_project, |_| ())
    else {
        return hand_over(prog, &env, "configuration override or invalid config file");
    };
    let check_project = !matches!(
        op,
        Read::Token(_) | Read::ConfigGet(..) | Read::ConfigList(..)
    );
    if check_project {
        if let Some(ref p) = flags.project {
            if let Err(out) = check_read_project_id("gcloud", p) {
                return Some(out);
            }
        }
    }
    let is_token_only = matches!(op, Read::Token(_));
    let mut fields = Vec::new();
    match op {
        Read::ConfigGet(section, prop) => {
            return match run_config_get_value(&cfg, "get", section, prop, flags.format.as_deref()) {
                Ok(out) => Some(out),
                Err(reason) => hand_over(prog, &env, &reason),
            };
        }
        Read::ConfigList(key, fmt) => {
            return match run_config_list(&cfg, key, false, fmt) {
                Ok(out) => Some(out),
                Err(reason) => hand_over(prog, &env, &reason),
            };
        }
        _ if sys::isatty(1)
            && (env.get("RUSH_TOOL_STRICT") == Some("1") || original_installed(prog, &env)) =>
        {
            return None;
        }
        _ if !cfg.standard_auth() => {
            let reason = cfg
                .nonstandard_auth_reason()
                .unwrap_or("non-standard auth configuration");
            return hand_over(prog, &env, reason);
        }
        Read::Token(_) => field(&mut fields, "kind", "auth_token"),
        Read::Storage(read) => {
            let Some(()) = read.fields(
                &mut fields,
                cfg.property("core", "project").filter(|s| identifier(s)),
            ) else {
                return hand_over(prog, &env, &describe_unsupported(args));
            };
        }
        Read::Service(q) => {
            let Some(()) = q.fields(&mut fields, &cfg) else {
                return hand_over(prog, &env, &describe_unsupported(args));
            };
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
                let Some(project) = cfg.property("core", "project") else {
                    return hand_over(prog, &env, "missing core/project configuration");
                };
                if let Err(out) = check_read_project_id(kind, project) {
                    return Some(out);
                }
                field(&mut fields, "project", project);
            }
            let location = match kind {
                "container_clusters_list" | "services_list" => Some(location.unwrap_or("-")),
                "container_node_pools_list" | "cluster_describe" => {
                    let Some(loc) = location
                        .or_else(|| cfg.property("compute", "zone"))
                        .or_else(|| cfg.property("compute", "region"))
                    else {
                        return hand_over(prog, &env, "missing --zone/--region/--location");
                    };
                    Some(loc)
                }
                "service_describe" => {
                    let Some(loc) = location.or_else(|| cfg.property("run", "region")) else {
                        return hand_over(prog, &env, "missing --region");
                    };
                    Some(loc)
                }
                _ => None,
            };
            if let Some(loc) = location {
                if !identifier(loc) {
                    return hand_over(prog, &env, &describe_unsupported(args));
                }
                field(&mut fields, "location", loc);
            }
            if kind == "container_node_pools_list" {
                let Some(cluster) = name
                    .or_else(|| cfg.property("container", "cluster"))
                    .filter(|s| identifier(s))
                else {
                    return hand_over(prog, &env, "missing --cluster");
                };
                field(&mut fields, "cluster", cluster);
            } else if let Some(n) = name {
                field(&mut fields, "name", n);
            }
        }
    }
    if check_project {
        if let Some(proj) = fields
            .iter()
            .find(|(k, _)| k == "project")
            .and_then(|(_, v)| v.as_str())
        {
            if let Err(out) = check_read_project_id("gcloud", proj) {
                return Some(out);
            }
        }
    }
    if let Some(var) = transport_override_var(&env) {
        return hand_over(prog, &env, &format!("environment variable '{var}'"));
    }
    push_common_api_fields(&mut fields, &cfg, &flags, vars, temp);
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
                let external_gcloud = has_external_gcloud(prog, vars, temp);
                match run_gcloud_read_inproc(&fields, &env, external_gcloud) {
                    Some(res) => res,
                    None => {
                        return hand_over(
                            prog,
                            &env,
                            &format!("daemon-accelerated {}", describe_unsupported(args)),
                        );
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                return hand_over(
                    prog,
                    &env,
                    &format!("daemon-accelerated {}", describe_unsupported(args)),
                );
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
            let Some(rendered) = display.render(&result.stdout) else {
                return hand_over(prog, &env, &describe_unsupported(args));
            };
            result.stdout = rendered;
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
    let Ok(cfg) = load_effective_config_with(prog, &flags, env.vars, env.temp, true, |_| ()) else {
        return None;
    };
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
// 1. In-Process Fast Path: `gcloud config` & `gcloud config configurations`
// ---------------------------------------------------------------------------

enum ConfigDispatch {
    Handled(CliOutput),
    Unsupported(String),
    NotConfig,
}

fn is_supported_config_command(args: &[String]) -> bool {
    let parsed = parse_config_args(args, "gcloud config");
    if parsed.unsupported.is_some() {
        return false;
    }
    let flags_ok = |allow_all: bool, allow_activate: bool, allow_new_name: bool| {
        (!parsed.all || allow_all)
            && (!parsed.saw_activate_flag || allow_activate)
            && (parsed.new_name.is_none() || allow_new_name)
    };
    let config_fmt_ok = |fmt: Option<&str>| match fmt {
        None | Some("json") | Some("yaml") => true,
        Some(s) => matches!(
            parse_config_list_format(Some(s)),
            Some(ConfigListFormat::Value(_))
        ),
    };
    match parsed.words.as_slice() {
        ["config", "set", _, _] | ["config", "unset", _] => flags_ok(false, false, false),
        ["config", "configurations", "list"] => {
            flags_ok(false, false, false) && config_fmt_ok(parsed.flags.format.as_deref())
        }
        ["config", "configurations", "create", _] => flags_ok(false, true, false),
        ["config", "configurations", "activate", _] => flags_ok(false, false, false),
        ["config", "configurations", "describe", _] => {
            flags_ok(true, false, false) && config_fmt_ok(parsed.flags.format.as_deref())
        }
        ["config", "configurations", "rename", _] => flags_ok(false, false, true),
        ["config", "configurations", "delete", rest @ ..] if !rest.is_empty() => {
            flags_ok(false, false, false)
        }
        _ => false,
    }
}

struct ConfigArgs<'a> {
    words: Vec<&'a str>,
    flags: GlobalFlags,
    all: bool,
    activate: bool,
    saw_activate_flag: bool,
    new_name: Option<&'a str>,
    unsupported: Option<String>,
}

fn parse_config_args<'a>(args: &'a [String], cmd_label: &str) -> ConfigArgs<'a> {
    let mut out = ConfigArgs {
        words: Vec::new(),
        flags: GlobalFlags::default(),
        all: false,
        activate: true,
        saw_activate_flag: false,
        new_name: None,
        unsupported: None,
    };
    let mut iter = args.iter().map(String::as_str);
    let mut after_double_dash = false;
    while let Some(arg) = iter.next() {
        if after_double_dash {
            out.words.push(arg);
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            continue;
        }
        let negative_val = matches!(out.words.as_slice(), ["config", "set", _])
            && arg.as_bytes().first() == Some(&b'-')
            && arg.as_bytes().get(1).is_some_and(u8::is_ascii_digit);
        if !arg.starts_with('-') || arg == "-" || negative_val {
            out.words.push(arg);
            continue;
        }
        let (key, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)));
        let mut take_val = |slot: &mut Option<String>, name: &str| -> bool {
            let Some(v) = inline.or_else(|| iter.next()) else {
                out.unsupported = Some(format!("flag '{name}' for '{cmd_label}'"));
                return false;
            };
            if slot.is_some() {
                out.unsupported = Some(format!("duplicate flag '{name}' for '{cmd_label}'"));
                return false;
            }
            *slot = Some(v.to_string());
            true
        };
        match key {
            "--project" => {
                if !take_val(&mut out.flags.project, "--project") {
                    break;
                }
            }
            "--account" => {
                if !take_val(&mut out.flags.account, "--account") {
                    break;
                }
            }
            "--billing-project" => {
                if !take_val(&mut out.flags.billing_project, "--billing-project") {
                    break;
                }
            }
            "--configuration" => {
                if !take_val(&mut out.flags.configuration, "--configuration") {
                    break;
                }
            }
            "--format" => {
                if !take_val(&mut out.flags.format, "--format") {
                    break;
                }
            }
            "--quiet" | "-q" if inline.is_none() => out.flags.quiet = true,
            "--all" if inline.is_none() => out.all = true,
            "--activate" if inline.is_none() => {
                out.activate = true;
                out.saw_activate_flag = true;
            }
            "--no-activate" if inline.is_none() => {
                out.activate = false;
                out.saw_activate_flag = true;
            }
            "--new-name" => {
                let Some(v) = inline.or_else(|| iter.next()) else {
                    out.unsupported = Some(format!("flag '--new-name' for '{cmd_label}'"));
                    break;
                };
                if out.new_name.is_some() {
                    out.unsupported =
                        Some(format!("duplicate flag '--new-name' for '{cmd_label}'"));
                    break;
                }
                out.new_name = Some(v);
            }
            other => {
                let safe = sanitize_token(other);
                out.unsupported = Some(format!("flag '{safe}' for '{cmd_label}'"));
                break;
            }
        }
    }
    out
}

fn check_read_project_id(cmd_path: &str, project: &str) -> Result<(), CliOutput> {
    if config_write::is_valid_project_id(project) {
        return Ok(());
    }
    let msg = match config_write::validate_project(project) {
        Err(e) => e.to_string(),
        Ok(()) => format!("Invalid project ID [{project}]."),
    };
    Err(gcloud_error(cmd_path, 1, &msg))
}

fn gcloud_error(cmd_path: &str, code: i32, msg: &str) -> CliOutput {
    crate::google::local(
        code,
        String::new(),
        format!("ERROR: (gcloud.{cmd_path}) {msg}\n"),
    )
}

fn config_active_override(
    flags: &GlobalFlags,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> Option<String> {
    if let Some(ref c) = flags.configuration {
        if !c.is_empty() {
            return Some(c.clone());
        }
    }
    env_lookup(vars, temp, "CLOUDSDK_ACTIVE_CONFIG_NAME").filter(|s| !s.is_empty())
}

fn env_override_warning(
    section: &str,
    prop: &str,
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
) -> String {
    let env_name = format!(
        "CLOUDSDK_{}_{}",
        section.to_ascii_uppercase().replace('-', "_"),
        prop.to_ascii_uppercase().replace('-', "_")
    );
    if let Some(val) = env_lookup(vars, temp, &env_name).filter(|s| !s.is_empty()) {
        let sensitive = matches!(
            prop,
            "client_secret"
                | "password"
                | "api_key"
                | "gs_xml_secret_access_key"
                | "access_token"
                | "refresh_token"
                | "private_key"
        );
        let shown = if sensitive {
            "<redacted>".to_string()
        } else {
            ipc::redact_secrets(&val)
        };
        format!(
            "WARNING: Property [{prop}] is overridden by environment setting [{env_name}={shown}]\n"
        )
    } else {
        String::new()
    }
}

fn try_run_config(
    prog: &str,
    args: &[String],
    vars: &HashMap<String, Var>,
    temp: &[(String, String)],
    env: &Env<'_>,
) -> ConfigDispatch {
    // Locate the first non-flag word without skipping global flag values.
    let mut first_word = None;
    let mut second_word = None;
    let mut third_word = None;
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if arg == "--help" || arg == "-h" {
            return ConfigDispatch::Unsupported(format!("flag '{arg}'"));
        }
        if arg.starts_with('-') {
            if !arg.contains('=')
                && matches!(
                    arg,
                    "--project"
                        | "--account"
                        | "--configuration"
                        | "--format"
                        | "--billing-project"
                        | "--new-name"
                )
            {
                iter.next();
            }
            continue;
        }
        if first_word.is_none() {
            first_word = Some(arg);
        } else if second_word.is_none() {
            second_word = Some(arg);
        } else if third_word.is_none() {
            third_word = Some(arg);
            break;
        }
    }
    if first_word != Some("config") {
        return ConfigDispatch::NotConfig;
    }
    let Some(sub) = second_word else {
        return ConfigDispatch::Unsupported("command 'gcloud config'".into());
    };
    let cmd_label = match (sub, third_word) {
        ("configurations", Some(csub)) => format!("gcloud config configurations {csub}"),
        ("configurations", None) => "gcloud config configurations".to_string(),
        _ => format!("gcloud config {sub}"),
    };
    let parsed = parse_config_args(args, &cmd_label);
    if let Some(reason) = parsed.unsupported {
        return ConfigDispatch::Unsupported(reason);
    }

    let check_unused =
        |allow_all: bool, allow_activate: bool, allow_new_name: bool| -> Option<String> {
            if parsed.all && !allow_all {
                return Some(format!("flag '--all' for '{cmd_label}'"));
            }
            if parsed.saw_activate_flag && !allow_activate {
                return Some(format!("flag '--activate' for '{cmd_label}'"));
            }
            if parsed.new_name.is_some() && !allow_new_name {
                return Some(format!("flag '--new-name' for '{cmd_label}'"));
            }
            None
        };

    match parsed.words.as_slice() {
        ["config", verb @ ("get" | "get-value"), rest @ ..] => {
            if let Some(r) = check_unused(false, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let [raw_key] = rest else {
                if rest.is_empty() {
                    return ConfigDispatch::Handled(gcloud_error(
                        &format!("config.{verb}"),
                        2,
                        "argument SECTION/PROPERTY: Must be specified.",
                    ));
                }
                return ConfigDispatch::Unsupported(format!(
                    "extra arguments for 'gcloud config {verb}'"
                ));
            };
            if let Some(fmt) = parsed.flags.format.as_deref() {
                if !matches!(fmt, "json" | "value(.)") {
                    let safe = sanitize_token(fmt);
                    return ConfigDispatch::Unsupported(format!(
                        "format '--format={safe}' for 'gcloud config {verb}'"
                    ));
                }
            }
            // Validate --configuration / CLOUDSDK_ACTIVE_CONFIG_NAME syntax before loading.
            if let Some(ref c) = parsed.flags.configuration {
                if !config_write::is_valid_config_name(c, true) {
                    return ConfigDispatch::Handled(gcloud_error(
                        &format!("config.{verb}"),
                        1,
                        &config_write::ConfigError::InvalidName(c.clone()).to_string(),
                    ));
                }
            }
            if let Some(c) = env_lookup(vars, temp, "CLOUDSDK_ACTIVE_CONFIG_NAME") {
                if !c.is_empty() && !config_write::is_valid_config_name(&c, true) {
                    return ConfigDispatch::Handled(gcloud_error(
                        &format!("config.{verb}"),
                        1,
                        &config_write::ConfigError::InvalidName(c).to_string(),
                    ));
                }
            }
            let (section, prop) = match parse_property_string_strict(raw_key) {
                Ok(pair) => pair,
                Err(msg) => {
                    return ConfigDispatch::Handled(gcloud_error(
                        &format!("config.{verb}"),
                        1,
                        &msg,
                    ));
                }
            };
            let allow_empty_ini_project = !(section == "core" && prop == "project");
            let Ok(cfg) = load_effective_config_with(
                prog,
                &parsed.flags,
                vars,
                temp,
                allow_empty_ini_project,
                |_| (),
            ) else {
                return ConfigDispatch::Unsupported(
                    "configuration override or invalid config file".into(),
                );
            };
            match run_config_get_value(&cfg, verb, section, prop, parsed.flags.format.as_deref()) {
                Ok(out) => ConfigDispatch::Handled(out),
                Err(reason) => ConfigDispatch::Unsupported(reason),
            }
        }
        ["config", "list", rest @ ..] if rest.len() <= 1 => {
            if let Some(r) = check_unused(true, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let fmt = match parse_config_list_format(parsed.flags.format.as_deref()) {
                Some(f) => f,
                None => {
                    let safe = sanitize_token(parsed.flags.format.as_deref().unwrap_or(""));
                    return ConfigDispatch::Unsupported(format!(
                        "format '--format={safe}' for 'gcloud config list'"
                    ));
                }
            };
            let Ok(cfg) = load_effective_config_with(prog, &parsed.flags, vars, temp, true, |_| ())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration override or invalid config file".into(),
                );
            };
            match run_config_list(&cfg, rest.first().copied(), parsed.all, fmt) {
                Ok(out) => ConfigDispatch::Handled(out),
                Err(reason) => ConfigDispatch::Unsupported(reason),
            }
        }
        ["config", "set", rest @ ..] => {
            if let Some(r) = check_unused(false, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let [raw_prop, value] = rest else {
                let msg = if rest.is_empty() {
                    "argument SECTION/PROPERTY: Must be specified."
                } else if rest.len() == 1 {
                    "argument VALUE: Must be specified."
                } else {
                    return ConfigDispatch::Unsupported(
                        "extra arguments for 'gcloud config set'".into(),
                    );
                };
                return ConfigDispatch::Handled(gcloud_error("config.set", 2, msg));
            };
            let (section, prop) = match parse_property_string_strict(raw_prop) {
                Ok(pair) => pair,
                Err(_) => {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.set",
                        1,
                        "Invalid value for [property]: Must be in the form: [SECTION/]PROPERTY",
                    ));
                }
            };
            let spec = match config_write::validate_property_value(&section, &prop, value) {
                Ok(s) => s,
                Err(e) => {
                    return ConfigDispatch::Handled(gcloud_error("config.set", 1, &e.to_string()));
                }
            };
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            let active_override = config_active_override(&parsed.flags, vars, temp);
            if let Err(e) = config_write::set_property(
                &config_dir,
                active_override.as_deref(),
                spec.section,
                spec.name,
                value,
            ) {
                return ConfigDispatch::Handled(gcloud_error("config.set", 1, &e.to_string()));
            }
            let mut stderr = env_override_warning(spec.section, spec.name, vars, temp);
            stderr.push_str(&format!(
                "Updated property [{}/{}].\n",
                spec.section, spec.name
            ));
            ConfigDispatch::Handled(crate::google::local(0, String::new(), stderr))
        }
        ["config", "unset", rest @ ..] => {
            if let Some(r) = check_unused(false, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let [raw_prop] = rest else {
                if rest.is_empty() {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.unset",
                        2,
                        "argument SECTION/PROPERTY: Must be specified.",
                    ));
                }
                return ConfigDispatch::Unsupported(
                    "extra arguments for 'gcloud config unset'".into(),
                );
            };
            let (section, prop) = match parse_property_string_strict(raw_prop) {
                Ok(pair) => pair,
                Err(_) => {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.unset",
                        1,
                        "Invalid value for [property]: Must be in the form: [SECTION/]PROPERTY",
                    ));
                }
            };
            let spec = match config_write::find_property(&section, &prop) {
                Ok(s) => s,
                Err(e) => {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.unset",
                        1,
                        &e.to_string(),
                    ));
                }
            };
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            let active_override = config_active_override(&parsed.flags, vars, temp);
            if let Err(e) = config_write::unset_property(
                &config_dir,
                active_override.as_deref(),
                spec.section,
                spec.name,
            ) {
                return ConfigDispatch::Handled(gcloud_error("config.unset", 1, &e.to_string()));
            }
            let mut stderr = env_override_warning(spec.section, spec.name, vars, temp);
            stderr.push_str(&format!(
                "Unset property [{}/{}].\n",
                spec.section, spec.name
            ));
            ConfigDispatch::Handled(crate::google::local(0, String::new(), stderr))
        }
        ["config", "configurations", "list"] => {
            if let Some(r) = check_unused(false, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            let active_override = config_active_override(&parsed.flags, vars, temp);
            let cfgs =
                match config_write::list_configurations(&config_dir, active_override.as_deref()) {
                    Ok(c) => c,
                    Err(e) => {
                        return ConfigDispatch::Handled(gcloud_error(
                            "config.configurations.list",
                            1,
                            &e.to_string(),
                        ));
                    }
                };
            match render_configurations_list(&cfgs, parsed.flags.format.as_deref()) {
                Ok(stdout) => {
                    ConfigDispatch::Handled(crate::google::local(0, stdout, String::new()))
                }
                Err(reason) => ConfigDispatch::Unsupported(reason),
            }
        }
        ["config", "configurations", "create", rest @ ..] => {
            if let Some(r) = check_unused(false, true, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let [name] = rest else {
                if rest.is_empty() {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.configurations.create",
                        2,
                        "argument CONFIGURATION_NAME: Must be specified.",
                    ));
                }
                return ConfigDispatch::Unsupported(
                    "extra arguments for 'gcloud config configurations create'".into(),
                );
            };
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            if let Err(e) = config_write::create_configuration(&config_dir, name, parsed.activate) {
                return ConfigDispatch::Handled(gcloud_error(
                    "config.configurations.create",
                    1,
                    &e.to_string(),
                ));
            }
            let mut stderr = format!("Created [{name}].\n");
            if parsed.activate {
                stderr.push_str(&format!("Activated [{name}].\n"));
            } else {
                stderr.push_str(&format!(
                    "To use this configuration, activate it by running:\n  $ gcloud config configurations activate {name}\n\n"
                ));
            }
            ConfigDispatch::Handled(crate::google::local(0, String::new(), stderr))
        }
        ["config", "configurations", "activate", rest @ ..] => {
            if let Some(r) = check_unused(false, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let [name] = rest else {
                if rest.is_empty() {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.configurations.activate",
                        2,
                        "argument CONFIGURATION_NAME: Must be specified.",
                    ));
                }
                return ConfigDispatch::Unsupported(
                    "extra arguments for 'gcloud config configurations activate'".into(),
                );
            };
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            if let Err(e) = config_write::activate_configuration(&config_dir, name) {
                return ConfigDispatch::Handled(gcloud_error(
                    "config.configurations.activate",
                    1,
                    &e.to_string(),
                ));
            }
            ConfigDispatch::Handled(crate::google::local(
                0,
                String::new(),
                format!("Activated [{name}].\n"),
            ))
        }
        ["config", "configurations", "describe", rest @ ..] => {
            if let Some(r) = check_unused(true, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            let [name] = rest else {
                if rest.is_empty() {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.configurations.describe",
                        2,
                        "argument CONFIGURATION_NAME: Must be specified.",
                    ));
                }
                return ConfigDispatch::Unsupported(
                    "extra arguments for 'gcloud config configurations describe'".into(),
                );
            };
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            let active_override = config_active_override(&parsed.flags, vars, temp);
            let cfg = match config_write::describe_configuration(
                &config_dir,
                active_override.as_deref(),
                name,
            ) {
                Ok(c) => c,
                Err(e) => {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.configurations.describe",
                        1,
                        &e.to_string(),
                    ));
                }
            };
            match render_configuration_describe(&cfg, parsed.all, parsed.flags.format.as_deref()) {
                Ok(stdout) => {
                    ConfigDispatch::Handled(crate::google::local(0, stdout, String::new()))
                }
                Err(reason) => ConfigDispatch::Unsupported(reason),
            }
        }
        ["config", "configurations", "rename", rest @ ..] => {
            if let Some(r) = check_unused(false, false, true) {
                return ConfigDispatch::Unsupported(r);
            }
            let [old_name] = rest else {
                if rest.is_empty() {
                    return ConfigDispatch::Handled(gcloud_error(
                        "config.configurations.rename",
                        2,
                        "argument CONFIGURATION_NAME: Must be specified.",
                    ));
                }
                return ConfigDispatch::Unsupported(
                    "extra arguments for 'gcloud config configurations rename'".into(),
                );
            };
            let Some(new_name) = parsed.new_name else {
                return ConfigDispatch::Handled(gcloud_error(
                    "config.configurations.rename",
                    2,
                    "argument --new-name: Must be specified.",
                ));
            };
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            let active_override = config_active_override(&parsed.flags, vars, temp);
            if let Err(e) = config_write::rename_configuration(
                &config_dir,
                active_override.as_deref(),
                old_name,
                new_name,
            ) {
                return ConfigDispatch::Handled(gcloud_error(
                    "config.configurations.rename",
                    1,
                    &e.to_string(),
                ));
            }
            ConfigDispatch::Handled(crate::google::local(
                0,
                String::new(),
                format!("Renamed [{old_name}] to be [{new_name}].\n"),
            ))
        }
        ["config", "configurations", "delete", rest @ ..] => {
            if let Some(r) = check_unused(false, false, false) {
                return ConfigDispatch::Unsupported(r);
            }
            if rest.is_empty() {
                return ConfigDispatch::Handled(gcloud_error(
                    "config.configurations.delete",
                    2,
                    "argument CONFIGURATION_NAMES [CONFIGURATION_NAMES ...]: Must be specified.",
                ));
            }
            let Some(config_dir) =
                resolve_config_dir(vars, temp).and_then(|p| std::path::absolute(p).ok())
            else {
                return ConfigDispatch::Unsupported(
                    "configuration directory (HOME/CLOUDSDK_CONFIG not set)".into(),
                );
            };
            let active_override = config_active_override(&parsed.flags, vars, temp);
            if let Err(e) =
                config_write::check_delete_active(&config_dir, active_override.as_deref(), rest)
            {
                return ConfigDispatch::Handled(gcloud_error(
                    "config.configurations.delete",
                    1,
                    &e.to_string(),
                ));
            }
            let mut stderr = String::from("The following configurations will be deleted:\n");
            for name in rest {
                stderr.push_str(&format!(" - {name}\n"));
            }
            let disable_prompts = parsed.flags.quiet
                || env
                    .nonempty("CLOUDSDK_CORE_DISABLE_PROMPTS")
                    .is_some_and(|v| {
                        matches!(
                            v.to_ascii_lowercase().as_str(),
                            "true" | "1" | "yes" | "y" | "on"
                        )
                    })
                || load_effective_config_with(prog, &parsed.flags, vars, temp, true, |_| ())
                    .ok()
                    .and_then(|c| c.property("core", "disable_prompts").map(str::to_owned))
                    .is_some_and(|v| {
                        matches!(
                            v.to_ascii_lowercase().as_str(),
                            "true" | "1" | "yes" | "y" | "on"
                        )
                    });
            if !disable_prompts && !prompt_continue_delete(&mut stderr) {
                stderr.push_str("ERROR: (gcloud.config.configurations.delete) Aborted by user.\n");
                return ConfigDispatch::Handled(crate::google::local(1, String::new(), stderr));
            }
            match config_write::delete_configurations(&config_dir, active_override.as_deref(), rest)
            {
                Ok(deleted) => {
                    for name in deleted {
                        stderr.push_str(&format!("Deleted [{name}].\n"));
                    }
                    ConfigDispatch::Handled(crate::google::local(0, String::new(), stderr))
                }
                Err(e) => {
                    stderr.push_str(&format!(
                        "ERROR: (gcloud.config.configurations.delete) {e}\n"
                    ));
                    ConfigDispatch::Handled(crate::google::local(1, String::new(), stderr))
                }
            }
        }
        _ => ConfigDispatch::Unsupported(format!("command '{cmd_label}'")),
    }
}

/// Interactive/piped yes/no confirmation matching SDK `console_io.PromptContinue(default=True)`.
fn prompt_continue_delete(stderr: &mut String) -> bool {
    use std::io::{BufRead, Write};
    let interactive = sys::isatty(0) && sys::isatty(2);
    if interactive {
        let mut err = std::io::stderr();
        let _ = err.write_all(stderr.as_bytes());
        stderr.clear();
        let _ = err.write_all(b"Do you want to continue (Y/n)?  ");
        let _ = err.flush();
    } else {
        stderr.push_str("Do you want to continue (Y/n)?  ");
    }
    let stdin = std::io::stdin();
    let mut handle = stdin.lock();
    let mut line = String::new();
    let accepted = loop {
        line.clear();
        match handle.read_line(&mut line) {
            Ok(0) => break true, // EOF -> default True
            Ok(_) => {
                let ans = line.trim().to_ascii_lowercase();
                if ans.is_empty() || matches!(ans.as_str(), "y" | "yes") {
                    break true;
                }
                if matches!(ans.as_str(), "n" | "no") {
                    break false;
                }
                if interactive {
                    let mut err = std::io::stderr();
                    let _ = err.write_all(b"Please enter 'y' or 'n':  ");
                    let _ = err.flush();
                } else {
                    stderr.push_str("Please enter 'y' or 'n':  ");
                }
            }
            Err(_) => break true,
        }
    };
    if interactive {
        let mut err = std::io::stderr();
        let _ = err.write_all(b"\n");
        let _ = err.flush();
    } else {
        stderr.push('\n');
    }
    accepted
}

fn parse_property_string_strict(raw: &str) -> Result<(String, String), String> {
    if raw.is_empty() {
        return Err("Invalid value for [property]: Must be in the form: [SECTION/]PROPERTY".into());
    }
    if let Some((sec, prop)) = raw.split_once('/') {
        if prop.is_empty() {
            if !sec.is_empty() {
                return Err(
                    "Invalid value for [property]: You cannot call get on a SECTION/. Did you mean `gcloud config list SECTION`?"
                        .into(),
                );
            }
            return Err(
                "Invalid value for [property]: Must be in the form: [SECTION/]PROPERTY".into(),
            );
        }
        let sec_l = if sec.is_empty() {
            "core".to_string()
        } else {
            sec.to_ascii_lowercase()
        };
        Ok((sec_l, prop.to_ascii_lowercase()))
    } else {
        Ok(("core".to_string(), raw.to_ascii_lowercase()))
    }
}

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
    verb: &str,
    section: String,
    prop: String,
    fmt: Option<&str>,
) -> Result<CliOutput, String> {
    let found_val = cfg
        .props
        .get(&section)
        .and_then(|s| s.get(&prop))
        .filter(|v| !v.is_empty())
        .cloned()
        .or_else(|| builtin_default_property(&section, &prop).map(|s| s.to_string()));

    if found_val.is_none() {
        if let Err(e) = config_write::find_property(&section, &prop) {
            return Ok(gcloud_error(&format!("config.{verb}"), 1, &e.to_string()));
        }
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
            if fmt == Some("json") {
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

    Ok(crate::google::local(0, stdout, stderr))
}

// ---------------------------------------------------------------------------
// 2. In-Process Fast Path: `gcloud config list`
// ---------------------------------------------------------------------------

enum ConfigListFormat {
    Ini,
    Json,
    Yaml,
    Value(Vec<String>),
}

fn parse_config_list_format(fmt: Option<&str>) -> Option<ConfigListFormat> {
    match fmt {
        None => Some(ConfigListFormat::Ini),
        Some("json") => Some(ConfigListFormat::Json),
        Some("yaml") => Some(ConfigListFormat::Yaml),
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

fn yaml_scalar(s: &str, out: &mut String) -> Option<()> {
    let quoted = s.is_empty()
        || matches!(
            s,
            "true"
                | "True"
                | "TRUE"
                | "false"
                | "False"
                | "FALSE"
                | "null"
                | "Null"
                | "NULL"
                | "~"
                | "-"
                | "?"
                | "="
        )
        || s.trim() != s
        || s.parse::<f64>().is_ok()
        || s.starts_with([
            '#', '*', '!', '&', '{', '[', '@', '%', ']', '}', ',', '|', '>', '"', '\'', '`',
        ])
        || s.starts_with("- ")
        || s.starts_with("? ")
        || s.starts_with("---")
        || s.starts_with("...")
        || s.ends_with(':')
        || s.contains(": ")
        || s.contains(" #");
    if quoted {
        out.push('\'');
        out.push_str(&s.replace('\'', "''"));
        out.push('\'');
    } else {
        out.push_str(s);
    }
    Some(())
}

fn run_config_list(
    cfg: &LoadedConfig,
    key: Option<&str>,
    all: bool,
    fmt: ConfigListFormat,
) -> Result<CliOutput, String> {
    // Build filtered display structure: BTreeMap<section, BTreeMap<prop, Option<val>>>
    // `None` value represents an unset property (`prop (unset)`).
    let mut display: BTreeMap<String, BTreeMap<String, Option<String>>> = BTreeMap::new();

    if let Some(arg) = key {
        if let Some(sec_only) = arg.strip_suffix('/') {
            let sec = sec_only.to_ascii_lowercase();
            if sec.is_empty() || sec.contains('/') {
                return Ok(gcloud_error(
                    "config.list",
                    1,
                    &format!("Section \"{sec}\" does not exist."),
                ));
            }
            let spec = config_write::find_section(&sec);
            if spec.is_none() && !cfg.props.contains_key(&sec) {
                return Ok(gcloud_error(
                    "config.list",
                    1,
                    &format!("Section \"{sec}\" does not exist."),
                ));
            }
            let mut m = BTreeMap::new();
            if all {
                if let Some(s) = spec {
                    for prop in s.visible_properties() {
                        m.insert(prop.to_string(), None);
                    }
                }
            }
            if let Some(entries) = cfg.props.get(&sec) {
                for (k, v) in entries {
                    m.insert(k.clone(), Some(v.clone()));
                }
            }
            if !m.is_empty() {
                display.insert(sec, m);
            }
        } else {
            if all {
                return Ok(gcloud_error(
                    "config.list",
                    1,
                    "Commands with the `--all` flag must be in the format `gcloud config list <SECTION>/` without a property specified.",
                ));
            }
            let (sec, prop) = match parse_property_string_strict(arg) {
                Ok(p) => p,
                Err(msg) => return Ok(gcloud_error("config.list", 1, &msg)),
            };
            let val = cfg.props.get(&sec).and_then(|s| s.get(&prop)).cloned();
            if sec == "core" && prop == "project" && val.as_deref() == Some("") {
                let msg = config_write::validate_project("")
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| {
                        "The project property is set to the empty string, which is invalid.".into()
                    });
                return Ok(gcloud_error("config.list", 1, &msg));
            }
            if val.is_none() {
                if let Err(e) = config_write::find_property(&sec, &prop) {
                    return Ok(gcloud_error("config.list", 1, &e.to_string()));
                }
            }
            let mut m = BTreeMap::new();
            m.insert(prop, val);
            display.insert(sec, m);
        }
    } else {
        if all {
            for s in config_write::visible_sections() {
                let mut m = BTreeMap::new();
                for prop in s.visible_properties() {
                    m.insert(prop.to_string(), None);
                }
                if !m.is_empty() {
                    display.insert(s.name.to_string(), m);
                }
            }
        }
        for (sec, entries) in &cfg.props {
            let m = display.entry(sec.clone()).or_default();
            for (k, v) in entries {
                m.insert(k.clone(), Some(v.clone()));
            }
            if m.is_empty() {
                display.remove(sec);
            }
        }
    }

    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut status = 0;

    match fmt {
        ConfigListFormat::Ini => {
            for (sec, entries) in &display {
                stdout.push('[');
                stdout.push_str(sec);
                stdout.push_str("]\n");
                for (k, v_opt) in entries {
                    match v_opt {
                        Some(v) if v.is_empty() => {
                            stdout.push_str(k);
                            stdout.push_str(" =\n");
                        }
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
            // Match SDK 594.0.1 `config/list.py` Epilog: reading core/project validates
            // an explicitly empty value after displaying the configuration.
            if cfg
                .props
                .get("core")
                .and_then(|s| s.get("project"))
                .is_some_and(String::is_empty)
            {
                let msg = config_write::validate_project("")
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| {
                        "The project property is set to the empty string, which is invalid.".into()
                    });
                stderr.push_str(&format!("ERROR: (gcloud.config.list) {msg}\n"));
                status = 1;
            }
        }
        ConfigListFormat::Json => {
            let root = display_map_to_json(&display);
            write_json_pretty(&root, 0, &mut stdout);
            stdout.push('\n');
        }
        ConfigListFormat::Yaml => {
            let root = display_map_to_json(&display);
            if crate::google::render_yaml_with(&root, &mut stdout, yaml_scalar).is_none() {
                return Err("format '--format=yaml' for 'gcloud config list'".into());
            }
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

    Ok(crate::google::local(status, stdout, stderr))
}

fn display_map_to_json(display: &BTreeMap<String, BTreeMap<String, Option<String>>>) -> Json {
    let mut root_entries = Vec::with_capacity(display.len());
    for (sec, entries) in display {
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
    Json::Object(root_entries)
}

fn named_config_to_json(cfg: &config_write::NamedConfig, include_unset: bool) -> Json {
    let mut props_map: BTreeMap<String, BTreeMap<String, Option<String>>> = BTreeMap::new();
    if include_unset {
        for s in config_write::visible_sections() {
            let mut m = BTreeMap::new();
            for prop in s.visible_properties() {
                m.insert(prop.to_string(), None);
            }
            if !m.is_empty() {
                props_map.insert(s.name.to_string(), m);
            }
        }
    }
    for (sec, entries) in &cfg.properties {
        let m = props_map.entry(sec.clone()).or_default();
        for (k, v) in entries {
            m.insert(k.clone(), Some(v.clone()));
        }
    }
    Json::Object(vec![
        ("is_active".into(), Json::Bool(cfg.is_active)),
        ("name".into(), Json::Str(cfg.name.clone())),
        ("properties".into(), display_map_to_json(&props_map)),
    ])
}

fn extract_config_field(cfg: &config_write::NamedConfig, field: &str) -> String {
    match field {
        "name" => cfg.name.clone(),
        "is_active" => if cfg.is_active { "True" } else { "False" }.to_string(),
        _ => {
            if let Some(rest) = field.strip_prefix("properties.") {
                if let Some((sec, prop)) = rest.split_once('.') {
                    return cfg
                        .properties
                        .get(sec)
                        .and_then(|s| s.get(prop))
                        .cloned()
                        .unwrap_or_default();
                }
            }
            String::new()
        }
    }
}

fn format_table(rows: &[Vec<String>]) -> String {
    let Some(first) = rows.first() else {
        return String::new();
    };
    let mut widths = vec![0usize; first.len()];
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            let cw: usize = cell.chars().map(crate::editor::char_width).sum();
            *w = (*w).max(cw);
        }
    }
    let mut out = String::new();
    for row in rows {
        let start = out.len();
        for (i, cell) in row.iter().enumerate() {
            out.push_str(cell);
            if i + 1 < row.len() {
                let cw: usize = cell.chars().map(crate::editor::char_width).sum();
                let pad = widths[i].saturating_sub(cw) + 2;
                out.extend(std::iter::repeat_n(' ', pad));
            }
        }
        let trimmed = out[start..].trim_end_matches(' ').len();
        out.truncate(start + trimmed);
        out.push('\n');
    }
    out
}

fn render_configurations_list(
    cfgs: &[config_write::NamedConfig],
    fmt: Option<&str>,
) -> Result<String, String> {
    match fmt {
        None => {
            let show_universe = cfgs.iter().any(|c| {
                c.properties
                    .get("core")
                    .and_then(|m| m.get("universe_domain"))
                    .is_some_and(|v| !v.is_empty() && v != "googleapis.com")
            });
            let mut rows = Vec::with_capacity(cfgs.len() + 1);
            if show_universe {
                rows.push(vec![
                    "NAME".into(),
                    "IS_ACTIVE".into(),
                    "ACCOUNT".into(),
                    "PROJECT".into(),
                    "UNIVERSE_DOMAIN".into(),
                    "COMPUTE_DEFAULT_ZONE".into(),
                    "COMPUTE_DEFAULT_REGION".into(),
                ]);
            } else {
                rows.push(vec![
                    "NAME".into(),
                    "IS_ACTIVE".into(),
                    "ACCOUNT".into(),
                    "PROJECT".into(),
                    "COMPUTE_DEFAULT_ZONE".into(),
                    "COMPUTE_DEFAULT_REGION".into(),
                ]);
            }
            for c in cfgs {
                let get = |s: &str, p: &str| {
                    c.properties
                        .get(s)
                        .and_then(|m| m.get(p))
                        .cloned()
                        .unwrap_or_default()
                };
                let mut row = vec![
                    c.name.clone(),
                    if c.is_active { "True" } else { "False" }.into(),
                    get("core", "account"),
                    get("core", "project"),
                ];
                if show_universe {
                    row.push(get("core", "universe_domain"));
                }
                row.push(get("compute", "zone"));
                row.push(get("compute", "region"));
                rows.push(row);
            }
            Ok(format_table(&rows))
        }
        Some("json") => {
            let arr = Json::Array(
                cfgs.iter()
                    .map(|c| named_config_to_json(c, false))
                    .collect(),
            );
            let mut out = String::new();
            write_json_pretty(&arr, 0, &mut out);
            out.push('\n');
            Ok(out)
        }
        Some("yaml") => {
            let mut out = String::new();
            for (i, c) in cfgs.iter().enumerate() {
                if i > 0 {
                    out.push_str("---\n");
                }
                let doc = named_config_to_json(c, false);
                if crate::google::render_yaml_with(&doc, &mut out, yaml_scalar).is_none() {
                    return Err(
                        "format '--format=yaml' for 'gcloud config configurations list'".into(),
                    );
                }
            }
            Ok(out)
        }
        Some(s) => {
            if let Some(ConfigListFormat::Value(fields)) = parse_config_list_format(Some(s)) {
                let mut out = String::new();
                for c in cfgs {
                    let vals: Vec<String> =
                        fields.iter().map(|f| extract_config_field(c, f)).collect();
                    out.push_str(&vals.join("\t"));
                    out.push('\n');
                }
                Ok(out)
            } else {
                let safe = sanitize_token(s);
                Err(format!(
                    "format '--format={safe}' for 'gcloud config configurations list'"
                ))
            }
        }
    }
}

fn render_configuration_describe(
    cfg: &config_write::NamedConfig,
    all: bool,
    fmt: Option<&str>,
) -> Result<String, String> {
    let doc = named_config_to_json(cfg, all);
    match fmt {
        None | Some("yaml") => {
            let mut out = String::new();
            if crate::google::render_yaml_with(&doc, &mut out, yaml_scalar).is_none() {
                return Err(
                    "format '--format=yaml' for 'gcloud config configurations describe'".into(),
                );
            }
            Ok(out)
        }
        Some("json") => {
            let mut out = String::new();
            write_json_pretty(&doc, 0, &mut out);
            out.push('\n');
            Ok(out)
        }
        Some(s) => {
            if let Some(ConfigListFormat::Value(fields)) = parse_config_list_format(Some(s)) {
                let vals: Vec<String> = fields
                    .iter()
                    .map(|f| extract_config_field(cfg, f))
                    .collect();
                Ok(format!("{}\n", vals.join("\t")))
            } else {
                let safe = sanitize_token(s);
                Err(format!(
                    "format '--format={safe}' for 'gcloud config configurations describe'"
                ))
            }
        }
    }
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
        /// Optional UTC Unix expiry timestamp (seconds since epoch) from the token response.
        expiry: Option<i64>,
    }

    impl GcloudTokenEntry {
        fn is_fresh(&self, now_epoch: i64) -> bool {
            self.fetched_at.elapsed() < TOKEN_CACHE_TTL
                && self.expiry.is_none_or(|exp| {
                    exp > now_epoch.saturating_add(super::token::EXPIRY_WINDOW_SECS)
                })
        }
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
        Unsupported(String),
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
                TokenResolution::Unsupported(msg) => ok_result(
                    3,
                    String::new(),
                    format!("rush: gcloud: {msg} and requires the original gcloud\n"),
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
            TokenResolution::Unsupported(msg) => {
                return ok_result(
                    3,
                    String::new(),
                    format!("rush: gcloud: {msg} and requires the original gcloud\n"),
                );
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
                if entry.is_fresh(super::token::now_epoch())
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
                                let now = super::token::now_epoch();
                                entries.retain(|_, v| v.is_fresh(now));
                                if entries.len() < 256 {
                                    entries.insert(
                                        key,
                                        GcloudTokenEntry {
                                            token: cached.token.clone(),
                                            fetched_at: Instant::now(),
                                            expiry: cached.expiry,
                                        },
                                    );
                                    if entries.len() < 256 {
                                        entries.insert(
                                            new_key,
                                            GcloudTokenEntry {
                                                token: cached.token.clone(),
                                                fetched_at: Instant::now(),
                                                expiry: cached.expiry,
                                            },
                                        );
                                    }
                                }
                            }
                            return TokenResolution::Token(cached.token, Source::Native);
                        }
                        Err(super::token::TokenError::NoCredentials(_)) => {}
                        Err(super::token::TokenError::UnsupportedCredentialType(msg)) => {
                            if no_external_gcloud {
                                return TokenResolution::Unsupported(msg);
                            }
                        }
                        Err(super::token::TokenError::Store(
                            super::store::StoreError::Sqlite { code: 26, .. },
                        )) if !no_external_gcloud => {}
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
            let now = super::token::now_epoch();
            entries.retain(|_, v| v.is_fresh(now));
            if entries.len() < 256 {
                entries.insert(
                    key,
                    GcloudTokenEntry {
                        token: token.clone(),
                        fetched_at: Instant::now(),
                        expiry: None,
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
                expiry: None,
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
        let strict = [("RUSH_TOOL_STRICT".to_string(), "1".to_string())];
        for invalid in ["../foo", "bad/name", "bad name", ".", "UPPER", "--account"] {
            assert_eq!(
                get(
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
                .unwrap()
                .status,
                1
            );
            assert_eq!(
                get(
                    &get_project,
                    &[("CLOUDSDK_ACTIVE_CONFIG_NAME".into(), invalid.into())]
                )
                .unwrap()
                .status,
                1
            );
        }
        for key in ["project/", "/", "/name", "", "section/prop/extra"] {
            assert_eq!(
                get(&["gcloud", "config", "get-value", key], &[])
                    .unwrap()
                    .status,
                1
            );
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
            assert_eq!(
                get(&["gcloud", "config", "list", key], &[]).unwrap().status,
                1
            );
        }
        for fmt in ["value()", "value(a,b!)", "value(a,,b)", "json(f)"] {
            assert_eq!(
                get(&["gcloud", "config", "list", "--format", fmt], &[])
                    .unwrap()
                    .status,
                3
            );
            assert!(get(&["gcloud", "config", "list", "--format", fmt], &strict).is_none());
        }
        assert_eq!(
            get(
                &get_project,
                &[("CLOUDSDK_CORE_PROJECT".into(), String::new())]
            )
            .unwrap()
            .status,
            3
        );
        assert!(get(
            &get_project,
            &[
                ("CLOUDSDK_CORE_PROJECT".into(), String::new()),
                ("RUSH_TOOL_STRICT".into(), "1".into())
            ]
        )
        .is_none());
        std::fs::write(&active, "[core]\nproject=\n").unwrap();
        assert_eq!(get(&get_project, &[]).unwrap().status, 3);
        assert!(get(&get_project, &strict).is_none());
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

        let strict = [("RUSH_TOOL_STRICT".to_string(), "1".to_string())];

        // Basic bypasses and unsupported exit-3 / strict-None behavior
        assert!(try_run_gcloud(&[], &vars, &[]).is_none());
        assert!(try_run_gcloud(&sv(&["other", "config", "list"]), &vars, &[]).is_none());
        assert!(try_run_gcloud(
            &sv(&["gcloud", "config", "list"]),
            &vars,
            &[("RUSH_EXTERNAL".into(), "1".into())]
        )
        .is_none());
        for unsup in [
            &["gcloud"][..],
            &["gcloud", "unknown"][..],
            &["gcloud", "auth", "login", "--cred-file=cred.json"][..],
            &["gcloud", "container", "clusters", "create"][..],
            &["gcloud", "storage", "cp", "a", "b"][..],
        ] {
            assert_eq!(
                try_run_gcloud(&sv(unsup), &vars, &[]).unwrap().status,
                3,
                "{unsup:?}"
            );
            assert!(
                try_run_gcloud(&sv(unsup), &vars, &strict).is_none(),
                "{unsup:?}"
            );
        }
        // `gcloud auth login` is natively implemented on macOS; without a configured
        // Rustation OAuth client or `--client-id-file` it exits 1 with setup guidance
        // (not exit 3 "unsupported") and performs no browser launch, network call, or write.
        #[cfg(target_os = "macos")]
        {
            let before_entries: Vec<_> = std::fs::read_dir(&cfg_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            let login_out = try_run_gcloud(&sv(&["gcloud", "auth", "login"]), &vars, &[]).unwrap();
            assert_eq!(login_out.status, 1, "expected exit 1 without OAuth client");
            assert!(login_out.stdout.is_empty());
            let login_err = String::from_utf8_lossy(&login_out.stderr);
            assert!(
                login_err.contains("No Rush OAuth client ID is configured")
                    && login_err.contains("--client-id-file"),
                "unexpected auth login stderr:\n{login_err}"
            );
            assert!(!login_err.contains("is not supported natively"));
            let after_entries: Vec<_> = std::fs::read_dir(&cfg_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(after_entries, before_entries);
        }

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
        // Unknown property reports SDK error (exit 1)
        assert_eq!(
            try_run_gcloud(
                &sv(&["gcloud", "config", "get-value", "bogus/prop"]),
                &vars,
                &[]
            )
            .unwrap()
            .status,
            1
        );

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

        // API arg validation fallbacks (exit 3 without original, None under RUSH_TOOL_STRICT=1)
        for api_bad in [
            &["gcloud", "container", "clusters", "list"][..],
            &[
                "gcloud",
                "container",
                "clusters",
                "list",
                "--format=json",
                "--bogus",
            ][..],
            &["gcloud", "container", "node-pools", "list", "--format=json"][..],
            &[
                "gcloud",
                "container",
                "node-pools",
                "list",
                "--cluster",
                "c1",
                "--format=json",
                "--bogus",
            ][..],
            &[
                "gcloud",
                "storage",
                "buckets",
                "list",
                "--format=json",
                "--bogus",
            ][..],
        ] {
            assert_eq!(
                try_run_gcloud(&sv(api_bad), &vars, &[]).unwrap().status,
                3,
                "{api_bad:?}"
            );
            assert!(
                try_run_gcloud(&sv(api_bad), &vars, &strict).is_none(),
                "{api_bad:?}"
            );
        }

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
        // Newly native commands succeed without original gcloud.
        assert_eq!(
            try_run_gcloud(&sv(&["gcloud", "--version"]), &vars, &[])
                .unwrap()
                .status,
            0
        );
        assert_eq!(
            try_run_gcloud(
                &sv(&["gcloud", "config", "list", "--format=yaml"]),
                &vars,
                &[]
            )
            .unwrap()
            .status,
            0
        );
        assert_eq!(
            try_run_gcloud(&sv(&["gcloud", "config", "get-value"]), &vars, &[])
                .unwrap()
                .status,
            2
        );

        // Table-driven matrix for unsupported gcloud CLI forms (exit 3 without original,
        // None under RUSH_TOOL_STRICT=1).
        let fallback_cases: &[&[&str]] = &[
            &["gcloud"],
            &["gcloud", "--help"],
            &[
                "gcloud",
                "compute",
                "instances",
                "list",
                "--format=unsupported",
            ],
            &["gcloud", "config"],
            &["gcloud", "config", "get-value", "a", "b"],
            &["gcloud", "config", "get-value", "--unknown", "core/project"],
            &["gcloud", "config", "list", "--unknown"],
            &["gcloud", "config", "configurations"],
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
            &["gcloud", "auth", "login", "--cred-file=cred.json"],
            &["gcloud", "auth", "print-access-token", "--unknown"],
        ];
        for case in fallback_cases {
            assert_eq!(
                try_run_gcloud(&sv(case), &vars, &[]).unwrap().status,
                3,
                "expected exit 3 for gcloud {case:?}"
            );
            assert!(
                try_run_gcloud(&sv(case), &vars, &strict).is_none(),
                "expected strict fallback None for gcloud {case:?}"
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
