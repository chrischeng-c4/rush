//! Issue #167: the third-party notices (`THIRD_PARTY_NOTICES`) and `rush --licenses`.
//!
//! The notices list every package that rush links into its executable, and every other
//! package of `Cargo.lock` with the reason it is not linked. These tests check the notices
//! against `Cargo.lock`, against `cargo tree -e normal` on four targets, and against the
//! license files of the packages in the Cargo registry. See docs/third-party-notices.md.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// A package of `Cargo.lock`, by name and version.
type Pkg = (String, String);

/// The targets that rush is built for: macOS and Linux, on x86_64 and aarch64.
const TARGETS: [&str; 4] = [
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
];

const LINKED_HEADING: &str = "## Linked packages";
const NOT_LINKED_HEADING: &str = "## Not linked";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn notices_text() -> String {
    read(&root().join("THIRD_PARTY_NOTICES"))
}

fn show(p: &Pkg) -> String {
    format!("{} {}", p.0, p.1)
}

/// Why a package of `Cargo.lock` is not in the executable on the targets above. A package
/// that is not linked but has no reason here stops the regeneration: a person decides.
fn not_linked_reason(name: &str) -> Option<&'static str> {
    match name {
        "cc" => Some(
            "A build-dependency of ring (build-dependencies only). It runs at build time, \
             and its code is not in the executable. The C objects that cc compiles for ring \
             belong to ring and are covered by its entry.",
        ),
        "find-msvc-tools" | "shlex" => Some(
            "A dependency of cc, which is a build-dependency of ring. It runs at build time \
             only, and its code is not in the executable.",
        ),
        "windows-sys" | "windows-targets" => {
            Some("Only for Windows targets. The macOS and Linux executables do not contain it.")
        }
        n if n.starts_with("windows_") => {
            Some("Only for Windows targets. The macOS and Linux executables do not contain it.")
        }
        "wasi" => Some(
            "Only for target_os = \"wasi\" (a getrandom dependency). The macOS and Linux \
             executables do not contain it.",
        ),
        _ => None,
    }
}

/// The packages of `Cargo.lock`, without rush itself.
fn lock_packages(lock: &str) -> BTreeSet<Pkg> {
    let mut out = BTreeSet::new();
    let mut name: Option<String> = None;
    for line in lock.lines() {
        if let Some(v) = line.strip_prefix("name = ") {
            name = Some(v.trim_matches('"').to_string());
        } else if let Some(v) = line.strip_prefix("version = ") {
            if let Some(n) = name.take() {
                if n != "rush" {
                    out.insert((n, v.trim_matches('"').to_string()));
                }
            }
        }
    }
    out
}

fn lock_file() -> BTreeSet<Pkg> {
    lock_packages(&read(&root().join("Cargo.lock")))
}

/// The packages that `cargo tree -e normal` reports for each target: the ones that rush
/// links into its executable. Build-dependencies are not in this list.
fn linked_by_target() -> BTreeMap<Pkg, BTreeSet<&'static str>> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut map: BTreeMap<Pkg, BTreeSet<&'static str>> = BTreeMap::new();
    for target in TARGETS {
        let out = common::command(&cargo)
            .current_dir(root())
            .args([
                "tree", "-e", "normal", "--prefix", "none", "--locked", "--target", target,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "cargo tree --target {target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut words = line.split_whitespace();
            let (Some(name), Some(version)) = (words.next(), words.next()) else {
                continue;
            };
            let Some(version) = version.strip_prefix('v') else {
                continue;
            };
            if name == "rush" {
                continue;
            }
            map.entry((name.to_string(), version.to_string()))
                .or_default()
                .insert(target);
        }
    }
    map
}

