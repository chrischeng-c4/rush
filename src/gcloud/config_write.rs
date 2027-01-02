//! Reading, writing, and managing `gcloud` named configurations and INI
//! property files (`$CLOUDSDK_CONFIG/active_config`,
//! `$CLOUDSDK_CONFIG/configurations/config_<name>`, and `config_sentinel`).
//!
//! Ported in part from Google Cloud SDK 594.0.1 (Apache-2.0, Copyright Google LLC):
//! - `lib/googlecloudsdk/core/configurations/named_configs.py`
//! - `lib/googlecloudsdk/core/configurations/properties_file.py`
//! - `lib/googlecloudsdk/core/properties/parsers.py`
//! - `lib/googlecloudsdk/core/properties/validators.py`
//! - `lib/googlecloudsdk/core/properties/exceptions.py`
//! - `lib/googlecloudsdk/core/properties/sections/*.py`

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const DEFAULT_CONFIG_NAME: &str = "default";
const NO_ACTIVE_CONFIG_NAME: &str = "NONE";
const CONFIG_FILE_PREFIX: &str = "config_";
const MAX_INI_BYTES: u64 = 1024 * 1024;
const MAX_ACTIVE_BYTES: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigError {
    InvalidName(String),
    ReadOnlyConfiguration(String),
    NotFound(String),
    AlreadyExists(String),
    ActiveConfiguration(String),
    ActiveInFile(String),
    InvalidProperty(String),
    InvalidValue(String),
    Io(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::InvalidName(name) => write!(
                f,
                "Invalid name [{name}] for a configuration.  Except for special cases (NONE), configuration names start with a lower case letter and contain only lower case letters a-z, digits 0-9, and hyphens '-'."
            ),
            ConfigError::ReadOnlyConfiguration(name) => {
                write!(f, "Properties in configuration [{name}] cannot be set.")
            }
            ConfigError::NotFound(msg)
            | ConfigError::AlreadyExists(msg)
            | ConfigError::ActiveConfiguration(msg)
            | ConfigError::ActiveInFile(msg)
            | ConfigError::InvalidProperty(msg)
            | ConfigError::InvalidValue(msg)
            | ConfigError::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedConfig {
    pub(crate) name: String,
    pub(crate) is_active: bool,
    pub(crate) properties: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PropertySpec {
    pub(crate) section: &'static str,
    pub(crate) name: &'static str,
    pub(crate) is_bool: bool,
    pub(crate) is_hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SectionSpec {
    pub(crate) name: &'static str,
    pub(crate) is_hidden: bool,
    props: &'static [(&'static str, u8)],
}

impl SectionSpec {
    pub(crate) fn visible_properties(&self) -> impl Iterator<Item = &'static str> {
        self.props
            .iter()
            .filter(|(_, flags)| flags & FLAG_HIDDEN == 0)
            .map(|(name, _)| *name)
    }
}

const FLAG_BOOL: u8 = 1;
const FLAG_HIDDEN: u8 = 2;

type SectionEntry = (&'static str, bool, &'static [(&'static str, u8)]);

/// Complete section/property name catalog extracted from Google Cloud SDK 594.0.1
/// (`lib/googlecloudsdk/core/properties/sections/*.py`, Apache-2.0).
/// Values/defaults (especially OAuth client fields) are intentionally omitted.
const SDK_SECTIONS: &[SectionEntry] = &[
    (
        "access_context_manager",
        true,
        &[("organization", 0), ("policy", 0)],
    ),
    ("accessibility", false, &[("screen_reader", 1)]),
    ("ai", false, &[("region", 0)]),
    ("ai_platform", false, &[("region", 0)]),
    (
        "api_client_overrides",
        true,
        &[
            ("alloydb", 0),
            ("appengine", 0),
            ("backupdr", 0),
            ("baremetalsolution", 0),
            ("cloudidentity", 0),
            ("cloudresourcemanager", 0),
            ("compute", 0),
            ("compute/alpha", 0),
            ("compute/beta", 0),
            ("compute/v1", 0),
            ("container", 0),
            ("run", 0),
            ("securitycenter", 0),
            ("speech", 0),
            ("sql", 0),
            ("storage", 0),
            ("workstations", 0),
        ],
    ),
    (
        "api_endpoint_overrides",
        false,
        &[
            ("accessapproval", 0),
            ("accesscontextmanager", 0),
            ("agentidentity", 0),
            ("agentregistry", 2),
            ("ai", 0),
            ("aiplatform", 0),
            ("alloydb", 2),
            ("anthosevents", 0),
            ("anthospolicycontrollerstatus_pa", 0),
            ("apigateway", 0),
            ("apigee", 0),
            ("apihub", 2),
            ("apikeys", 2),
            ("appengine", 0),
            ("apphub", 0),
            ("appoptimize", 0),
            ("apptopology", 0),
            ("artifactregistry", 0),
            ("assuredworkloads", 0),
            ("auditmanager", 0),
            ("authztoolkit", 2),
            ("backupdr", 2),
            ("baremetalsolution", 0),
            ("batch", 2),
            ("beyondcorp", 2),
            ("biglake", 2),
            ("bigquery", 2),
            ("bigquerymigration", 2),
            ("bigtableadmin", 0),
            ("binaryauthorization", 2),
            ("categorymanager", 2),
            ("certificatemanager", 0),
            ("cloudaicompanion", 2),
            ("cloudasset", 0),
            ("cloudbilling", 0),
            ("cloudbuild", 0),
            ("cloudcommerceconsumerprocurement", 0),
            ("clouddeploy", 0),
            ("clouderrorreporting", 0),
            ("cloudfunctions", 0),
            ("cloudidentity", 0),
            ("cloudkms", 0),
            ("cloudlocationfinder", 0),
            ("cloudnumberregistry", 2),
            ("cloudquotas", 2),
            ("cloudresourcemanager", 0),
            ("cloudresourcesearch", 2),
            ("cloudscheduler", 0),
            ("cloudsecuritycompliance", 0),
            ("cloudshell", 2),
            ("cloudsupport", 0),
            ("cloudtasks", 0),
            ("cloudtrace", 0),
            ("composer", 0),
            ("compute", 0),
            ("config", 0),
            ("configdelivery", 2),
            ("connectgateway", 2),
            ("container", 0),
            ("containeranalysis", 2),
            ("datacatalog", 0),
            ("dataflow", 0),
            ("datafusion", 0),
            ("datalineage", 0),
            ("datamigration", 0),
            ("datapipelines", 0),
            ("dataplex", 0),
            ("datapol", 2),
            ("dataproc", 0),
            ("dataprocgdc", 2),
            ("datastore", 0),
            ("datastream", 0),
            ("deploymentmanager", 0),
            ("designcenter", 2),
            ("developerconnect", 0),
            ("developerknowledge", 2),
            ("devicerun", 0),
            ("discovery", 2),
            ("dns", 0),
            ("domains", 0),
            ("edgecontainer", 0),
            ("edgenetwork", 2),
            ("eventarc", 0),
            ("eventarcpublishing", 0),
            ("externalexposure", 2),
            ("faultinjectiontesting", 0),
            ("faulttesting", 0),
            ("file", 0),
            ("firebase", 2),
            ("firebasedataconnect", 0),
            ("firebaserules", 2),
            ("firestore", 0),
            ("ftp", 0),
            ("geminicloudassist", 2),
            ("gkebackup", 2),
            ("gkehub", 2),
            ("gkemulticloud", 0),
            ("gkeonprem", 2),
            ("gkerecommender", 2),
            ("healthcare", 0),
            ("hypercomputecluster", 0),
            ("iam", 0),
            ("iamconnectors", 0),
            ("iamcredentials", 0),
            ("iap", 0),
            ("identitytoolkit", 2),
            ("ids", 0),
            ("kmsinventory", 0),
            ("krmapihosting", 0),
            ("kubernetespolicy", 2),
            ("language", 0),
            ("logging", 0),
            ("looker", 0),
            ("lustre", 2),
            ("managedidentities", 0),
            ("managedkafka", 2),
            ("manager", 2),
            ("marketplacesolutions", 0),
            ("mediaasset", 0),
            ("memcache", 0),
            ("memorystore", 2),
            ("meridian", 2),
            ("metastore", 0),
            ("ml", 2),
            ("modelarmor", 2),
            ("monitoring", 0),
            ("netapp", 0),
            ("networkconnectivity", 0),
            ("networkmanagement", 0),
            ("networksecurity", 0),
            ("networkservices", 0),
            ("notebooks", 0),
            ("observability", 0),
            ("ondemandscanning", 2),
            ("oracledatabase", 2),
            ("orchestration", 2),
            ("orglifecycle", 2),
            ("orgpolicy", 0),
            ("osconfig", 2),
            ("oslogin", 2),
            ("parametermanager", 2),
            ("policyanalyzer", 0),
            ("policysimulator", 2),
            ("policytroubleshooter", 2),
            ("privateca", 0),
            ("privilegedaccessmanager", 0),
            ("publicca", 0),
            ("pubsub", 0),
            ("pubsublite", 2),
            ("ratelimiting", 2),
            ("recaptchaenterprise", 0),
            ("recommender", 0),
            ("redis", 0),
            ("remotebuildexecution", 2),
            ("replicapoolupdater", 2),
            ("run", 0),
            ("runtimeconfig", 0),
            ("saasservicemgmt", 0),
            ("sasportal", 2),
            ("sddc", 0),
            ("seclm", 2),
            ("secretmanager", 0),
            ("securesourcemanager", 2),
            ("securitycenter", 0),
            ("securitycentermanagement", 2),
            ("securityposture", 2),
            ("servicedirectory", 0),
            ("servicehealth", 0),
            ("servicemanagement", 0),
            ("serviceregistry", 2),
            ("serviceusage", 2),
            ("softwaredeliverytrust", 2),
            ("source", 2),
            ("sourcerepo", 0),
            ("spanner", 0),
            ("speech", 0),
            ("sql", 0),
            ("storage", 0),
            ("storage_grpc", 2),
            ("storagebatchoperations", 2),
            ("storageinsights", 2),
            ("stream", 2),
            ("testing", 0),
            ("toolresults", 2),
            ("tpu", 2),
            ("transcoder", 2),
            ("transfer", 0),
            ("transferappliance", 0),
            ("useronboarding", 0),
            ("vectorsearch", 0),
            ("vision", 0),
            ("vmmigration", 0),
            ("vmwareengine", 0),
            ("vpcaccess", 2),
            ("workflowexecutions", 0),
            ("workflows", 0),
            ("workloadcertificate", 2),
            ("workloadidentity", 2),
            ("workloadmanager", 2),
            ("workspacekeyaccess", 2),
            ("workstations", 0),
        ],
    ),
    (
        "app",
        false,
        &[
            ("cloud_build_timeout", 0),
            ("container_builder_image", 2),
            ("num_file_upload_threads", 2),
            ("promote_by_default", 1),
            ("runtime_builders_root", 2),
            ("runtime_root", 2),
            ("stop_previous_version", 1),
            ("trigger_build_server_side", 3),
            ("use_appengine_api", 3),
            ("use_flex_with_buildpacks", 3),
            ("use_runtime_builders", 0),
        ],
    ),
    (
        "artifacts",
        false,
        &[
            ("allow_unrecognized_registry", 3),
            ("domain", 2),
            ("gcr_host", 2),
            ("location", 0),
            ("max_notes_per_batch_request", 2),
            ("registry_endpoint_prefix", 2),
            ("repository", 0),
        ],
    ),
    (
        "auth",
        false,
        &[
            ("access_token_file", 0),
            ("auth_host", 2),
            ("authority_selector", 2),
            ("authorization_token_file", 2),
            ("client_id", 2),
            ("client_secret", 2),
            ("credential_file_override", 2),
            ("disable_code_verifier", 3),
            ("disable_credentials", 1),
            ("disable_ssl_validation", 3),
            ("enable_sts_revoke_workforce_token", 3),
            ("git_helper_use_adc", 3),
            ("impersonate_service_account", 0),
            ("login_config_file", 0),
            ("mtls_token_host", 2),
            ("service_account_disable_id_token_refresh", 1),
            ("service_account_use_self_signed_jwt", 1),
            ("token_host", 0),
            ("token_introspection_endpoint", 2),
        ],
    ),
    ("batch", false, &[("location", 0)]),
    ("billing", false, &[("quota_project", 0)]),
    ("binauthz", true, &[("location", 0)]),
    (
        "builds",
        false,
        &[
            ("check_tag", 3),
            ("kaniko_cache_ttl", 0),
            ("kaniko_image", 2),
            ("region", 0),
            ("timeout", 0),
            ("use_kaniko", 1),
        ],
    ),
    (
        "code",
        true,
        &[
            ("minikube_event_timeout", 2),
            ("minikube_path_override", 2),
            ("skaffold_path_override", 2),
        ],
    ),
    ("colab", false, &[("region", 0)]),
    (
        "component_manager",
        false,
        &[
            ("additional_repositories", 0),
            ("disable_update_check", 1),
            ("disable_warning", 3),
            ("fixed_sdk_version", 2),
            ("original_snapshot_url", 2),
            ("snapshot_url", 2),
        ],
    ),
    ("composer", false, &[("location", 0)]),
    (
        "compute",
        false,
        &[
            ("allow_partial_error", 3),
            ("disable_batch_request", 3),
            ("force_batch_request", 3),
            ("gce_metadata_check_timeout_sec", 2),
            ("gce_metadata_read_timeout_sec", 2),
            ("iap_tunnel_use_new_websocket", 3),
            ("image_family_scope", 0),
            ("region", 0),
            ("use_new_list_usable_subnets_api", 1),
            ("zone", 0),
        ],
    ),
    ("config_delivery", true, &[("location", 0)]),
    (
        "container",
        false,
        &[
            ("build_check_tag", 3),
            ("build_timeout", 0),
            ("cluster", 0),
            ("use_application_default_credentials", 1),
            ("use_client_certificate", 1),
        ],
    ),
    ("container_attached", false, &[("location", 0)]),
    ("container_aws", false, &[("location", 0)]),
    ("container_azure", false, &[("location", 0)]),
    ("container_bare_metal", false, &[("location", 0)]),
    ("container_vmware", false, &[("location", 0)]),
    (
        "context_aware",
        false,
        &[
            ("always_use_mtls_endpoint", 3),
            ("auto_discovery_file_path", 2),
            ("certificate_config_file_path", 2),
            ("use_client_certificate", 1),
            ("use_ecp_http_proxy", 3),
            ("use_mtls_for_grpc", 3),
        ],
    ),
    (
        "core",
        false,
        &[
            ("account", 0),
            ("api_key", 2),
            ("assert", 2),
            ("check_gce_metadata", 3),
            ("color_theme", 2),
            ("command_impl", 2),
            ("console_log_format", 0),
            ("credentialed_hosted_repo_domains", 2),
            ("custom_ca_certs_file", 0),
            ("default_format", 0),
            ("default_regional_backend_service", 1),
            ("disable_collection_path_deprecation_warning", 3),
            ("disable_color", 1),
            ("disable_command_lazy_loading", 3),
            ("disable_file_logging", 1),
            ("disable_prompts", 1),
            ("disable_usage_reporting", 1),
            ("display_hints", 3),
            ("enable_gri", 3),
            ("format", 0),
            ("http_timeout", 2),
            ("interactive_ux_style", 2),
            ("lint", 2),
            ("log_http", 1),
            ("log_http_redact_token", 3),
            ("log_http_show_request_body", 3),
            ("log_http_streaming_body", 3),
            ("max_log_days", 0),
            ("parse_error_details", 0),
            ("pass_credentials_to_gsutil", 1),
            ("print_completion_tracebacks", 3),
            ("print_handled_tracebacks", 3),
            ("print_unhandled_tracebacks", 3),
            ("project", 0),
            ("project_number", 2),
            ("request_reason", 2),
            ("resource_completion_style", 2),
            ("should_prompt_to_enable_api", 3),
            ("show_structured_logs", 0),
            ("trace_token", 0),
            ("universe_domain", 0),
            ("use_legacy_flattened_format", 3),
            ("user_output_enabled", 1),
            ("verbosity", 0),
        ],
    ),
    (
        "dataflow",
        false,
        &[
            ("disable_public_ips", 1),
            ("enable_streaming_engine", 1),
            ("print_only", 1),
        ],
    ),
    ("datafusion", false, &[("location", 0)]),
    (
        "datapipelines",
        false,
        &[("disable_public_ips", 1), ("enable_streaming_engine", 1)],
    ),
    (
        "dataplex",
        false,
        &[("asset", 0), ("lake", 0), ("location", 0), ("zone", 0)],
    ),
    ("dataproc", false, &[("location", 0), ("region", 0)]),
    ("declarative", true, &[("client_type", 0), ("format", 0)]),
    ("deploy", false, &[("delivery_pipeline", 0), ("region", 0)]),
    ("deployment_manager", false, &[("glob_imports", 1)]),
    ("devshell", false, &[("image", 2), ("metadata_image", 2)]),
    ("diagnostics", true, &[("hidden_property_allowlist", 0)]),
    ("edge_container", true, &[("location", 0)]),
    (
        "emulator",
        true,
        &[
            ("bigtable_host_port", 0),
            ("datastore_data_dir", 0),
            ("datastore_host_port", 0),
            ("pubsub_data_dir", 0),
            ("pubsub_host_port", 0),
        ],
    ),
    ("eventarc", false, &[("location", 0)]),
    ("experimental", true, &[]),
    (
        "filestore",
        false,
        &[("location", 0), ("region", 0), ("zone", 0)],
    ),
    ("functions", false, &[("gen2", 1), ("region", 0), ("v2", 3)]),
    ("gcloudignore", false, &[("enabled", 1)]),
    (
        "gkebackup",
        false,
        &[
            ("backup", 0),
            ("backup_plan", 0),
            ("location", 0),
            ("restore", 0),
            ("restore_plan", 0),
        ],
    ),
    ("gkehub", true, &[("location", 0)]),
    (
        "grpc",
        true,
        &[
            ("enable_http2_bdp_probe", 3),
            ("http2_lookahead_bytes", 2),
            ("max_metadata_size", 2),
        ],
    ),
    ("healthcare", false, &[("dataset", 0), ("location", 0)]),
    ("infra-manager", true, &[("location", 0)]),
    (
        "interactive",
        false,
        &[
            ("bottom_bindings_line", 1),
            ("bottom_status_line", 1),
            ("completion_menu_lines", 0),
            ("context", 0),
            ("debug", 3),
            ("fixed_prompt_position", 0),
            ("help_lines", 0),
            ("hidden", 1),
            ("justify_bottom_lines", 1),
            ("manpage_generator", 0),
            ("multi_column_completion_menu", 1),
            ("obfuscate", 3),
            ("prompt", 0),
            ("show_help", 1),
            ("suggest", 1),
        ],
    ),
    (
        "kuberun",
        false,
        &[
            ("cluster", 2),
            ("cluster_location", 2),
            ("context", 2),
            ("enable_experimental_commands", 3),
            ("environment", 2),
            ("kubeconfig", 2),
            ("use_kubeconfig", 3),
        ],
    ),
    ("looker", false, &[("region", 0)]),
    ("lustre", false, &[("location", 0)]),
    ("media_asset", false, &[("location", 0)]),
    ("memcache", false, &[("region", 0)]),
    ("metastore", false, &[("location", 0), ("tier", 0)]),
    (
        "metrics",
        true,
        &[
            ("agent_name", 2),
            ("command_name", 0),
            ("environment", 2),
            ("environment_version", 2),
            ("request_attribution", 2),
        ],
    ),
    (
        "ml_engine",
        false,
        &[
            ("local_python", 0),
            ("location", 0),
            ("polling_interval", 0),
        ],
    ),
    ("mps", false, &[("product", 0)]),
    ("netapp", false, &[("location", 0)]),
    ("notebooks", false, &[("location", 0)]),
    ("privateca", false, &[("location", 0)]),
    (
        "proxy",
        false,
        &[
            ("address", 0),
            ("password", 0),
            ("port", 0),
            ("rdns", 0),
            ("type", 0),
            ("username", 0),
        ],
    ),
    ("pubsub", false, &[("legacy_output", 3)]),
    ("recaptcha", false, &[]),
    ("redis", false, &[("region", 0)]),
    (
        "regional",
        false,
        &[("endpoint_compatibility", 2), ("endpoint_mode", 0)],
    ),
    ("resource_policy", true, &[("org_restriction_header", 0)]),
    (
        "run",
        false,
        &[
            ("cluster", 0),
            ("cluster_location", 0),
            ("namespace", 2),
            ("platform", 0),
            ("region", 0),
        ],
    ),
    ("scc", false, &[("organization", 0), ("parent", 0)]),
    (
        "secrets",
        false,
        &[("locations", 0), ("replication-policy", 0)],
    ),
    ("servicehealth", false, &[("location", 0)]),
    ("softwaredeliverytrust", true, &[("location", 0)]),
    ("spanner", false, &[("instance", 0)]),
    (
        "ssh",
        false,
        &[("putty_force_connect", 1), ("verify_internal_ip", 1)],
    ),
    (
        "storage",
        false,
        &[
            ("additional_headers", 0),
            ("attempt_grpc_direct_path", 3),
            ("base_retry_delay", 0),
            ("bidi_streaming_finalize_writes", 3),
            ("bidi_streaming_flush_size", 2),
            ("check_hashes", 0),
            ("check_mv_early_deletion_fee", 1),
            ("convert_incompatible_windows_path_characters", 1),
            ("copy_chunk_size", 0),
            ("delete_source_objects_in_compose", 3),
            ("download_chunk_size", 0),
            ("enable_server_side_hash_validation", 1),
            ("enable_task_graph_debugging", 3),
            ("enable_zonal_buckets_bidi_streaming", 3),
            ("exponential_sleep_multiplier", 0),
            ("gs_xml_access_key_id", 2),
            ("gs_xml_endpoint_url", 2),
            ("gs_xml_secret_access_key", 2),
            ("json_api_version", 2),
            ("key_store_path", 0),
            ("max_retries", 0),
            ("max_retry_delay", 0),
            ("multipart_chunksize", 0),
            ("multipart_threshold", 0),
            ("multiprocessing_default_method", 2),
            ("parallel_composite_upload_compatibility_check", 1),
            ("parallel_composite_upload_component_prefix", 0),
            ("parallel_composite_upload_component_size", 0),
            ("parallel_composite_upload_enabled", 1),
            ("parallel_composite_upload_threshold", 0),
            ("preallocate_disk_space", 3),
            ("preferred_api", 2),
            ("process_count", 0),
            ("resumable_threshold", 0),
            ("rsync_files_directory", 0),
            ("rsync_list_chunk_size", 0),
            ("run_by_gsutil_shim", 3),
            ("s3_endpoint_url", 0),
            ("sliced_object_download_component_size", 0),
            ("sliced_object_download_max_components", 0),
            ("sliced_object_download_threshold", 0),
            ("suggest_transfer", 1),
            ("symlink_placeholder_directory", 2),
            ("task_graph_debugging_snapshot_duration", 2),
            ("thread_count", 0),
            ("tracker_files_directory", 0),
            ("upload_chunk_size", 0),
            ("use_gcloud_crc32c", 1),
            ("use_grpc_if_available", 3),
            ("use_gsutil", 1),
            (
                "use_gsutil_rsync_delete_unmatched_destination_objects_behavior",
                1,
            ),
            ("use_magicfile", 1),
            ("use_move_object_api", 3),
            ("use_mrd_bidi_downloads", 3),
            ("use_nic_isolation", 1),
            ("use_rsync_unmatched_gstmp_handling", 3),
            ("use_threading_local", 1),
            ("use_url_based_rsync_sorting", 3),
        ],
    ),
    ("survey", false, &[("disable_prompts", 1)]),
    (
        "test",
        false,
        &[("matrix_status_interval", 2), ("results_base_url", 2)],
    ),
    ("transcoder", true, &[("location", 0)]),
    ("transfer", true, &[("no_async_polling_interval_ms", 2)]),
    ("transport", true, &[]),
    ("vector_search", false, &[("location", 0)]),
    ("vmware", false, &[("node-type", 2), ("region", 0)]),
    ("web3", true, &[("location", 0)]),
    ("workflows", true, &[("location", 0)]),
    (
        "workstations",
        false,
        &[("cluster", 0), ("config", 0), ("region", 0)],
    ),
];

pub(crate) fn visible_sections() -> impl Iterator<Item = SectionSpec> {
    SDK_SECTIONS
        .iter()
        .filter(|(_, hidden, _)| !*hidden)
        .map(|&(name, is_hidden, props)| SectionSpec {
            name,
            is_hidden,
            props,
        })
}

pub(crate) fn find_section(section: &str) -> Option<SectionSpec> {
    let key = if section == "inframanager" {
        "infra-manager"
    } else {
        section
    };
    SDK_SECTIONS
        .binary_search_by_key(&key, |&(name, _, _)| name)
        .ok()
        .map(|idx| {
            let &(name, is_hidden, props) = &SDK_SECTIONS[idx];
            SectionSpec {
                name,
                is_hidden,
                props,
            }
        })
}

pub(crate) fn find_property(section: &str, property: &str) -> Result<PropertySpec, ConfigError> {
    let sec = find_section(section).ok_or_else(|| {
        ConfigError::InvalidProperty(format!("Section \"{section}\" does not exist."))
    })?;
    let idx = sec
        .props
        .binary_search_by_key(&property, |&(name, _)| name)
        .map_err(|_| {
            ConfigError::InvalidProperty(format!(
                "Section [{}] has no property [{property}].",
                sec.name
            ))
        })?;
    let &(name, flags) = &sec.props[idx];
    Ok(PropertySpec {
        section: sec.name,
        name,
        is_bool: flags & FLAG_BOOL != 0,
        is_hidden: sec.is_hidden || (flags & FLAG_HIDDEN != 0),
    })
}

const SET_PROJECT_HELP: &str = "\nTo set your project, run:\n\n  $ gcloud config set project PROJECT_ID\n\nor to unset it, run:\n\n  $ gcloud config unset project";

fn invalid_prop(section: &str, name: &str, detail: String) -> ConfigError {
    ConfigError::InvalidValue(format!(
        "Invalid value for property [{section}/{name}]: {detail}"
    ))
}

fn validate_boolean(section: &str, name: &str, value: &str) -> Result<(), ConfigError> {
    const ACCEPTED: &[&str] = &[
        "true", "1", "on", "yes", "y", "false", "0", "off", "no", "n", "", "none",
    ];
    let lower = value.to_ascii_lowercase();
    if ACCEPTED.contains(&lower.as_str()) {
        return Ok(());
    }
    Err(invalid_prop(
        section,
        name,
        format!(
            "The [{name}] value [{value}] is not valid. Possible values: [true, 1, on, yes, y, false, 0, off, no, n, '', none]. (See http://yaml.org/type/bool.html)"
        ),
    ))
}

fn validate_choice(
    section: &str,
    name: &str,
    value: &str,
    choices: &[&str],
) -> Result<(), ConfigError> {
    if choices.contains(&value) {
        return Ok(());
    }
    let formatted: Vec<String> = choices.iter().map(|c| format!("'{c}'")).collect();
    Err(invalid_prop(
        section,
        name,
        format!("[{value}] is not one of [{}].", formatted.join(", ")),
    ))
}

fn is_lower_id_label(s: &str, require_alpha_start: bool) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 63 {
        return false;
    }
    let first_ok = if require_alpha_start {
        b[0].is_ascii_lowercase()
    } else {
        b[0].is_ascii_lowercase() || b[0].is_ascii_digit()
    };
    if !first_ok {
        return false;
    }
    if b.len() == 1 {
        return true;
    }
    let last_ok = b[b.len() - 1].is_ascii_lowercase() || b[b.len() - 1].is_ascii_digit();
    last_ok
        && b[1..b.len() - 1]
            .iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub(crate) fn is_valid_project_id(value: &str) -> bool {
    let id_part = match value.split_once(':') {
        None => value,
        Some((domain, rest)) => {
            if domain.is_empty() || rest.contains(':') {
                return false;
            }
            let labels: Vec<&str> = domain.split('.').collect();
            let Some((last, prefix)) = labels.split_last() else {
                return false;
            };
            if !is_lower_id_label(last, true) {
                return false;
            }
            if !prefix.iter().all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && l.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            }) {
                return false;
            }
            rest
        }
    };
    // Match SDK 594.0.1 `_VALID_PROJECT_REGEX` actual runtime behavior:
    // pure-numeric IDs (e.g. `123456789101`) are accepted even though the
    // upstream comment says otherwise.
    is_lower_id_label(id_part, false)
}

fn looks_like_project_name(value: &str) -> bool {
    value.starts_with(|c: char| matches!(c, '-' | '0'..='9' | 'A'..='Z'))
        || value.contains([' ', '!', '"', '\''])
}

pub(crate) fn validate_project(value: &str) -> Result<(), ConfigError> {
    if value.is_empty() {
        return Err(invalid_prop(
            "core",
            "project",
            format!("The project property is set to the empty string, which is invalid.{SET_PROJECT_HELP}"),
        ));
    }
    if is_valid_project_id(value) {
        return Ok(());
    }
    let detail = if looks_like_project_name(value) {
        format!(
            "The project property must be set to a valid project ID, not the project name [{value}]{SET_PROJECT_HELP}"
        )
    } else {
        format!(
            "The project property must be set to a valid project ID, [{value}] is not a valid project ID.{SET_PROJECT_HELP}"
        )
    };
    Err(invalid_prop("core", "project", detail))
}

fn is_valid_host(host: &str) -> bool {
    if host.len() < 2 {
        return false;
    }
    let b = host.as_bytes();
    // IPv4: \d{1,3}(?:\.\d{1,3}){3}
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    // IPv6: \[?[A-F0-9]*:[A-F0-9:]+\]?
    let inner = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Some((left, right)) = inner.split_once(':') {
        if left.bytes().all(|c| c.is_ascii_hexdigit())
            && !right.is_empty()
            && right.bytes().all(|c| c.is_ascii_hexdigit() || c == b':')
        {
            return true;
        }
    }
    // Domain name / localhost: [A-Z0-9][A-Z0-9-.]+ (case-insensitive)
    b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
}

fn split_host_port(authority: &str) -> Option<(&str, Option<&str>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        let host = &authority[..addr.len() + 2];
        if after.is_empty() {
            return Some((host, None));
        }
        let port = after.strip_prefix(':')?;
        return (!port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()))
            .then_some((host, Some(port)));
    }
    if let Some((host, port)) = authority.rsplit_once(':') {
        if !host.contains(':') && !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()) {
            return Some((host, Some(port)));
        }
    }
    Some((authority, None))
}

