//! `gws auth setup`: the `gcloud` calls gws 0.22.5 makes, in its order, then
//! the OAuth client the user created by hand. Without a terminal it can only
//! preview, or say what to do; with one and no installed gws it asks line by
//! line. Ported in part from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/setup.rs.
use super::{account, auth, login, prompt};
use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::google::{field, local, pretty, CliOutput, Env};
use crate::ipc::Json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The APIs setup offers, as (name before `.googleapis.com`, title).
const APIS: [(&str, &str); 22] = [
    ("drive", "Google Drive"),
    ("sheets", "Google Sheets"),
    ("gmail", "Gmail"),
    ("calendar-json", "Google Calendar"),
    ("docs", "Google Docs"),
    ("slides", "Google Slides"),
    ("tasks", "Google Tasks"),
    ("people", "People (Contacts)"),
    ("chat", "Google Chat"),
    ("vault", "Google Vault"),
    ("groupssettings", "Groups Settings"),
    ("reseller", "Reseller"),
    ("licensing", "Licensing"),
    ("script", "Apps Script"),
    ("admin", "Admin SDK"),
    ("classroom", "Classroom"),
    ("cloudidentity", "Cloud Identity"),
    ("alertcenter", "Alert Center"),
    ("forms", "Google Forms"),
    ("keep", "Google Keep"),
    ("meet", "Google Meet"),
    ("pubsub", "Cloud Pub/Sub"),
];

#[derive(Default)]
pub(crate) struct Options {
    project: Option<String>,
    login: bool,
    dry_run: bool,
}

pub(super) fn parse(args: &[&str]) -> Option<Options> {
    let mut options = Options::default();
    let mut words = args.iter();
    while let Some(&word) = words.next() {
        match word {
            "--login" if !options.login => options.login = true,
            "--dry-run" if !options.dry_run => options.dry_run = true,
            _ if options.project.is_none() => {
                let value = match word.strip_prefix("--project") {
                    Some("") => words.next().copied()?,
                    Some(rest) => rest.strip_prefix('=')?,
                    None => return None,
                };
                if value.starts_with('-') {
                    return None;
                }
                options.project = Some(value.to_string());
            }
            _ => return None,
        }
    }
    Some(options)
}

/// Why setup stops: the code gws reports, and the message.
struct Stop(u16, String);

fn invalid(message: impl Into<String>) -> Stop {
    Stop(400, message.into())
}

fn denied(message: impl Into<String>) -> Stop {
    Stop(401, message.into())
}

fn cancelled() -> Stop {
    invalid("Setup cancelled")
}

struct Gcloud<'a> {
    env: &'a Env<'a>,
    program: PathBuf,
}

impl<'a> Gcloud<'a> {
    fn find(env: &'a Env<'a>) -> Option<Self> {
        let program = crate::shell::Shell::search_path(env.nonempty("PATH")?, "gcloud")?;
        Some(Gcloud {
            env,
            program: program.into(),
        })
    }

    fn plain(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.env_clear();
        for (k, v) in self.env.vars.iter().filter(|(_, v)| v.exported) {
            cmd.env(k, &v.val);
        }
        cmd.envs(self.env.temp.iter().map(|(k, v)| (k, v)));
        cmd.args(args);
        cmd
    }

    /// With gcloud's own questions turned off.
    fn quiet(&self, args: &[&str]) -> Command {
        let mut cmd = self.plain(args);
        cmd.env("CLOUDSDK_CORE_DISABLE_PROMPTS", "1");
        cmd
    }