/// The sections of the notices: the linked packages, and the packages that are not linked
/// (with their reason), each with its text.
fn parse_notices(text: &str) -> (BTreeMap<Pkg, String>, BTreeMap<Pkg, String>) {
    let mut linked = BTreeMap::new();
    let mut not_linked = BTreeMap::new();
    let mut section: Option<bool> = None; // Some(true) = linked
    let mut current: Option<(bool, Pkg)> = None;
    let mut body = String::new();
    let mut flush = |current: &mut Option<(bool, Pkg)>, body: &mut String| {
        if let Some((is_linked, pkg)) = current.take() {
            if is_linked {
                linked.insert(pkg, std::mem::take(body));
            } else {
                not_linked.insert(pkg, std::mem::take(body));
            }
        }
        body.clear();
    };
    for line in text.lines() {
        if line == LINKED_HEADING {
            flush(&mut current, &mut body);
            section = Some(true);
        } else if line == NOT_LINKED_HEADING {
            flush(&mut current, &mut body);
            section = Some(false);
        } else if line.starts_with("## ") {
            flush(&mut current, &mut body);
            section = None;
        } else if let (Some(header), Some(is_linked)) = (line.strip_prefix("### "), section) {
            flush(&mut current, &mut body);
            let mut words = header.split_whitespace();
            if let (Some(name), Some(version)) = (words.next(), words.next()) {
                current = Some((is_linked, (name.to_string(), version.to_string())));
            }
        } else if current.is_some() {
            body.push_str(line);
            body.push('\n');
        }
    }
    flush(&mut current, &mut body);
    (linked, not_linked)
}

/// Every difference between the notices and the facts: `Cargo.lock`, the linked set from
/// `cargo tree`, and the reasons. An empty list means the notices are up to date.
fn check_notices(lock: &BTreeSet<Pkg>, linked: &BTreeSet<Pkg>, notices: &str) -> Vec<String> {
    let (linked_listed, not_linked_listed) = parse_notices(notices);
    let listed: BTreeSet<Pkg> = linked_listed.keys().cloned().collect();
    let mut problems = Vec::new();
    for p in linked.difference(&listed) {
        problems.push(format!("linked, but not in Linked packages: {}", show(p)));
    }
    for p in listed.difference(linked) {
        problems.push(format!(
            "in Linked packages, but cargo tree does not link it (or Cargo.lock does not have it): {}",
            show(p)
        ));
    }
    for p in lock {
        if !linked.contains(p) && !not_linked_listed.contains_key(p) {
            problems.push(format!("in Cargo.lock, but not listed: {}", show(p)));
        }
    }
    for (p, body) in &not_linked_listed {
        if !lock.contains(p) {
            problems.push(format!(
                "listed as not linked, but not in Cargo.lock: {}",
                show(p)
            ));
        } else if linked.contains(p) {
            problems.push(format!(
                "listed as not linked, but cargo tree links it: {}",
                show(p)
            ));
        }
        let has_reason = body
            .lines()
            .filter_map(|l| l.strip_prefix("Reason: "))
            .any(|r| !r.trim().is_empty());
        if !has_reason {
            problems.push(format!("no reason given: {}", show(p)));
        }
    }
    problems
}

/// The registry directory of a package: `$CARGO_HOME/registry/src/<index>/<name>-<version>`.
fn package_dir(pkg: &Pkg) -> PathBuf {
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cargo"));
    let src = cargo_home.join("registry/src");
    for index in std::fs::read_dir(&src).unwrap() {
        let dir = index.unwrap().path().join(format!("{}-{}", pkg.0, pkg.1));
        if dir.is_dir() {
            return dir;
        }
    }
    panic!(
        "{} is not in {}: run cargo fetch --locked",
        show(pkg),
        src.display()
    );
}

/// A field of the package's own Cargo.toml, such as `license` or `repository`.
fn manifest_field(dir: &Path, key: &str) -> Option<String> {
    let text = read(&dir.join("Cargo.toml"));
    let prefix = format!("{key} = \"");
    text.lines()
        .find_map(|l| l.strip_prefix(&prefix))
        .and_then(|v| v.strip_suffix('"'))
        .map(str::to_string)
}

