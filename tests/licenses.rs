//! Issue #167: the third-party notices (`THIRD_PARTY_NOTICES`) and `rush --licenses`.
//!
//! The notices list every package that rush links into its executable, every other
//! package of `Cargo.lock` with the reason it is not linked, the code that rush ported
//! or generated from other projects, and the Rust standard library. These tests check
//! the notices against `Cargo.lock`, against `cargo tree -e normal` on four targets, against
//! the license files in the Cargo registry and in `third_party/`, and against the files
//! of `src/` that are marked as ported. See docs/third-party-notices.md.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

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
const PORTED_HEADING: &str = "## Code ported from other projects";
const STD_HEADING: &str = "## Rust standard library";
const NOT_LINKED_HEADING: &str = "## Not linked";

/// Markers in the header of a source file that rush ported or generated from another project.
const PORTED_MARKERS: [&str; 4] = ["Ported ", "Generated from", "adapted from", "Copyright "];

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

/// The target of this test run, as one of `TARGETS`.
fn host_target() -> &'static str {
    match (cfg!(target_os = "macos"), cfg!(target_arch = "aarch64")) {
        (true, true) => "aarch64-apple-darwin",
        (true, false) => "x86_64-apple-darwin",
        (false, true) => "aarch64-unknown-linux-gnu",
        (false, false) => "x86_64-unknown-linux-gnu",
    }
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
/// links into its executable. Build-dependencies are not in this list. It runs once per
/// test binary, and every test reads the same result.
fn linked_map() -> &'static BTreeMap<Pkg, BTreeSet<&'static str>> {
    static LINKED: OnceLock<BTreeMap<Pkg, BTreeSet<&'static str>>> = OnceLock::new();
    LINKED.get_or_init(|| {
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
    })
}

fn linked_set() -> BTreeSet<Pkg> {
    linked_map().keys().cloned().collect()
}

/// The sections of the notices: the linked packages, and the packages that are not linked
/// (with their reason), each with its text. Other sections are not returned.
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
fn find_package_dir(pkg: &Pkg) -> Option<PathBuf> {
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cargo"));
    let src = cargo_home.join("registry/src");
    for index in std::fs::read_dir(&src).ok()? {
        let dir = index.ok()?.path().join(format!("{}-{}", pkg.0, pkg.1));
        if dir.is_dir() {
            return Some(dir);
        }
    }
    None
}

/// The registry directory of a package. When it is missing, `cargo fetch --locked` runs once
/// for the whole lock file, then the lookup is tried again. `None` if it is still missing.
fn package_dir(pkg: &Pkg) -> Option<PathBuf> {
    if let Some(dir) = find_package_dir(pkg) {
        return Some(dir);
    }
    static FETCHED: OnceLock<()> = OnceLock::new();
    FETCHED.get_or_init(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = common::command(&cargo)
            .current_dir(root())
            .args(["fetch", "--locked"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "cargo fetch --locked: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    });
    find_package_dir(pkg)
}

/// The registry directory of a package that the regeneration needs: it must exist.
fn required_package_dir(pkg: &Pkg) -> PathBuf {
    package_dir(pkg).unwrap_or_else(|| panic!("{} is not in the Cargo registry", show(pkg)))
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

/// Every file below `dir`, at any depth, sorted.
fn all_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

fn is_license_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_license_file)
}

/// The license files of a package, at any depth, sorted.
fn license_files(dir: &Path) -> Vec<PathBuf> {
    all_files(dir)
        .into_iter()
        .filter(|p| is_license_path(p))
        .collect()
}

/// The lines of the non-license files of a package that name their copyright holders:
/// a `Copyright` line, or a `Written by` attribution. Sorted and without duplicates.
fn source_attribution_lines(dir: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for path in all_files(dir) {
        if is_license_path(&path) {
            continue;
        }
        // A binary file has no lines of text to read.
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let t = line.trim();
            if t.contains("Copyright") || t.contains("Written by ") {
                out.insert(t.to_string());
            }
        }
    }
    out
}

/// Whether this target links the package. Only such a package must have its source in the
/// registry; a package that only another target links may be missing here.
fn linked_on_host(pkg: &Pkg) -> bool {
    linked_map()
        .get(pkg)
        .is_some_and(|targets| targets.contains(host_target()))
}

/// The text of a `## ` section of the notices, without its heading. Empty if it is missing.
fn section<'a>(text: &'a str, heading: &str) -> &'a str {
    let Some(start) = text.find(&format!("{heading}\n")) else {
        return "";
    };
    let rest = &text[start + heading.len() + 1..];
    match rest.find("\n## ") {
        Some(end) => &rest[..end],
        None => rest,
    }
}

