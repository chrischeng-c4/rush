//! gws 0.22.5 loads the first `.env` found from its current directory upwards.
//! Native reads must hand any such file that may configure gws to the original
//! command. The "original" here is a stand-in script in a temporary HOME.
use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

const LIST: &str = "gws drive files list";
const SCHEMA: &str = "gws schema drive.files.list";
const SETTING: &str = "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE=projects/p/templates/t\n";

struct Project {
    mock: Mock,
    /// `<HOME>/outer`
    outer: PathBuf,
    /// `<HOME>/outer/inner`, the usual working directory.
    inner: PathBuf,
}

impl Project {
    fn start(tag: &str) -> Option<Self> {
        let mock = Mock::start(tag)?;
        drive_cache(&mock.dir);
        let bin = mock.dir.join("google-cloud-sdk/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("gws"), "#!/bin/sh\necho external\n").unwrap();
        fs::set_permissions(bin.join("gws"), fs::Permissions::from_mode(0o755)).unwrap();
        let outer = mock.dir.join("outer");
        let inner = outer.join("inner");
        fs::create_dir_all(&inner).unwrap();
        Some(Project { mock, outer, inner })
    }

    fn output(&self, cwd: &Path, cmd: &str) -> String {
        let bin = self.mock.dir.join("google-cloud-sdk/bin");
        let out = self
            .mock
            .client(rush_bin())
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env_remove("RUSH_TOOL_STRICT")
            .current_dir(cwd)
            .args(["-c", cmd])
            .output()
            .unwrap();
        assert!(out.status.success(), "{cmd}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    #[track_caller]
    fn external(&self, cwd: &Path, cmd: &str) {
        let sent = self.mock.log.lock().unwrap().len();
        assert_eq!(self.output(cwd, cmd), "external\n", "{cmd}");
        assert_eq!(self.mock.log.lock().unwrap().len(), sent, "{cmd}");
    }

    #[track_caller]
    fn native(&self, cwd: &Path, cmd: &str) {
        let out = self.output(cwd, cmd);
        let needle = if cmd.contains("schema") {
            "\"httpMethod\""
        } else {
            "報表"
        };
        assert!(out.contains(needle), "{cmd}: {out}");
    }
}

#[test]
fn dotenv_settings_in_the_working_directory_or_a_parent_use_the_original() {
    let Some(p) = Project::start("022-dotenv-find") else {
        return;
    };
    p.native(&p.inner, LIST);
    p.native(&p.inner, SCHEMA);
    for dir in [&p.inner, &p.outer] {
        let file = dir.join(".env");
        fs::write(&file, SETTING).unwrap();
        p.external(&p.inner, LIST);
        p.external(&p.inner, SCHEMA);
        fs::remove_file(file).unwrap();
    }
    p.native(&p.inner, LIST);
}

#[test]
fn dotenv_names_are_matched_in_any_case_and_unrelated_files_stay_native() {
    let Some(p) = Project::start("022-dotenv-names") else {
        return;
    };
    let file = p.inner.join(".env");
    for text in [
        "export gws_sanitize_template=x\n",
        "Google_Application_Credentials=/nowhere\n",
        "https_proxy=http://127.0.0.1:1\n",
        "Ssl_Cert_File=/nowhere\n",
    ] {
        fs::write(&file, text).unwrap();
        p.external(&p.inner, LIST);
    }
    // gws applies the lines it can parse even when other bytes are not UTF-8.
    fs::write(&file, b"GWS_SANITIZE_TEMPLATE=x\nNOTE=\xff\n").unwrap();
    p.external(&p.inner, LIST);
    fs::write(&file, "DATABASE_URL=postgres://localhost/app\nDEBUG=1\n").unwrap();
    p.native(&p.inner, LIST);
    p.native(&p.inner, SCHEMA);
}

#[test]
fn the_nearest_dotenv_wins() {
    let Some(p) = Project::start("022-dotenv-nearest") else {
        return;
    };
    fs::write(p.outer.join(".env"), SETTING).unwrap();
    fs::write(p.inner.join(".env"), "DEBUG=1\n").unwrap();
    p.native(&p.inner, LIST);
    p.external(&p.outer, LIST);
    fs::write(p.outer.join(".env"), "DEBUG=1\n").unwrap();
    fs::write(p.inner.join(".env"), SETTING).unwrap();
    p.external(&p.inner, LIST);
    p.native(&p.outer, LIST);
}

#[test]
fn dotenv_is_found_from_the_directory_the_command_runs_in() {
    let Some(p) = Project::start("022-dotenv-cd") else {
        return;
    };
    fs::write(p.inner.join(".env"), SETTING).unwrap();
    p.external(&p.outer, &format!("cd inner && {LIST}"));
    p.external(&p.outer, &format!("cd inner && {SCHEMA}"));
    p.native(&p.inner, &format!("cd .. && {LIST}"));
}

#[test]
fn a_dotenv_that_cannot_be_checked_uses_the_original() {
    let Some(p) = Project::start("022-dotenv-unsafe") else {
        return;
    };
    let file = p.inner.join(".env");

    fs::write(&file, "DEBUG=1\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    // A privileged user can read the file anyway.
    if fs::read(&file).is_err() {
        p.external(&p.inner, LIST);
        p.external(&p.inner, SCHEMA);
    }
    fs::remove_file(&file).unwrap();

    fs::write(&file, "#".repeat(2 * 1024 * 1024)).unwrap();
    p.external(&p.inner, LIST);
    fs::remove_file(&file).unwrap();

    fs::create_dir(&file).unwrap();
    p.external(&p.inner, LIST);
    fs::remove_dir(&file).unwrap();

    // A symlink loop: the file exists but cannot be examined.
    symlink(".env", &file).unwrap();
    p.external(&p.inner, LIST);
    fs::remove_file(&file).unwrap();

    // Without a working directory there is nowhere to look from.
    p.external(
        &p.outer,
        &format!("mkdir gone && cd gone && rmdir ../gone && {LIST}"),
    );

    // gws treats a dangling link as absent and keeps searching upwards.
    symlink("absent", &file).unwrap();
    p.native(&p.inner, LIST);
    fs::write(p.outer.join(".env"), SETTING).unwrap();
    p.external(&p.inner, LIST);
}
