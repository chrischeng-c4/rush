//! Behavioral integration tests for rush CLI modes, shims, builtins (`read`, `local`),
//! rollout snapshot status/shadow comparison, and piped text tools.

mod common;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

fn rush_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rush")
}

fn temp_dir(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rush-it-cov-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn cli_flags_read_local_and_piped_tools() {
    // `--help` and unknown flag handling
    let help = common::command(rush_bin()).arg("--help").output().unwrap();
    assert!(help.status.success());

    // `read` builtin with backslash escapes, line continuation, default `REPLY`, trailing IFS trim,
    // and `local` inside a function (with bare + assigned + invalid identifier)
    let script = r#"
read <<'EOF'
   hello\ world\
cont   
EOF
printf 'REPLY=%s\n' "$REPLY"
IFS=: read a b <<'EOF'
x\:y:rest:tail
EOF
printf 'AB=%s|%s\n' "$a" "$b"
f() {
  local x
  local y=42
  local 1bad 2>/dev/null || true
  printf 'LOC=%s|%s\n' "$x" "$y"
}
f
"#;
    let out = common::command(rush_bin())
        .args(["-c", script])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("REPLY=hello worldcont"));
    assert!(stdout.contains("AB=x:y|rest:tail"));
    assert!(stdout.contains("LOC=|42"));

    // Piped text tools: `tr [:upper:] [:lower:]`, `grep` on binary stdin, `tee` to file, `shasum -`
    let dir = temp_dir("pipes");
    let tee_out = dir.join("tee.txt");
    let pipe_script = format!(
        "printf 'ABC\\n' | tr '[:upper:]' '[:lower:]'; \
         printf 'a\\0match\\n' | grep match; \
         printf 'hi\\n' | tee '{}' >/dev/null; \
         printf 'abc' | shasum -a 256 -",
        tee_out.display()
    );
    let out = common::command(rush_bin())
        .args(["-c", &pipe_script])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("abc\n"));
    assert!(stdout.contains("Binary file (standard input) matches"));
    assert_eq!(std::fs::read_to_string(&tee_out).unwrap(), "hi\n");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rollout_status_snapshots_and_shadow_compare_mismatches() {
    let dir = temp_dir("rollout");
    let snap_dir = dir.join(".claude").join("shell-snapshots");
    std::fs::create_dir_all(&snap_dir).unwrap();
    let settings = dir.join(".claude").join("settings.json");

    // 1. Snapshot with no recognized grep function
    let snap1 = snap_dir.join("snapshot-zsh-1.sh");
    std::fs::write(&snap1, "# empty snapshot\n").unwrap();
    let out1 = common::command(rush_bin())
        .args(["agent", "status", "--settings"])
        .arg(&settings)
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert!(out1.status.success());
    assert!(String::from_utf8_lossy(&out1.stdout).contains("no recognized function grep"));

    // 2. Newer snapshot with unknown grep function body
    std::thread::sleep(std::time::Duration::from_millis(20));
    let snap2 = snap_dir.join("snapshot-zsh-2.sh");
    std::fs::write(&snap2, "function grep {\n  custom_grep \"$@\"\n}\n").unwrap();
    let out2 = common::command(rush_bin())
        .args(["agent", "status", "--settings"])
        .arg(&settings)
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert!(out2.status.success());
    assert!(String::from_utf8_lossy(&out2.stdout).contains("not known"));

    // 3. Shadow compare with bad zsh path (`zsh_spawn_failed`) + compare mismatch log fallback
    let cwd_file = dir.join("cwd.txt");
    let log_file = dir.join("cmp.log");
    let inv = format!(
        "eval 'echo hi 1>&2; false' < /dev/null && pwd -P >| {}",
        cwd_file.display()
    );
    let out3 = common::command(rush_bin())
        .args(["--agent-prefix", &inv])
        .env("HOME", &dir)
        .env("SHELL", "/no/such/dir/zsh")
        .env("RUSH_AGENT_COMPARE", "1")
        .env("RUSH_AGENT_COMPARE_LOG", &log_file)
        .output()
        .unwrap();
    assert_eq!(out3.status.code(), Some(1));
    let log_txt = std::fs::read_to_string(&log_file).unwrap();
    assert!(log_txt.contains("zsh_spawn_failed"));

    // 4. Shadow compare mismatch fallback to daemon dir when RUSH_AGENT_COMPARE_LOG unset
    let daemon_dir = dir.join("d");
    std::fs::create_dir_all(&daemon_dir).unwrap();
    let out4 = common::command(rush_bin())
        .args(["--agent-prefix", &inv])
        .env("HOME", &dir)
        .env("SHELL", "/no/such/dir/zsh")
        .env("RUSH_AGENT_COMPARE", "1")
        .env_remove("RUSH_AGENT_COMPARE_LOG")
        .env_remove("RUSH_AGENT_TRACE")
        .env("RUSH_DAEMON_DIR", &daemon_dir)
        .output()
        .unwrap();
    assert_eq!(out4.status.code(), Some(1));
    assert!(daemon_dir.join("compare-mismatch.log").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shim_and_agent_prefix_guard_and_positional_paths() {
    let dir = temp_dir("shim");
    let sh_link = dir.join("sh");
    let bash_link = dir.join("bash");
    let zsh_link = dir.join("zsh");
    symlink(rush_bin(), &sh_link).unwrap();
    symlink(rush_bin(), &bash_link).unwrap();
    symlink(rush_bin(), &zsh_link).unwrap();

    let sandbox = common::Sandbox::new(&dir);
    let victim = sandbox.victim.clone();
    let trash_dir = sandbox.home.join(".Trash");
    std::fs::create_dir_all(&trash_dir).unwrap();
    let protected_path = trash_dir.join("saved");
    std::fs::write(&protected_path, "keep-trash").unwrap();
    let protected = protected_path.display().to_string();

    // `sh -c -- 'echo $0 $1 $2' myname arg1 arg2`
    let out = common::command(&sh_link)
        .args(["-c", "--", "echo $0 $1 $2", "myname", "arg1", "arg2"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "myname arg1 arg2"
    );

    // Direct sh guard blocks: parse-error deny_text, direct deny, runtime deny
    let out_deny = sandbox
        .command(&sh_link)
        .args(["-c", &format!("rm -rf {protected}")])
        .output()
        .unwrap();
    assert_eq!(out_deny.status.code(), Some(126));

    let out_parse_deny = sandbox
        .command(&sh_link)
        .args(["-c", &format!("rm -rf {protected} && (")])
        .output()
        .unwrap();
    assert_eq!(out_parse_deny.status.code(), Some(126));

    let out_rt_deny = sandbox
        .command(&bash_link)
        .args(["-c", "rm -rf \"$TARGET\" && [[ a =~ b ]]"])
        .output()
        .unwrap();
    assert_eq!(out_rt_deny.status.code(), Some(126));

    // `--agent-prefix "/bin/sh -c ..."` direct sh parse error & guard deny
    let out_ap_deny = sandbox
        .command(rush_bin())
        .args([
            "--agent-prefix",
            &format!("/bin/sh -c 'rm -rf {protected}'"),
        ])
        .output()
        .unwrap();
    assert_eq!(out_ap_deny.status.code(), Some(126));

    let out_ap_parse = sandbox
        .command(rush_bin())
        .args([
            "--agent-prefix",
            &format!("/bin/sh -c 'rm -rf {protected} && ('"),
        ])
        .output()
        .unwrap();
    assert_eq!(out_ap_parse.status.code(), Some(126));

    // `zsh` shim with Claude wrapper + guard deny + runtime deny + unsupported flag fallback
    let cwd_file = dir.join("cwd.txt");
    let inv_deny = format!(
        "eval 'rm -rf {protected}' < /dev/null && pwd -P >| '{}'",
        cwd_file.display()
    );
    let out_z_deny = sandbox
        .command(&zsh_link)
        .args(["-c", &inv_deny])
        .output()
        .unwrap();
    assert_eq!(out_z_deny.status.code(), Some(126));

    let inv_rt = format!(
        "eval 'rm -rf \"$TARGET\" && [[ a =~ b ]]' < /dev/null && pwd -P >| '{}'",
        cwd_file.display()
    );
    let out_z_rt = sandbox
        .command(&zsh_link)
        .args(["-c", &inv_rt])
        .output()
        .unwrap();
    assert_eq!(out_z_rt.status.code(), Some(126));

    // Non-UTF-8 arg to shim triggers fallback to real shell
    let non_utf8 = OsStr::from_bytes(b"echo \xff");
    let out_nu = common::command(&sh_link)
        .arg("-c")
        .arg(non_utf8)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out_nu.status.success());
    sandbox.assert_untouched();

    // Protected target must remain untouched; non-protected outside target executes directly.
    assert_eq!(
        std::fs::read_to_string(&protected_path).unwrap(),
        "keep-trash"
    );
    let out_direct = sandbox
        .command(&sh_link)
        .args(["-c", &format!("rm -f {victim}")])
        .output()
        .unwrap();
    assert_eq!(out_direct.status.code(), Some(0));
    assert!(
        sandbox
            .stand_ins
            .log()
            .contains(&format!("RAN rm -f {victim}")),
        "log={:?}",
        sandbox.stand_ins.log()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shadow_compare_diff_fields_known_grep_hash_and_shell_runtime_paths() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("extra");
    let sandbox = common::Sandbox::new(&dir);
    let victim = sandbox.victim.clone();

    // 1. `rollout::cmd_status` with known Claude grep snapshot hash from fixture
    let snap_dir = dir.join(".claude").join("shell-snapshots");
    std::fs::create_dir_all(&snap_dir).unwrap();
    let settings = dir.join(".claude").join("settings.json");
    let fake_claude = dir.join(".local").join("bin").join("claude");
    std::fs::create_dir_all(fake_claude.parent().unwrap()).unwrap();
    std::fs::write(&fake_claude, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir_s = dir.to_string_lossy().into_owned();
    let cut = dir_s.rfind('/').unwrap();
    let parent_s = &dir_s[..cut];
    let base_s = &dir_s[cut..];
    let claude_s = fake_claude.to_string_lossy().into_owned();
    let grep_fn = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/claude_grep_function.txt"
    ))
    .unwrap()
    .replace("@HOME@", &dir_s)
    .replace("@PARENT@", parent_s)
    .replace("@BASE@", base_s)
    .replace("@CLAUDE1@", &claude_s)
    .replace("@CLAUDE2@", &claude_s);
    let known_snap = snap_dir.join("snapshot-zsh-known.sh");
    std::fs::write(&known_snap, format!("# snap\n{grep_fn}\n")).unwrap();
    let st_out = common::command(rush_bin())
        .args(["agent", "status", "--settings"])
        .arg(&settings)
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert!(st_out.status.success());
    let st_txt = String::from_utf8_lossy(&st_out.stdout);
    assert!(
        st_txt.contains("known") || st_txt.contains("hash"),
        "unexpected status output: {st_txt}"
    );

    // 2. Shadow compare against a fake zsh executable that emits different stdout/stderr/status
    let fake_zsh = dir.join("zsh");
    std::fs::write(
        &fake_zsh,
        "#!/bin/sh\necho different_out\necho different_err 1>&2\nexit 2\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_zsh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cwd_file = dir.join("cwd.txt");
    let log_file = dir.join("cmp_diff.log");
    let inv = format!(
        "eval 'echo rush_out' < /dev/null && pwd -P >| '{}'",
        cwd_file.display()
    );
    let cmp_out = common::command(rush_bin())
        .args(["--agent-prefix", &inv])
        .env("HOME", &dir)
        .env("SHELL", &fake_zsh)
        .env("RUSH_AGENT_COMPARE", "1")
        .env("RUSH_AGENT_COMPARE_LOG", &log_file)
        .output()
        .unwrap();
    assert!(cmp_out.status.success());
    let cmp_log = std::fs::read_to_string(&log_file).unwrap();
    assert!(cmp_log.contains("stdout"));
    assert!(cmp_log.contains("stderr"));
    assert!(cmp_log.contains("status"));

    // 3. `spawn_external` ENOEXEC fallback (executable script without shebang -> /bin/sh) + multi-stage pipefail
    let no_shebang = dir.join("no_shebang_cmd");
    std::fs::write(&no_shebang, "echo from_enoexec_sh\n").unwrap();
    std::fs::set_permissions(&no_shebang, std::fs::Permissions::from_mode(0o755)).unwrap();
    let sh_out = common::command(rush_bin())
        .args([
            "-c",
            &format!(
                "'{}'; set -o pipefail; false | cat | cat; echo pf=$?",
                no_shebang.display()
            ),
        ])
        .output()
        .unwrap();
    let sh_txt = String::from_utf8_lossy(&sh_out.stdout);
    assert!(sh_txt.contains("from_enoexec_sh"));
    assert!(sh_txt.contains("pf=1"));

    // 4. `read -r`, trailing backslash at EOF, and multi-var IFS trimming
    let rd_out = common::command(rush_bin())
        .args([
            "-c",
            "read -r a b <<'EOF'\n  foo\\bar  baz  qux  \nEOF\nprintf '%s|%s\\n' \"$a\" \"$b\"\nprintf 'end\\\\' | { read x; printf 'E=%s\\n' \"$x\"; }",
        ])
        .output()
        .unwrap();
    assert!(rd_out.status.success());
    let rd_txt = String::from_utf8_lossy(&rd_out.stdout);
    assert!(rd_txt.contains("foo\\bar|baz  qux"));

    // 5. Piped `grep` through `--agent-prefix` with known Claude grep snapshot & dummy claude binary:
    // covers `grep_stdin` (UTF-8, non-UTF-8, no trailing newline, BOM, non-ASCII `-i`), `shell::feed()`,
    // `GrepRun::Zsh`, `GREP_OPTIONS`, `null_output()`, `same_file`, and `agent_grep` empty-operand modes.
    let grep_inv = format!(
        "source '{}' 2>/dev/null || true && eval 'grep -i hit' && pwd -P >| '{}'",
        known_snap.display(),
        cwd_file.display()
    );
    for payload in [
        b"hello HIT world\n" as &[u8],
        b"\xff\xfeHIT\n",
        b"no newline hit",
        b"\xef\xbb\xbfbom hit\n",
        "café HIT\n".as_bytes(),
    ] {
        let mut child = common::command(rush_bin())
            .args(["--agent-prefix", &grep_inv])
            .env("HOME", &dir)
            .env("SHELL", "/bin/zsh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(payload).unwrap();
        let _ = child.wait_with_output().unwrap();
    }
    let sample_f = dir.join("sample.txt");
    std::fs::write(&sample_f, "hello hit\nother line\n").unwrap();
    let sample_s = sample_f.to_string_lossy().into_owned();
    // Subdirectory inside HOME so `agent_grep::walk` does NOT reject `.` as `$HOME`!
    let work_sub = dir.join("work");
    std::fs::create_dir_all(&work_sub).unwrap();
    std::fs::write(work_sub.join("w.txt"), "hello hit\nother line\n").unwrap();
    // Invalid UTF-16 surrogate forces `agent_grep` to call child callback -> covers `shell::capture` (21 lines)!
    std::fs::write(work_sub.join("u16.txt"), b"\xff\xfe\x00\xd8\n").unwrap();
    // Large piped stdin (> GREP_STDIN_MAX = 256KiB) to cover `grep_stdin` long-input + `shell::feed()` loop
    {
        let mut child = common::command(rush_bin())
            .args(["--agent-prefix", &grep_inv])
            .env("HOME", &dir)
            .env("SHELL", "/bin/zsh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || {
            let big = "line hit\n".repeat(35_000);
            let _ = stdin.write_all(big.as_bytes());
        });
        let _ = child.wait_with_output().unwrap();
        let _ = writer.join();
    }
    // Same-file output, null-output `-v`, null-output normal, GREP_OPTIONS, recursive u16 (hits `shell::capture`),
    // and empty-operand modes (`-rc`, `-rcH`, `-rlv`, `-rL`, `-rqv`) inside `work_sub`
    for (cmd_str, extra_env) in [
        (format!("grep hit '{sample_s}' > '{sample_s}'"), None),
        (format!("grep -v hit '{sample_s}' > /dev/null"), None),
        (format!("grep hit '{sample_s}' > /dev/null"), None),
        (
            format!("grep hit '{sample_s}'"),
            Some(("GREP_OPTIONS", "--color=never")),
        ),
        ("grep -rn hit .".to_string(), None),
        ("grep -rc hit".to_string(), None),
        ("grep -rcH hit".to_string(), None),
        ("grep -rlv hit".to_string(), None),
        ("grep -rL hit".to_string(), None),
        ("grep -rqv hit".to_string(), None),
    ] {
        let inv_g = format!(
            "source '{}' 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| '{}'",
            known_snap.display(),
            cmd_str.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let mut c = common::command(rush_bin());
        c.args(["--agent-prefix", &inv_g])
            .current_dir(&work_sub)
            .env("HOME", &dir)
            .env("SHELL", "/bin/zsh")
            .stdin(Stdio::null());
        if let Some((k, v)) = extra_env {
            c.env(k, v);
        }
        let _ = c.output().unwrap();
    }

    // 6. `BIN`-winning split-closure & `agent.rs` guard/source/invocation edges:
    // - `if [ -f snap ]; then source snap ...; fi` invocation form
    // - `local` bare + repeated inside function
    // - sourced script with guard deny & runtime verdict (both `--agent-prefix` & `bash -c`)
    let trash_dir = sandbox.home.join(".Trash");
    std::fs::create_dir_all(&trash_dir).unwrap();
    let protected_path = trash_dir.join("saved");
    std::fs::write(&protected_path, "keep-trash").unwrap();
    let protected = protected_path.display().to_string();
    let deny_src = dir.join("deny_src.sh");
    std::fs::write(&deny_src, format!("rm -rf {protected}\n")).unwrap();
    let allow_src = dir.join("allow_src.sh");
    std::fs::write(&allow_src, format!("rm -f {victim}\n")).unwrap();
    let rt_src = dir.join("rt_src.sh");
    std::fs::write(&rt_src, "rm -rf \"$TARGET\"\nfalse\n").unwrap();
    let if_snap_inv = format!(
        "if [ -f '{s}' ]; then source '{s}' 2>/dev/null || true; fi && eval 'f() {{ local x; local x=1; echo $x; }}; f' < /dev/null && pwd -P >| '{c}'",
        s = known_snap.display(),
        c = cwd_file.display()
    );
    let _ = common::command(rush_bin())
        .args(["--agent-prefix", &if_snap_inv])
        .env("HOME", &dir)
        .output()
        .unwrap();
    let bash_link = dir.join("bash");
    symlink(rush_bin(), &bash_link).unwrap();
    for (src_path, must_block) in [(&deny_src, true), (&rt_src, false)] {
        let inv_s = format!(
            "eval 'source \"{p}\"; source \"{p}\"' < /dev/null && pwd -P >| '{c}'",
            p = src_path.display(),
            c = cwd_file.display()
        );
        let out_s = sandbox
            .command(rush_bin())
            .args(["--agent-prefix", &inv_s])
            .env_remove("TARGET")
            .output()
            .unwrap();
        if must_block {
            assert_eq!(out_s.status.code(), Some(126));
        } else {
            assert!(!out_s.status.success());
        }
        let bash_cmd = format!("source \"{p}\"; source \"{p}\"", p = src_path.display());
        let out_b = sandbox
            .command(&bash_link)
            .args(["-c", &bash_cmd])
            .env_remove("TARGET")
            .output()
            .unwrap();
        if must_block {
            assert_eq!(out_b.status.code(), Some(126));
        } else {
            assert!(!out_b.status.success());
        }
    }
    let parse_deny_inv = format!(
        "eval 'rm -rf {protected} && (' < /dev/null && pwd -P >| '{}'",
        cwd_file.display()
    );
    let out_pd = sandbox
        .command(rush_bin())
        .args(["--agent-prefix", &parse_deny_inv])
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert_eq!(out_pd.status.code(), Some(126));
    assert_eq!(
        std::fs::read_to_string(&protected_path).unwrap(),
        "keep-trash"
    );

    // 7. `BIN`-winning split closures for `jq::eval`/`jq::run`/`jq::write_json`, `expand::param`/`replace`,
    // `builtins::cd`/`read`, `tools::timeout_tool`/`head_fd`, `fs_tools::rm`, `parser::parse_braced`.
    let jq_script = r#"
printf '{"k":"x","v":9}' | jq '{(.k): .v, a: (1 != 2), b: (1 <= 2)}'
printf '{"k":1,"v":9}' | jq '{(.k): .v}' 2>/dev/null || true
printf 'null' | jq '.a, .[0], has("a")'
printf '[1,2]' | jq 'keys, keys_unsorted'
printf '42' | jq 'keys' 2>/dev/null || true
printf '42' | jq 'keys_unsorted' 2>/dev/null || true
printf '{}' | jq '.[0]' 2>/dev/null || true
printf '[1,2,3]' | jq '.[2:1]'
printf '"abc"' | jq '.[2:1]'
printf '42' | jq '.[]' 2>/dev/null || true
jq -n '{a:1, a:2}'
jq -n '[1,"x"] | add' 2>/dev/null || true
jq --unknown . 2>/dev/null || true
jq . /tmp 2>/dev/null || true
jq -r '"hi"' /no/such/jq/file_xyz 2>/dev/null || true
X="abc"; echo "${X:=d}" "${X:+e}" "${X:?f}" "${X/a/A}" "${X//b/B}" "${#X}" "${X:1:2}" "${UNSET_P:-fb}"
cd -L . && cd -P .
cd no_such_in_pwd repl 2>/dev/null || true
read -Z x 2>/dev/null || true
read -p "p:" -- 1bad 2>/dev/null || true
read -p "p:" -r v <<'EOF'
ok
EOF
true <> rw_tmp.txt
echo a > "" 2>/dev/null || true
timeout 2>/dev/null || true
timeout bad true 2>/dev/null || true
timeout 5 /usr/bin/true
timeout 0.02 /bin/sleep 0.5 || true
timeout 0.02 /bin/sh -c "trap '' TERM; sleep 0.5" || true
rm 2>/dev/null || true
printf '[1 2]' | jq '.' 2>/dev/null || true
jq -e 'false' <<< 'null' 2>/dev/null || true
jq -n 'empty'
echo $(pwd) $(basename /a/b/c) $(dirname /a/b/c) $(echo fast)
echo {a,b}{1..2} {01..03}
echo $((1/0)) 2>/dev/null || true
echo $((1%0)) 2>/dev/null || true
echo $((2**-1)) 2>/dev/null || true
echo $((a=1, a+=2, a))
sed -n 'badcmd' sample.txt 2>/dev/null || true
tr -Z a b <<< 'a' 2>/dev/null || true
grep -Z foo sample.txt 2>/dev/null || true
awk 'bad{{{prog' sample.txt 2>/dev/null || true
diff -- sample.txt sample.txt || true
df -- . >/dev/null 2>&1 || true
pgrep -- nonexistent_proc_xyz_999 >/dev/null 2>&1 || true
echo [a-z]* [!0-9]* []a]*
"#;
    let out_bin = common::command(rush_bin())
        .args(["-c", jq_script])
        .current_dir(&dir)
        .output()
        .unwrap();
    let bin_stdout = String::from_utf8_lossy(&out_bin.stdout);
    assert!(bin_stdout.contains("Abc") || bin_stdout.contains("\"x\": 9"));

    // 8. `run_direct_sh` (`--agent-prefix` plain command parse-error/guard-deny/runtime-deny/opaque-deny),
    // `bash -c ... arg0 arg1` (without `--`), `zsh` shim parse-error deny, runtime guard block on expanded var.
    for (inv_arg, want_code) in [
        (format!("rm -rf {protected} && ("), 126),
        ("rm -rf \"$TARGET\" && set -o pipefail".to_string(), 126),
        (
            format!("eval \"$X\" && set -o pipefail # rm -rf {protected}"),
            126,
        ),
    ] {
        let out_d = sandbox
            .command(rush_bin())
            .args(["--agent-prefix", &inv_arg])
            .env("HOME", &dir)
            .output()
            .unwrap();
        assert_eq!(out_d.status.code(), Some(want_code), "inv={inv_arg}");
    }
    let out_b_arg0 = common::command(&bash_link)
        .args(["-c", "echo $0 $1", "mybash0", "argone"])
        .output()
        .unwrap();
    assert!(out_b_arg0.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_b_arg0.stdout).trim(),
        "mybash0 argone"
    );
    let zsh_dir = dir.join("shim_zsh");
    std::fs::create_dir_all(&zsh_dir).unwrap();
    let zsh_link = zsh_dir.join("zsh");
    symlink(rush_bin(), &zsh_link).unwrap();
    let out_z_pd = sandbox
        .command(&zsh_link)
        .args([
            "-c",
            &format!(
                "eval 'rm -rf {protected} && (' < /dev/null && pwd -P >| '{}'",
                cwd_file.display()
            ),
        ])
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert_eq!(out_z_pd.status.code(), Some(126));
    let out_rt_guard = sandbox
        .command(rush_bin())
        .args([
            "--agent-prefix",
            &format!(
                "eval 'CMD=rm; $CMD -rf {protected}' < /dev/null && pwd -P >| '{}'",
                cwd_file.display()
            ),
        ])
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert_eq!(out_rt_guard.status.code(), Some(126));
    // The only removal that can run is `rm -rf ""`, from the sourced file when `TARGET`
    // is not set: it names nothing.
    let ran = sandbox.stand_ins.log();
    assert!(ran.lines().all(|l| l == "RAN rm -rf "), "{ran}");
    sandbox.assert_victim_kept();
    assert_eq!(
        std::fs::read_to_string(&protected_path).unwrap(),
        "keep-trash"
    );

    // 9. Live daemon subprocess integration (`rush --daemon`, `rush stats`, UDS `acquire_gate`, `rush_daemon` route)
    let d_dir = PathBuf::from(format!("/tmp/rd-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d_dir);
    std::fs::create_dir_all(&d_dir).unwrap();
    let mut daemon_child = common::command(rush_bin())
        .args([
            "--daemon",
            "--dir",
            &d_dir.to_string_lossy(),
            "--gate-limit",
            "2",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..50 {
        if d_dir.join("stats.json").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let stats_txt = common::command(rush_bin())
        .args(["stats", "--dir", &d_dir.to_string_lossy()])
        .output()
        .unwrap();
    assert!(stats_txt.status.success());
    let stats_json = common::command(rush_bin())
        .args(["stats", "--dir", &d_dir.to_string_lossy(), "--json"])
        .output()
        .unwrap();
    assert!(stats_json.status.success());
    // Run a gated command (`cargo --version` or `/usr/bin/true` via `--agent-prefix`) while daemon is live
    let inv_gate = format!(
        "eval 'cargo --version >/dev/null 2>&1 || true; echo ok' < /dev/null && pwd -P >| '{}'",
        cwd_file.display()
    );
    let out_gate = common::command(rush_bin())
        .args(["--agent-prefix", &inv_gate])
        .env("HOME", &dir)
        .env("RUSH_DAEMON_DIR", &d_dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out_gate.status.success());
    let stats_reset = common::command(rush_bin())
        .args(["stats", "--dir", &d_dir.to_string_lossy(), "--reset"])
        .output()
        .unwrap();
    assert!(stats_reset.status.success());
    unsafe {
        libc::kill(daemon_child.id() as libc::pid_t, libc::SIGTERM);
    }
    let _ = daemon_child.wait();
    let _ = std::fs::remove_dir_all(&d_dir);

    // 10. Wave L: `run_shim` / `run_shim_claude_zsh` / `grep_stdin` regular-file & unsupported form /
    // `execute_rush_prog` exit flow / `shell` fused & temp-var redir error / `jq` index errors
    let _ = common::command(&bash_link)
        .args(["-x", "-c", "echo hi"])
        .output()
        .unwrap();
    let _ = common::command(&zsh_link)
        .args(["-c", "echo plain_zsh"])
        .output()
        .unwrap();
    let bash_snap = dir.join("snapshot-bash-1.sh");
    std::fs::write(&bash_snap, "# bash\n").unwrap();
    let _ = common::command(&zsh_link)
        .args([
            "-c",
            &format!(
                "source '{}' 2>/dev/null || true && eval 'echo hi' < /dev/null && pwd -P >| '{}'",
                bash_snap.display(),
                cwd_file.display()
            ),
        ])
        .env("HOME", &dir)
        .output()
        .unwrap();
    let out_exit7 = common::command(rush_bin())
        .args([
            "--agent-prefix",
            &format!(
                "eval 'exit 7' < /dev/null && pwd -P >| '{}'",
                cwd_file.display()
            ),
        ])
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert_eq!(out_exit7.status.code(), Some(7));
    // Regular-file stdin to `grep_stdin` (both valid UTF-8 and non-UTF-8) + unsupported `grep -P` & `grep -c -q`
    let bad_utf8_f = dir.join("bad_u8.bin");
    std::fs::write(&bad_utf8_f, b"\xff\xfehit\n").unwrap();
    for gcmd in [
        format!("grep hit < '{sample_s}'"),
        format!("grep hit < '{}'", bad_utf8_f.display()),
        format!("grep -P hit '{sample_s}'"),
        "printf 'hit\\n' | grep -c -q hit".to_string(),
    ] {
        let inv_gl = format!(
            "source '{}' 2>/dev/null || true && eval '{}' && pwd -P >| '{}'",
            known_snap.display(),
            gcmd.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let _ = common::command(rush_bin())
            .args(["--agent-prefix", &inv_gl])
            .current_dir(&work_sub)
            .env("HOME", &dir)
            .env("SHELL", "/bin/zsh")
            .output()
            .unwrap();
    }
    let extra_sh = r#"
printf 'b\na\nb\n' | sort | uniq | wc -l
printf 'a\n' | /usr/bin/tr a b | cat
TMP_X=1 echo hi > "" 2>/dev/null || true
TMP_Y=1 /usr/bin/true < /no/such/file_xyz_rush 2>/dev/null || true
printf '42' | jq '.[0:1]' 2>/dev/null || true
printf '42' | jq '.["a"]' 2>/dev/null || true
printf '42' | jq '.a?, .[0]?'
printf 'null' | jq '.[0:1], .["a"]'
"#;
    let _ = common::command(rush_bin())
        .args(["-c", extra_sh])
        .current_dir(&dir)
        .output()
        .unwrap();

    // 11. Wave M `BIN`-winning closures: `env_boot` missing HOME/USER & skip, `fs_tools` symlink rm / bad flags,
    // `guard` gh/glab/git_push/git_switch, `expand` param/cmdsub/braces, `parser` errors, `pattern` globstar/bracket, `tools` ls/grep
    let _ = common::command(rush_bin())
        .args(["-c", "echo $HOME $USER"])
        .env_remove("HOME")
        .env_remove("USER")
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args(["-c", "echo skip"])
        .env("RUSH_SKIP_ENV_BOOT", "1")
        .output()
        .unwrap();
    let sym_rm = dir.join("sym_rm");
    let _ = symlink(&sample_f, &sym_rm);
    let m_script = format!(
        r#"
rm -- '{sym}'
rm -f -- /no/such/file_xyz_rush
diff -Z sample.txt sample.txt 2>/dev/null || true
df -Z 2>/dev/null || true
pgrep -Z x 2>/dev/null || true
pgrep '[unclosed' 2>/dev/null || true
echo ${{#@}} ${{1:=x}} 2>/dev/null || true
echo ${{UNSET_Q_XYZ:?}} 2>/dev/null || true
echo $(echo a; echo b)
echo {{1..100000}} 2>/dev/null || true
LC_TIME=fr_FR.UTF-8 ls -l sample.txt >/dev/null 2>&1 || true
grep -Z foo sample.txt 2>/dev/null || true
grep foo /no/such/file_xyz_rush 2>/dev/null || true
"#,
        sym = sym_rm.display()
    );
    let _ = common::command(rush_bin())
        .args(["-c", &m_script])
        .current_dir(&dir)
        .output()
        .unwrap();
    for bad_parse in ["echo ${", "echo ${a@}", "$x() { :; }"] {
        let _ = common::command(rush_bin())
            .args(["-c", bad_parse])
            .output()
            .unwrap();
    }
    // `pattern::glob_rec` + `bracket` in `BIN` (zsh globstar & escaped bracket range)
    let _ = common::command(&zsh_link)
        .args([
            "-c",
            &format!(
                "eval 'echo **/w.txt [a\\-z]* [a-z\\]]*' < /dev/null && pwd -P >| '{}'",
                cwd_file.display()
            ),
        ])
        .current_dir(&dir)
        .env("HOME", &dir)
        .output()
        .unwrap();
    // `guard::gh` / `glab` / `git_push` / `git_switch` in `BIN`
    for g_cmd in [
        "gh -R o/r api -- -X DELETE repos/o/r",
        "gh $SUB",
        "glab -R g/p api -- -X DELETE projects/1",
        "glab $SUB",
        "git push --force-with-lease origin main",
        "git switch -- -f main",
    ] {
        let inv_guard = format!(
            "eval '{}' < /dev/null && pwd -P >| '{}'",
            g_cmd,
            cwd_file.display()
        );
        let _ = sandbox
            .command(rush_bin())
            .args(["--agent-prefix", &inv_guard])
            .output()
            .unwrap();
    }

    // 12. Wave N: `shell::wait_pid` SIGSTOP/SIGCONT, `shell::buf_to_fd` >64KiB spill,
    // `tools` (timeout WIFSIGNALED, tee open fail & -a, head/tail 0, base64 missing),
    // `builtins` (pushd -n/+99/bad, zsh_which), `agent` (Check::builtin + collect_modified_cmds)
    let big_pipe_f = dir.join("big_pipe.txt");
    std::fs::write(&big_pipe_f, "0123456789abcdef\n".repeat(5000)).unwrap();
    let tee_app_f = dir.join("tee_app.txt");
    let n_script = format!(
        r#"
cat '{big}' | /usr/bin/wc -l >/dev/null
timeout 5 /bin/sh -c 'kill -KILL $$' 2>/dev/null || true
printf 'hi\n' | tee /dev/null/no_such_tee 2>/dev/null || true
printf 'hi\n' | tee -a '{tee_app}' >/dev/null
head -n 0 sample.txt
tail -n 0 sample.txt
tail /no/such/file_xyz_rush 2>/dev/null || true
base64 -i /no/such/file_xyz_rush 2>/dev/null || true
base64 -D -i /no/such/file_xyz_rush 2>/dev/null || true
pushd -n /tmp >/dev/null 2>&1 || true
pushd +99 >/dev/null 2>&1 || true
pushd /no/such/dir_xyz >/dev/null 2>&1 || true
pushd a b >/dev/null 2>&1 || true
"#,
        big = big_pipe_f.display(),
        tee_app = tee_app_f.display()
    );
    let _ = common::command(rush_bin())
        .args(["-c", &n_script])
        .current_dir(&dir)
        .output()
        .unwrap();
    for ap_cmd in [
        "while true; do break 1; done",
        "while false; do break $N; done",
        "trap 'exit 1' EXIT; true",
        "exit abc",
        "unset 1bad",
        "export 1bad",
        "f() { local 1bad; }; f",
        "f() { local x; local x; }; f",
        "set",
        "set $FLAG",
        "while false; do echo a; done; for x in a; do echo $x; done; case a in a) echo b;; esac; f() { echo c; }; f",
        "which echo /bin/sh no_such_cmd_xyz",
        "read $V; export $E; unset $U",
    ] {
        let inv_n = format!(
            "eval '{}' < /dev/null && pwd -P >| '{}'",
            ap_cmd.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let _ = common::command(rush_bin())
            .args(["--agent-prefix", &inv_n])
            .env("HOME", &dir)
            .output()
            .unwrap();
    }
    // Wave O: `run_direct_sh` parse error handover, `head`/`grep` on directory, `jq` EOF array & map error, `read` trailing ws
    let _ = common::command(rush_bin())
        .args(["--agent-prefix", "if true; then"])
        .env("HOME", &dir)
        .output()
        .unwrap();
    let o_script = r#"
head . 2>/dev/null || true
grep foo . 2>/dev/null || true
printf '[1' | jq '.' 2>/dev/null || true
printf '42' | jq 'map(.)' 2>/dev/null || true
IFS=' :' read a b <<'EOF'
foo : bar   
EOF
"#;
    let _ = common::command(rush_bin())
        .args(["-c", o_script])
        .current_dir(&dir)
        .output()
        .unwrap();

    // 13. Wave P2 `BIN`-winning closures across `agent.rs`, `shell.rs`, `jq.rs`, `tools.rs`,
    // `text.rs`, `awk_xargs.rs`, `pattern.rs`, `parser.rs`, `fs_tools.rs`, `expand.rs`, `builtins.rs`
    // (a) Old-mtime file (> 6 months) for `tools::long_listing` `%b %e  %Y`, read-only file for `fs_tools::rm`,
    //     non-empty subdir tree for `pattern::glob_rec`, and `awk` `++x` + fallback programs
    let old_f = dir.join("old_mtime.txt");
    std::fs::write(&old_f, "old\n").unwrap();
    let old_c = std::ffi::CString::new(old_f.to_string_lossy().as_bytes()).unwrap();
    unsafe {
        let tv = [
            libc::timeval {
                tv_sec: 1_500_000_000,
                tv_usec: 0,
            },
            libc::timeval {
                tv_sec: 1_500_000_000,
                tv_usec: 0,
            },
        ];
        libc::utimes(old_c.as_ptr(), tv.as_ptr());
    }
    let ro_rm = dir.join("ro_rm.txt");
    std::fs::write(&ro_rm, "ro\n").unwrap();
    std::fs::set_permissions(&ro_rm, std::fs::Permissions::from_mode(0o444)).unwrap();
    let glob_sub = dir.join("g1").join("g2");
    std::fs::create_dir_all(&glob_sub).unwrap();
    std::fs::write(glob_sub.join("leaf.txt"), "ok\n").unwrap();

    let p2_script = format!(
        r#"
# tools::long_listing (old mtime, dir, symlink, unsupported flag) & tools::grep
ls -l '{old}' >/dev/null
ls -la '{dir}' >/dev/null
ls -l -Z '{old}' >/dev/null 2>&1 || true
grep -- foo sample.txt >/dev/null 2>&1 || true
grep -e foo -e bar sample.txt >/dev/null 2>&1 || true

# text::sed_parse, text::tr, text::grep
printf 'hello\n' | sed 's/l/L/g' >/dev/null
printf 'hello\n' | sed 's/a/b\nc/' >/dev/null 2>&1 || true
printf 'hello\n' | sed '1,2p' >/dev/null 2>&1 || true
printf 'hello\n' | sed -e 's/a' >/dev/null 2>&1 || true
printf 'hello\n' | tr '[:lower:]' '[:upper:]' >/dev/null
printf 'hello\n' | tr '[:upper:]' '[:lower:]' >/dev/null
printf 'hello\n' | tr '[:upper:]' '[:digit:]' >/dev/null 2>&1 || true
printf 'hello\n' | tr -Z a b >/dev/null 2>&1 || true
printf 'hello\n' | tr a >/dev/null 2>&1 || true

# jq::run, jq::parse_primary, jq::eval
printf 'null\n' | jq '.a' >/dev/null
printf 'null\n' | jq '.[0]' >/dev/null
printf '1\n' | jq '.[0]' >/dev/null 2>&1 || true
printf '1\n' | jq '.[]' >/dev/null 2>&1 || true
printf '{{}}\n' | jq --arg x 1 '.x' >/dev/null 2>&1 || true
printf '{{}}\n' | RUSH_TOOL_STRICT=1 jq --arg x 1 '.x' >/dev/null 2>&1 || true
for f in '.[' '.a[' '{{a:}}' '[1,' '(1' 'if true' '1 +' 'select('; do
    printf '{{}}\n' | RUSH_TOOL_STRICT=1 jq "$f" >/dev/null 2>&1 || true
done

# awk_xargs::parse_awk_program (`++x` and unsupported forms)
printf 'a b\nc d\n' | awk '{{++c}} END {{print c}}' >/dev/null 2>&1 || true
printf 'a b\n' | awk '' >/dev/null 2>&1 || true
printf 'a b\n' | awk 'BEGIN {{x=1}} {{print x}}' >/dev/null 2>&1 || true
printf 'a b\n' | awk '{{if ($1=="a") print $2}}' >/dev/null 2>&1 || true

# fs_tools::rm (read-only file), diff (`--` & bad flag), pgrep (`--` & invalid regex)
rm -f '{ro}' 2>/dev/null || true
diff -- sample.txt sample.txt >/dev/null 2>&1 || true
diff -q -Z sample.txt sample.txt >/dev/null 2>&1 || true
pgrep -- no_such_proc_xyz_999 >/dev/null 2>&1 || true

# builtins::cd (`--`, unset HOME, unset OLDPWD), builtins::read (`-p`)
(unset HOME; cd 2>/dev/null) || true
(unset OLDPWD; cd - 2>/dev/null) || true
(cd -- /tmp && pwd >/dev/null)
read -p 'pr:' rval <<'EOF'
hello
EOF

# expand::cmdsub_fast & expand_braces_into & shell::try_run_fused_pipe / run_pipe
echo $(printf 'fast\n') >/dev/null
echo $(true && echo ok) >/dev/null
echo $(echo a > /dev/null) >/dev/null
echo a{{b,c}}d {{}} {{a}} >/dev/null
echo hi | (cat; exit 3) >/dev/null || true
echo hi | while read line; do echo "$line"; done >/dev/null

# parser::parse_braced in BIN
echo ${{PB_A=def}} ${{PB_A+alt}} >/dev/null
"#,
        old = old_f.display(),
        dir = dir.display(),
        ro = ro_rm.display(),
    );
    let _ = common::command(rush_bin())
        .args(["-c", &p2_script])
        .current_dir(&dir)
        .output()
        .unwrap();
    for bad_braced in ["echo ${a", "echo ${a:-", "echo ${1x}", "echo ${!}"] {
        let _ = common::command(rush_bin())
            .args(["-c", bad_braced])
            .output()
            .unwrap();
    }

    // (b) `agent.rs` `BIN`-winning paths: `run_shim` (non-UTF-8 arg, Runtime guard block),
    // `execute_rush_prog` (`exit 7` flow), `Check::builtin` (`typeset`, `setopt`, bad flags),
    // `collect_modified_cmd` (`while`, non-literal `export`/`read`), `grep_stdin` (closed/pipe forms)
    let _ = common::command(&bash_link)
        .arg("-c")
        .arg(OsStr::from_bytes(b"echo \xff"))
        .output()
        .unwrap();
    let _ = sandbox
        .command(&bash_link)
        .args(["-c", "rm -rf \"$HOME/.Trash/saved\" && set -o pipefail"])
        .output()
        .unwrap();
    for ap_p2 in [
        "exit 7",
        "typeset -a arr",
        "setopt no_such_opt",
        "while false; do X=1; done",
        "read \"$VAR\"",
        "export \"$VAR=1\"",
        "unset \"$VAR\"",
        "echo a | grep -e a",
        "printf 'hi\\n' | grep --color=always hi",
    ] {
        let inv_p2 = format!(
            "eval '{}' < /dev/null && pwd -P >| '{}'",
            ap_p2.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let _ = common::command(rush_bin())
            .args(["--agent-prefix", &inv_p2])
            .env("HOME", &dir)
            .output()
            .unwrap();
    }
    // `agent::grep_stdin` with piped stdin through Claude grep wrapper
    let mut grep_stdin_child = common::command(rush_bin())
        .args([
            "--agent-prefix",
            &format!(
                "source '{}' && eval 'grep -E alpha' && pwd -P >| '{}'",
                dir.join("snap_grep.sh").display(),
                cwd_file.display()
            ),
        ])
        .env("HOME", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(mut stdin) = grep_stdin_child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(b"alpha one\nbeta two\n");
    }
    let _ = grep_stdin_child.wait_with_output();

    // `pattern::glob_rec` with `**` subdirs, missing literal path, and unreadable subdir
    let locked_g = dir.join("g_locked");
    std::fs::create_dir_all(&locked_g).unwrap();
    std::fs::set_permissions(&locked_g, std::fs::Permissions::from_mode(0o000)).unwrap();
    let _ = common::command(&zsh_link)
        .args([
            "-c",
            &format!(
                "eval 'echo g1/**/leaf.txt g_locked/* no_such_dir/x*' < /dev/null && pwd -P >| '{}'",
                cwd_file.display()
            ),
        ])
        .current_dir(&dir)
        .env("HOME", &dir)
        .output()
        .unwrap();
    std::fs::set_permissions(&locked_g, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 14. Wave Q2 `BIN`-winning closures: `main.rs` CLI modes, `< .` (stdin EISDIR across head/grep/sed/tr/tee),
    // `rollout::cmd_status` bad settings, `expand::replace`, `jq` NaN/Inf & bad root JSON, `awk_xargs`,
    // `tools` (base64/timeout/tail), `text` (sed -nE / sort), `pattern::bracket`, `parser::read_dq`,
    // `fs_tools::df --`, `guard::git_push`, `shell::splice_alias` & `run_simple_non_func`
    // (a) `main.rs` CLI flags (`--version`, `--agent-prefix` bad arity, `--agent-coverage` bad arity,
    //     `--agent-grep-hash`, `--`, `-s` stdin)
    let _ = common::command(rush_bin())
        .arg("--version")
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args(["--agent-prefix"])
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args(["--agent-coverage"])
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args([
            "--agent-grep-hash",
            &dir.join("snap_grep.sh").to_string_lossy(),
        ])
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args(["--", "-c", "echo dashdash"])
        .output()
        .unwrap();
    let mut stdin_sh = common::command(rush_bin())
        .args(["-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(mut si) = stdin_sh.stdin.take() {
        use std::io::Write;
        let _ = si.write_all(b"echo from_stdin\n");
    }
    let _ = stdin_sh.wait_with_output();

    // (b) `rollout::cmd_status` with corrupt settings.json & non-object JSON
    let bad_st = dir.join("bad_status.json");
    std::fs::write(&bad_st, "{not valid").unwrap();
    let _ = common::command(rush_bin())
        .args(["agent", "status", "--settings", &bad_st.to_string_lossy()])
        .output()
        .unwrap();
    let arr_st = dir.join("arr_status.json");
    std::fs::write(&arr_st, "[1,2]").unwrap();
    let _ = common::command(rush_bin())
        .args(["agent", "status", "--settings", &arr_st.to_string_lossy()])
        .output()
        .unwrap();

    // (c) Stdin `EISDIR` (`< .`) + tool/text/jq/expand/parser/pattern/fs_tools/shell `BIN` split closures
    let q2_script = r#"
# Stdin EISDIR (`< .`) hits read(0)<0 error paths in head_fd, text::Lines::next, text::grep_stdin, text::tr, tools::tee_tool!
head -n 5 < . 2>/dev/null || true
grep foo < . 2>/dev/null || true
sed 's/a/b/' < . 2>/dev/null || true
tr a b < . 2>/dev/null || true
tee /dev/null < . 2>/dev/null || true

# `text::sed` (-n -E, -nE, bad flag) & `text::sort` (unsupported flags)
printf 'abc\n' | sed -nE 's/(a)/[\1]/p' >/dev/null
printf 'abc\n' | sed -Z 's/a/b/' >/dev/null 2>&1 || true
printf 'b\na\n' | sort -Z >/dev/null 2>&1 || true
printf 'b\na\n' | sort -k 1,1 >/dev/null 2>&1 || true
printf 'b\na\n' | sort -t: -k1 >/dev/null 2>&1 || true

# `tools::base64_tool`, `tools::timeout_tool`, `tools::tail`
base64 -b 10 sample.txt >/dev/null 2>&1 || true
base64 a b >/dev/null 2>&1 || true
timeout -Z 1 true >/dev/null 2>&1 || true
timeout 1 >/dev/null 2>&1 || true
tail -c +2 sample.txt >/dev/null 2>&1 || true
tail -Z sample.txt >/dev/null 2>&1 || true

# `fs_tools::df` (`--`, path)
df -- /tmp >/dev/null 2>&1 || true

# `jq` `StreamParser::parse_value` (invalid root `@`), `JqNum::from_f64` (Inf/NaN via 1e308*10)
printf '@' | RUSH_TOOL_STRICT=1 jq '.' >/dev/null 2>&1 || true
printf '1e308\n' | jq '. * 10' >/dev/null 2>&1 || true
printf '1e308\n' | jq '(. * 10) - (. * 10)' >/dev/null 2>&1 || true

# `parser::read_dq` line continuation & `pattern::bracket` negated/unclosed
printf '%s\n' "line\
cont" >/dev/null
case a in [!b-z]) echo ok >/dev/null;; esac
case a in [^b-z]) echo ok >/dev/null;; esac
case a in [a-) echo ok >/dev/null;; esac

# `expand::replace` (single, global, prefix `#`, suffix `%`, empty pattern) & `expand::cmdsub`
V="foo bar foo"
printf '%s %s %s %s %s\n' "${V/foo/baz}" "${V//foo/baz}" "${V/#foo/baz}" "${V/%foo/baz}" "${V//}" >/dev/null
X=$(printf 'cmdsub_val')
printf '%s\n' "$X" >/dev/null
"#;
    let _ = common::command(rush_bin())
        .args(["-c", q2_script])
        .current_dir(&dir)
        .output()
        .unwrap();

    // (d) `--agent-prefix` `BIN` paths: `awk_xargs::is_proven_xargs_form` (negative forms),
    // `guard::git_push`, `expand::replace` in zsh mode, `shell::run_simple_non_func`
    for ap_q2 in [
        "printf 'a\\n' | xargs -I {} echo {}",
        "printf 'a\\n' | xargs -0 echo",
        "printf 'a\\n' | xargs",
        "git push --force origin feat",
        "git push -f origin feat",
        "V='a-b-a'; echo ${V/a/X} ${V//a/X} ${V/#a/X} ${V/%a/X}",
    ] {
        let inv_q2 = format!(
            "eval '{}' < /dev/null && pwd -P >| '{}'",
            ap_q2.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let _ = sandbox
            .command(rush_bin())
            .args(["--agent-prefix", &inv_q2])
            .output()
            .unwrap();
    }

    // (e) `agent::run_shim` (non-`c|l` flag after `-c`, Runtime & Opaque guard blocks on dialect fallback,
    // `sh.arg0`+`positional` with plain command) & `agent::run_shim_claude_zsh` (unknown form, unsupported snap,
    // source guard-deny, opaque deny-text) & `agent::write_cwd` open error
    let _ = common::command(&bash_link)
        .args(["-c", "-z"])
        .output()
        .unwrap();
    let _ = common::command(&bash_link)
        .args(["-c", "echo ok", "custom0", "arg1", "arg2"])
        .output()
        .unwrap();
    let _ = sandbox
        .command(&bash_link)
        .args(["-c", "rm -rf \"$TARGET\" && shopt -s globstar"])
        .output()
        .unwrap();
    let _ = sandbox
        .command(&bash_link)
        .args([
            "-c",
            &format!("eval \"$X\" && shopt -s globstar # rm -rf {protected}"),
        ])
        .output()
        .unwrap();
    let bad_snap = dir.join("bad_snap.sh");
    std::fs::write(&bad_snap, "setopt extendedglob\n").unwrap();
    let good_snap = dir.join("good_snap.sh");
    std::fs::write(&good_snap, "# clean snapshot\n").unwrap();
    let deny_src = dir.join("deny_src.sh");
    std::fs::write(&deny_src, format!("rm -rf {protected} && (\n")).unwrap();
    for z_inv in [
        "source '/tmp/shell-snapshots/snapshot-zsh-1.sh' && echo weird".to_string(),
        format!(
            "source '{}' 2>/dev/null || true && eval 'echo hi' < /dev/null && pwd -P >| '{}'",
            bad_snap.display(),
            cwd_file.display()
        ),
        format!(
            "source '{}' 2>/dev/null || true && eval 'source {}' < /dev/null && pwd -P >| '{}'",
            good_snap.display(),
            deny_src.display(),
            cwd_file.display()
        ),
        format!(
            "source '{}' 2>/dev/null || true && eval 'eval \"$X\" # rm -rf {protected}' < /dev/null && pwd -P >| '{}'",
            bad_snap.display(),
            cwd_file.display()
        ),
    ] {
        let _ = sandbox
            .command(&zsh_link)
            .args(["-c", &z_inv])
            .output()
            .unwrap();
    }
    let _ = common::command(rush_bin())
        .args([
            "--agent-prefix",
            "eval 'echo hi' < /dev/null && pwd -P >| '/dev/null/no_such_cwd'",
        ])
        .env("HOME", &dir)
        .output()
        .unwrap();

    // 15. Wave R `BIN`-winning closures: `agent::Check::builtin` (all 9 branches), `expand::cmdsub_fast`
    // (redirect, dynamic cmd, grep_fn, zsh echo \u, which, guard deny), `shell::try_run_fused_pipe`
    // (`pipefail`, `RUSH_FUSE_TRACE`, stage fallback, guard), `shell::run_simple_non_func` (tool/git/gh
    // runtime guard + `RUSH_TOOL_STRICT=1 git`), `tools::long_listing` (directory with BLOCKSIZE, LC_TIME,
    // unset locale, and xattr-cleared file for ACL branch)
    for ap_r in [
        "set -o bogus_opt_xyz",
        "set -x",
        "kill -l",
        "umask u=rwx",
        "which",
        "which \"$W\"",
        "typeset",
        "setopt",
        "setopt \"$OPT\"",
        "CMD=git; $CMD push --force origin main",
        "CMD=gh; $CMD api -X DELETE repos/o/r",
        "X=$(> /dev/null); Y=$($CMD); Z=$(echo '\\u0041'); W=$(A=1 which echo); Q=$(which no_match_xyz_*)",
        "X=$(rm -rf \"$HOME/.Trash/saved\")",
    ] {
        let inv_r = format!(
            "eval '{}' < /dev/null && pwd -P >| '{}'",
            ap_r.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let _ = sandbox
            .command(rush_bin())
            .args(["--agent-prefix", &inv_r])
            .output()
            .unwrap();
    }
    // no forced push, no API deletion and no removal reached a program
    let ran = sandbox.stand_ins.log();
    // (`gh api -- -X DELETE` is allowed: after `--` the words are not options)
    for forbidden in ["git push", "RAN gh api -X DELETE", "victim", ".Trash/saved"] {
        assert!(!ran.contains(forbidden), "{forbidden}: {ran}");
    }
    sandbox.assert_victim_kept();
    assert_eq!(
        std::fs::read_to_string(&protected_path).unwrap(),
        "keep-trash"
    );

    // Issue #330: sourcing a non-protected outside target executes directly.
    let out_allow_src = sandbox
        .command(&bash_link)
        .args(["-c", &format!("source \"{}\"", allow_src.display())])
        .output()
        .unwrap();
    assert_eq!(out_allow_src.status.code(), Some(0));
    assert!(
        sandbox
            .stand_ins
            .log()
            .contains(&format!("RAN rm -f {victim}")),
        "log={:?}",
        sandbox.stand_ins.log()
    );
    let fuse_trace = dir.join("fuse.trace");
    let r_script = format!(
        r#"
set -o pipefail
cat /no/such/file_xyz_rush | wc -l >/dev/null 2>&1 || true
set +o pipefail
RUSH_FUSE_TRACE='{ft}' cat sample.txt | grep alpha >/dev/null 2>&1 || true
cat sample.txt | grep -Z alpha >/dev/null 2>&1 || true
RUSH_TOOL_STRICT=1 git rebase --help >/dev/null 2>&1 || true
BLOCKSIZE=1024 ls -l . >/dev/null
LC_TIME=fr_FR.UTF-8 ls -l . >/dev/null 2>&1 || true
"#,
        ft = fuse_trace.display()
    );
    let _ = common::command(rush_bin())
        .args(["-c", &r_script])
        .current_dir(&dir)
        .output()
        .unwrap();
    // `tools::long_listing` with no LC_TIME/LC_ALL/LANG set + xattr-free & ACL file
    let ls_dir = dir.join("ls_acl_dir");
    std::fs::create_dir_all(&ls_dir).unwrap();
    let ls_f = ls_dir.join("plain.txt");
    std::fs::write(&ls_f, "ok\n").unwrap();
    let _ = common::command("/usr/bin/xattr")
        .args(["-c", &ls_f.to_string_lossy()])
        .output();
    let _ = common::command(rush_bin())
        .args(["-c", &format!("ls -l '{}'", ls_dir.display())])
        .env_remove("LC_ALL")
        .env_remove("LC_TIME")
        .env_remove("LANG")
        .output()
        .unwrap();
    let _ = common::command("/bin/chmod")
        .args(["+a", "everyone allow read", &ls_f.to_string_lossy()])
        .output();
    let _ = common::command(rush_bin())
        .args(["-c", &format!("ls -l '{}'", ls_dir.display())])
        .output()
        .unwrap();

    // 16. Wave S: (a) `BIN`-winning `git/read.rs` (`cmd_show`, `cmd_branch`, `cmd_rev_parse`,
    // `walk_untracked`, `cmd_log`, `compute_tree_to_tree_diff`) + (b) `jq::eval` (`first`/`last`/`add`),
    // `tools::grep` (`LC_ALL=C grep < .`), and `shell::run_simple`/`run_simple_non_func` error/temp paths
    let grepo = dir.join("git_bin_repo");
    std::fs::create_dir_all(grepo.join("sub")).unwrap();
    let g_run = |args: &[&str], cwd: &std::path::Path| {
        common::command("/usr/bin/git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Rush")
            .env("GIT_AUTHOR_EMAIL", "rush@example.com")
            .env("GIT_COMMITTER_NAME", "Rush")
            .env("GIT_COMMITTER_EMAIL", "rush@example.com")
            .output()
            .unwrap()
    };
    assert!(g_run(&["init", "-b", "main"], &grepo).status.success());
    std::fs::write(grepo.join("a.txt"), "hello\n").unwrap();
    std::fs::write(grepo.join("sub/b.txt"), "sub\n").unwrap();
    assert!(g_run(&["add", "."], &grepo).status.success());
    assert!(g_run(&["commit", "-m", "root commit"], &grepo)
        .status
        .success());
    let root_sha = String::from_utf8_lossy(&g_run(&["rev-parse", "HEAD"], &grepo).stdout)
        .trim()
        .to_string();
    std::fs::write(grepo.join("a.txt"), "hello v2\n").unwrap();
    assert!(g_run(&["add", "a.txt"], &grepo).status.success());
    assert!(g_run(&["commit", "-m", "second commit"], &grepo)
        .status
        .success());
    let head_sha = String::from_utf8_lossy(&g_run(&["rev-parse", "HEAD"], &grepo).stdout)
        .trim()
        .to_string();
    // Create remote ref + symbolic remote HEAD + untracked nested git repo + linked worktree
    let rem_dir = grepo.join(".git/refs/remotes/origin");
    std::fs::create_dir_all(&rem_dir).unwrap();
    std::fs::write(rem_dir.join("main"), format!("{head_sha}\n")).unwrap();
    std::fs::write(rem_dir.join("HEAD"), "ref: refs/remotes/origin/main\n").unwrap();
    std::fs::create_dir_all(grepo.join("nested_repo/.git")).unwrap();
    std::fs::write(
        grepo.join("nested_repo/.git/HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();
    let gwt = dir.join("git_bin_wt");
    let _ = g_run(
        &["worktree", "add", "-b", "wt-br", &gwt.to_string_lossy()],
        &grepo,
    );

    let git_bin_script = format!(
        r#"
# `cmd_show`: tree listing (with subdir), root commit (no parent), --stat, --format, unknown flag, missing blob
git show HEAD: >/dev/null
git show '{root}' >/dev/null
git show --stat HEAD >/dev/null
git show --format=oneline HEAD >/dev/null
git show -Z HEAD >/dev/null 2>&1 || true
git show HEAD:no_such_file >/dev/null 2>&1 || true

# `cmd_branch`: -a, -r, --remotes, -v, -Z (exercises remote + symbolic HEAD refs!)
git branch -a >/dev/null
git branch -r >/dev/null
git branch --remotes >/dev/null
git branch -v >/dev/null
git branch -Z >/dev/null 2>&1 || true

# `cmd_rev_parse`: empty, inside .git dir, from subdir, from worktree, --abbrev-ref, --short, unknown/missing
git rev-parse >/dev/null
git -C .git rev-parse --git-dir --is-inside-git-dir --is-inside-work-tree >/dev/null
git -C sub rev-parse --git-dir --git-common-dir --is-inside-work-tree >/dev/null
git -C '{wt}' rev-parse --git-dir --git-common-dir >/dev/null
git rev-parse --abbrev-ref HEAD >/dev/null
git rev-parse --short=7 HEAD >/dev/null
git rev-parse --verify no_such_ref_xyz >/dev/null 2>&1 || true
git rev-parse --bogus-flag-xyz >/dev/null 2>&1 || true

# `walk_untracked`: untracked nested git repo `nested_repo/`
git status --porcelain >/dev/null

# `cmd_log`: -n0, -n1, --max-count=1, --format=%H, --pretty=format:%s, --abbrev-commit, --no-abbrev-commit, range, bad flag
git log -n0 >/dev/null
git log -n1 >/dev/null
git log --max-count=1 >/dev/null
git log --format=%H >/dev/null
git log --pretty=format:%s >/dev/null
git log --abbrev-commit --oneline >/dev/null
git log --no-abbrev-commit --oneline >/dev/null
git log HEAD..HEAD >/dev/null
git log -Z >/dev/null 2>&1 || true
git log no_such_ref_xyz >/dev/null 2>&1 || true

# `jq::eval` (`first`, `last`, `add` on null & number) + `tools::grep` (`LC_ALL=C grep < .`)
printf 'null\n' | jq 'first' >/dev/null
printf 'null\n' | jq 'last' >/dev/null
printf '1\n' | jq 'last' >/dev/null 2>&1 || true
printf '1\n' | jq 'add' >/dev/null 2>&1 || true
LC_ALL=C grep foo < . 2>/dev/null || true

# `shell::run_simple` & `run_simple_non_func` (`exec`, func temp-redir errors, redir abort)
(exec < /no/such/rush_exec_xyz) 2>/dev/null || true
(FOO=1 exec /usr/bin/true)
f_s() {{ echo hi; }}
FOO=1 f_s < /no/such/rush_func_xyz 2>/dev/null || true
(FOO=1 f_s > "${{UNSET_RS_XYZ:?err}}") 2>/dev/null || true
(/bin/echo hi > "${{UNSET_RS_XYZ:?err}}") 2>/dev/null || true
"#,
        root = root_sha,
        wt = gwt.display(),
    );
    let _ = common::command(rush_bin())
        .args(["-c", &git_bin_script])
        .current_dir(&grepo)
        .output()
        .unwrap();
    // Zsh `which` temp-redir error & abort in `shell::run_simple_non_func`
    for z_s in [
        "FOO=1 which echo < /no/such/rush_which_xyz",
        "FOO=1 which echo > \"${UNSET_ZS_XYZ:?err}\"",
    ] {
        let inv_s = format!(
            "eval '{}' < /dev/null && pwd -P >| '{}'",
            z_s,
            cwd_file.display()
        );
        let _ = common::command(rush_bin())
            .args(["--agent-prefix", &inv_s])
            .env("HOME", &dir)
            .output()
            .unwrap();
    }

    // 17. Wave T: `agent::grep_run` fallbacks (`-Z`, `-vl`, `GREP_OPTIONS`, `-r -z`), `expand` (empty `$()`,
    // non-matching `#`/`%` replace, brace edges), `awk` (`parse_slash_matcher` & `parse_awk_program`),
    // `shell::eval_cond` full operator matrix, `tools::grep`/`timeout_tool`
    let snap_g = dir.join("snap_grep.sh");
    for g_t in [
        "grep -Z alpha sample.txt",
        "grep -vl alpha sample.txt",
        "grep -r -z alpha .",
        "GREP_OPTIONS=-i grep -r alpha .",
    ] {
        let inv_gt = format!(
            "source '{}' 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| '{}'",
            snap_g.display(),
            g_t,
            cwd_file.display()
        );
        let _ = common::command(rush_bin())
            .args(["--agent-prefix", &inv_gt])
            .current_dir(&dir)
            .env("HOME", &dir)
            .output()
            .unwrap();
    }
    let t_script = r#"
# `expand`: empty `$()`, non-matching prefix/suffix replace, brace expansion edge cases
E=$()
V="hello"
printf '%s %s %s\n' "$E" "${V/#zzz/X}" "${V/%zzz/X}" >/dev/null
printf '%s\n' {3..1} {a..e..2} {1..5..2} '{unclosed' {a,b >/dev/null 2>&1 || true

# `awk`: `parse_slash_matcher` (escaped slash, unclosed, non-C locale) & `parse_awk_program`
printf 'a/b c\n' | awk '/a\/b/ {print $1}' >/dev/null 2>&1 || true
printf 'a/b c\n' | awk '/unclosed {print}' >/dev/null 2>&1 || true
printf 'a/b c\n' | LC_ALL=fr_FR.UTF-8 awk '/a/ {print $1}' >/dev/null 2>&1 || true
printf 'a b\n' | awk '{++x; print x}' >/dev/null 2>&1 || true
printf 'a b\n' | awk 'NR==1 {print $1, $2; next}' >/dev/null 2>&1 || true
printf 'a b\n' | awk '1 {print}' >/dev/null 2>&1 || true

# `tools::grep` & `tools::timeout_tool`
LC_ALL=C grep -Z alpha sample.txt >/dev/null 2>&1 || true
LC_ALL=C grep -f /dev/null sample.txt >/dev/null 2>&1 || true
timeout 0 /usr/bin/true >/dev/null 2>&1 || true
timeout -s KILL 5 /usr/bin/true >/dev/null 2>&1 || true
timeout notanum /usr/bin/true >/dev/null 2>&1 || true

# `shell::eval_cond` full operator matrix
[[ -e sample.txt && -f sample.txt && -d . && -r sample.txt && -w sample.txt && -s sample.txt ]]
[[ ! -x sample.txt && ! -L sample.txt ]]
[[ 1 -eq 1 && 1 -ne 2 && 1 -lt 2 && 1 -le 1 && 2 -gt 1 && 2 -ge 2 ]]
[[ a < b && b > a && a == a && a != b && abc =~ ^a.*c$ && -n a && ! -z a ]]
"#;
    let _ = common::command(&zsh_link)
        .args([
            "-c",
            &format!(
                "eval '{}' < /dev/null && pwd -P >| '{}'",
                t_script.replace('\'', "'\"'\"'"),
                cwd_file.display()
            ),
        ])
        .current_dir(&dir)
        .env("HOME", &dir)
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args(["-c", t_script])
        .current_dir(&dir)
        .output()
        .unwrap();

    // 18. Wave U: `text::sed_parse` (all 10 edge branches), `text::tr`, `jq::run` (`-n`, `-`, error paths),
    // `agent::grep_stdin` (`-cq`, closed fd 0, EISDIR `< .`, non-UTF-8, no trailing newline),
    // `shell::run_pipe` (`exit` in pipeline), and `ipc::acquire_gate` mock `rpc.sock` error responses
    let u_script = "
for s in '1,xp' '$,2p' '1 p' '1,2q' 's\\a\\b\\' 'p ' '' 's/a/b\nc/'; do
    printf 'a\\n' | sed \"$s\" >/dev/null 2>&1 || true
done
printf 'abc\\n' | tr -c a b >/dev/null 2>&1 || true
printf 'aaab\\n' | tr -s a >/dev/null 2>&1 || true
printf 'abc\\n' | tr -d a >/dev/null 2>&1 || true
printf '123\\n' | tr '[:digit:]' '[:lower:]' >/dev/null 2>&1 || true
jq -n '1 + 2' >/dev/null
jq -n '1 + \"x\"' >/dev/null 2>&1 || true
printf '1\\n' | jq '.' - >/dev/null
printf '1\\n' | jq '.[0]' - >/dev/null 2>&1 || true
printf '[1' | jq '.' - >/dev/null 2>&1 || true
printf 'hi\\n' | (exit 3) || true
";
    let _ = common::command(rush_bin())
        .args(["-c", u_script])
        .current_dir(&dir)
        .output()
        .unwrap();

    for gs_cmd in [
        "grep -cq alpha",
        "grep alpha <&-",
        "grep alpha < .",
        "printf 'alpha' | grep alpha",
        "printf '\\377\\376\\n' | grep alpha",
    ] {
        let inv_gs = format!(
            "source '{}' 2>/dev/null || true && eval '{}' && pwd -P >| '{}'",
            snap_g.display(),
            gs_cmd.replace('\'', "'\"'\"'"),
            cwd_file.display()
        );
        let _ = common::command(rush_bin())
            .args(["--agent-prefix", &inv_gs])
            .current_dir(&dir)
            .env("HOME", &dir)
            .output()
            .unwrap();
    }

    // `ipc::acquire_gate` mock `rpc.sock` error responses (EOF, bad JSON, `ok:false`)
    let gate_err_dir = PathBuf::from(format!("/tmp/rd-gerr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&gate_err_dir);
    std::fs::create_dir_all(&gate_err_dir).unwrap();
    let gate_sock = gate_err_dir.join("rpc.sock");
    if let Ok(listener) = std::os::unix::net::UnixListener::bind(&gate_sock) {
        let _ = listener.set_nonblocking(true);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_c = stop.clone();
        let srv = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let mut n = 0u8;
            while n < 3 && !stop_c.load(std::sync::atomic::Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let mut line = String::new();
                        let _ = BufReader::new(&s).read_line(&mut line);
                        match n {
                            0 => {} // immediate EOF
                            1 => {
                                let _ = s.write_all(b"{not_json\n");
                            }
                            _ => {
                                let _ = s.write_all(b"{\"ok\":false}\n");
                            }
                        }
                        n += 1;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        for _ in 0..3 {
            let _ = common::command(rush_bin())
                .args(["-c", "cargo --version >/dev/null 2>&1 || true"])
                .env("RUSH_DAEMON_DIR", &gate_err_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = srv.join();
    }
    let _ = std::fs::remove_dir_all(&gate_err_dir);

    // 19. Wave V: `arith.rs` (`ternary`, `apply`, `unary` in BIN), `env_boot.rs` (login shell with
    // unset HOME/USER, skip, and corrupt `.profile`), `captools::id` fallbacks, `agent::execute_rush_prog`
    // (`return 2` non-Exit flow), `agent::load_index` missing snapshot, `zsh::visible` control/high bytes,
    // and `pattern::glob_rec` double-slash / missing dir
    let v_script = r#"
echo $((0 && 1)) $((2 >= 1)) $((+5)) >/dev/null
(echo $((1 ? 2))) 2>/dev/null || true
(echo $((0 ? 2))) 2>/dev/null || true
id -Z >/dev/null 2>&1 || true
id -u extra_arg >/dev/null 2>&1 || true
echo a//b* /no/such/rush_glob_dir_xyz/* >/dev/null 2>&1 || true
"#;
    let _ = common::command(rush_bin())
        .args(["-c", v_script])
        .current_dir(&dir)
        .output()
        .unwrap();
    // `env_boot`: login shell `-l` with HOME/USER unset, with `RUSH_SKIP_ENV_BOOT=1`, and with corrupt `.profile`
    let boot_home = dir.join("boot_home");
    std::fs::create_dir_all(&boot_home).unwrap();
    std::fs::write(boot_home.join(".profile"), "if true; then\n").unwrap();
    let _ = common::command(rush_bin())
        .args(["-l", "-c", "echo boot_ok"])
        .env("HOME", &boot_home)
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args(["-l", "-c", "echo boot_skip"])
        .env("HOME", &boot_home)
        .env("RUSH_SKIP_ENV_BOOT", "1")
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args(["-l", "-c", "echo $HOME $USER"])
        .env_remove("HOME")
        .env_remove("USER")
        .output()
        .unwrap();
    // `agent::execute_rush_prog` (`return 2` non-Exit flow) + `load_index` missing snapshot + `zsh::visible`
    let _ = common::command(rush_bin())
        .args([
            "--agent-prefix",
            &format!(
                "source '/no/such/rush_snap_missing.sh' 2>/dev/null || true && eval 'return 2' < /dev/null && pwd -P >| '{}'",
                cwd_file.display()
            ),
        ])
        .env("HOME", &dir)
        .output()
        .unwrap();
    let _ = common::command(rush_bin())
        .args([
            "--agent-prefix",
            &format!(
                "eval 'cd \"bad\x7f\nname\"' < /dev/null && pwd -P >| '{}'",
                cwd_file.display()
            ),
        ])
        .env("HOME", &dir)
        .output()
        .unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}