    fn lines(&self, args: &[&str]) -> Option<String> {
        let output = self.quiet(args).output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn value(&self, name: &str) -> Option<String> {
        let value = self.lines(&["config", "get-value", name])?;
        let value = value.trim();
        (!value.is_empty() && value != "(unset)").then(|| value.to_string())
    }

    fn set(&self, name: &str, value: &str) -> bool {
        self.quiet(&["config", "set", name, value])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn set_project(&self, project: &str) -> Result<(), Stop> {
        self.set("project", project)
            .then_some(())
            .ok_or_else(|| invalid(format!("Failed to set project to '{project}'")))
    }

    fn login(&self) -> Result<String, Stop> {
        let done = self.quiet(&["auth", "login"]).status();
        if !done.is_ok_and(|s| s.success()) {
            return Err(denied("gcloud auth login failed"));
        }
        self.value("account")
            .ok_or_else(|| denied("Authentication failed \u{2014} no active account"))
    }

    fn enabled(&self, project: &str) -> Vec<String> {
        let listed = self.lines(&[
            "services",
            "list",
            "--enabled",
            "--project",
            project,
            "--format=json",
        ]);
        let parsed = listed.and_then(|text| Json::parse_exact(&text).ok());
        let services = parsed.as_ref().and_then(Json::as_array).unwrap_or_default();
        services
            .iter()
            .filter_map(|s| s.get("config")?.get_str("name").map(str::to_string))
            .collect()
    }
}

/// The APIs enabled in the project, as far as `gcloud` can tell.
pub(super) fn enabled_apis(env: &Env<'_>, project: &str) -> Vec<String> {
    Gcloud::find(env).map_or_else(Vec::new, |g| g.enabled(project))
}

fn account_step(gcloud: &Gcloud<'_>, asking: bool) -> Result<String, Stop> {
    if !asking {
        prompt::say("Step 2/6: Checking authentication...\n");
        return match gcloud.value("account") {
            Some(account) => {
                prompt::say(&format!("  \u{2713} Authenticated as {account}\n"));
                Ok(account)
            }
            None => {
                prompt::say("  \u{2192} Not logged in. Running gcloud auth login...\n");
                gcloud.login()
            }
        };
    }
    let listed = gcloud
        .lines(&["auth", "list", "--format=value(account,status)"])
        .unwrap_or_default();
    let current = gcloud.value("account").unwrap_or_default();
    let accounts: Vec<&str> = listed
        .lines()
        .filter_map(|l| l.split('\t').next())
        .filter(|a| !a.is_empty())
        .collect();
    let mut items = vec!["\u{2795} Login with new account".to_string()];
    items.extend(accounts.iter().map(|a| a.to_string()));
    let default = accounts.iter().position(|a| *a == current).map(|i| i + 1);
    match prompt::choose("Select a Google account", &items, default).ok_or_else(cancelled)? {
        0 => gcloud.login(),
        chosen => {
            let account = accounts[chosen - 1];
            if !gcloud.set("account", account) {
                return Err(denied(format!("Failed to set account to '{account}'")));
            }
            Ok(account.to_string())
        }
    }
}

/// What gws says when `gcloud projects create` fails.
fn create_failure(project: &str, account: &str, output: &str) -> String {
    let lower = output.to_ascii_lowercase();
    let has = |part: &str| lower.contains(part);
    if has("callers must accept terms of service")
        || ((has("terms of service") || has("failed_precondition")) && has("type: tos"))
    {
        return format!("Failed to create project '{project}' because the active gcloud account has not accepted Google Cloud Terms of Service.\n\nFix:\n1. Verify the active account: `gcloud auth list` and `gcloud config get-value account`\n2. Sign in to https://console.cloud.google.com/ with that same account and accept Terms of Service.\n3. Retry `gws auth setup` (or `gcloud projects create {project}`).\n\nIf this is a Google Workspace-managed account, an org admin may need to enable Google Cloud for the domain first.\n\nActive account in this setup run: {account}");
    }
    if has("argument project_id: bad value")
        || has("project ids must be between 6 and 30 characters")
    {
        return format!("Failed to create project '{project}' because the project ID format is invalid.\n\nProject IDs must:\n- be 6 to 30 characters\n- start with a lowercase letter\n- use only lowercase letters, digits, or hyphens\n\nEnter a new project ID and retry.");
    }
    if [
        "already in use",
        "already exists",
        "already being used",
        "project ids are immutable",
    ]
    .iter()
    .any(|part| has(part))
    {
        return format!("Failed to create project '{project}' because the ID is already in use. Enter a different unique project ID and retry.");
    }
    if let Some(line) = output
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("ERROR:"))
    {
        return format!(
            "Failed to create project '{project}'.\n\n{line}\n\nEnter a different project ID and retry."
        );
    }
    match output.trim() {
        "" => {
            format!("Failed to create project '{project}'. Enter a different project ID and retry.")
        }
        details => format!("Failed to create project '{project}'.\n\ngcloud error:\n{details}"),
    }
}

fn create_project(gcloud: &Gcloud<'_>, account: &str) -> Result<String, Stop> {
    loop {
        let name = prompt::line("Enter a unique project ID (q to cancel): ")
            .filter(|n| n != "q")
            .ok_or_else(cancelled)?;
        if name.is_empty() {
            prompt::say("Project ID cannot be empty.\n");
            continue;
        }
        let output = gcloud
            .quiet(&["projects", "create", &name])
            .output()
            .map_err(|e| invalid(format!("Failed to create project: {e}")))?;
        if output.status.success() {
            gcloud.set_project(&name)?;
            return Ok(name);
        }
        let complaint = [output.stderr, output.stdout]
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
            .join("\n");
        let complaint = create_failure(&name, account, complaint.trim());
        prompt::say(&format!("{}\n", printable(&complaint)));
    }
}

/// Text from another program, without terminal control characters.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

fn project_step(
    gcloud: &Gcloud<'_>,
    options: &Options,
    asking: bool,
    account: &str,
) -> Result<String, Stop> {
    if let Some(project) = &options.project {
        if !options.dry_run {
            gcloud.set_project(project)?;
        }
        if !asking {
            prompt::say(&format!("Step 3/6: Project set to {project}\n"));
        }
        return Ok(project.clone());
    }
    if !asking {
        let project = gcloud.value("project").ok_or_else(|| {
            invalid("No GCP project configured. Use --project <id> or run `gcloud config set project <id>`")
        })?;
        prompt::say(&format!("Step 3/6: Using current project: {project}\n"));
        return Ok(project);
    }
    let listed = gcloud.lines(&[
        "projects",
        "list",
        "--format=value(projectId,name)",
        "--sort-by=projectId",
    ]);
    if listed.is_none() {
        prompt::say("\u{26a0} Could not list projects: gcloud projects list failed\n");
    }
    let listed = listed.unwrap_or_default();
    let projects: Vec<(&str, &str)> = listed
        .lines()
        .map(|l| l.split_once('\t').unwrap_or((l, "")))
        .filter(|(id, _)| !id.is_empty())
        .collect();
    let current = gcloud.value("project").unwrap_or_default();
    let mut items = vec![
        "\u{2795} Create new project".to_string(),
        "\u{2328} Enter project ID manually".to_string(),
    ];
    items.extend(projects.iter().map(|(id, name)| format!("{id}  {name}")));
    let default = projects
        .iter()
        .position(|(id, _)| *id == current)
        .map(|i| i + 2);
    let project =
        match prompt::choose("Select a GCP project", &items, default).ok_or_else(cancelled)? {
            0 => return create_project(gcloud, account),
            1 => prompt::line("Type your existing project ID: ")
                .filter(|p| !p.is_empty() && !p.starts_with('-'))
                .ok_or_else(|| invalid("Project entry cancelled by user"))?,
            chosen => projects[chosen - 2].0.to_string(),
        };
    gcloud.set_project(&project)?;
    Ok(project)
}

fn choose_apis(gcloud: &Gcloud<'_>, project: &str) -> Result<Vec<String>, Stop> {
    let enabled = gcloud.enabled(project);
    let ids: Vec<String> = APIS
        .iter()
        .map(|(a, _)| format!("{a}.googleapis.com"))
        .collect();
    let marked: Vec<bool> = ids.iter().map(|id| enabled.contains(id)).collect();
    let items: Vec<String> = APIS
        .iter()
        .zip(&ids)
        .map(|((_, title), id)| format!("{title}  {id}"))
        .collect();
    let chosen = prompt::select("Select APIs to enable", &items, &marked).ok_or_else(cancelled)?;
    // What is already enabled stays listed, as in the original.
    Ok((0..ids.len())
        .filter(|i| marked[*i] || chosen.contains(i))
        .map(|i| ids[i].clone())
        .collect())
}

#[derive(Default)]
struct Enabled {
    enabled: usize,
    skipped: usize,
    failed: Vec<(String, String)>,
}

/// Enable what is not yet enabled, five at a time.
fn enable(gcloud: &Gcloud<'_>, project: &str, ids: &[String]) -> Enabled {
    let already = gcloud.enabled(project);
    let wanted: Vec<&String> = ids.iter().filter(|id| !already.contains(id)).collect();
    let mut result = Enabled {
        skipped: ids.len() - wanted.len(),
        ..Default::default()
    };
    for batch in wanted.chunks(5) {
        let complaints: Vec<Option<String>> = std::thread::scope(|scope| {
            let running: Vec<_> = batch
                .iter()
                .map(|id| {
                    let command = gcloud.quiet(&["services", "enable", id, "--project", project]);
                    scope.spawn(move || run_enable(command))
                })
                .collect();
            running
                .into_iter()
                .map(|t| t.join().unwrap_or_default())
                .collect()
        });
        for (id, complaint) in batch.iter().zip(complaints) {
            match complaint {
                Some(complaint) => result.failed.push((id.to_string(), complaint)),
                None => result.enabled += 1,
            }
        }
    }
    result
}

/// `None`: enabled. Otherwise gcloud's complaint.
fn run_enable(mut command: Command) -> Option<String> {
    match command.stdout(Stdio::null()).output() {
        Ok(output) if output.status.success() => None,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Some(if stderr.is_empty() {
                format!(
                    "gcloud services enable failed (exit code {:?})",
                    output.status.code()
                )
            } else {
                stderr
            })
        }
        Err(e) => Some(format!("Failed to run gcloud: {e}")),
    }
}

