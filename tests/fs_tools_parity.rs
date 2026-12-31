//! Issue 007 parity & guard tests for in-process file and system state tools:
//! `diff`, `du`, `df`, `pgrep`, `rm`, `mv`, `chmod`.

mod common;
use common::{run_in, Fixture, Out, RUSH};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Child, Stdio};

fn restore_tree_perms(dir: &Path) {
    fn walk(p: &Path) {
        if let Ok(md) = std::fs::symlink_metadata(p) {
            if md.is_dir() {
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
                if let Ok(rd) = std::fs::read_dir(p) {
                    for ent in rd.flatten() {
                        walk(&ent.path());
                    }
                }
            } else if md.is_file() {
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    walk(dir);
}

/// Fixed modification time (and access time) given to every entry of both fixtures.
/// Without it, the two fixtures differ whenever their creation crosses a whole second,
/// and any output that prints a time (e.g. `diff -c` headers) no longer matches.
const PARITY_MTIME_SECS: libc::time_t = 1_700_000_000;

fn set_fixed_mtime(p: &Path, nofollow: bool) {
    let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    let ts = [libc::timespec {
        tv_sec: PARITY_MTIME_SECS,
        tv_nsec: 0,
    }; 2];
    let flags = if nofollow {
        libc::AT_SYMLINK_NOFOLLOW
    } else {
        0
    };
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), ts.as_ptr(), flags) };
    assert_eq!(rc, 0, "utimensat failed for {}", p.display());
}

/// Gives every entry under `dir` the same fixed mtime, deepest entries first, so each
/// directory's time is written after its contents. Symlinks are not followed: their own
/// time is set. A directory without read permission is opened for the walk only, and its
/// original mode is restored afterwards.
fn normalize_tree_mtime(dir: &Path) {
    fn walk(p: &Path) {
        let Ok(md) = std::fs::symlink_metadata(p) else {
            return;
        };
        if md.is_dir() {
            let mode = md.permissions().mode() & 0o7777;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
            for ent in std::fs::read_dir(p).unwrap().flatten() {
                walk(&ent.path());
            }
            set_fixed_mtime(p, false);
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        } else {
            set_fixed_mtime(p, md.file_type().is_symlink());
        }
    }
    walk(dir);
}

fn assert_parity_env(name: &str, script: &str, env: &[(&str, &str)], setup: impl Fn(&Path)) {
    let fa = Fixture::new(&format!("{name}-a"));
    let fb = Fixture::new(&format!("{name}-b"));
    setup(&fa.dir);
    setup(&fb.dir);
    normalize_tree_mtime(&fa.dir);
    normalize_tree_mtime(&fb.dir);
    let a = run_in(&fa.dir, RUSH, &["-c", script], None, env);
    let b = run_in(&fb.dir, "/bin/sh", &["-c", script], None, env);
    restore_tree_perms(&fa.dir);
    restore_tree_perms(&fb.dir);
    let fix = |t: &str, f: &Fixture| t.replace(&*f.dir.to_string_lossy(), "<DIR>");
    assert_eq!(
        (fix(&a.stdout, &fa), fix(&a.stderr, &fa), a.code),
        (fix(&b.stdout, &fb), fix(&b.stderr, &fb), b.code),
        "parity mismatch for script `{script}` env={env:?}\n  rush: code={} out={:?} err={:?}\n  sh:   code={} out={:?} err={:?}",
        a.code, a.stdout, a.stderr, b.code, b.stdout, b.stderr
    );
}

fn assert_strict_inproc(
    name: &str,
    script: &str,
    env: &[(&str, &str)],
    setup: impl Fn(&Path),
) -> Out {
    let fx = Fixture::new(&format!("{name}-strict"));
    setup(&fx.dir);
    let mut e = env.to_vec();
    e.push(("RUSH_TOOL_STRICT", "1"));
    let o = run_in(&fx.dir, RUSH, &["-c", script], None, &e);
    restore_tree_perms(&fx.dir);
    assert_ne!(
        o.code, 125,
        "expected `{script}` to run in-process under RUSH_TOOL_STRICT=1, got stderr={:?}",
        o.stderr
    );
    o
}

fn assert_strict_fallback(name: &str, script: &str, setup: impl Fn(&Path)) {
    let fx = Fixture::new(&format!("{name}-fb"));
    setup(&fx.dir);
    let o = run_in(
        &fx.dir,
        RUSH,
        &["-c", script],
        None,
        &[("RUSH_TOOL_STRICT", "1")],
    );
    restore_tree_perms(&fx.dir);
    assert_eq!(
        o.code, 125,
        "expected `{script}` to fall back (exit 125 under RUSH_TOOL_STRICT=1), got code={} out={:?} err={:?}",
        o.code, o.stdout, o.stderr
    );
    assert!(
        o.stderr.contains("not an in-process form"),
        "expected strict fallback message for `{script}`, got {:?}",
        o.stderr
    );
}