fn is_valid_http_endpoint(value: &str) -> bool {
    let rest = if value.len() >= 8 && value[..8].eq_ignore_ascii_case("https://") {
        &value[8..]
    } else if value.len() >= 7 && value[..7].eq_ignore_ascii_case("http://") {
        &value[7..]
    } else {
        return false;
    };
    let Some(sep) = rest.find(['/', '?']) else {
        return false;
    };
    let (authority, tail) = rest.split_at(sep);
    let Some((host, _port)) = split_host_port(authority) else {
        return false;
    };
    if !is_valid_host(host) {
        return false;
    }
    tail == "/"
        || (tail.len() >= 2
            && tail.ends_with('/')
            && !tail.bytes().any(|c| c.is_ascii_whitespace()))
}

fn is_valid_storage_grpc_endpoint(value: &str) -> bool {
    if is_valid_http_endpoint(value) {
        return true;
    }
    // dns:/// or google-c2p:///
    let grpc_rest = if value.len() >= 7 && value[..7].eq_ignore_ascii_case("dns:///") {
        Some(&value[7..])
    } else if value.len() >= 14 && value[..14].eq_ignore_ascii_case("google-c2p:///") {
        Some(&value[14..])
    } else {
        None
    };
    if let Some(rest) = grpc_rest {
        let (authority, tail) = match rest.find(['/', '?']) {
            Some(sep) => rest.split_at(sep),
            None => (rest, ""),
        };
        let Some((host, _)) = split_host_port(authority) else {
            return false;
        };
        return is_valid_host(host)
            && (tail.is_empty()
                || tail == "/"
                || (tail.len() >= 2
                    && tail.ends_with('/')
                    && !tail.bytes().any(|c| c.is_ascii_whitespace())));
    }
    // Pure gRPC: hostname:port
    if let Some((host, Some(_port))) = split_host_port(value) {
        return is_valid_host(host);
    }
    false
}