fn is_license_file(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["LICENSE", "LICENCE", "COPYING", "NOTICE"]
        .iter()
        .any(|p| upper.starts_with(p))
}

/// The license files of a package, at any depth, sorted.
fn license_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_license_file)
            {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

/// The notices text for the packages of `Cargo.lock`. The license texts are copied from
/// the registry, unchanged.
fn render_notices(lock: &BTreeSet<Pkg>, linked: &BTreeMap<Pkg, BTreeSet<&'static str>>) -> String {
    let mut out = format!(
        "THIRD-PARTY NOTICES for rush {version}\n\
         \n\
         rush links the packages in \"Linked packages\" into its executable. Each license\n\
         text below is copied unchanged from the package's own files in the Cargo registry.\n\
         Do not edit this file by hand. After a dependency change, regenerate it with:\n\
         \n\
         \tcargo test --locked --test licenses -- --ignored regenerate_third_party_notices\n\
         \n\
         {LINKED_HEADING}\n\
         \n",
        version = env!("CARGO_PKG_VERSION"),
    );
    for (pkg, targets) in linked {
        let dir = package_dir(pkg);
        let repository = manifest_field(&dir, "repository").unwrap_or_else(|| "none".into());
        let license = manifest_field(&dir, "license")
            .unwrap_or_else(|| panic!("{}: no license in Cargo.toml", show(pkg)));
        let targets: Vec<&str> = targets.iter().copied().collect();
        out.push_str(&format!(
            "### {} {}\nSource: crates.io, repository: {repository}\nLicense: {license}\nLinked on: {}\n\n",
            pkg.0,
            pkg.1,
            targets.join(", ")
        ));
        let files = license_files(&dir);
        assert!(!files.is_empty(), "{}: no license file", show(pkg));
        for file in files {
            let rel = file.strip_prefix(&dir).unwrap().display().to_string();
            let content = read(&file);
            assert!(
                content.lines().all(|l| !l.starts_with('#')),
                "{}: {rel} has a line that starts with #, which the notices cannot hold",
                show(pkg)
            );
            out.push_str(&format!(
                "#### {}-{}/{rel}\n----- BEGIN LICENSE FILE -----\n{content}",
                pkg.0, pkg.1
            ));
            if !content.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("----- END LICENSE FILE -----\n\n");
        }
    }
    out.push_str(&format!("{NOT_LINKED_HEADING}\n\n"));
    let linked_set: BTreeSet<Pkg> = linked.keys().cloned().collect();
    for pkg in lock.difference(&linked_set) {
        let reason = not_linked_reason(&pkg.0).unwrap_or_else(|| {
            panic!(
                "{} is not linked, and has no reason: add it to not_linked_reason in tests/licenses.rs",
                show(pkg)
            )
        });
        out.push_str(&format!("### {} {}\nReason: {reason}\n\n", pkg.0, pkg.1));
    }
    out
}

/// The output of `rush --licenses`: rush's own license, then the notices.
fn expected_licenses_output() -> String {
    format!("{}\n{}", read(&root().join("LICENSE")), notices_text())
}

#[test]
fn licenses_flag_prints_rush_license_and_notices() {
    let out = common::command(common::RUSH)
        .arg("--licenses")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        expected_licenses_output()
    );
}

#[test]
fn licenses_flag_with_closed_stdout_ends_like_version() {
    // `rush --version` and the other output of rush: a closed pipe ends the process by
    // SIGPIPE (the default for the shell), without a message on stderr.
    let mut child = common::command(common::RUSH)
        .arg("--licenses")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.stderr.is_empty(), "stderr: {:?}", out.stderr);
    assert!(
        out.status.success() || out.status.signal() == Some(libc::SIGPIPE),
        "status: {:?}",
        out.status
    );
}