/// Create the consent screen if the project has none. Its outcome is not
/// checked, as in the original; only an unreachable endpoint stops setup.
fn consent(env: &Env<'_>, project: &str, token: &str, account: &str) -> Result<(), Stop> {
    let mut encoded = String::new();
    for b in project.bytes() {
        if b.is_ascii_alphanumeric() || b"-._:".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    let public = format!("https://oauth2.googleapis.com/v1/projects/{encoded}/brands");
    let failed = |verb: &str| {
        denied(format!(
            "Failed to {verb} consent screen: error sending request for url ({public})"
        ))
    };
    let url = account::endpoint(env, &public).ok_or_else(|| failed("check"))?;
    let bearer = format!("Authorization: Bearer {token}");
    let options = ApiOptions {
        max_bytes: 1024 * 1024,
        timeout_ms: 30_000,
        ca_pem: None,
    };
    let mut client = CurlClient::new().map_err(|_| failed("check"))?;
    let existing = client
        .api_get(&url, std::slice::from_ref(&bearer), options)
        .map_err(|_| failed("check"))?;
    let brands = std::str::from_utf8(&existing.body)
        .ok()
        .and_then(|text| Json::parse_exact(text).ok());
    let has_brand = (200..300).contains(&existing.status)
        && brands
            .as_ref()
            .and_then(|b| b.get("brands"))
            .and_then(Json::as_array)
            .is_some_and(|b| !b.is_empty());
    if has_brand {
        return Ok(());
    }
    let mut brand = Vec::new();
    field(&mut brand, "applicationTitle", "gws CLI");
    field(&mut brand, "supportEmail", account);
    let body = Json::Object(brand).to_json_string();
    let headers = [bearer, "Content-Type: application/json".to_string()];
    client
        .request("POST", &url, &headers, Some(body.as_bytes()))
        .map_err(|_| failed("create"))?;
    Ok(())
}

fn manual_instructions(project: &str, config: &Path) -> String {
    let query = format!("?project={project}");
    let base = "https://console.cloud.google.com/apis/credentials";
    format!(
        "OAuth client creation requires manual setup in the Google Cloud Console.\n\nFollow these steps:\n\n1. Configure the OAuth consent screen (if not already done):\n   {base}/consent{query}\n   \u{2192} User Type: External\n   \u{2192} App name: gws CLI (or your preferred name)\n   \u{2192} Support email: your Google account email\n   \u{2192} Save and continue through all screens\n\n2. Create an OAuth client ID:\n   {base}{query}\n   \u{2192} Click 'Create Credentials' \u{2192} 'OAuth client ID'\n   \u{2192} Application type: Desktop app\n   \u{2192} Name: gws CLI (or your preferred name)\n   \u{2192} Click 'Create'\n\n3. Copy the Client ID and Client Secret shown in the dialog.\n\n4. Provide the credentials to gws using one of these methods:\n\n   Option A \u{2014} Environment variables (recommended for CI/scripts):\n     export GOOGLE_WORKSPACE_CLI_CLIENT_ID=\"<your-client-id>\"\n     export GOOGLE_WORKSPACE_CLI_CLIENT_SECRET=\"<your-client-secret>\"\n     gws auth login\n\n   Option B \u{2014} Download the JSON file:\n     Download 'client_secret_*.json' from the Cloud Console dialog\n     and save it to: {}\n     Then run: gws auth login\n\n   Option C \u{2014} Re-run setup interactively (recommended for first-time setup):\n     gws auth setup\n\nNote: The redirect URI used by gws is http://localhost (auto-negotiated port).\nDesktop app clients do not require you to register a redirect URI manually.",
        config.display()
    )
}

/// Ask for the client made in the console and save it.
fn save_typed_client(env: &Env<'_>, dir: &Path, project: &str) -> Result<(), Stop> {
    prompt::say(&format!(
        "\nManual OAuth client setup required.\n\nStep A \u{2014} Consent screen (if not configured):\nhttps://console.cloud.google.com/apis/credentials/consent?project={project}\n\u{2192} User Type: External, then save through all screens.\n\nStep B \u{2014} Create an OAuth client:\nhttps://console.cloud.google.com/apis/credentials?project={project}\n\u{2192} 'Create Credentials' \u{2192} 'OAuth client ID'\n\u{2192} Application type: Desktop app\n\u{2192} Redirect URI: http://localhost (auto-negotiated; no manual entry needed)\n\nCopy the Client ID and Client Secret from the dialog, then paste them below.\n"
    ));
    let ask = |what: &str| {
        let value = prompt::line(&format!("OAuth {what} (q to cancel): "))
            .filter(|v| v != "q")
            .ok_or_else(cancelled)?;
        if value.is_empty() {
            return Err(invalid(format!("{what} cannot be empty")));
        }
        Ok(value)
    };
    let id = ask("Client ID")?;
    let secret = ask("Client Secret")?;
    login::save_client(env, dir, &id, &secret, project)
        .ok_or_else(|| invalid("Failed to save client config: the file cannot be written"))
}

fn wants_login() -> bool {
    loop {
        let Some(answer) = prompt::line("Run `gws auth login` now? [Y/n]: ") else {
            return false;
        };
        match answer.to_ascii_lowercase().as_str() {
            "" | "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => prompt::say("Please answer 'y' or 'n'.\n"),
        }
    }
}

struct Report {
    account: String,
    project: String,
    enabled: Enabled,
}

/// The five steps. A dry run prints its preview at the fourth.
fn steps(env: &Env<'_>, dir: &Path, options: &Options, asking: bool) -> Result<Report, Stop> {
    let gcloud = Gcloud::find(env).filter(|g| {
        g.plain(&["version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    let gcloud = gcloud.ok_or_else(|| {
        invalid("gcloud CLI not found. Install it from https://cloud.google.com/sdk/docs/install")
    })?;
    if !asking {
        prompt::say("Step 1/6: Checking for gcloud CLI...\n  \u{2713} gcloud CLI found\n");
    }
    let account = account_step(&gcloud, asking)?;
    let project = project_step(&gcloud, options, asking, &account)?;
    let ids = if asking {
        choose_apis(&gcloud, &project)?
    } else {
        APIS.iter()
            .map(|(a, _)| format!("{a}.googleapis.com"))
            .collect()
    };

    if options.dry_run {
        prompt::say(&format!("Step 4/5: Would enable {} APIs:\n", ids.len()));
        for id in &ids {
            prompt::say(&format!("  - {id}\n"));
        }
        prompt::say("Step 5/5: Would configure OAuth credentials (Consent + Client)\n\n");
        let mut out = Vec::new();
        field(&mut out, "status", "dry_run");
        field(
            &mut out,
            "message",
            "No changes were made. Run `gws auth login` to authenticate.",
        );
        field(&mut out, "account", &account);
        field(&mut out, "project", &project);
        let ids = ids.into_iter().map(Json::Str).collect();
        out.push(("apis_would_enable".into(), Json::Array(ids)));
        crate::sys::write_all(1, pretty(Json::Object(out)).as_bytes());
        return Ok(Report {
            account,
            project,
            enabled: Enabled::default(),
        });
    }

    let enabled = enable(&gcloud, &project, &ids);
    if !enabled.failed.is_empty() {
        prompt::say("\n");
        for (api, complaint) in &enabled.failed {
            prompt::say(&format!(
                "  \u{26a0}  {api} \u{2014} {}\n",
                printable(complaint)
            ));
        }
        prompt::say("\n");
    }

    let token = gcloud
        .lines(&["auth", "print-access-token"])
        .ok_or_else(|| {
            denied("Failed to get gcloud access token. Run `gcloud auth login` first.")
        })?;
    consent(env, &project, token.trim(), &account)?;
    if !asking {
        return Err(invalid(manual_instructions(
            &project,
            &dir.join("client_secret.json"),
        )));
    }
    save_typed_client(env, dir, &project)?;
    Ok(Report {
        account,
        project,
        enabled,
    })
}

pub(super) fn run(env: &Env<'_>, dir: &Path, options: &Options) -> Option<CliOutput> {
    let asking = !options.dry_run && prompt::attended(env, 0);
    // A login after the preview would ask too: decided before any output.
    let asks_later = options.login && prompt::attended(env, 0);
    if (asking || asks_later) && prompt::original(env) {
        return None;
    }
    if options.dry_run {
        prompt::say("\u{1f3c3} DRY RUN \u{2014} no changes will be made\n\n");
    }
    let report = match steps(env, dir, options, asking) {
        Ok(report) => report,
        Err(Stop(code, message)) => return Some(auth::failure(env, String::new(), code, &message)),
    };
    let offered = asking && !options.login && prompt::attended(env, 1);
    let then_login = options.login || (offered && wants_login());
    let message = if then_login {
        "Setup complete! Starting `gws auth login`..."
    } else {
        "Setup complete! Run `gws auth login` to authenticate."
    };

    let mut out = Vec::new();
    field(&mut out, "status", "success");
    field(&mut out, "message", message);
    field(&mut out, "account", &report.account);
    field(&mut out, "project", &report.project);
    let count = |n: usize| Json::Int(n as i64);
    out.push(("apis_enabled".into(), count(report.enabled.enabled)));
    out.push(("apis_skipped".into(), count(report.enabled.skipped)));
    let failed = report.enabled.failed.into_iter().map(|(api, error)| {
        let mut one = Vec::new();
        field(&mut one, "api", &api);
        field(&mut one, "error", &error);
        Json::Object(one)
    });
    out.push(("apis_failed".into(), Json::Array(failed.collect())));
    field(
        &mut out,
        "client_config",
        &dir.join("client_secret.json").display().to_string(),
    );
    crate::sys::write_all(1, pretty(Json::Object(out)).as_bytes());
    prompt::say(&format!("\n\u{2705} {message}\n"));

    if then_login {
        // As the original: a plain login, with its own questions.
        return Some(login::report(env, dir, &Default::default()));
    }
    Some(local(0, String::new(), String::new()))
}