fn validate_endpoint_override(section: &str, name: &str, value: &str) -> Result<(), ConfigError> {
    if is_valid_http_endpoint(value) {
        return Ok(());
    }
    Err(invalid_prop(
        section,
        name,
        format!(
            "The endpoint_overrides property must be an absolute URI beginning with http:// or https:// and ending with a trailing '/'. [{value}] is not a valid endpoint override."
        ),
    ))
}

fn validate_storage_grpc_endpoint(
    section: &str,
    name: &str,
    value: &str,
) -> Result<(), ConfigError> {
    if is_valid_storage_grpc_endpoint(value) {
        return Ok(());
    }
    Err(invalid_prop(
        section,
        name,
        format!(
            "The endpoint_overrides property must be an absolute URI (http:// or https:// ending with '/'), a gRPC Target (dns:///, google-c2p:///), or a valid hostname:port. [{value}] is not a valid endpoint override."
        ),
    ))
}

fn validate_digits_only(
    section: &str,
    name: &str,
    value: &str,
    detail: &str,
) -> Result<(), ConfigError> {
    if !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit()) {
        return Ok(());
    }
    Err(invalid_prop(section, name, detail.to_string()))
}

fn validate_integer(
    section: &str,
    name: &str,
    value: &str,
    positive: bool,
) -> Result<(), ConfigError> {
    let Ok(n) = value.trim().parse::<i64>() else {
        return Err(invalid_prop(
            section,
            name,
            format!("The value [{value}] is not valid. Only integer values are allowed."),
        ));
    };
    if positive && n <= 0 {
        return Err(invalid_prop(
            section,
            name,
            format!("The value [{value}] is not valid. Only positive integer values are allowed."),
        ));
    }
    if !positive && n < 0 {
        return Err(invalid_prop(
            section,
            name,
            format!(
                "The value [{value}] is not valid. Only integer values greater than or equal to 0 are allowed."
            ),
        ));
    }
    Ok(())
}