#[test]
fn notices_agree_with_cargo_lock_and_cargo_tree() {
    let lock = lock_file();
    let linked: BTreeSet<Pkg> = linked_by_target().into_keys().collect();
    let problems = check_notices(&lock, &linked, &notices_text());
    assert!(
        problems.is_empty(),
        "THIRD_PARTY_NOTICES is out of date (see docs/third-party-notices.md):\n{}",
        problems.join("\n")
    );
}

#[test]
fn a_dependency_change_without_notice_is_reported() {
    let notices = notices_text();
    let lock = lock_file();
    let linked: BTreeSet<Pkg> = linked_by_target().into_keys().collect();
    assert!(check_notices(&lock, &linked, &notices).is_empty());

    // A new linked dependency that the notices do not mention.
    let mut lock_added = lock.clone();
    lock_added.insert(("new-crate".into(), "1.0.0".into()));
    let mut linked_added = linked.clone();
    linked_added.insert(("new-crate".into(), "1.0.0".into()));
    let problems = check_notices(&lock_added, &linked_added, &notices);
    assert!(
        problems.iter().any(|p| p.contains("new-crate 1.0.0")),
        "{problems:?}"
    );

    // An upgrade: the lock has ring 0.17.15, the notices still say 0.17.14.
    let ring = |v: &str| ("ring".to_string(), v.to_string());
    let mut lock_upgraded = lock.clone();
    lock_upgraded.remove(&ring("0.17.14"));
    lock_upgraded.insert(ring("0.17.15"));
    let mut linked_upgraded = linked.clone();
    linked_upgraded.remove(&ring("0.17.14"));
    linked_upgraded.insert(ring("0.17.15"));
    let problems = check_notices(&lock_upgraded, &linked_upgraded, &notices);
    assert!(
        problems.iter().any(|p| p.contains("ring 0.17.15")),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|p| p.contains("ring 0.17.14")),
        "{problems:?}"
    );

    // A removal: untrusted is gone from the lock and the tree, but the notices keep it.
    let untrusted = ("untrusted".to_string(), "0.9.0".to_string());
    let mut lock_removed = lock.clone();
    lock_removed.remove(&untrusted);
    let mut linked_removed = linked.clone();
    linked_removed.remove(&untrusted);
    let problems = check_notices(&lock_removed, &linked_removed, &notices);
    assert!(
        problems.iter().any(|p| p.contains("untrusted 0.9.0")),
        "{problems:?}"
    );
}

#[test]
fn linked_packages_carry_their_license_files_unchanged() {
    let notices = notices_text();
    let (linked, _) = parse_notices(&notices);
    assert!(!linked.is_empty());
    for pkg in linked.keys() {
        let files = license_files(&package_dir(pkg));
        assert!(!files.is_empty(), "{}: no license file", show(pkg));
        for file in files {
            assert!(
                notices.contains(&read(&file)),
                "{}: {} is not copied unchanged",
                show(pkg),
                file.display()
            );
        }
    }
}

#[test]
fn ring_lists_all_of_its_license_files() {
    let (linked, _) = parse_notices(&notices_text());
    let ring = linked
        .iter()
        .find(|(p, _)| p.0 == "ring")
        .expect("ring is a linked package")
        .1;
    for file in [
        "LICENSE",
        "LICENSE-BoringSSL",
        "LICENSE-other-bits",
        "third_party/fiat/LICENSE",
        "src/polyfill/once_cell/LICENSE-APACHE",
        "src/polyfill/once_cell/LICENSE-MIT",
    ] {
        let header = format!("#### ring-0.17.14/{file}\n");
        assert!(ring.contains(&header), "ring: {file} is not listed");
    }
}

#[test]
#[ignore = "writes THIRD_PARTY_NOTICES: run it after a dependency change"]
fn regenerate_third_party_notices() {
    let lock = lock_file();
    let linked = linked_by_target();
    let text = render_notices(&lock, &linked);
    std::fs::write(root().join("THIRD_PARTY_NOTICES"), text).unwrap();
}
