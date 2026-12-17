use std::process::Command;
const BIN: &str = env!("CARGO_BIN_EXE_rush");
#[test]
fn identity() {
    let out = Command::new(BIN)
        .args(["--version", "--json"])
        .output()
        .unwrap();
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("\"protocol_version\":2") && s.contains("\"git_sha\":"));
}