fn parse_duration_seconds(raw: &str) -> Result<f64, String> {
    if let Ok(secs) = raw.trim().parse::<i64>() {
        return Ok(secs as f64);
    }
    let upper = raw.to_ascii_uppercase();
    let (sign, mut s) = if let Some(rest) = upper.strip_prefix('-') {
        (-1.0f64, rest)
    } else if let Some(rest) = upper.strip_prefix('+') {
        (1.0f64, rest)
    } else {
        (1.0f64, upper.as_str())
    };
    let mut t_separator = false;
    let mut t_implied = false;
    if let Some(rest) = s.strip_prefix('P') {
        s = rest;
    } else {
        t_implied = true;
    }
    if s.is_empty() {
        return Err(format!("Invalid duration syntax [{raw}]."));
    }
    let mut total = 0.0f64;
    let mut amount = String::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_ascii_digit() {
            amount.push(c);
            i += 1;
        } else if c == '.' || c == ',' {
            amount.push('.');
            i += 1;
        } else if c == 'T' {
            if t_separator {
                return Err("A duration may contain at most one 'T' separator.".into());
            }
            t_separator = true;
            t_implied = true;
            i += 1;
        } else if amount.is_empty() {
            return Err(format!(
                "Duration unit '{}' must be preceded by a number.",
                &raw[i.min(raw.len())..]
            ));
        } else {
            let number: f64 = amount
                .parse()
                .map_err(|_| format!("Invalid duration number [{amount}]."))?;
            amount.clear();
            let val = sign * number;
            if matches!(c, 'M' | 'U' | 'N') && i + 2 == bytes.len() && bytes[i + 1] == b'S' {
                let div = match c {
                    'M' => 1_000.0,
                    'U' => 1_000_000.0,
                    _ => 1_000_000_000.0,
                };
                total += val / div;
                break;
            }
            match c {
                'Y' => total += val * 365.0 * 86400.0,
                'W' => total += val * 7.0 * 86400.0,
                'D' => total += val * 86400.0,
                'M' if !t_implied => {
                    t_implied = true;
                    total += val * 30.0 * 86400.0;
                }
                'H' => {
                    t_implied = true;
                    total += val * 3600.0;
                }
                'M' => {
                    t_implied = true;
                    total += val * 60.0;
                }
                'S' => {
                    t_implied = true;
                    total += val;
                }
                _ => return Err(format!("Unknown character '{c}' in duration.")),
            }
            i += 1;
        }
    }
    if !amount.is_empty() && upper.trim_start_matches(['+', '-']) != "P0" {
        return Err("Duration must end with time part character.".into());
    }
    Ok(total)
}

