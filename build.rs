fn main() {
    fn git(args: &[&str]) -> Option<String> {
        let out = std::process::Command::new("git").args(args).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
    for p in ["src", "Cargo.toml", "Cargo.lock", "tests", "build.rs"] {
        println!("cargo:rerun-if-changed={p}");
    }
    for f in [
        "HEAD",
        "index",
        "packed-refs",
        &git(&["symbolic-ref", "-q", "HEAD"]).unwrap_or_default(),
    ] {
        if !f.is_empty() {
            if let Some(p) = git(&["rev-parse", "--git-path", f]) {
                if std::path::Path::new(&p).exists() {
                    println!("cargo:rerun-if-changed={p}");
                }
            }
        }
    }
    let sha = git(&["rev-parse", "HEAD"]).unwrap_or_default();
    let dirty =
        git(&["--no-optional-locks", "status", "--porcelain"]).is_none_or(|s| !s.is_empty());
    println!("cargo:rustc-env=RUSH_SHA={sha}");
    println!("cargo:rustc-env=RUSH_DIRTY={dirty}");
    println!(
        "cargo:rustc-env=RUSH_BUILD_ID={}",
        if sha.is_empty() {
            "unknown".to_owned()
        } else if dirty {
            format!("{sha}-dirty")
        } else {
            sha
        }
    );

    // The `libc` crate asks for libiconv, which rush does not use. Leaving it out
    // saves the dynamic loader some work every time the shell starts.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-dead_strip_dylibs");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
