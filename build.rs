fn main() {
    // The `libc` crate asks for libiconv, which rush does not use. Leaving it out
    // saves the dynamic loader some work every time the shell starts.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-dead_strip_dylibs");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