/// The directories below `third_party/<kind>/`, sorted.
fn third_party_dirs(kind: &str) -> Vec<PathBuf> {
    let base = root().join("third_party").join(kind);
    let Ok(entries) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// The `files:` list of an ORIGIN file: one path of rush per line after the `files:` key.
fn origin_files(origin: &str) -> BTreeSet<String> {
    let mut in_files = false;
    let mut out = BTreeSet::new();
    for line in origin.lines() {
        if in_files {
            if !line.trim().is_empty() {
                out.insert(line.trim().to_string());
            }
        } else if line == "files:" {
            in_files = true;
        }
    }
    out
}

/// The paths of rush that the notices list under "Code ported from other projects".
fn listed_ported_files(notices: &str) -> BTreeSet<String> {
    section(notices, PORTED_HEADING)
        .lines()
        .filter_map(|l| l.strip_prefix("  "))
        .filter(|l| l.starts_with("src/"))
        .map(str::to_string)
        .collect()
}

/// The files of `src/` whose header marks them as ported or generated from another project.
fn marked_src_files() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for path in all_files(&root().join("src")) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let head: String = text.lines().take(12).collect::<Vec<_>>().join("\n");
        if PORTED_MARKERS.iter().any(|m| head.contains(m)) {
            out.insert(path.strip_prefix(root()).unwrap().display().to_string());
        }
    }
    out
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
        format!("{}\n{}", read(&root().join("LICENSE")), notices_text())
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
    let problems = check_notices(&lock_file(), &linked_set(), &notices_text());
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
    let linked = linked_set();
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
        let Some(dir) = package_dir(pkg) else {
            assert!(
                !linked_on_host(pkg),
                "{} is linked on this target, but its source is missing",
                show(pkg)
            );
            eprintln!(
                "skipped {}: not linked on this target, and not in the registry",
                show(pkg)
            );
            continue;
        };
        let files = license_files(&dir);
        assert!(!files.is_empty(), "{}: no license file", show(pkg));
        for file in files {
            assert!(
                notices.contains(&read(&file)),
                "{}: {} is not copied unchanged",
                show(pkg),
                file.display()
            );
        }
        for line in source_attribution_lines(&dir) {
            assert!(
                notices.contains(&line),
                "{}: copyright line not in the notices: {line}",
                show(pkg)
            );
        }
    }
}