fn validate_build_timeout(section: &str, name: &str, value: &str) -> Result<(), ConfigError> {
    let secs = parse_duration_seconds(value).map_err(|e| invalid_prop(section, name, e))?;
    if secs <= 0.0 {
        return Err(invalid_prop(
            section,
            name,
            "Timeout must be a positive time duration.".into(),
        ));
    }
    Ok(())
}

fn validate_human_readable_bytes(
    section: &str,
    name: &str,
    value: &str,
) -> Result<(), ConfigError> {
    let split = value
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(value.len());
    if split == 0 {
        return Err(invalid_prop(
            section,
            name,
            format!(
                "[{value}] must the form INTEGER[UNIT][B] where units may be one of [kB,kiB,MB,MiB,GB,GiB,TB,TiB,PB,PiB]."
            ),
        ));
    }
    let suffix = &value[split..];
    if suffix.is_empty() {
        return Ok(());
    }
    if !suffix
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || matches!(b, b'-' | b'/'))
    {
        return Err(invalid_prop(
            section,
            name,
            format!(
                "[{value}] must the form INTEGER[UNIT][B] where units may be one of [kB,kiB,MB,MiB,GB,GiB,TB,TiB,PB,PiB]."
            ),
        ));
    }
    let prefix = suffix.strip_suffix(['B', 'b']).unwrap_or(suffix);
    if prefix.is_empty() {
        return Ok(());
    }
    let mut chars = prefix.chars();
    let first = chars.next().unwrap().to_ascii_uppercase();
    let mut unit = String::with_capacity(2);
    unit.push(if first == 'K' { 'k' } else { first });
    let rest: String = chars.collect();
    let tail = if let Some(after_i) = rest.strip_prefix(['i', 'I']) {
        unit.push('i');
        after_i
    } else {
        rest.as_str()
    };
    if !tail.is_empty() {
        return Err(invalid_prop(
            section,
            name,
            format!("Invalid type [{tail}] in [{suffix}], expected [B] or nothing."),
        ));
    }
    if !matches!(
        unit.as_str(),
        "k" | "M" | "G" | "T" | "P" | "ki" | "Mi" | "Gi" | "Ti" | "Pi"
    ) {
        return Err(invalid_prop(
            section,
            name,
            format!(
                "Invalid suffix [{unit}] in [{suffix}], expected one of [k,ki,M,Mi,G,Gi,T,Ti,P,Pi]."
            ),
        ));
    }
    Ok(())
}

fn validate_existing_absolute_filepath(
    section: &str,
    name: &str,
    value: &str,
) -> Result<(), ConfigError> {
    let path = Path::new(value);
    if !path.is_file() {
        return Err(invalid_prop(
            section,
            name,
            "The provided path must exist.".into(),
        ));
    }
    if !path.is_absolute() {
        return Err(invalid_prop(
            section,
            name,
            "The provided path must be absolute.".into(),
        ));
    }
    Ok(())
}

fn validate_user_agent_header(section: &str, name: &str, value: &str) -> Result<(), ConfigError> {
    if value.trim().is_empty() {
        return Err(invalid_prop(
            section,
            name,
            "Value cannot be empty or whitespace only.".into(),
        ));
    }
    if value.contains(['\r', '\n', '\0']) {
        return Err(invalid_prop(
            section,
            name,
            "Value cannot contain newline or control characters.".into(),
        ));
    }
    if !value.is_ascii() {
        return Err(invalid_prop(
            section,
            name,
            "Value must contain only ASCII characters.".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_property_value(
    section: &str,
    property: &str,
    value: &str,
) -> Result<PropertySpec, ConfigError> {
    let spec = find_property(section, property)?;
    if value.contains(['\r', '\n', '\0']) {
        return Err(invalid_prop(
            spec.section,
            spec.name,
            "Value cannot contain newline or NUL characters.".into(),
        ));
    }
    if spec.is_bool {
        validate_boolean(spec.section, spec.name, value)?;
        return Ok(spec);
    }
    match (spec.section, spec.name) {
        ("core", "project") => validate_project(value)?,
        ("api_endpoint_overrides", "storage_grpc") => {
            validate_storage_grpc_endpoint(spec.section, spec.name, value)?
        }
        ("api_endpoint_overrides", _) => {
            validate_endpoint_override(spec.section, spec.name, value)?
        }
        ("access_context_manager", "policy") => validate_digits_only(
            spec.section,
            spec.name,
            value,
            "The access_context_manager.policy property must be set to the policy number, not a string.",
        )?,
        ("access_context_manager", "organization") => validate_digits_only(
            spec.section,
            spec.name,
            value,
            "The access_context_manager.organization property must be set to the organization ID number, not a string.",
        )?,
        ("core", "max_log_days") | ("grpc", "http2_lookahead_bytes") => {
            validate_integer(spec.section, spec.name, value, false)?
        }
        ("grpc", "max_metadata_size") | ("storage", "task_graph_debugging_snapshot_duration") => {
            validate_integer(spec.section, spec.name, value, true)?
        }
        ("app", "cloud_build_timeout")
        | ("builds", "timeout")
        | ("container", "build_timeout") => validate_build_timeout(spec.section, spec.name, value)?,
        (
            "storage",
            "copy_chunk_size"
            | "download_chunk_size"
            | "upload_chunk_size"
            | "multipart_chunksize"
            | "multipart_threshold"
            | "resumable_threshold"
            | "sliced_object_download_component_size"
            | "sliced_object_download_threshold"
            | "parallel_composite_upload_component_size"
            | "parallel_composite_upload_threshold"
            | "bidi_streaming_flush_size",
        ) => validate_human_readable_bytes(spec.section, spec.name, value)?,
        ("context_aware", "auto_discovery_file_path" | "certificate_config_file_path")
        | ("core", "custom_ca_certs_file") => {
            validate_existing_absolute_filepath(spec.section, spec.name, value)?
        }
        ("metrics", "environment" | "request_attribution") => {
            validate_user_agent_header(spec.section, spec.name, value)?
        }
        // All 20 SDK 594.0.1 `choices=` properties.
        ("core", "assert") => validate_choice(spec.section, spec.name, value, &["readonly"])?,
        ("core", "command_impl") => {
            validate_choice(spec.section, spec.name, value, &["declarative", "python"])?
        }
        ("core", "resource_completion_style") => {
            validate_choice(spec.section, spec.name, value, &["flags", "gri"])?
        }
        ("core", "interactive_ux_style") => {
            validate_choice(spec.section, spec.name, value, &["NORMAL", "OFF", "TESTING"])?
        }
        ("core", "color_theme") => {
            validate_choice(spec.section, spec.name, value, &["off", "normal", "testing"])?
        }
        ("core", "format" | "default_format") => validate_choice(
            spec.section,
            spec.name,
            value,
            &[
                "config",
                "default",
                "disable",
                "flattened",
                "json",
                "list",
                "none",
                "object",
                "text",
            ],
        )?,
        ("core", "show_structured_logs") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["always", "log", "terminal", "never"],
        )?,
        ("core", "console_log_format") => {
            validate_choice(spec.section, spec.name, value, &["standard", "detailed"])?
        }
        ("declarative", "client_type") => {
            validate_choice(spec.section, spec.name, value, &["dcl", "kcc"])?
        }
        ("declarative", "format") => {
            validate_choice(spec.section, spec.name, value, &["krm", "terraform"])?
        }
        ("metastore", "tier") => {
            validate_choice(spec.section, spec.name, value, &["developer", "enterprise"])?
        }
        ("proxy", "type") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["http", "http_no_tunnel", "socks4", "socks5"],
        )?,
        ("regional", "endpoint_mode") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["global", "regional", "regional-preferred"],
        )?,
        ("regional", "endpoint_compatibility") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["supported", "required", "not-supported"],
        )?,
        ("run", "platform") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["gke", "managed", "kubernetes"],
        )?,
        ("secrets", "replication-policy") => {
            validate_choice(spec.section, spec.name, value, &["automatic", "user-managed"])?
        }
        ("storage", "check_hashes") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["if_fast_else_fail", "if_fast_else_skip", "always", "never"],
        )?,
        ("storage", "multiprocessing_default_method") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["fork", "spawn", "forkserver"],
        )?,
        ("storage", "preferred_api") => validate_choice(
            spec.section,
            spec.name,
            value,
            &["json", "grpc_with_json_fallback"],
        )?,
        _ => {}
    }
    Ok(spec)
}