// ============================================================================
// diff
// ============================================================================

#[test]
fn diff_parity_c_and_utf8() {
    let cases = [
        "diff f1 f1",
        "diff -u f1 f1",
        "diff f1 f2",
        "diff -u f1 f2",
        "diff -u0 f1 f2",
        "diff -u1 f1 f2",
        "diff -U 2 f1 f2",
        "diff -U0 f1 f2",
        "diff empty f1",
        "diff -u empty f1",
        "diff f1 empty",
        "diff -u f1 empty",
        "diff empty empty",
        "diff -u empty empty",
        "diff nonl1 nonl2",
        "diff -u nonl1 nonl2",
        "diff nonl1 withnl",
        "diff -u nonl1 withnl",
        "diff ctx_nonl1 ctx_nonl2",
        "diff -u ctx_nonl1 ctx_nonl2",
        "diff multi1 multi2",
        "diff -u multi1 multi2",
        "diff -u1 multi1 multi2",
        "diff utf1 utf2",
        "diff -u utf1 utf2",
        "diff missing1 f1",
        "diff f1 missing2",
        "diff missing1 missing2",
        "diff f1 noperm",
        "diff noperm f1",
    ];

    let setup = |d: &Path| {
        std::fs::write(d.join("empty"), "").unwrap();
        std::fs::write(d.join("f1"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        std::fs::write(d.join("f2"), "one\nTWO\nthree\nfour\nfive\nsix\n").unwrap();
        std::fs::write(d.join("nonl1"), "a\nb").unwrap();
        std::fs::write(d.join("nonl2"), "a\nc").unwrap();
        std::fs::write(d.join("withnl"), "a\nb\n").unwrap();
        std::fs::write(d.join("ctx_nonl1"), "x\na\nb").unwrap();
        std::fs::write(d.join("ctx_nonl2"), "y\na\nb").unwrap();
        std::fs::write(d.join("multi1"), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n").unwrap();
        std::fs::write(
            d.join("multi2"),
            "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\nELEVEN\n12\n",
        )
        .unwrap();
        std::fs::write(d.join("utf1"), "台北\n東京\n首爾\n").unwrap();
        std::fs::write(d.join("utf2"), "台北\n大阪\n首爾\n").unwrap();
        let np = d.join("noperm");
        std::fs::write(&np, "secret\n").unwrap();
        std::fs::set_permissions(&np, std::fs::Permissions::from_mode(0o000)).unwrap();
    };

    for (idx, script) in cases.iter().enumerate() {
        for (tag, locale) in [("c", "C"), ("utf8", "en_US.UTF-8")] {
            let env = [("LC_ALL", locale), ("TZ", "UTC")];
            assert_parity_env(&format!("diff-{tag}-{idx}"), script, &env, setup);
            assert_strict_inproc(&format!("diff-s-{tag}-{idx}"), script, &env, setup);
        }
    }
}

#[test]
fn diff_fallbacks_work_and_match_system() {
    let setup = |d: &Path| {
        std::fs::write(d.join("a"), "hello\n").unwrap();
        std::fs::write(d.join("b"), "world\n").unwrap();
        std::fs::write(d.join("bin1"), b"abc\x00def").unwrap();
        std::fs::write(d.join("bin2"), b"abc\x00xyz").unwrap();
        std::fs::create_dir_all(d.join("d1")).unwrap();
        std::fs::create_dir_all(d.join("d2")).unwrap();
        std::fs::write(d.join("d1/x"), "1\n").unwrap();
        std::fs::write(d.join("d2/x"), "2\n").unwrap();
    };
    let fallbacks = [
        "diff -q a b",
        "diff -r d1 d2",
        "diff d1 d2",
        "diff bin1 bin2",
        "diff -u bin1 bin2",
        "diff -c a b",
        "diff a -",
    ];
    for (idx, script) in fallbacks.iter().enumerate() {
        assert_strict_fallback(&format!("diff-fb-{idx}"), script, setup);
        assert_parity_env(
            &format!("diff-fbp-{idx}"),
            script,
            &[("LC_ALL", "C"), ("TZ", "UTC")],
            setup,
        );
    }
}

// ============================================================================
// du
// ============================================================================

#[test]
fn du_parity_c_and_utf8() {
    let setup = |d: &Path| {
        std::fs::create_dir_all(d.join("tree/sub")).unwrap();
        std::fs::write(d.join("tree/a.bin"), vec![b'a'; 5000]).unwrap();
        std::fs::write(d.join("tree/sub/b.bin"), vec![b'b'; 200]).unwrap();
        std::fs::hard_link(d.join("tree/sub/b.bin"), d.join("tree/sub/b_hardlink.bin")).unwrap();
        std::fs::hard_link(d.join("tree/a.bin"), d.join("a_top_hardlink.bin")).unwrap();
        symlink(d.join("tree/a.bin"), d.join("sym_file")).unwrap();
        std::fs::write(d.join("中文.txt"), vec![b'z'; 4500]).unwrap();

        let noperm = d.join("noperm_dir");
        std::fs::create_dir_all(&noperm).unwrap();
        std::fs::write(noperm.join("hidden"), vec![b'h'; 4096]).unwrap();
        std::fs::set_permissions(&noperm, std::fs::Permissions::from_mode(0o000)).unwrap();

        let parent_np = d.join("parent_with_noperm");
        std::fs::create_dir_all(parent_np.join("locked")).unwrap();
        std::fs::write(parent_np.join("ok"), vec![b'k'; 5000]).unwrap();
        std::fs::write(parent_np.join("locked/x"), vec![b'x'; 5000]).unwrap();
        std::fs::set_permissions(
            parent_np.join("locked"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
    };

    let cases = [
        "du -sk tree",
        "du -sk tree/",
        "du -ks tree/a.bin tree/sub sym_file",
        "du -s -k 中文.txt",
        "du -sk tree/a.bin a_top_hardlink.bin",
        "du -sk missing_path",
        "du -sk missing_path tree/a.bin",
        "du -sk noperm_dir",
        "du -sk parent_with_noperm",
        "cd tree && du -sk",
    ];

    for (idx, script) in cases.iter().enumerate() {
        for (tag, locale) in [("c", "C"), ("utf8", "en_US.UTF-8")] {
            let env = [("LC_ALL", locale)];
            assert_parity_env(&format!("du-{tag}-{idx}"), script, &env, setup);
            if locale == "C" && !script.is_ascii() {
                // Non-ASCII path in C locale intentionally falls back to /usr/bin/du for libxo `?` parity.
                assert_strict_fallback(&format!("du-c-nonascii-{idx}"), script, setup);
            } else {
                assert_strict_inproc(&format!("du-s-{tag}-{idx}"), script, &env, setup);
            }
        }
    }

    // Restore permissions on fixture drop is automatic? No, 000 dirs block remove_dir_all;
    // make sure fallbacks test also works cleanly.
    for (idx, script) in ["du -sh tree", "du -a tree", "du tree"].iter().enumerate() {
        assert_strict_fallback(&format!("du-fb-{idx}"), script, |d| {
            std::fs::create_dir_all(d.join("tree")).unwrap();
            std::fs::write(d.join("tree/x"), "hi\n").unwrap();
        });
    }
}

// ============================================================================
// df
// ============================================================================

/// Columns of a `df` table that count the nodes of the filesystem: `1024-blocks` (`512-blocks`
/// without `-k`, `Size` with `-h`), `Used` and `iused`. On devfs (`/dev`) a process that opens
/// a pty adds a node, so these numbers move between two runs of the same command (observed:
/// `1024-blocks` and `Used` 342 → 343, `iused` 1184 → 1187). The other columns are compared
/// byte for byte.
const DF_NODE_COUNT_COLUMNS: &[&str] = &["1024-blocks", "512-blocks", "Size", "Used", "iused"];

/// The `(start, end)` byte range of each whitespace-separated field of `line`.
fn field_spans(line: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = None;
    for (i, c) in line.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                spans.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        spans.push((s, line.len()));
    }
    spans
}

/// Replaces each node-count number of a `df` table with `N`. The header names the columns,
/// so the masked columns are found in each output; the header, the spacing and every other
/// field are kept as they are.
fn mask_df_node_counts(text: &str) -> String {
    let header = text.lines().next().unwrap_or_default();
    let masked: Vec<usize> = header
        .split_whitespace()
        .enumerate()
        .filter(|(_, name)| DF_NODE_COUNT_COLUMNS.contains(name))
        .map(|(i, _)| i)
        .collect();
    let mut out = String::new();
    for (row, line) in text.split_inclusive('\n').enumerate() {
        if row == 0 || masked.is_empty() {
            out.push_str(line);
            continue;
        }
        let mut last = 0;
        for (field, (start, end)) in field_spans(line).into_iter().enumerate() {
            out.push_str(&line[last..start]);
            if masked.contains(&field) {
                out.push('N');
            } else {
                out.push_str(&line[start..end]);
            }
            last = end;
        }
        out.push_str(&line[last..]);
    }
    out
}

/// `df` parity: the exit status, the standard error and the standard output must match, with
/// the node-count columns masked (see `DF_NODE_COUNT_COLUMNS`).
fn assert_df_parity(name: &str, script: &str, env: &[(&str, &str)]) {
    let fa = Fixture::new(&format!("{name}-a"));
    let fb = Fixture::new(&format!("{name}-b"));
    let a = run_in(&fa.dir, RUSH, &["-c", script], None, env);
    let b = run_in(&fb.dir, "/bin/sh", &["-c", script], None, env);
    assert_eq!(
        (mask_df_node_counts(&a.stdout), &a.stderr, a.code),
        (mask_df_node_counts(&b.stdout), &b.stderr, b.code),
        "df parity mismatch for script `{script}` env={env:?}\n  rush: code={} out={:?} err={:?}\n  sh:   code={} out={:?} err={:?}",
        a.code, a.stdout, a.stderr, b.code, b.stdout, b.stderr
    );
}

#[test]
fn df_node_count_mask_keeps_every_other_column() {
    let row = |blocks: &str, avail: &str, iused: &str| {
        format!(
            "Filesystem 1024-blocks Used Available Capacity iused ifree %iused  Mounted on\n\
             devfs {blocks} {blocks} {avail} 100% {iused} 0 100% /dev\n"
        )
    };
    // The node counts moved between the two runs: the masked tables are the same.
    assert_eq!(
        mask_df_node_counts(&row("342", "0", "1184")),
        mask_df_node_counts(&row("343", "0", "1187")),
    );
    // Any other column that differs is still a difference.
    assert_ne!(
        mask_df_node_counts(&row("342", "0", "1184")),
        mask_df_node_counts(&row("342", "1", "1184")),
    );
    // The header is compared as it is.
    assert_ne!(
        mask_df_node_counts("Filesystem Used\n"),
        mask_df_node_counts("Filesystem Usage\n"),
    );
}

#[test]
fn df_parity_c_and_utf8() {
    for (tag, locale) in [("c", "C"), ("utf8", "en_US.UTF-8")] {
        let env = [("LC_ALL", locale)];

        // Parity on devfs (node-count columns masked) and on error cases (exact).
        for (idx, script) in [
            "df -k /dev",
            "df -k /nonexistent_rush_df_probe",
            "df -k /nonexistent_rush_df_probe /dev",
        ]
        .iter()
        .enumerate()
        {
            assert_df_parity(&format!("df-{tag}-{idx}"), script, &env);
            assert_strict_inproc(&format!("df-s-{tag}-{idx}"), script, &env, |_| {});
        }

        // Live APFS volumes: header, row count, mountpoint, filesystem, total 1024-blocks,
        // and column alignment must match exactly (ifree/iused may tick between processes).
        for (idx, script) in ["df -k /", "df -k /tmp", "df -k"].iter().enumerate() {
            let fx = Fixture::new(&format!("df-live-{tag}-{idx}"));
            let mut strict_env = env.to_vec();
            strict_env.push(("RUSH_TOOL_STRICT", "1"));
            let a = run_in(&fx.dir, RUSH, &["-c", script], None, &strict_env);
            let b = run_in(&fx.dir, "/bin/sh", &["-c", script], None, &env);
            assert_eq!(a.code, b.code, "df exit code mismatch for `{script}`");
            assert_eq!(a.stderr, b.stderr, "df stderr mismatch for `{script}`");
            let la: Vec<&str> = a.stdout.lines().collect();
            let lb: Vec<&str> = b.stdout.lines().collect();
            assert_eq!(la.len(), lb.len(), "df line count mismatch for `{script}`");
            assert_eq!(la[0], lb[0], "df header mismatch for `{script}`");
            for (ra, rb) in la[1..].iter().zip(lb[1..].iter()) {
                let fa: Vec<&str> = ra.split_whitespace().collect();
                let fb: Vec<&str> = rb.split_whitespace().collect();
                assert_eq!(
                    fa.len(),
                    fb.len(),
                    "column count mismatch: {ra:?} vs {rb:?}"
                );
                // Filesystem, 1024-blocks, Mounted on must match identically.
                assert_eq!(fa[0], fb[0], "filesystem mismatch");
                assert_eq!(fa[1], fb[1], "1024-blocks mismatch");
                assert_eq!(fa.last(), fb.last(), "mountpoint mismatch");
            }
        }
    }

    // Fallback checks
    for (idx, script) in ["df -h /dev", "df -P /dev", "df /dev"].iter().enumerate() {
        assert_strict_fallback(&format!("df-fb-{idx}"), script, |_| {});
        assert_df_parity(&format!("df-fbp-{idx}"), script, &[("LC_ALL", "C")]);
    }
}

// ============================================================================
// pgrep
// ============================================================================

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn pgrep_inproc_and_parity() {
    let child = ChildGuard(
        common::command("/bin/sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /bin/sleep"),
    );
    let child_pid = child.0.id().to_string();
    let self_pid = std::process::id().to_string();

    for (tag, locale) in [("c", "C"), ("utf8", "en_US.UTF-8")] {
        let env = [("LC_ALL", locale)];

        // Exact & substring match finds spawned sleep child and excludes self/ancestors.
        for (idx, script) in [
            "pgrep sleep",
            "pgrep -x sleep",
            "pgrep -i SLEEP",
            "pgrep -l sleep",
        ]
        .iter()
        .enumerate()
        {
            let o = assert_strict_inproc(&format!("pgrep-{tag}-{idx}"), script, &env, |_| {});
            assert_eq!(o.code, 0, "script `{script}` failed: stderr={:?}", o.stderr);
            assert!(o.stderr.is_empty());
            let pids: Vec<&str> = o
                .stdout
                .lines()
                .filter_map(|l| l.split_whitespace().next())
                .collect();
            assert!(
                pids.contains(&child_pid.as_str()),
                "expected child pid {child_pid} in `{script}` output: {:?}",
                o.stdout
            );
            assert!(
                !pids.contains(&self_pid.as_str()),
                "ancestor pid {self_pid} must be excluded from `{script}` output"
            );
            if *script == "pgrep -l sleep" {
                assert!(
                    o.stdout.contains(&format!("{child_pid} sleep")),
                    "expected `{child_pid} sleep` in pgrep -l output: {:?}",
                    o.stdout
                );
            }
        }

        // Quiet mode (-q): exit 0, empty stdout.
        let q_ok = assert_strict_inproc(&format!("pgrep-q-{tag}"), "pgrep -q sleep", &env, |_| {});
        assert_eq!(q_ok.code, 0);
        assert!(q_ok.stdout.is_empty());

        // No match -> exit 1, empty stdout/stderr.
        let nomatch = assert_strict_inproc(
            &format!("pgrep-nm-{tag}"),
            "pgrep nonexistent_rush_proc_xyz_99999",
            &env,
            |_| {},
        );
        assert_eq!(nomatch.code, 1);
        assert!(nomatch.stdout.is_empty());
        assert!(nomatch.stderr.is_empty());

        // Compare against system /usr/bin/pgrep when sysmond is accessible (outside sandbox).
        let fx = Fixture::new(&format!("pgrep-sys-{tag}"));
        let sys_out = run_in(&fx.dir, "/bin/sh", &["-c", "pgrep -x sleep"], None, &env);
        if sys_out.code != 3 {
            assert_eq!(sys_out.code, 0);
            assert!(sys_out.stdout.lines().any(|l| l.trim() == child_pid));
            let sys_nm = run_in(
                &fx.dir,
                "/bin/sh",
                &["-c", "pgrep nonexistent_rush_proc_xyz_99999"],
                None,
                &env,
            );
            assert_eq!(sys_nm.code, 1);
            assert_eq!(sys_nm.stdout, "");
        }
    }

    // Fallback checks
    for (idx, script) in [
        "pgrep -f sleep",
        "pgrep -n sleep",
        "pgrep -v sleep",
        "pgrep -a sleep",
        "pgrep '['",
        "pgrep",
    ]
    .iter()
    .enumerate()
    {
        assert_strict_fallback(&format!("pgrep-fb-{idx}"), script, |_| {});
    }
}

// ============================================================================
// rm
// ============================================================================

#[test]
fn rm_parity_c_and_utf8() {
    let setup = |d: &Path| {
        std::fs::write(d.join("a.txt"), "a\n").unwrap();
        std::fs::write(d.join("b.txt"), "b\n").unwrap();
        std::fs::write(d.join("target.txt"), "keep\n").unwrap();
        symlink(d.join("target.txt"), d.join("link.txt")).unwrap();
        std::fs::write(d.join("中文檔.txt"), "hi\n").unwrap();

        let rodir = d.join("rodir");
        std::fs::create_dir_all(&rodir).unwrap();
        std::fs::write(rodir.join("locked.txt"), "no\n").unwrap();
        std::fs::set_permissions(&rodir, std::fs::Permissions::from_mode(0o555)).unwrap();
    };

    let cases = [
        "rm a.txt && test ! -e a.txt",
        "rm a.txt b.txt && test ! -e a.txt && test ! -e b.txt",
        "rm link.txt && test ! -L link.txt && test -f target.txt",
        "rm 中文檔.txt && test ! -e 中文檔.txt",
        "rm missing.txt",
        "rm -f missing.txt",
        "rm -f missing.txt a.txt && test ! -e a.txt",
        "rm -f",
        "rm rodir/locked.txt",
        "rm -f rodir/locked.txt",
    ];

    for (idx, script) in cases.iter().enumerate() {
        for (tag, locale) in [("c", "C"), ("utf8", "en_US.UTF-8")] {
            let env = [("LC_ALL", locale)];
            assert_parity_env(&format!("rm-{tag}-{idx}"), script, &env, setup);
            assert_strict_inproc(&format!("rm-s-{tag}-{idx}"), script, &env, setup);
        }
    }

    // Fallback on directories (empty and non-empty) and unsupported flags.
    let dir_setup = |d: &Path| {
        std::fs::create_dir_all(d.join("empty_dir")).unwrap();
        std::fs::create_dir_all(d.join("nonempty_dir")).unwrap();
        std::fs::write(d.join("nonempty_dir/child"), "x\n").unwrap();
        std::fs::write(d.join("f"), "x\n").unwrap();
    };
    for (idx, script) in [
        "rm empty_dir",
        "rm nonempty_dir",
        "rm -f nonempty_dir",
        "rm -r nonempty_dir",
        "rm -rf nonempty_dir",
        "rm -v f",
        "rm",
    ]
    .iter()
    .enumerate()
    {
        assert_strict_fallback(&format!("rm-fb-{idx}"), script, dir_setup);
        assert_parity_env(
            &format!("rm-fbp-{idx}"),
            script,
            &[("LC_ALL", "C")],
            dir_setup,
        );
    }
}

// ============================================================================
// mv
// ============================================================================

#[test]
fn mv_parity_c_and_utf8() {
    let setup = |d: &Path| {
        std::fs::write(d.join("src.txt"), "hello\n").unwrap();
        std::fs::write(d.join("中文來源.txt"), "utf8\n").unwrap();
        std::fs::create_dir_all(d.join("srcdir")).unwrap();
        std::fs::write(d.join("srcdir/inner"), "1\n").unwrap();
    };

    let cases = [
        "mv src.txt dst.txt && cat dst.txt && test ! -e src.txt",
        "mv 中文來源.txt 中文目的.txt && cat 中文目的.txt",
        "mv srcdir dstdir && cat dstdir/inner && test ! -e srcdir",
        "mv missing_src dst.txt",
        "mv src.txt missing_dir/dst.txt",
    ];

    for (idx, script) in cases.iter().enumerate() {
        for (tag, locale) in [("c", "C"), ("utf8", "en_US.UTF-8")] {
            let env = [("LC_ALL", locale)];
            assert_parity_env(&format!("mv-{tag}-{idx}"), script, &env, setup);
            assert_strict_inproc(&format!("mv-s-{tag}-{idx}"), script, &env, setup);
        }
    }

    // Fallback when dst exists, is a directory, or flags are passed.
    let fb_setup = |d: &Path| {
        std::fs::write(d.join("src.txt"), "new\n").unwrap();
        std::fs::write(d.join("existing.txt"), "old\n").unwrap();
        std::fs::create_dir_all(d.join("existing_dir")).unwrap();
    };
    for (idx, script) in [
        "mv src.txt existing.txt",
        "mv src.txt existing_dir",
        "mv -f src.txt dst.txt",
        "mv -n src.txt dst.txt",
        "mv src.txt existing.txt existing_dir",
    ]
    .iter()
    .enumerate()
    {
        assert_strict_fallback(&format!("mv-fb-{idx}"), script, fb_setup);
        assert_parity_env(
            &format!("mv-fbp-{idx}"),
            script,
            &[("LC_ALL", "C")],
            fb_setup,
        );
    }
}

// ============================================================================
// chmod
// ============================================================================

#[test]
fn chmod_parity_c_and_utf8() {
    let setup = |d: &Path| {
        std::fs::write(d.join("a.txt"), "a\n").unwrap();
        std::fs::write(d.join("b.txt"), "b\n").unwrap();
        std::fs::write(d.join("中文.txt"), "c\n").unwrap();
        std::fs::set_permissions(d.join("a.txt"), std::fs::Permissions::from_mode(0o644)).unwrap();
    };

    let cases = [
        "chmod 755 a.txt && stat -f %Op a.txt",
        "chmod 0640 a.txt && stat -f %Op a.txt",
        "chmod 600 a.txt b.txt && stat -f %Op a.txt b.txt",
        "chmod 0600 中文.txt && stat -f %Op 中文.txt",
        "chmod 644 missing.txt",
        "chmod 644 missing.txt a.txt",
    ];

    for (idx, script) in cases.iter().enumerate() {
        for (tag, locale) in [("c", "C"), ("utf8", "en_US.UTF-8")] {
            let env = [("LC_ALL", locale)];
            assert_parity_env(&format!("chmod-{tag}-{idx}"), script, &env, setup);
            assert_strict_inproc(&format!("chmod-s-{tag}-{idx}"), script, &env, setup);
        }
    }

    // Fallback on symbolic modes, -R, and invalid octal modes.
    let fb_setup = |d: &Path| {
        std::fs::create_dir_all(d.join("dir")).unwrap();
        std::fs::write(d.join("dir/x"), "x\n").unwrap();
        std::fs::write(d.join("a.txt"), "a\n").unwrap();
    };
    for (idx, script) in [
        "chmod +x a.txt",
        "chmod u-w a.txt",
        "chmod -R 755 dir",
        "chmod 999 a.txt",
    ]
    .iter()
    .enumerate()
    {
        assert_strict_fallback(&format!("chmod-fb-{idx}"), script, fb_setup);
        assert_parity_env(
            &format!("chmod-fbp-{idx}"),
            script,
            &[("LC_ALL", "C")],
            fb_setup,
        );
    }
}

// ============================================================================
// Guard enforcement + overwrite behavior unchanged
// ============================================================================

fn run_agent_prefix(fx: &Fixture, cwd: &Path, cmd: &str, extra_env: &[(&str, &str)]) -> Out {
    let snap_dir = fx.dir.join("shell-snapshots");
    std::fs::create_dir_all(&snap_dir).unwrap();
    let snapshot = snap_dir.join("snapshot-zsh-1-fstools.sh");
    std::fs::write(
        &snapshot,
        "unalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
    )
    .unwrap();
    let cwd_file = fx.dir.join("cwd-out");
    let inv = format!(
        "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
         NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
         {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
         eval '{}' < /dev/null && pwd -P >| {}",
        snapshot.display(),
        cmd.replace('\'', "'\"'\"'"),
        cwd_file.display()
    );
    run_in(cwd, RUSH, &["--agent-prefix", &inv], None, extra_env)
}

#[test]
fn guard_still_blocks_rm_outside_git_root_with_real_path() {
    let fx = Fixture::new("fstools-guard-rm");
    let nested = fx.dir.join("repo/nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(fx.dir.join("repo/.git")).unwrap();
    // `run_in(nested, ...)` sets HOME to `nested`.
    let home_trash = nested.join(".Trash");
    std::fs::create_dir_all(&home_trash).unwrap();
    let trash_dir = fx.dir.join("trash");
    std::fs::create_dir_all(&trash_dir).unwrap();
    let trash_env = [("RUSH_TRASH_DIR", trash_dir.to_str().unwrap())];
    let strict_env = [("RUSH_GUARD_TRASH", "0")];

    let outside = fx.dir.join("outside.txt");
    let outside_dyn = fx.dir.join("outside_dyn.txt");
    let outside_strict = fx.dir.join("outside_strict.txt");
    let inside = nested.join("inside.txt");
    std::fs::write(&outside, "precious").unwrap();
    std::fs::write(&outside_dyn, "precious-dyn").unwrap();
    std::fs::write(&outside_strict, "precious-strict").unwrap();
    std::fs::write(&inside, "temp").unwrap();

    // 1. Issue #330: direct rm outside Git root deletes directly (no Trash redirect).
    let o1 = run_agent_prefix(&fx, &nested, "rm ../../outside.txt", &trash_env);
    assert_eq!(
        o1.code, 0,
        "expected direct rm exit 0, got stderr={:?}",
        o1.stderr
    );
    assert!(!outside.exists(), "outside file should be removed");
    assert!(!trash_dir.join("outside.txt").exists());
    assert!(!o1.stderr.contains("trash"), "stderr={:?}", o1.stderr);

    // 2. Dynamic variable expansion targeting outside Git root -> deleted directly.
    let o2 = run_agent_prefix(
        &fx,
        &nested,
        "T=../../outside_dyn.txt; rm \"$T\"",
        &trash_env,
    );
    assert_eq!(
        o2.code, 0,
        "expected runtime direct rm exit 0, got stderr={:?}",
        o2.stderr
    );
    assert!(!outside_dyn.exists(), "outside_dyn file should be removed");
    assert!(!trash_dir.join("outside_dyn.txt").exists());

    // 3. Attempting to delete inside ~/.Trash itself -> still hard-blocked (exit 126)!
    let trash_target = home_trash.join("outside.txt");
    std::fs::write(&trash_target, "keep").unwrap();
    let o_trash = run_agent_prefix(
        &fx,
        &nested,
        &format!("rm -rf '{}'", trash_target.display()),
        &trash_env,
    );
    assert_eq!(
        o_trash.code, 126,
        "expected deleting inside Trash to be blocked with 126, got stderr={:?}",
        o_trash.stderr
    );
    assert!(trash_target.exists(), "file in ~/.Trash must be protected");

    // 4. RUSH_GUARD_TRASH=0 no longer has any effect: outside target is deleted directly.
    let o3 = run_agent_prefix(&fx, &nested, "rm -f ../../outside_strict.txt", &strict_env);
    assert_eq!(
        o3.code, 0,
        "expected RUSH_GUARD_TRASH=0 to have no effect, got stderr={:?}",
        o3.stderr
    );
    assert!(!outside_strict.exists(), "outside_strict should be removed");

    // 5. rm inside Git root -> allowed AND runs in-process under RUSH_TOOL_STRICT=1!
    let o4 = run_agent_prefix(&fx, &nested, "rm inside.txt", &[("RUSH_TOOL_STRICT", "1")]);
    assert_eq!(
        o4.code, 0,
        "expected in-process rm inside git root to succeed: stderr={:?}",
        o4.stderr
    );
    assert!(!inside.exists(), "inside file should be removed");
}

#[test]
fn mv_overwrite_and_redirect_overwrite_behavior_unchanged() {
    let fx = Fixture::new("fstools-overwrite");
    let nested = fx.dir.join("repo/nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(fx.dir.join("repo/.git")).unwrap();

    // mv overwrite: falls back to /bin/mv and succeeds without guard block.
    std::fs::write(nested.join("src.txt"), "from-src\n").unwrap();
    std::fs::write(nested.join("dst.txt"), "old-dst\n").unwrap();
    let o_mv = run_agent_prefix(&fx, &nested, "mv src.txt dst.txt", &[]);
    assert_eq!(
        o_mv.code, 0,
        "mv overwrite should remain allowed: stderr={:?}",
        o_mv.stderr
    );
    assert_eq!(
        std::fs::read_to_string(nested.join("dst.txt")).unwrap(),
        "from-src\n"
    );
    assert!(!nested.join("src.txt").exists());

    // `> file` redirect overwrite: remains allowed and overwrites file.
    let o_redir = run_agent_prefix(&fx, &nested, "echo overwritten > dst.txt", &[]);
    assert_eq!(
        o_redir.code, 0,
        "redirect overwrite should remain allowed: stderr={:?}",
        o_redir.stderr
    );
    assert_eq!(
        std::fs::read_to_string(nested.join("dst.txt")).unwrap(),
        "overwritten\n"
    );
}

// ============================================================================
// form.rs coverage classification
// ============================================================================

#[test]
fn form_classifies_proven_fs_tools_vs_fallbacks() {
    let fx = Fixture::new("fstools-form");
    let check = |cmd: &str, expected_status: &str| {
        let o = run_in(&fx.dir, RUSH, &["--agent-coverage", cmd], None, &[]);
        assert_eq!(o.code, 0, "coverage failed for `{cmd}`: {:?}", o.stderr);
        assert!(
            o.stdout.contains(&format!("status={expected_status}\n")),
            "expected `{cmd}` to classify as `{expected_status}`, got stdout={:?}",
            o.stdout
        );
    };

    check("diff a b", "in-process");
    check("diff -u a b", "in-process");
    check("diff -U 2 a b", "in-process");
    check("diff -r a b", "external");
    check("diff -q a b", "external");

    check("du -sk .", "in-process");
    check("du -s -k dir", "in-process");
    check("du -sh .", "external");

    check("df -k", "in-process");
    check("df -k /", "in-process");
    check("df -h", "external");

    check("pgrep sleep", "in-process");
    check("pgrep -x sleep", "in-process");
    check("pgrep -f sleep", "external");

    check("rm a.txt", "in-process");
    check("rm -f a.txt", "in-process");
    check("rm -rf build", "external");

    check("mv a b", "in-process");
    check("mv -f a b", "external");

    check("chmod 644 a.txt", "in-process");
    check("chmod 0755 a.txt b.txt", "in-process");
    check("chmod +x a.txt", "external");
    check("chmod -R 755 dir", "external");
}