#[test]
fn ring_notice_names_the_copyright_holders_of_its_headers() {
    let (linked, _) = parse_notices(&notices_text());
    let ring = linked
        .iter()
        .find(|(p, _)| p.0 == "ring")
        .expect("ring is a linked package")
        .1;
    for holder in [
        "Intel Corporation",
        "Google Inc.",
        "The OpenSSL Project Authors",
        "Andy Polyakov",
    ] {
        assert!(
            ring.contains(holder),
            "ring: no copyright line for {holder}"
        );
    }
    assert!(
        ring.contains("Copyright (c) 2014, Intel Corporation"),
        "ring: the ISC Intel line is missing"
    );
    assert!(
        ring.contains("Copyright (c) 2014, Google Inc."),
        "ring: the ISC Google line is missing"
    );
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
fn header_has_no_rush_version() {
    // A version in the header would be stale after the next release.
    let notices = notices_text();
    let version = env!("CARGO_PKG_VERSION");
    assert!(
        !notices.lines().next().unwrap_or_default().contains(version),
        "the first line names the version {version}"
    );
}

#[test]
fn notices_end_with_a_single_newline() {
    let notices = notices_text();
    assert!(notices.ends_with('\n'));
    assert!(
        !notices.ends_with("\n\n"),
        "the notices end with a blank line"
    );
}

#[test]
fn ported_source_files_are_listed() {
    let notices = notices_text();
    let marked = marked_src_files();
    assert!(!marked.is_empty(), "no src file is marked as ported");
    let listed = listed_ported_files(&notices);
    for file in &marked {
        assert!(
            listed.contains(file),
            "{file} is marked as ported, but it is not listed under \"{PORTED_HEADING}\""
        );
    }
    for file in &listed {
        assert!(
            root().join(file).is_file(),
            "{file} is listed under \"{PORTED_HEADING}\", but it does not exist"
        );
    }
}

#[test]
fn ported_listing_matches_the_origin_manifests() {
    let notices = notices_text();
    let listed = listed_ported_files(&notices);
    let dirs = third_party_dirs("ported");
    assert!(!dirs.is_empty(), "no third_party/ported/<source> directory");
    let mut from_origin = BTreeSet::new();
    for dir in dirs {
        assert!(
            dir.join("LICENSE").is_file(),
            "{}: no LICENSE",
            dir.display()
        );
        from_origin.extend(origin_files(&read(&dir.join("ORIGIN"))));
    }
    assert_eq!(listed, from_origin);
}

#[test]
fn third_party_license_files_are_copied_unchanged() {
    let notices = notices_text();
    for kind in ["ported", "rust-std"] {
        for dir in third_party_dirs(kind) {
            for file in license_files(&dir) {
                assert!(
                    notices.contains(&read(&file)),
                    "{} is not copied unchanged",
                    file.display()
                );
            }
        }
    }
}

#[test]
fn rust_std_notice_is_for_the_pinned_toolchain() {
    let toolchain = read(&root().join("rust-toolchain.toml"));
    let channel = toolchain
        .lines()
        .find_map(|l| l.strip_prefix("channel = \""))
        .and_then(|v| v.strip_suffix('"'))
        .expect("channel in rust-toolchain.toml");
    assert!(
        root().join("third_party/rust-std").join(channel).is_dir(),
        "no third_party/rust-std/{channel}"
    );
    let body = section(&notices_text(), STD_HEADING).to_string();
    assert!(
        body.contains(&format!("#### rust-std-{channel}/LICENSE-APACHE\n")),
        "the Apache license for {channel} is not listed under \"{STD_HEADING}\""
    );
    assert!(
        body.contains(&format!("#### rust-std-{channel}/LICENSE-MIT\n")),
        "the MIT license for {channel} is not listed under \"{STD_HEADING}\""
    );
}

/// The `third_party/rust-std-deps/<channel>/` directories: the packages that the standard
/// library links, and its Unicode data. Each has an `ORIGIN` file and its license files.
fn std_dep_dirs() -> Vec<PathBuf> {
    let channel = pinned_channel();
    let base = root().join("third_party/rust-std-deps").join(&channel);
    assert!(
        base.is_dir(),
        "no third_party/rust-std-deps/{channel}: list the packages that the standard library \
         {channel} links (docs/third-party-notices.md, 3.1)"
    );
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&base)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn pinned_channel() -> String {
    read(&root().join("rust-toolchain.toml"))
        .lines()
        .find_map(|l| l.strip_prefix("channel = \""))
        .and_then(|v| v.strip_suffix('"'))
        .expect("channel in rust-toolchain.toml")
        .to_string()
}

/// The output of a `rustc` of the pinned toolchain. The tests do not use the network: when
/// the toolchain is not installed, they fail with this message and do not pass.
fn rustc(args: &[&str]) -> String {
    let out = common::command("rustc")
        .args(args)
        .current_dir(root())
        .output()
        .unwrap_or_else(|e| {
            panic!("rustc cannot run ({e}): the standard library notices are checked against the toolchain")
        });
    assert!(out.status.success(), "rustc {args:?} failed");
    String::from_utf8(out.stdout).unwrap()
}

/// The `crate name -> version seen in the rlib` of the standard library of the toolchain,
/// for every rlib that is not a package of the Rust tree itself. The version is `None` when
/// neither its own rlib nor the one of `std` carries a `/rust/deps/<name>-<version>` path.
fn toolchain_std_packages() -> BTreeMap<String, Option<String>> {
    // Packages of the Rust tree: covered by the license of Rust, not listed one by one.
    // `getopts`, `test`, `proc_macro`, `profiler_builtins` and `rustc_literal_escaper` are in
    // the toolchain, but an ordinary program does not link them.
    const IN_TREE: [&str; 16] = [
        "alloc",
        "core",
        "std",
        "std_detect",
        "panic_abort",
        "panic_unwind",
        "unwind",
        "sysroot",
        "rustc_std_workspace_alloc",
        "rustc_std_workspace_core",
        "rustc_std_workspace_std",
        "getopts",
        "test",
        "proc_macro",
        "profiler_builtins",
        "rustc_literal_escaper",
    ];
    let sysroot = rustc(&["--print", "sysroot"]);
    let verbose = rustc(&["-vV"]);
    let host = verbose
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .expect("host in rustc -vV");
    let lib = Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(host)
        .join("lib");
    assert!(
        lib.is_dir(),
        "{} is not a directory: install the pinned toolchain (rust-toolchain.toml) to check the standard library notices",
        lib.display()
    );
    let mut rlibs: BTreeMap<String, String> = BTreeMap::new();
    for entry in std::fs::read_dir(&lib).unwrap() {
        let path = entry.unwrap().path();
        let Some(file) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = file
            .strip_prefix("lib")
            .and_then(|f| f.strip_suffix(".rlib"))
        else {
            continue;
        };
        let name = stem.rsplit_once('-').map_or(stem, |(n, _)| n).to_string();
        let bytes = std::fs::read(&path).unwrap();
        rlibs.insert(name, String::from_utf8_lossy(&bytes).into_owned());
    }
    let std_rlib = rlibs.get("std").expect("the rlib of std").clone();
    rlibs
        .into_iter()
        .filter(|(name, _)| !IN_TREE.contains(&name.as_str()))
        .map(|(name, own)| {
            let version =
                version_in_rlib(&own, &name).or_else(|| version_in_rlib(&std_rlib, &name));
            (name, version)
        })
        .collect()
}

/// The version in the first `/rust/deps/<name>-<version>` path of an rlib.
fn version_in_rlib(text: &str, name: &str) -> Option<String> {
    [name.replace('_', "-"), name.to_string()]
        .iter()
        .find_map(|n| {
            let prefix = format!("/rust/deps/{n}-");
            let at = text.find(&prefix)? + prefix.len();
            let v: String = text[at..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            Some(v.trim_end_matches('.').to_string()).filter(|v| !v.is_empty())
        })
}

#[test]
fn rust_std_notice_matches_the_installed_toolchain() {
    let channel = pinned_channel();
    let verbose = rustc(&["-vV"]);
    let release = verbose
        .lines()
        .find_map(|l| l.strip_prefix("release: "))
        .expect("release in rustc -vV");
    let commit = verbose
        .lines()
        .find_map(|l| l.strip_prefix("commit-hash: "))
        .expect("commit-hash in rustc -vV");
    assert_eq!(
        release, channel,
        "rustc is {release}, rust-toolchain.toml pins {channel}"
    );
    let origin = read(
        &root()
            .join("third_party/rust-std")
            .join(&channel)
            .join("ORIGIN"),
    );
    let fields = origin_fields(&origin);
    assert_eq!(
        field(&fields, "commit"),
        commit,
        "third_party/rust-std/{channel}/ORIGIN is for another commit than the toolchain's rustc"
    );
    assert_eq!(field(&fields, "version"), channel);
    for dir in std_dep_dirs() {
        let fields = origin_fields(&read(&dir.join("ORIGIN")));
        assert_eq!(
            field(&fields, "toolchain"),
            channel,
            "{} is for another toolchain",
            dir.display()
        );
    }
}

#[test]
fn rust_std_packages_agree_with_the_toolchain() {
    let installed = toolchain_std_packages();
    let mut listed: BTreeMap<String, String> = BTreeMap::new();
    for dir in std_dep_dirs() {
        let fields = origin_fields(&read(&dir.join("ORIGIN")));
        if field(&fields, "kind") != "crate" {
            continue;
        }
        listed.insert(
            field(&fields, "project").replace('-', "_"),
            field(&fields, "version"),
        );
    }
    let installed_names: BTreeSet<&String> = installed.keys().collect();
    let listed_names: BTreeSet<&String> = listed.keys().collect();
    assert_eq!(
        installed_names, listed_names,
        "the packages in the rlibs of the toolchain's standard library and the packages in third_party/rust-std-deps differ"
    );
    for (name, seen) in &installed {
        match seen {
            Some(seen) => assert_eq!(
                &listed[name], seen,
                "{name}: the rlib of the toolchain has version {seen}"
            ),
            // docs/third-party-notices.md, 3.1: compared with library/Cargo.lock by hand.
            None => assert!(
                ["adler2", "compiler_builtins"].contains(&name.as_str()),
                "{name}: no rlib of the toolchain shows its version, so it is not checked"
            ),
        }
    }
}

/// A changed `License:` or `Copyright:` line is a difference too, not only a license text.
#[test]
fn rust_std_section_is_the_output_of_the_generator() {
    let notices = notices_text();
    let mut expected = String::new();
    push_std_section(&mut expected);
    let expected = expected
        .strip_prefix(STD_HEADING)
        .expect("the heading")
        .trim();
    let actual = section(&notices, STD_HEADING);
    let actual = actual.strip_prefix(STD_HEADING).unwrap_or(actual).trim();
    if let Some((a, e)) = actual.lines().zip(expected.lines()).find(|(a, e)| a != e) {
        panic!("THIRD_PARTY_NOTICES has {a:?}, the generator gives {e:?}: regenerate it");
    }
    assert!(
        actual == expected,
        "the standard library section has another length than the generator's output: regenerate it"
    );
}

/// Code inside the standard library with other copyright holders: the math functions of
/// `compiler_builtins` (libm, in part from musl), `library/backtrace`, and `sync/mpmc`.
#[test]
fn rust_std_notice_names_the_holders_of_the_code_inside_its_packages() {
    let notices = notices_text();
    let body = section(&notices, STD_HEADING);
    for line in [
        "Copyright (c) 2018 Jorge Aparicio",
        "Copyright © 2005-2020 Rich Felker, et al.",
        "Copyright © 1993,2004 Sun Microsystems",
        "Copyright (c) 2014 Alex Crichton",
        "2019 The Crossbeam Project Developers",
        "Copyright 2016 The rust-dwarf Developers",
        "Copyright (c) 2021-2022 Alexei Sibidanov",
        "Copyright (c) 2022 Alexei Sibidanov",
    ] {
        assert!(body.contains(line), "the notices lack {line:?}");
    }
    for heading in [
        "compiler_builtins-0.1.160/LICENSE-LIBM.txt",
        "backtrace-0.3.76/LICENSE-MIT",
    ] {
        assert!(
            body.contains(&format!("#### rust-std-dep-{heading}\n")),
            "the notices lack {heading}"
        );
    }
}

#[test]
fn rust_std_dependencies_carry_their_license_files_and_copyright() {
    let notices = notices_text();
    let body = section(&notices, STD_HEADING).to_string();
    for dir in std_dep_dirs() {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let fields = origin_fields(&read(&dir.join("ORIGIN")));
        for key in [
            "project",
            "version",
            "kind",
            "source",
            "license",
            "copyright",
            "toolchain",
        ] {
            assert!(fields.contains_key(key), "{name}: ORIGIN has no {key}:");
        }
        let files = license_files(&dir);
        assert!(!files.is_empty(), "{name}: no license file");
        let all: String = files.iter().map(|f| read(f)).collect();
        for line in field(&fields, "copyright").split(" | ") {
            assert!(
                all.contains(line),
                "{name}: the copyright line {line:?} is not in its license files"
            );
        }
        let heading = format!(
            "### {} {} (Rust standard library dependency)\n",
            field(&fields, "project"),
            field(&fields, "version")
        );
        assert!(
            body.contains(&heading),
            "{name}: no \"{}\" in the notices",
            heading.trim()
        );
        for file in files {
            let rel = file.strip_prefix(&dir).unwrap().display().to_string();
            assert!(
                body.contains(&format!("#### rust-std-dep-{name}/{rel}\n")),
                "{name}: {rel} is not listed under \"{STD_HEADING}\""
            );
            assert!(
                body.contains(&read(&file)),
                "{name}: {rel} is not copied unchanged"
            );
        }
    }
}

#[test]
fn rust_std_notice_covers_the_unicode_data_and_the_expected_packages() {
    let dirs = std_dep_dirs();
    let names: BTreeSet<String> = dirs
        .iter()
        .map(|d| d.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    for expected in [
        "addr2line",
        "adler2",
        "cfg-if",
        "compiler_builtins",
        "gimli",
        "hashbrown",
        "libc",
        "memchr",
        "miniz_oxide",
        "object",
        "rustc-demangle",
    ] {
        assert!(
            names.iter().any(|n| n.starts_with(&format!("{expected}-"))),
            "{expected} is not listed"
        );
    }
    let unicode = dirs
        .into_iter()
        .find(|d| {
            d.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("unicode-data")
        })
        .expect("unicode-data directory");
    let license = read(&unicode.join("LICENSE-UNICODE-3.0"));
    assert!(
        license.contains("UNICODE LICENSE V3"),
        "not the Unicode-3.0 text"
    );
    let fields = origin_fields(&read(&unicode.join("ORIGIN")));
    assert_eq!(field(&fields, "license"), "Unicode-3.0");
    assert!(field(&fields, "copyright").contains("1991-2024 Unicode, Inc"));
}

#[test]
fn gws_test_fixtures_carry_the_apache_license() {
    let fixture = root().join("tests/fixtures/google/gws-cli/LICENSE");
    let ported = root().join("third_party/ported/googleworkspace-cli-0.22.5/LICENSE");
    assert_eq!(
        read(&fixture),
        read(&ported),
        "tests/fixtures/google/gws-cli/LICENSE is missing or differs from third_party/ported"
    );
}

#[test]
fn workspace_rs_is_marked_and_listed_as_ported() {
    let path = "src/google/workspace.rs";
    let head: String = read(&root().join(path))
        .lines()
        .take(12)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        head.contains("Ported in part from gws"),
        "{path} has no source mark"
    );
    let origin = read(&root().join("third_party/ported/googleworkspace-cli-0.22.5/ORIGIN"));
    assert!(
        origin_files(&origin).contains(path),
        "{path} is not in the ORIGIN file"
    );
}

#[test]
fn docs_state_the_limits_of_the_ported_file_check() {
    let docs = read(&root().join("docs/third-party-notices.md"));
    for sentence in ["測試只能偵測有標示來源的檔案", "所有列出的移植檔都已修改"]
    {
        assert!(
            docs.contains(sentence),
            "docs/third-party-notices.md lacks: {sentence}"
        );
    }
}

#[test]
fn not_linked_packages_have_their_reason_in_the_notices() {
    let (_, not_linked) = parse_notices(&notices_text());
    for pkg in not_linked.keys() {
        assert!(
            not_linked_reason(&pkg.0).is_some(),
            "{} has no reason in tests/licenses.rs",
            show(pkg)
        );
    }
}

#[test]
#[ignore = "writes THIRD_PARTY_NOTICES: run it after a dependency change"]
fn regenerate_third_party_notices() {
    let lock = lock_file();
    let text = render_notices(&lock, linked_map());
    std::fs::write(root().join("THIRD_PARTY_NOTICES"), text).unwrap();
}

/// The fields of an ORIGIN file: the `key: value` lines before `files:`. A line that starts
/// with two spaces continues the value of the key before it.
fn origin_fields(origin: &str) -> BTreeMap<String, String> {
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut last: Option<String> = None;
    for line in origin.lines() {
        if line == "files:" {
            break;
        }
        if let (Some(key), Some(value)) = (last.as_ref(), line.strip_prefix("  ")) {
            let v = fields.get_mut(key).unwrap();
            v.push(' ');
            v.push_str(value);
        } else if let Some((key, value)) = line.split_once(": ") {
            fields.insert(key.to_string(), value.to_string());
            last = Some(key.to_string());
        }
    }
    fields
}

/// A required field of an ORIGIN file.
fn field(fields: &BTreeMap<String, String>, key: &str) -> String {
    fields
        .get(key)
        .unwrap_or_else(|| panic!("ORIGIN has no {key}:"))
        .clone()
}

/// The license files of a directory, each as a block that holds the text unchanged.
fn push_license_blocks(out: &mut String, label: &str, dir: &Path) {
    for file in license_files(dir) {
        let rel = file.strip_prefix(dir).unwrap().display().to_string();
        let content = read(&file);
        assert!(
            content.lines().all(|l| !l.starts_with('#')),
            "{label}: {rel} has a line that starts with #, which the notices cannot hold"
        );
        out.push_str(&format!(
            "#### {label}/{rel}\n----- BEGIN LICENSE FILE -----\n{content}"
        ));
        if !content.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("----- END LICENSE FILE -----\n\n");
    }
}

/// The section of the code that rush ported or generated from other projects, from
/// `third_party/ported/<source>/ORIGIN`.
fn push_ported_section(out: &mut String) {
    out.push_str(&format!("{PORTED_HEADING}\n\n"));
    for dir in third_party_dirs("ported") {
        let origin = read(&dir.join("ORIGIN"));
        let fields = origin_fields(&origin);
        out.push_str(&format!(
            "### {}\nSource: {}\nCopyright: {}\nLicense: {}\nNotice file: {}\nChanges: {}\nFiles in rush:\n",
            field(&fields, "project"),
            field(&fields, "source"),
            field(&fields, "copyright"),
            field(&fields, "license"),
            field(&fields, "notice-file"),
            field(&fields, "modifications"),
        ));
        for file in origin_files(&origin) {
            out.push_str(&format!("  {file}\n"));
        }
        out.push('\n');
        let label = dir.file_name().unwrap().to_string_lossy().into_owned();
        push_license_blocks(out, &label, &dir);
    }
}

/// The section of the Rust standard library, from `third_party/rust-std/<version>/ORIGIN`.
fn push_std_section(out: &mut String) {
    out.push_str(&format!("{STD_HEADING}\n\n"));
    for dir in third_party_dirs("rust-std") {
        let fields = origin_fields(&read(&dir.join("ORIGIN")));
        out.push_str(&format!(
            "### Rust standard library {}\nSource: {}\nCopyright: {}\nLicense: {}\nLinked into: every rush executable, statically\nChanges: {}\n\n",
            field(&fields, "version"),
            field(&fields, "source"),
            field(&fields, "copyright"),
            field(&fields, "license"),
            field(&fields, "modifications"),
        ));
        let version = field(&fields, "version");
        push_license_blocks(out, &format!("rust-std-{version}"), &dir);
        push_std_dependencies(out, &version);
    }
}

/// The packages that the standard library links and its Unicode data, from
/// `third_party/rust-std-deps/<version>/<name>-<version>/`.
fn push_std_dependencies(out: &mut String, std_version: &str) {
    let base = root().join("third_party/rust-std-deps").join(std_version);
    let Ok(entries) = std::fs::read_dir(&base) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let fields = origin_fields(&read(&dir.join("ORIGIN")));
        let mut copyright = field(&fields, "copyright").replace(" | ", "; ");
        // A copyright line in a source file that the license files do not have.
        if let Some(line) = fields.get("source-copyright") {
            copyright.push_str(&format!("; {line}"));
        }
        out.push_str(&format!(
            "### {} {} (Rust standard library dependency)\nSource: {}\nCopyright: {}\nLicense: {}\nLinked into: {}\nChanges: {}\n\n",
            field(&fields, "project"),
            field(&fields, "version"),
            field(&fields, "source"),
            copyright,
            field(&fields, "license"),
            field(&fields, "linked-by"),
            field(&fields, "modifications"),
        ));
        push_license_blocks(out, &format!("rust-std-dep-{name}"), &dir);
    }
}

/// The notices text for the packages of `Cargo.lock`, the code from other projects and the
/// Rust standard library. Each license text is copied unchanged from the registry or from
/// `third_party/`.
fn render_notices(lock: &BTreeSet<Pkg>, linked: &BTreeMap<Pkg, BTreeSet<&'static str>>) -> String {
    let mut out = format!(
        "THIRD-PARTY NOTICES for rush\n\
         \n\
         rush links the packages in \"Linked packages\" into its executable. Each license\n\
         text below is copied unchanged from the package's own files in the Cargo registry,\n\
         or from third_party/. Do not edit this file by hand. After a dependency change,\n\
         or a change of third_party/, regenerate it with:\n\
         \n\
         \tcargo test --locked --test licenses -- --ignored regenerate_third_party_notices\n\
         \n\
         {LINKED_HEADING}\n\
         \n"
    );
    for (pkg, targets) in linked {
        let dir = required_package_dir(pkg);
        let repository = manifest_field(&dir, "repository").unwrap_or_else(|| "none".into());
        let license = manifest_field(&dir, "license")
            .unwrap_or_else(|| panic!("{}: no license in Cargo.toml", show(pkg)));
        let targets: Vec<&str> = targets.iter().copied().collect();
        out.push_str(&format!(
            "### {} {}\nSource: crates.io, repository: {repository}\nLicense: {license}\nLinked on: {}\n",
            pkg.0,
            pkg.1,
            targets.join(", ")
        ));
        let attribution = source_attribution_lines(&dir);
        if !attribution.is_empty() {
            if pkg.0 == "ring" {
                out.push_str(
                    "Note: some source files carry their copyright notice and license terms in the \
                     file header, not in the license files below: Intel, Google, OpenSSL Project \
                     Authors and Andy Polyakov. Their lines are listed here.\n",
                );
            }
            out.push_str("Copyright lines in the package's source files:\n");
            for line in attribution {
                out.push_str(&format!("  {line}\n"));
            }
        }
        out.push('\n');
        push_license_blocks(&mut out, &format!("{}-{}", pkg.0, pkg.1), &dir);
    }
    push_ported_section(&mut out);
    push_std_section(&mut out);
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
    // One newline at the end, and no blank line after it.
    format!("{}\n", out.trim_end())
}