pub(crate) fn is_valid_config_name(name: &str, allow_reserved: bool) -> bool {
    if name == NO_ACTIVE_CONFIG_NAME {
        return allow_reserved;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Escape `%` for Python `configparser.ConfigParser` compatibility, matching
/// SDK 594.0.1 `core/properties/parsers.py:_EscapePercentSign`.
pub(crate) fn escape_ini_value(value: &str) -> String {
    if value.contains("%%") || !value.contains('%') {
        value.to_string()
    } else {
        value.replace('%', "%%")
    }
}

/// Reverse `%%` interpolation escaping written by `configparser`.
pub(crate) fn unescape_ini_value(value: &str) -> String {
    if value.contains("%%") {
        value.replace("%%", "%")
    } else {
        value.to_string()
    }
}

struct ConfigLock(File);

impl ConfigLock {
    fn acquire(config_dir: &Path) -> Result<Self, ConfigError> {
        fs::create_dir_all(config_dir).map_err(|e| {
            ConfigError::Io(format!(
                "Failed to create configuration directory [{}]: {e}",
                config_dir.display()
            ))
        })?;
        let sentinel = config_dir.join("config_sentinel");
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&sentinel)
            .map_err(|e| {
                ConfigError::Io(format!(
                    "Unable to lock configuration directory [{}]: {e}",
                    config_dir.display()
                ))
            })?;
        loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                return Ok(Self(file));
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(ConfigError::Io(format!(
                    "Unable to lock configuration directory [{}]: {err}",
                    config_dir.display()
                )));
            }
        }
    }

    fn touch_sentinel(&self) {
        let now = libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_NOW,
        };
        let times = [now, now];
        unsafe {
            let _ = libc::futimens(self.0.as_raw_fd(), times.as_ptr());
        }
    }
}

fn atomic_write(path: &Path, content: &[u8]) -> Result<(), ConfigError> {
    atomic_write_with_mode(path, content, None)
}

fn atomic_write_with_mode(
    path: &Path,
    content: &[u8],
    mode_override: Option<u32>,
) -> Result<(), ConfigError> {
    use std::os::unix::fs::OpenOptionsExt;
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| ConfigError::Io(format!("Invalid file path [{}]", path.display())))?;
    fs::create_dir_all(parent).map_err(|e| {
        ConfigError::Io(format!(
            "Could not create directory [{}]: {e}",
            parent.display()
        ))
    })?;
    let target_mode = mode_override
        .or_else(|| fs::metadata(path).ok().map(|m| m.permissions().mode()))
        .map(|m| m & 0o777);
    let create_mode = target_mode.unwrap_or(0o666);
    let pid = std::process::id();
    let mut attempt = 0usize;
    let (tmp_path, mut tmp_file) = loop {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let cand = parent.join(format!(".rush-cfg-{pid}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(create_mode)
            .open(&cand)
        {
            Ok(f) => break (cand, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 64 => {
                attempt += 1;
            }
            Err(e) => {
                return Err(ConfigError::Io(format!(
                    "Unable to write file [{}]: {e}",
                    path.display()
                )))
            }
        }
    };
    let res = (|| -> Result<(), ConfigError> {
        tmp_file.write_all(content).map_err(|e| {
            ConfigError::Io(format!("Unable to write file [{}]: {e}", path.display()))
        })?;
        tmp_file.sync_all().map_err(|e| {
            ConfigError::Io(format!("Unable to sync file [{}]: {e}", path.display()))
        })?;
        if let Some(mode) = target_mode {
            tmp_file
                .set_permissions(fs::Permissions::from_mode(mode))
                .map_err(|e| {
                    ConfigError::Io(format!(
                        "Unable to set permissions on file [{}]: {e}",
                        path.display()
                    ))
                })?;
        }
        drop(tmp_file);
        fs::rename(&tmp_path, path).map_err(|e| {
            ConfigError::Io(format!("Unable to update file [{}]: {e}", path.display()))
        })?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn config_file_path(config_dir: &Path, name: &str) -> Option<PathBuf> {
    if name == NO_ACTIVE_CONFIG_NAME {
        None
    } else {
        Some(
            config_dir
                .join("configurations")
                .join(format!("{CONFIG_FILE_PREFIX}{name}")),
        )
    }
}

fn read_active_from_file(config_dir: &Path) -> Result<Option<String>, ConfigError> {
    let path = config_dir.join("active_config");
    if !path.exists() {
        return Ok(None);
    }
    let Some(raw) = crate::google::read_text(&path, MAX_ACTIVE_BYTES) else {
        return Err(ConfigError::Io(format!(
            "Active configuration name could not be read from: [{}].",
            path.display()
        )));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if is_valid_config_name(trimmed, true) {
        Ok(Some(trimmed.to_string()))
    } else {
        // Match SDK named_configs.py: remove corrupt activator so default can be recreated.
        let _ = fs::remove_file(&path);
        Ok(None)
    }
}

fn ensure_default_config(config_dir: &Path) -> Result<String, ConfigError> {
    let cfgs_dir = config_dir.join("configurations");
    fs::create_dir_all(&cfgs_dir).map_err(|e| {
        ConfigError::Io(format!(
            "Failed to create the default configuration. Ensure you have the correct permissions on: [{}].\n  {e}",
            cfgs_dir.display()
        ))
    })?;
    let default_file = cfgs_dir.join(format!("{CONFIG_FILE_PREFIX}{DEFAULT_CONFIG_NAME}"));
    if !default_file.exists() {
        atomic_write(&default_file, b"")?;
    }
    atomic_write(
        &config_dir.join("active_config"),
        DEFAULT_CONFIG_NAME.as_bytes(),
    )?;
    Ok(DEFAULT_CONFIG_NAME.to_string())
}

fn effective_active_name(
    config_dir: &Path,
    active_override: Option<&str>,
    force_create: bool,
) -> Result<String, ConfigError> {
    if let Some(name) = active_override.filter(|s| !s.is_empty()) {
        if !is_valid_config_name(name, true) {
            return Err(ConfigError::InvalidName(name.to_string()));
        }
        return Ok(name.to_string());
    }
    if let Some(name) = read_active_from_file(config_dir)? {
        return Ok(name);
    }
    if force_create {
        ensure_default_config(config_dir)
    } else {
        Ok(DEFAULT_CONFIG_NAME.to_string())
    }
}

fn read_ini_file(path: &Path) -> Result<BTreeMap<String, BTreeMap<String, String>>, ConfigError> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let Some(content) = crate::google::read_text(path, MAX_INI_BYTES) else {
        return Err(ConfigError::Io(format!(
            "Unable to read properties file [{}].",
            path.display()
        )));
    };
    let mut map: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    super::parse_ini_into(&content, &mut map).ok_or_else(|| {
        ConfigError::Io(format!(
            "Failed to parse properties file [{}].",
            path.display()
        ))
    })?;
    Ok(map)
}

fn format_ini(props: &BTreeMap<String, BTreeMap<String, String>>) -> String {
    let mut out = String::new();
    for (section, entries) in props {
        if entries.is_empty() {
            continue;
        }
        out.push('[');
        out.push_str(section);
        out.push_str("]\n");
        for (key, value) in entries {
            out.push_str(key);
            out.push_str(" = ");
            out.push_str(&escape_ini_value(value));
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn is_safe_section_key(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_safe_property_key(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'))
}

/// Persist a single property in the target `gcloud` configuration INI file.
///
/// - `config_dir`: path to `$CLOUDSDK_CONFIG` (or `$HOME/.config/gcloud`).
/// - `configuration`: optional configuration name override (from `--configuration`
///   or `CLOUDSDK_ACTIVE_CONFIG_NAME`). Pass `None` to use the active configuration
///   from `active_config` (auto-creating `default` if none exists yet).
/// - `section`: property section name (e.g. `"core"`).
/// - `property`: property name within the section (e.g. `"account"`).
/// - `value`: property value to write (must not contain CR, LF, or NUL).
pub(crate) fn set_property(
    config_dir: &Path,
    configuration: Option<&str>,
    section: &str,
    property: &str,
    value: &str,
) -> Result<(), ConfigError> {
    set_properties(config_dir, configuration, &[(section, property, value)])
}

/// Read-only check verifying that `entries` can be written to the target
/// configuration without creating or modifying any file.
#[cfg(target_os = "macos")]
pub(crate) fn check_target_config_writable(
    config_dir: &Path,
    configuration: Option<&str>,
    entries: &[(&str, &str, &str)],
) -> Result<(), ConfigError> {
    for &(section, property, value) in entries {
        let sec = section.to_ascii_lowercase();
        let prop = property.to_ascii_lowercase();
        if !is_safe_section_key(&sec) || !is_safe_property_key(&prop) {
            return Err(ConfigError::InvalidProperty(
                "Invalid value for [property]: Must be in the form: [SECTION/]PROPERTY".into(),
            ));
        }
        if value.contains(['\r', '\n', '\0']) {
            return Err(ConfigError::InvalidValue(format!(
                "The property [{sec}/{prop}] value cannot contain newline or NUL characters."
            )));
        }
        if find_property(&sec, &prop).is_ok() {
            validate_property_value(&sec, &prop, value)?;
        }
    }
    let target_name = effective_active_name(config_dir, configuration, false)?;
    let Some(file_path) = config_file_path(config_dir, &target_name) else {
        return Err(ConfigError::ReadOnlyConfiguration(target_name));
    };
    let mut existing_props: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    match fs::symlink_metadata(&file_path) {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(ConfigError::Io(format!(
                    "Properties file [{}] is a directory.",
                    file_path.display()
                )));
            }
            match fs::metadata(&file_path) {
                Ok(target_meta) if target_meta.is_dir() => {
                    return Err(ConfigError::Io(format!(
                        "Properties file [{}] is a directory.",
                        file_path.display()
                    )));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(ConfigError::Io(format!(
                        "Properties file [{}] is a dangling symlink.",
                        file_path.display()
                    )));
                }
                Err(e) => {
                    return Err(ConfigError::Io(format!(
                        "Unable to inspect properties file [{}]: {e}",
                        file_path.display()
                    )));
                }
            }
            let Some(content) = crate::google::read_text(&file_path, MAX_INI_BYTES) else {
                return Err(ConfigError::Io(format!(
                    "Unable to read properties file [{}].",
                    file_path.display()
                )));
            };
            super::parse_ini_into(&content, &mut existing_props).ok_or_else(|| {
                ConfigError::Io(format!(
                    "Failed to parse properties file [{}].",
                    file_path.display()
                ))
            })?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !(configuration.is_none() && target_name == DEFAULT_CONFIG_NAME) {
                return Err(ConfigError::NotFound(format!(
                    "Cannot set property in configuration [{target_name}], it does not exist."
                )));
            }
        }
        Err(e) => {
            return Err(ConfigError::Io(format!(
                "Unable to inspect properties file [{}]: {e}",
                file_path.display()
            )));
        }
    }
    // Validate EFFECTIVE core/account and core/project after applying `entries`
    // so an already-stored invalid project stops at step 0 when no override is given.
    for &(section, property, value) in entries {
        existing_props
            .entry(section.to_ascii_lowercase())
            .or_default()
            .insert(property.to_ascii_lowercase(), value.to_string());
    }
    if let Some(core) = existing_props.get("core") {
        for key in ["account", "project"] {
            if let Some(val) = core.get(key) {
                validate_property_value("core", key, val)?;
            }
        }
    }
    crate::gcloud::store::check_parent_dir_writable(&file_path)
        .map_err(|e| ConfigError::Io(e.to_string()))?;
    // If `active_config` does not yet exist and we will target implicit default,
    // verify `config_dir` itself (or nearest existing ancestor) is writable too.
    if configuration.is_none() && target_name == DEFAULT_CONFIG_NAME {
        crate::gcloud::store::check_parent_dir_writable(&config_dir.join("active_config"))
            .map_err(|e| ConfigError::Io(e.to_string()))?;
    }
    Ok(())
}

/// Write one or more `(section, property, value)` entries atomically in a
/// single rewrite of the target `gcloud` configuration INI file.
///
/// All entries are validated before acquiring `config_sentinel` or modifying
/// any file.
pub(crate) fn set_properties(
    config_dir: &Path,
    configuration: Option<&str>,
    entries: &[(&str, &str, &str)],
) -> Result<(), ConfigError> {
    let mut normalized = Vec::with_capacity(entries.len());
    for &(section, property, value) in entries {
        let sec = section.to_ascii_lowercase();
        let prop = property.to_ascii_lowercase();
        if !is_safe_section_key(&sec) || !is_safe_property_key(&prop) {
            return Err(ConfigError::InvalidProperty(
                "Invalid value for [property]: Must be in the form: [SECTION/]PROPERTY".into(),
            ));
        }
        if value.contains(['\r', '\n', '\0']) {
            return Err(ConfigError::InvalidValue(format!(
                "The property [{sec}/{prop}] value cannot contain newline or NUL characters."
            )));
        }
        if find_property(&sec, &prop).is_ok() {
            validate_property_value(&sec, &prop, value)?;
        }
        normalized.push((sec, prop, value));
    }
    let lock = ConfigLock::acquire(config_dir)?;
    let target_name = effective_active_name(config_dir, configuration, configuration.is_none())?;
    let Some(file_path) = config_file_path(config_dir, &target_name) else {
        return Err(ConfigError::ReadOnlyConfiguration(target_name));
    };
    if !file_path.exists() {
        if configuration.is_none() && target_name == DEFAULT_CONFIG_NAME {
            atomic_write(&file_path, b"")?;
        } else {
            return Err(ConfigError::NotFound(format!(
                "Cannot set property in configuration [{target_name}], it does not exist."
            )));
        }
    }
    let mut props = read_ini_file(&file_path)?;
    for (sec, prop, value) in normalized {
        props
            .entry(sec)
            .or_default()
            .insert(prop, value.to_string());
    }
    let rendered = format_ini(&props);
    atomic_write(&file_path, rendered.as_bytes())?;
    lock.touch_sentinel();
    Ok(())
}

/// Remove a single property from the target `gcloud` configuration INI file.
pub(crate) fn unset_property(
    config_dir: &Path,
    configuration: Option<&str>,
    section: &str,
    property: &str,
) -> Result<(), ConfigError> {
    let sec = section.to_ascii_lowercase();
    let prop = property.to_ascii_lowercase();
    if !is_safe_section_key(&sec) || !is_safe_property_key(&prop) {
        return Err(ConfigError::InvalidProperty(
            "Invalid value for [property]: Must be in the form: [SECTION/]PROPERTY".into(),
        ));
    }
    let lock = ConfigLock::acquire(config_dir)?;
    let target_name = effective_active_name(config_dir, configuration, configuration.is_none())?;
    let Some(file_path) = config_file_path(config_dir, &target_name) else {
        return Err(ConfigError::ReadOnlyConfiguration(target_name));
    };
    if !file_path.exists() {
        if configuration.is_none() && target_name == DEFAULT_CONFIG_NAME {
            atomic_write(&file_path, b"")?;
        } else {
            return Err(ConfigError::NotFound(format!(
                "Cannot set property in configuration [{target_name}], it does not exist."
            )));
        }
    }
    let mut props = read_ini_file(&file_path)?;
    if let Some(entries) = props.get_mut(&sec) {
        entries.remove(&prop);
        if entries.is_empty() {
            props.remove(&sec);
        }
        let rendered = format_ini(&props);
        atomic_write(&file_path, rendered.as_bytes())?;
    }
    lock.touch_sentinel();
    Ok(())
}

pub(crate) fn list_configurations(
    config_dir: &Path,
    active_override: Option<&str>,
) -> Result<Vec<NamedConfig>, ConfigError> {
    let _lock = ConfigLock::acquire(config_dir)?;
    let active_name = effective_active_name(config_dir, active_override, true)?;
    let cfgs_dir = config_dir.join("configurations");
    let mut names = Vec::new();
    match fs::read_dir(&cfgs_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| {
                    ConfigError::Io(format!(
                        "List of configurations could not be read from: [{}].\n  {e}",
                        cfgs_dir.display()
                    ))
                })?;
                let fname = entry.file_name();
                let Some(s) = fname.to_str() else { continue };
                let Some(name) = s.strip_prefix(CONFIG_FILE_PREFIX) else {
                    continue;
                };
                if is_valid_config_name(name, false) {
                    names.push(name.to_string());
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(ConfigError::Io(format!(
                "List of configurations could not be read from: [{}].\n  {e}",
                cfgs_dir.display()
            )));
        }
    }
    names.sort();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let path = cfgs_dir.join(format!("{CONFIG_FILE_PREFIX}{name}"));
        let properties = read_ini_file(&path)?;
        out.push(NamedConfig {
            is_active: name == active_name,
            name,
            properties,
        });
    }
    Ok(out)
}

pub(crate) fn create_configuration(
    config_dir: &Path,
    name: &str,
    activate: bool,
) -> Result<(), ConfigError> {
    if !is_valid_config_name(name, false) {
        return Err(ConfigError::InvalidName(name.to_string()));
    }
    let lock = ConfigLock::acquire(config_dir)?;
    let file_path = config_file_path(config_dir, name).expect("validated non-NONE");
    if file_path.exists() {
        return Err(ConfigError::AlreadyExists(format!(
            "Cannot create configuration [{name}], it already exists."
        )));
    }
    atomic_write(&file_path, b"")?;
    if activate {
        atomic_write(&config_dir.join("active_config"), name.as_bytes())?;
        lock.touch_sentinel();
    }
    Ok(())
}

pub(crate) fn activate_configuration(config_dir: &Path, name: &str) -> Result<(), ConfigError> {
    if !is_valid_config_name(name, true) {
        return Err(ConfigError::InvalidName(name.to_string()));
    }
    let lock = ConfigLock::acquire(config_dir)?;
    if let Some(file_path) = config_file_path(config_dir, name) {
        if !file_path.exists() {
            return Err(ConfigError::NotFound(format!(
                "Cannot activate configuration [{name}], it does not exist."
            )));
        }
    }
    atomic_write(&config_dir.join("active_config"), name.as_bytes())?;
    lock.touch_sentinel();
    Ok(())
}

pub(crate) fn describe_configuration(
    config_dir: &Path,
    active_override: Option<&str>,
    name: &str,
) -> Result<NamedConfig, ConfigError> {
    let _lock = ConfigLock::acquire(config_dir)?;
    let active_name = effective_active_name(config_dir, active_override, true)?;
    if name == NO_ACTIVE_CONFIG_NAME {
        return Ok(NamedConfig {
            name: NO_ACTIVE_CONFIG_NAME.to_string(),
            is_active: active_name == NO_ACTIVE_CONFIG_NAME,
            properties: BTreeMap::new(),
        });
    }
    if !is_valid_config_name(name, false) {
        return Err(ConfigError::NotFound(format!(
            "The configuration [{name}] does not exist."
        )));
    }
    let file_path = config_file_path(config_dir, name).expect("validated non-NONE");
    if !file_path.exists() {
        return Err(ConfigError::NotFound(format!(
            "The configuration [{name}] does not exist."
        )));
    }
    let properties = read_ini_file(&file_path)?;
    Ok(NamedConfig {
        name: name.to_string(),
        is_active: name == active_name,
        properties,
    })
}

pub(crate) fn rename_configuration(
    config_dir: &Path,
    active_override: Option<&str>,
    old_name: &str,
    new_name: &str,
) -> Result<(), ConfigError> {
    if !is_valid_config_name(new_name, false) {
        return Err(ConfigError::InvalidName(new_name.to_string()));
    }
    let _lock = ConfigLock::acquire(config_dir)?;
    let Some(old_path) = is_valid_config_name(old_name, false)
        .then(|| config_file_path(config_dir, old_name))
        .flatten()
    else {
        return Err(ConfigError::NotFound(format!(
            "Cannot rename configuration [{old_name}], it does not exist."
        )));
    };
    if !old_path.exists() {
        return Err(ConfigError::NotFound(format!(
            "Cannot rename configuration [{old_name}], it does not exist."
        )));
    }
    let effective = effective_active_name(config_dir, active_override, false)?;
    if old_name == effective {
        return Err(ConfigError::ActiveConfiguration(format!(
            "Cannot rename configuration [{old_name}], it is the currently active configuration."
        )));
    }
    if read_active_from_file(config_dir)?.as_deref() == Some(old_name) {
        return Err(ConfigError::ActiveInFile(format!(
            "Cannot rename configuration [{old_name}], it is currently set as the active configuration in your gcloud properties."
        )));
    }
    let new_path = config_file_path(config_dir, new_name).expect("validated non-NONE");
    if new_path.exists() {
        return Err(ConfigError::AlreadyExists(format!(
            "Cannot rename configuration [{old_name}], [{new_name}] already exists."
        )));
    }
    let old_mode = fs::metadata(&old_path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777);
    let bytes = fs::read(&old_path).map_err(|e| {
        ConfigError::Io(format!(
            "Failed to rename configuration [{old_name}].  Ensure you have the correct permissions on [{}].\n  {e}",
            old_path.display()
        ))
    })?;
    atomic_write_with_mode(&new_path, &bytes, old_mode)?;
    fs::remove_file(&old_path).map_err(|e| {
        ConfigError::Io(format!(
            "Failed to rename configuration [{old_name}].  Ensure you have the correct permissions on [{}].\n  {e}",
            old_path.display()
        ))
    })?;
    Ok(())
}

/// Check that none of `names` is the currently active configuration before
/// prompting the user (matches SDK `surface/config/configurations/delete.py`).
pub(crate) fn check_delete_active(
    config_dir: &Path,
    active_override: Option<&str>,
    names: &[&str],
) -> Result<(), ConfigError> {
    let _lock = ConfigLock::acquire(config_dir)?;
    let active = effective_active_name(config_dir, active_override, true)?;
    if names.contains(&active.as_str()) {
        return Err(ConfigError::ActiveConfiguration(format!(
            "Deleting named configuration failed because configuration [{active}] is set as active.  Use `gcloud config configurations activate` to change the active configuration."
        )));
    }
    Ok(())
}

pub(crate) fn delete_configurations(
    config_dir: &Path,
    active_override: Option<&str>,
    names: &[&str],
) -> Result<Vec<String>, ConfigError> {
    let _lock = ConfigLock::acquire(config_dir)?;
    let active = effective_active_name(config_dir, active_override, true)?;
    if names.contains(&active.as_str()) {
        return Err(ConfigError::ActiveConfiguration(format!(
            "Deleting named configuration failed because configuration [{active}] is set as active.  Use `gcloud config configurations activate` to change the active configuration."
        )));
    }
    let file_active = read_active_from_file(config_dir)?;
    let mut deleted = Vec::with_capacity(names.len());
    for &name in names {
        if !is_valid_config_name(name, false) {
            return Err(ConfigError::InvalidName(name.to_string()));
        }
        let path = config_file_path(config_dir, name).expect("validated non-NONE");
        if !path.exists() {
            return Err(ConfigError::NotFound(format!(
                "Cannot delete configuration [{name}], it does not exist."
            )));
        }
        if name == active {
            return Err(ConfigError::ActiveConfiguration(format!(
                "Cannot delete configuration [{name}], it is the currently active configuration."
            )));
        }
        if file_active.as_deref() == Some(name) {
            return Err(ConfigError::ActiveInFile(format!(
                "Cannot delete configuration [{name}], it is currently set as the active configuration in your gcloud properties."
            )));
        }
        fs::remove_file(&path).map_err(|e| {
            ConfigError::Io(format!(
                "Failed to delete configuration [{name}].  Ensure you have the correct permissions on [{}].\n  {e}",
                config_dir.join("configurations").display()
            ))
        })?;
        // Remove optional per-configuration SQLite store if present (matches delete.py).
        let cfg_db = config_dir.join(format!("{name}_configs.db"));
        if cfg_db.exists() {
            let _ = fs::remove_file(cfg_db);
        }
        deleted.push(name.to_string());
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_sections_and_properties_are_sorted_for_binary_search() {
        for pair in SDK_SECTIONS.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "sections out of order: {} >= {}",
                pair[0].0,
                pair[1].0
            );
        }
        for &(sec, _, props) in SDK_SECTIONS {
            for pair in props.windows(2) {
                assert!(
                    pair[0].0 < pair[1].0,
                    "properties in {sec} out of order: {} >= {}",
                    pair[0].0,
                    pair[1].0
                );
            }
        }
        assert!(find_property("core", "project").is_ok());
        assert!(find_property("inframanager", "location").is_ok());
        assert!(find_property("infra-manager", "location").is_ok());
        assert!(find_property("bogus", "x").is_err());
        assert!(find_property("core", "bogus").is_err());
    }

    #[test]
    fn percent_escaping_and_config_name_validation() {
        assert_eq!(escape_ini_value("plain"), "plain");
        assert_eq!(escape_ini_value("a%b"), "a%%b");
        assert_eq!(escape_ini_value("a%%b"), "a%%b");
        assert_eq!(unescape_ini_value("a%%b"), "a%b");
        assert!(is_valid_config_name("default", false));
        assert!(is_valid_config_name("my-cfg-2", false));
        assert!(!is_valid_config_name("NONE", false));
        assert!(is_valid_config_name("NONE", true));
        assert!(!is_valid_config_name("Bad", false));
        assert!(!is_valid_config_name("1abc", false));
        assert!(!is_valid_config_name("", true));
    }

    #[test]
    fn set_and_unset_property_direct_api() {
        let dir = std::env::temp_dir().join(format!("rush-cfg-write-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        set_property(&dir, None, "core", "account", "user@example.invalid").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("active_config")).unwrap(),
            "default"
        );
        let cfgs = list_configurations(&dir, None).unwrap();
        assert_eq!(cfgs.len(), 1);
        assert_eq!(
            cfgs[0].properties["core"]["account"],
            "user@example.invalid"
        );
        assert_eq!(
            set_property(&dir, Some("NONE"), "core", "project", "p"),
            Err(ConfigError::ReadOnlyConfiguration("NONE".into()))
        );
        unset_property(&dir, None, "core", "account").unwrap();
        let cfgs = list_configurations(&dir, None).unwrap();
        assert!(cfgs[0].properties.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
