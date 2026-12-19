//! The search of several files and of folders in agent prefix mode: the result of rush
//! must be the same as with zsh and the `grep` function of Claude Code, which runs the
//! ugrep of the `claude` program. Without that program these tests do nothing.
//!
//! The order of the files in the output of ugrep changes from run to run; rush has a
//! fixed order. So the output is compared file by file: the lines of each file must be
//! equal and in the same order. A case with `head` must give that many lines of the
//! whole result. Standard error is compared as sorted lines, and the status must be
//! equal.
//!
//! `cargo test --test agent_grep` runs a list of fixed cases.
//! `cargo test --release --test agent_grep -- --ignored --nocapture` runs the matrix.

mod common;
use common::{run_in, skipped, Fixture, Out, RUSH};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const ZSH: &str = "/bin/zsh";

fn claude() -> Option<String> {
    let c = std::env::var("HOME")
        .ok()
        .map(|home| format!("{home}/.local/bin/claude"));
    let c = c.filter(|c| !c.contains(' ') && Path::new(c).exists() && Path::new(ZSH).exists());
    if c.is_none() {
        skipped("no ~/.local/bin/claude or no /bin/zsh");
    }
    c
}

/// A home directory with the snapshot and the trees. Each thread has one.
struct Env {
    fx: Fixture,
    snapshot: PathBuf,
}

fn snapshot_text(home: &Path, claude: &str) -> String {
    let home = home.to_str().unwrap();
    let cut = home.rfind('/').unwrap();
    let function = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_grep_function.txt"),
    )
    .unwrap()
    .replace("@CLAUDE1@", "/nonexistent/claude")
    .replace("@CLAUDE2@", claude)
    .replace("@HOME@", home)
    .replace("@BASE@", &home[cut..])
    .replace("@PARENT@", &home[..cut]);
    // the alias and its removal, as Claude Code writes them
    format!(
        "# Snapshot file\nunalias -a 2>/dev/null || true\n\
         alias -- grep='grep --color=auto --exclude-dir={{.bzr,CVS,.git,.hg,.svn,.idea,.tox,.venv,venv}}'\n\
         unalias grep 2>/dev/null || true\n{function}export PATH='/usr/bin:/bin'\n"
    )
}

fn write(dir: &Path, path: &str, data: &[u8]) {
    let p = dir.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
}

/// Files of many kinds.
fn main_tree(d: &Path) {
    write(
        d,
        "a.txt",
        b"only_a here\nboth\nother line\nonly_a again x1\n\nOnly_A upper\n",
    );
    write(d, "b.txt", b"first\nboth\nb line only_b\n");
    write(d, "empty.txt", b"");
    write(d, "nonl.txt", b"x\nboth nonl only_nonl");
    write(d, "sp ace.txt", b"only_space foo\n");
    write(
        d,
        "中文.txt",
        "中文 測試 only_cjk\n第二行 both\n".as_bytes(),
    );
    write(d, "sub/s.txt", b"only_s\nboth\n");
    write(d, "sub/s.md", b"only_md\n");
    write(d, "sub/deep/d.txt", b"one\nonly_deep foo.bar\ntwo\nthree\n");
    write(d, ".hidden/h.txt", b"only_hidden\n");
    write(d, ".dot", b"only_dot\n");
    write(d, "bin.dat", b"only_bin\0x\nmore\n");
    write(d, "crlf.txt", b"only_crlf\r\nsecond\r\n");
    write(d, "bom.txt", b"\xef\xbb\xbfonly_bom\nnext\n");
    write(d, "latin.txt", b"only_latin \xff\xfa\nplain\n");
    write(d, "ctl.txt", b"only_ctl \x01\n");
    write(
        d,
        "long.txt",
        format!("{}only_long{}\n", "a".repeat(70000), "b".repeat(70000)).as_bytes(),
    );
    write(
        d,
        "kelvin.txt",
        "only_\u{212a}elvin \u{17f}ome\n".as_bytes(),
    );
    write(d, ".git/g", b"only_git\n");
    write(d, "venv/v.txt", b"only_venv\n");
    write(d, "node_modules/m.js", b"only_nm\n");
    let _ = symlink("a.txt", d.join("link.txt"));
    let _ = symlink("sub", d.join("dirlink"));
    let _ = symlink("nowhere", d.join("broken"));
}

/// Files that a `.gitignore` can name.
fn ignore_tree(d: &Path) {
    write(d, ".gitignore", b"ig*.txt\nbuild/\n/anch.txt\nsub/x.txt\n!keep.txt\n**/gg\n[Cc]ache\n# only_comment\n\nlogs/**\n");
    for (p, w) in [
        ("igfile.txt", "only_ign"),
        ("keep.txt", "only_keep"),
        ("build/b.txt", "only_build"),
        ("anch.txt", "only_anch"),
        ("sub/anch.txt", "only_subanch"),
        ("sub/x.txt", "only_subx"),
        ("gg/g.txt", "only_gg"),
        ("Cache/c.txt", "only_cache"),
        ("logs/l.txt", "only_logs"),
        ("fine/f.txt", "only_fine"),
        ("sub/n.md", "only_nmd"),
        ("sub/deep/o.md", "only_omd"),
        ("other/o.md", "only_othermd"),
        ("other/build", "only_buildfile"),
    ] {
        write(d, p, format!("{w}\nboth\n").as_bytes());
    }
    write(d, "sub/.gitignore", b"*.md\n");
}

/// `!` lines that take back names that a flag or the function excludes.
fn taken_tree(d: &Path) {
    write(d, "back/.gitignore", b"!taken.txt\n!.hg\n");
    write(d, "back/taken.txt", b"only_taken\n");
    write(d, "back/plain.txt", b"only_plain\n");
    write(d, "back/.hg/h", b"only_hg\n");
    write(d, "dirs/.gitignore", b"!sub\n");
    write(d, "dirs/sub/s.txt", b"only_dirsub\n");
}

/// Things that a search cannot read.
fn odd_tree(d: &Path) {
    write(d, "ok.txt", b"only_ok\nboth\n");
    write(d, "wide/utf16.txt", b"\xff\xfeo\0n\0l\0y\0_\0u\0\n\0");
    write(d, "no/no.txt", b"both\n");
    write(d, "closed.txt", b"both\n");
    write(d, "fifo/f.txt", b"only_fifo\n");
    let c = std::ffi::CString::new(d.join("fifo/p").to_str().unwrap()).unwrap();
    unsafe { libc_mkfifo(c.as_ptr(), 0o600) };
    let _ = std::fs::set_permissions(d.join("closed.txt"), std::fs::Permissions::from_mode(0o0));
    let _ = std::fs::set_permissions(d.join("no"), std::fs::Permissions::from_mode(0o0));
}

extern "C" {
    #[link_name = "mkfifo"]
    fn libc_mkfifo(path: *const std::os::raw::c_char, mode: u16) -> i32;
}

/// Many files: `tree` within the limits of rush, `more` above them.
fn large_tree(d: &Path) {
    write(d, "more/zlatin.txt", b"common \xff\n");
    for (top, dirs) in [("tree", 30), ("more", 45)] {
        for i in 0..dirs {
            for k in 0..100 {
                let mut text = format!("line {k} of {i}\ncommon word\n");
                if i == 17 && k == 31 {
                    text.push_str("only_needle\n");
                }
                if k == 5 && i < 3 {
                    text.push_str("in_three\n");
                }
                write(d, &format!("{top}/d{i}/f{k}.txt"), text.as_bytes());
            }
        }
    }
}

impl Env {
    fn new(name: &str, claude: &str, large: bool) -> Env {
        let fx = Fixture::new(name);
        let snapshot = fx.dir.join("shell-snapshots/snapshot-zsh-1-test.sh");
        write(
            &fx.dir,
            "shell-snapshots/snapshot-zsh-1-test.sh",
            snapshot_text(&fx.dir, claude).as_bytes(),
        );
        main_tree(&fx.dir.join("main"));
        ignore_tree(&fx.dir.join("ignore"));
        odd_tree(&fx.dir.join("odd"));
        taken_tree(&fx.dir.join("taken"));
        if large {
            large_tree(&fx.dir.join("large"));
        }
        Env { fx, snapshot }
    }

    fn run(&self, shell: &str, case: &Case, locale: &str) -> (Out, String) {
        let trace = self.fx.dir.join("trace-out");
        let _ = std::fs::remove_file(&trace);
        let inv = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL 2>/dev/null || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            self.snapshot.display(),
            case.cmd.replace('\'', "'\"'\"'"),
            self.fx.dir.join("cwd-out").display()
        );
        let dir = self.fx.dir.join(case.tree);
        let vars = [
            ("HOME", self.fx.dir.to_str().unwrap()),
            ("LC_ALL", locale),
            ("RUSH_AGENT_TRACE", trace.to_str().unwrap()),
        ];
        let o = if shell == ZSH {
            run_in(&dir, ZSH, &["-c", &inv], None, &vars[..2])
        } else {
            run_in(&dir, RUSH, &["--agent-prefix", &inv], None, &vars)
        };
        (o, std::fs::read_to_string(&trace).unwrap_or_default())
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(
            self.fx.dir.join("odd/no"),
            std::fs::Permissions::from_mode(0o755),
        );
    }
}

#[derive(Clone, Debug)]
struct Case {
    tree: &'static str,
    cmd: String,
}

#[derive(PartialEq, Debug, Clone, Copy)]
enum By {
    Rush,
    Zsh,
}

fn sorted(s: &str) -> Vec<&str> {
    let mut v: Vec<&str> = s.lines().collect();
    v.sort();
    v
}

/// The lines of the output by the file that they are about. A `--` belongs to the file
/// of the line before it. Lines about no file are sorted.
fn by_file<'a>(dir: &Path, out: &'a str) -> std::collections::BTreeMap<String, Vec<&'a str>> {
    let mut groups = std::collections::BTreeMap::<String, Vec<&str>>::new();
    let mut last = String::new();
    for line in out.split_inclusive('\n') {
        let text = line.trim_end_matches('\n');
        let mut ends: Vec<usize> = text.match_indices([':', '-']).map(|m| m.0).collect();
        ends.push(text.len());
        let file = ends
            .iter()
            .map(|e| &text[..*e])
            .find(|n| !n.is_empty() && dir.join(n).is_file());
        let key = match file {
            Some(f) => f.to_string(),
            None if text == "--" => last.clone(),
            None => String::new(),
        };
        last = key.clone();
        groups.entry(key).or_default().push(line);
    }
    if let Some(other) = groups.get_mut("") {
        other.sort();
    }
    groups
}

/// The command with `-H` in place of `-h`, if it has `-h` and prints lines of files.
fn with_names(cmd: &str) -> Option<String> {
    let mut words: Vec<String> = cmd.split(' ').map(String::from).collect();
    let flags = words.iter().position(|w| {
        w.starts_with('-')
            && !w.starts_with("--")
            && w.contains('h')
            && !w.contains(['c', 'l', 'L', 'q'])
    })?;
    words[flags] = words[flags].replace('h', "H");
    Some(words.join(" "))
}

/// Compare one case. The value says who ran the search.
fn compare(env: &Env, case: &Case, locale: &str) -> Result<By, String> {
    let (z, _) = env.run(ZSH, case, locale);
    let (r, trace) = env.run(RUSH, case, locale);
    let by = if trace.starts_with("rush") && !trace.contains("grep\tzsh") {
        By::Rush
    } else {
        By::Zsh
    };
    let dir = env.fx.dir.join(case.tree);
    let same = if let Some((whole, rest)) = case.cmd.split_once(" | head -1") {
        // one line of the whole result, whatever it is
        let whole = Case {
            tree: case.tree,
            cmd: format!("{}{rest}", whole.trim_end_matches(" 2>&1")),
        };
        let (all, _) = env.run(ZSH, &whole, locale);
        let lines: Vec<&str> = all.stdout.lines().chain(all.stderr.lines()).collect();
        z.code == r.code
            && r.stdout.lines().count() == z.stdout.lines().count()
            && r.stdout.lines().all(|l| lines.contains(&l))
    } else {
        let out = z.stdout == r.stdout
            || by_file(&dir, &z.stdout) == by_file(&dir, &r.stdout)
                && sorted(&z.stdout) == sorted(&r.stdout);
        out && sorted(&z.stderr) == sorted(&r.stderr) && z.code == r.code
    };
    // without names the lines of the files cannot be told apart, and only the sorted
    // lines are compared above. With `-H` they can: that output is compared file by
    // file, and it must be this output when the names are taken away
    if same && by == By::Rush {
        if let Some(named) = with_names(&case.cmd) {
            let (n, _) = env.run(
                RUSH,
                &Case {
                    tree: case.tree,
                    cmd: named.clone(),
                },
                locale,
            );
            let bare: String = n
                .stdout
                .split_inclusive('\n')
                .map(|l| {
                    l.split_once(':')
                        .filter(|(name, _)| dir.join(name).is_file())
                        .map_or(l, |x| x.1)
                })
                .collect();
            if bare != r.stdout {
                return Err(format!(
                    "{locale} [{}] {:?}: not the lines of {named:?} without the names",
                    case.tree, case.cmd
                ));
            }
            compare(
                env,
                &Case {
                    tree: case.tree,
                    cmd: named,
                },
                locale,
            )?;
        }
    }
    if same {
        Ok(by)
    } else {
        let cut = |s: &str| s.chars().take(400).collect::<String>();
        Err(format!(
            "{locale} [{}] {:?} ({by:?} {:?}):\n  zsh  {:?} {:?} {}\n  rush {:?} {:?} {}",
            case.tree,
            case.cmd,
            trace.trim_end(),
            cut(&z.stdout),
            cut(&z.stderr),
            z.code,
            cut(&r.stdout),
            cut(&r.stderr),
            r.code
        ))
    }
}

/// Trees with `.gitignore` files of lines from a list, at several depths.
fn random_ignore_trees(d: &Path, seed: u64, count: usize) {
    const LINES: &[&str] = &[
        "a",
        "b.txt",
        "*.log",
        "d",
        "d/",
        "/a",
        "/d/",
        "d/a",
        "d/e",
        "e/",
        "**/a",
        "d/**",
        "/d/**",
        "**/d/",
        "**/e/a",
        "d/**/b.txt",
        "!a",
        "!*.log",
        "!d",
        "!d/",
        "!/d/a",
        "!d/a",
        "!**/b.txt",
        "!b.txt",
        "?",
        "[ab].txt",
        "[!a]*",
        "*",
        "!*/",
        "**",
        "d/*",
        "!d/*.log",
        "*.t?t",
        "x y",
        "é*",
        "?.txt",
        "# note",
        "",
        "c.log ",
        "  a",
        "d/e/",
        "/d/e/*",
        "!e",
        "*/a",
        "*/*/a",
        ".h",
        "!.git",
        "!.hg",
        "!*",
        "a/**",
        "**/**/a",
        "/**/b.txt",
        "./a",
        "d//a",
        "[a-c].log",
        "[^x]",
        "!",
        "/",
        "b.*",
        "*e*",
    ];
    const FILES: &[&str] = &[
        "a",
        "b.txt",
        "c.log",
        "x y",
        "é.txt",
        "d/a",
        "d/b.txt",
        "d/c.log",
        "d/e/a",
        "d/e/b.txt",
        "d/e/c.log",
        ".h/a",
        "f/d",
        "e/a",
        ".git/a",
        "d/.hg/a",
    ];
    let mut r = Random(seed | 1);
    for k in 0..count {
        let tree = d.join(format!("t{k}"));
        for f in FILES {
            write(&tree, f, b"only_x\n");
        }
        for place in [".gitignore", "d/.gitignore", "d/e/.gitignore"] {
            let n = r.below(if place == ".gitignore" { 5 } else { 3 });
            if n == 0 {
                continue;
            }
            let mut text = String::new();
            for _ in 0..n {
                let line = r.pick(LINES);
                // a line that rush does not read sends the search to zsh
                text.push_str(if line == "./a" { "a" } else { line });
                text.push('\n');
            }
            write(&tree, place, text.as_bytes());
        }
    }
}

/// Fixed cases: the tree, the command, and who must run the search.
const CASES: &[(&str, &str, By)] = &[
    // several files
    ("main", "grep only_a a.txt b.txt", By::Rush),
    ("main", "grep -n only_a a.txt b.txt empty.txt", By::Rush),
    ("main", "grep -hn only_b a.txt b.txt", By::Rush),
    ("main", "grep -o 'only_[a-z]' a.txt b.txt", By::Rush),
    ("main", "grep -o 'onl+y_b' a.txt b.txt", By::Rush),
    (
        "main",
        "grep -n -A1 -B1 only_b a.txt b.txt nonl.txt",
        By::Rush,
    ),
    ("main", "grep -w only_b a.txt b.txt", By::Rush),
    ("main", "grep -m1 only_a b.txt a.txt", By::Rush),
    ("main", "grep -i ONLY_B a.txt b.txt", By::Rush),
    ("main", "grep zzz_none a.txt b.txt; echo st=$?", By::Rush),
    ("main", "grep only_nonl nonl.txt a.txt", By::Rush),
    ("main", "grep only_space 'sp ace.txt' b.txt", By::Rush),
    ("main", "grep 測試 中文.txt a.txt", By::Zsh),
    ("main", "grep only_cjk 中文.txt a.txt", By::Rush),
    ("main", "grep only_a *.txt", By::Rush),
    ("main", "grep only_b b.t*", By::Rush),
    ("main", "grep only_b *.zzz; echo st=$?", By::Rush),
    (
        "main",
        "grep only_b a.txt *.zzz 2>/dev/null; echo st=$?",
        By::Rush,
    ),
    ("main", "true\ngrep only_b *.zzz", By::Zsh),
    ("main", "grep -h only_a a.txt missing", By::Rush),
    ("main", "grep only_a a.txt missing empty.txt", By::Rush),
    ("main", "f=b.txt; grep only_b a.txt \"$f\"", By::Rush),
    ("main", "grep both a.txt b.txt", By::Rush),
    ("main", "grep -c only_a a.txt b.txt", By::Rush),
    ("main", "grep -v only_a a.txt b.txt", By::Rush),
    ("main", "grep only_bin a.txt bin.dat", By::Rush),
    ("main", "grep only_a a.txt bin.dat", By::Rush),
    ("main", "grep only_crlf a.txt crlf.txt", By::Rush),
    ("main", "grep only_bom a.txt bom.txt", By::Rush),
    ("odd", "grep only_u wide/utf16.txt ok.txt", By::Rush),
    ("main", "grep -i only_kelvin a.txt kelvin.txt", By::Zsh),
    ("main", "grep only_a a.txt sub", By::Rush),
    ("main", "grep only_s sub", By::Rush),
    ("main", "grep -n only sub/ a.txt", By::Rush),
    ("main", "grep -h only_s sub", By::Rush),
    ("main", "grep -c only_s sub", By::Rush),
    ("main", "grep -l only_hidden . .hidden", By::Rush),
    ("main", "grep -l both a.txt sub/ b.txt 2>&1", By::Rush),
    ("main", "grep -rn 'only_s\\|only_md' .", By::Rush),
    (
        "main",
        "grep -rl --exclude-dir='.*' both sub/.; echo st=$?",
        By::Rush,
    ),
    (
        "main",
        "grep -o 'only_[a-z]*\\|only_a here' a.txt b.txt",
        By::Rush,
    ),
    (
        "main",
        "grep -L zzz_none a.txt sub missing; echo st=$?",
        By::Rush,
    ),
    ("main", "grep -rl only_a . --exclude-dir='.*'", By::Rush),
    (
        "main",
        "grep -rl only_s sub --exclude-dir=sub; echo st=$?",
        By::Rush,
    ),
    (
        "main",
        "grep -rl only_deep sub/deep --exclude-dir=sub",
        By::Rush,
    ),
    ("main", "grep -c only_a a.txt /dev/null", By::Rush),
    // `-l`, `-L`: the function makes ugrep search one file after the other
    ("main", "grep -l both a.txt b.txt nonl.txt", By::Rush),
    ("main", "grep -l both nonl.txt b.txt a.txt", By::Rush),
    ("main", "grep -il only_a b.txt a.txt 中文.txt", By::Rush),
    (
        "main",
        "grep -L both a.txt empty.txt b.txt 'sp ace.txt'",
        By::Rush,
    ),
    ("main", "grep -L both a.txt b.txt; echo st=$?", By::Rush),
    ("main", "grep -l zzz_none a.txt b.txt; echo st=$?", By::Rush),
    ("main", "grep -l both a.txt b.txt | head -1", By::Rush),
    ("main", "grep -L only_bin bin.dat a.txt", By::Rush),
    // `-q`: only the status
    ("main", "grep -q both a.txt b.txt && echo yes", By::Rush),
    ("main", "grep -q zzz_none a.txt b.txt || echo no", By::Rush),
    ("main", "grep -q both a.txt missing; echo st=$?", By::Rush),
    ("main", "grep -rq only_deep . && echo yes", By::Rush),
    ("main", "grep -rq zzz_none .; echo st=$?", By::Rush),
    ("main", "grep -rq zzz_none sub; echo st=$?", By::Rush),
    // files that do not exist
    ("main", "grep only_a a.txt missing", By::Rush),
    ("main", "grep -n only_a missing a.txt nope 2>&1", By::Rush),
    ("main", "grep only_a missing; echo st=$?", By::Rush),
    ("main", "grep -s only_a a.txt missing; echo st=$?", By::Rush),
    (
        "main",
        "grep -l both a.txt missing b.txt 2>/dev/null; echo st=$?",
        By::Rush,
    ),
    ("main", "grep only_a a.txt/x; echo st=$?", By::Rush),
    ("main", "grep -w only_a a.txt missing", By::Rush),
    // one file that the routing cannot look at
    ("main", "cd sub && grep -n only_s s.txt", By::Rush),
    ("main", "f=a.txt; grep -c only_a $f", By::Rush),
    ("main", "true && grep -v only_a sub/s.txt", By::Rush),
    (
        "main",
        "cd sub && grep only_md s.md && grep only_s s.txt",
        By::Rush,
    ),
    ("main", "grep only_a a.txt; grep only_b b.txt", By::Rush),
    (
        "main",
        "for f in a.txt b.txt; do grep only_a $f; done",
        By::Zsh,
    ),
    ("main", "grep only_a a.txt >&-; echo st=$?", By::Zsh),
    (
        "main",
        "set -o pipefail; grep only_a a.txt b.txt | head -1",
        By::Zsh,
    ),
    ("main", "grep only_a a.txt >> ./a.txt; echo st=$?", By::Zsh),
    // the output of the search in other places
    ("main", "x=$(grep -rn only_deep .); echo \"[$x]\"", By::Rush),
    ("main", "grep -l both a.txt b.txt | wc -l", By::Rush),
    (
        "main",
        "if grep -q both a.txt b.txt; then echo yes; fi",
        By::Rush,
    ),
    ("main", "v=only_b; grep $v a.txt b.txt", By::Zsh),
    (
        "main",
        "f='a.txt b.txt'; grep only_b $f; echo st=$?",
        By::Rush,
    ),
    ("main", "e=; echo only_b | grep only_b $e", By::Rush),
    ("main", "grep only_bom < bom.txt", By::Zsh),
    ("main", "cat bom.txt | grep only_bom", By::Zsh),
    ("main", "grep -rn --exclude='s*' only_deep .", By::Rush),
    (
        "main",
        "grep -l both a.txt '缺 檔' b.txt; echo st=$?",
        By::Rush,
    ),
    ("main", "grep only_b b.txt '缺 檔'", By::Rush),
    // folders
    ("main", "grep -r only_deep .", By::Rush),
    ("main", "grep -rn only_deep", By::Rush),
    ("main", "grep -rn only_deep ./", By::Rush),
    ("main", "grep -rn only_deep sub/", By::Rush),
    ("main", "grep -rn only_deep ./sub", By::Rush),
    ("main", "grep -rn only_deep sub/.", By::Rush),
    ("main", "grep -rh only_hidden .", By::Rush),
    ("main", "grep -rl only_dot . sub", By::Rush),
    ("main", "grep -rn -C1 only_deep . 2>&1", By::Rush),
    ("main", "grep -rn zzz_none . ; echo st=$?", By::Rush),
    ("main", "grep -rn zzz_none sub; echo st=$?", By::Rush),
    ("main", "grep -rc only_deep; echo st=$?", By::Rush),
    ("main", "grep -vc only_nonl nonl.txt; echo st=$?", By::Rush),
    ("main", "grep -vc -m1 zzz_none a.txt nonl.txt", By::Rush),
    ("main", "grep -rvc -m1 only_nonl .", By::Rush),
    ("main", "grep -rvl only_nonl .", By::Rush),
    ("main", "grep -rvL only_nonl .", By::Rush),
    ("main", "grep -rvl only_nonl; echo st=$?", By::Rush),
    ("main", "grep -rvq only_nonl; echo st=$?", By::Rush),
    ("odd", "grep -rvl only_u wide", By::Rush),
    ("main", "grep -vn -m1 only_a a.txt nonl.txt", By::Rush),
    ("main", "grep -rhc only_deep", By::Rush),
    ("main", "grep -rL only_deep; echo st=$?", By::Rush),
    ("main", "grep -rL only_deep .", By::Rush),
    ("odd", "grep only_u wide/utf16.txt ok.txt", By::Rush),
    ("main", "grep -rn only_s sub missing", By::Rush),
    ("main", "grep -r only_git .; echo st=$?", By::Rush),
    ("main", "grep -r only_venv .", By::Rush),
    ("main", "grep -r only_nm .", By::Rush),
    ("main", "grep -r only_s dirlink", By::Rush),
    ("main", "grep -R only_deep sub", By::Rush),
    ("main", "grep -R only_deep .", By::Zsh),
    ("main", "grep -r only sub", By::Rush),
    ("main", "grep -rl only sub", By::Rush),
    ("main", "grep -rc only_s sub", By::Rush),
    ("main", "grep -rv only_s sub", By::Rush),
    ("main", "grep -rn --include='*.txt' only_deep .", By::Rush),
    ("main", "grep -rn only_md . --include='*.md'", By::Rush),
    ("main", "grep -rn --exclude='*.txt' only_md sub", By::Rush),
    ("main", "grep -rn --exclude-dir=deep only_s sub", By::Rush),
    ("main", "grep -rn --exclude-dir=sub only_hidden .", By::Rush),
    (
        "main",
        "grep -rn --include=*.md only_md sub; echo st=$?",
        By::Rush,
    ),
    (
        "main",
        "grep -sn only_a missing a.txt; echo st=$?",
        By::Rush,
    ),
    ("main", "grep -rn only_a a.txt", By::Rush),
    ("main", "echo only_deep | grep -r only_deep", By::Zsh),
    // `.gitignore`
    ("ignore", "grep -r only_fine .", By::Rush),
    ("ignore", "grep -r only_ign .; echo st=$?", By::Rush),
    ("ignore", "grep -r only_keep .", By::Rush),
    ("ignore", "grep -r only_build .; echo st=$?", By::Rush),
    ("ignore", "grep -r only_anch .; echo st=$?", By::Rush),
    ("ignore", "grep -r only_cache .; echo st=$?", By::Rush),
    ("ignore", "grep -r only_logs .; echo st=$?", By::Rush),
    ("ignore", "grep -r only_nmd .; echo st=$?", By::Rush),
    ("ignore", "grep -r only_othermd .", By::Rush),
    ("ignore", "grep -r only_nmd sub/n.md", By::Rush),
    ("ignore", "grep -r only_omd sub/deep", By::Rush),
    ("ignore", "grep -r zzz_none .; echo st=$?", By::Rush),
    ("ignore", "grep -l only_ign igfile.txt keep.txt", By::Rush),
    ("ignore", "cd sub && grep -r only_subx .", By::Rush),
    (
        "taken",
        "grep -r only_taken back --exclude='*.txt'",
        By::Rush,
    ),
    ("taken", "grep -r only_hg back", By::Rush),
    ("taken", "grep -r zzz_none back; echo st=$?", By::Rush),
    (
        "taken",
        "grep -r only_dirsub dirs --exclude-dir=sub",
        By::Rush,
    ),
    ("taken", "grep -r only_dirsub dirs", By::Rush),
    // a link as an argument is followed
    ("main", "grep -rn only_a link.txt", By::Rush),
    ("main", "grep -rs only_a link.txt | cat", By::Rush),
    ("main", "grep -R only_a link.txt", By::Rush),
    // things that cannot be read
    ("odd", "grep only_ok ok.txt closed.txt", By::Rush),
    ("odd", "grep -r only_ok .; echo st=$?", By::Rush),
    ("odd", "grep -rq only_ok .; echo st=$?", By::Rush),
    ("odd", "grep -r only_fifo fifo", By::Rush),
    // a search does not read its own output
    (
        "main",
        "grep -r only_s sub >> sub/s.md; tail -1 sub/s.md; printf 'only_md\\n' > sub/s.md",
        By::Rush,
    ),
    // found by GREP_SEED=731904: single-file -lv uses BSD command grep semantics,
    // and -R with a symlink in a later operand must fall back before writing output
    ("main", "grep -lv 'only_a|zzz_none' empty.txt", By::Rush),
    ("main", "grep -lv 'only_[a-z]*' b.txt", By::Rush),
    (
        "main",
        "grep -R --include='*.txt' --exclude-dir=deep 'only_[a-z]*' sub .",
        By::Zsh,
    ),
];

#[test]
fn search_forms_are_the_same() {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("agent-search", &claude, false);
    let mut failures = Vec::new();
    for locale in ["C", "en_US.UTF-8"] {
        for (tree, cmd, want) in CASES {
            let case = Case {
                tree,
                cmd: cmd.to_string(),
            };
            match compare(&env, &case, locale) {
                Ok(by) if by == *want => {}
                Ok(by) => failures.push(format!(
                    "{locale} [{tree}] {cmd:?}: {by:?} ran the search, not {want:?}"
                )),
                Err(e) => failures.push(e),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The order of the files: the arguments in their order, and in a folder the names
/// sorted by their bytes, depth first. It is the same in each locale.
#[test]
fn order_of_the_files() {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("agent-search-order", &claude, false);
    for name in ["b", "C", "a/z", "a/A", "a.c", "a0", "_x", "中", "é"] {
        write(&env.fx.dir.join("order"), name, b"hit\n");
    }
    for locale in ["C", "en_US.UTF-8"] {
        for (cmd, want) in [
            ("grep -rl hit .", "C\n_x\na/A\na/z\na.c\na0\nb\né\n中\n"),
            ("grep -rl hit b a C", "b\na/A\na/z\nC\n"),
            ("grep hit b a.c C", "b:hit\na.c:hit\nC:hit\n"),
        ] {
            let (out, trace) = env.run(
                RUSH,
                &Case {
                    tree: "order",
                    cmd: cmd.to_string(),
                },
                locale,
            );
            assert_eq!(out.stdout, want, "{locale} {cmd}");
            assert_eq!(trace, "rush\t\n", "{locale} {cmd}");
        }
    }
}

#[test]
fn search_of_a_large_tree() {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("agent-search-large", &claude, true);
    let mut failures = Vec::new();
    for (cmd, want) in [
        ("grep -rn only_needle tree", By::Rush),
        ("grep -rl only_needle tree", By::Rush),
        ("grep -rq common tree && echo yes", By::Rush),
        ("grep -rn zzz_none tree; echo st=$?", By::Rush),
        ("grep -rn in_three tree", By::Rush),
        ("grep -rn only_needle more", By::Rush),
        ("grep -rc common more", By::Rush),
        ("grep -rn common more | head -1", By::Rush),
        // the last file has a matching line that is not UTF-8. After output that is
        // written, the function searches that file; before, the whole search
        ("grep -rn common more", By::Rush),
        ("grep -rn 'common.' more/d0/f0.txt more/zlatin.txt", By::Zsh),
    ] {
        match compare(
            &env,
            &Case {
                tree: "large",
                cmd: cmd.to_string(),
            },
            "C",
        ) {
            Ok(by) if by == want => {}
            Ok(by) => failures.push(format!("{cmd:?}: {by:?} ran the search, not {want:?}")),
            Err(e) => failures.push(e),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A very long line, as in minified JavaScript. The result is compared on lines that
/// the ugrep of zsh can search (it is slow itself for some of these patterns). The time
/// of rush alone is tested on longer lines: a search that starts again at each byte of
/// them does not end in that time.
#[test]
fn search_of_a_long_line() {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("agent-search-long", &claude, false);
    for (dir, n) in [("main/min", 8_000), ("main/big", 150_000)] {
        let a = "a".repeat(n);
        let dir = env.fx.dir.join(dir);
        write(&dir, "no.js", format!("{a}c\n").as_bytes());
        write(&dir, "yes.js", format!("{a}b\nshort ab\n").as_bytes());
        write(
            &dir,
            "dots.js",
            format!("{}\n", "a.".repeat(n / 2)).as_bytes(),
        );
    }
    let mut failures = Vec::new();
    for cmd in [
        "grep -c 'a*b' DIR/no.js",
        "grep -c 'a*b' DIR/yes.js",
        "grep -c 'a*b' DIR/no.js DIR/yes.js",
        "grep -rn 'a*b' DIR",
        "grep -rvc 'a*b' DIR",
        "grep -rE -o 'a+b' DIR",
        "grep -E -o 'a.*b|a' DIR/yes.js DIR/no.js",
        "grep -rE -c 'a.*zz' DIR",
        "grep -rE -wc 'a.*zz' DIR",
        "grep -rwc 'a\\.*' DIR",
        "grep -w -n 'a.*b' DIR/yes.js DIR/dots.js",
        "grep -x -c 'a*b' DIR/yes.js DIR/no.js",
    ] {
        if let Err(e) = compare(
            &env,
            &Case {
                tree: "main",
                cmd: cmd.replace("DIR", "min"),
            },
            "C",
        ) {
            failures.push(e);
        }
        let case = Case {
            tree: "main",
            cmd: format!("{} > /dev/null", cmd.replace("DIR", "big")),
        };
        let start = std::time::Instant::now();
        let (_, trace) = env.run(RUSH, &case, "C");
        let took = start.elapsed();
        if !trace.starts_with("rush")
            || trace.contains("grep\tzsh")
            || took > std::time::Duration::from_secs(30)
        {
            failures.push(format!("{:?}: {took:?} {trace:?}", case.cmd));
            break;
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Files in `main/min`, and commands that must give what zsh gives.
fn same_as_zsh(name: &str, files: &[(&str, &str)], cmds: &[&str]) {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new(name, &claude, false);
    for (file, text) in files {
        write(&env.fx.dir.join("main/min"), file, text.as_bytes());
    }
    let failures: Vec<String> = cmds
        .iter()
        .filter_map(|cmd| {
            compare(
                &env,
                &Case {
                    tree: "main",
                    cmd: cmd.to_string(),
                },
                "C",
            )
            .err()
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// With `-v` and `-L` the function runs the grep of the system, and with `-v` and
/// standard output to `/dev/null` too.
#[test]
fn inverted_search_that_the_system_grep_runs() {
    same_as_zsh(
        "agent-search-inverted",
        &[
            ("a", "foo\nbar\n"),
            ("b", "bar\n"),
            ("c", "foo\n"),
            ("nonl", "foo\nbar"),
        ],
        &[
            "grep -Lv foo min/a min/b min/c",
            "grep -L -v foo min/a min/c",
            "grep -vL foo min/b",
            "grep -vc foo min/nonl > /dev/null; echo $?",
            "grep -v foo min/a min/missing > /dev/null; echo $?",
            "grep -v foo min/c > /dev/null; echo $?",
        ],
    );
}

/// ugrep reads folders to a depth of 100 and warns about those below.
#[test]
fn search_of_a_very_deep_tree() {
    let mut files = vec![("top/shallow".to_string(), "x\n")];
    let mut dir = "deep".to_string();
    for i in 1..=103 {
        files.push((format!("{dir}/f{i}"), "x\n"));
        dir.push_str("/d");
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (n.as_str(), *t)).collect();
    same_as_zsh(
        "agent-search-deep",
        &files,
        &[
            "grep -rl x min/deep",
            "grep -rc x min",
            "grep -rl x min/top min/deep/d/d",
        ],
    );
}

/// The basic pattern `.+` and nothing more means to ugrep what it means to `-E`, with
/// its own results for `-x` and `-v`.
#[test]
fn search_for_dot_plus() {
    same_as_zsh(
        "agent-search-dot-plus",
        &[("a", "a\n\n \nb+c\n\t\nx\n"), ("b", "one\n\ntwo\n")],
        &[
            "grep -c '.+' min/a",
            "grep -n '.+' min/a min/b",
            "grep -o '.+' min/a",
            "grep -x -n '.+' min/a",
            "grep -v -n '.+' min/a",
            "grep -w -c '.+' min/a",
            "grep -rn '.+' min",
            "grep -e '.+' -c min/a",
            "grep -n '.+' < min/a",
            "cat min/a | grep -c '.+'",
            "grep -E -n '.+' min/a",
            "grep -F -c '.+' min/a",
        ],
    );
}

/// `-w` with a pattern whose end is optional: a shorter match than the longest one can
/// be the word.
#[test]
fn word_search_with_an_optional_end() {
    same_as_zsh(
        "agent-search-word",
        &[("a", "a.b\nab\na.\n.a\nfoo bar\nfooo\n")],
        &[
            "grep -nw 'a\\.*' min/a",
            "grep -cw 'a\\.*' min/a",
            "grep -w -l 'fo*' min/a",
            "grep -nw 'a\\.\\?' min/a",
            "grep -nw 'foo *' min/a",
            "grep -E -nw 'a\\.?' min/a",
            "grep -nw 'a\\.*' < min/a",
            "cat min/a | grep -cw 'a\\.*'",
            "grep -nw 'ab\\|a' min/a",
            "grep -rnw 'a\\.*' min",
        ],
    );
}

/// With standard output to `/dev/null` ugrep behaves as with `-q`, which changes the
/// status with `-v` and `-L`.
#[test]
fn search_with_output_to_null() {
    let cmds: Vec<String> = [
        "-rv", "-rvc", "-rL", "-rLv", "-L", "-r", "-rl", "-rc", "-rn", "-rvn",
    ]
    .iter()
    .flat_map(|flags| {
        ["all", "some", "none", "empty"]
            .iter()
            .map(move |f| format!("grep {flags} foo min/{f} > /dev/null; echo $?"))
    })
    .collect();
    let mut cmds: Vec<&str> = cmds.iter().map(|c| c.as_str()).collect();
    cmds.push("grep -n foo min/all min/missing > /dev/null; echo $?");
    cmds.push("grep -rl foo min min/missing > /dev/null; echo $?");
    cmds.push("grep -l foo min min/all > /dev/null; echo $?");
    same_as_zsh(
        "agent-search-null",
        &[
            ("all", "foo\nfoo\n"),
            ("some", "foo\nbar\n"),
            ("none", "bar\n"),
            ("empty", ""),
        ],
        &cmds,
    );
}

/// After output is written, the function searches a file that rush cannot read as ugrep
/// does. If it cannot be started, the file is missing from the result, and the message
/// must say so.
#[test]
fn a_file_that_is_not_searched_is_named() {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("agent-search-dropped", &claude, false);
    let dir = env.fx.dir.join("main/min");
    write(&dir, "a", b"needle plain\n");
    write(&dir, "latin", b"needle \xff\n");
    let nowhere = env.fx.dir.join("nowhere");
    let no_zsh = nowhere.join("zsh");
    // without the zsh that runs the function, and without a place for its output
    let broken = [
        ("SHELL", no_zsh.to_str().unwrap()),
        ("TMPDIR", nowhere.to_str().unwrap()),
    ];
    let mut failures = Vec::new();
    for (var, value) in broken {
        for flags in ["-n", "-c", "-l"] {
            // the message about the missing file is the output that is written first
            let inv = format!(
                "source {} 2>/dev/null || true && eval 'grep {flags} need.e min/missing min/a min/latin' < /dev/null && pwd -P >| {}",
                env.snapshot.display(),
                env.fx.dir.join("cwd-out").display()
            );
            let vars = [
                ("HOME", env.fx.dir.to_str().unwrap()),
                ("LC_ALL", "C"),
                (var, value),
            ];
            let out = run_in(
                &env.fx.dir.join("main"),
                RUSH,
                &["--agent-prefix", &inv],
                None,
                &vars,
            );
            let said = out
                .stderr
                .lines()
                .any(|l| l.contains("min/latin") && l.contains("incomplete"));
            if !said || out.code != 2 {
                failures.push(format!(
                    "{var} {flags}: status {} {:?} {:?}",
                    out.code, out.stdout, out.stderr
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// For a search that shows no lines (`-q`, or output to `/dev/null`), ugrep stops at
/// the first match while other threads still open files. Whether it has met the file that
/// cannot be read by then changes its status from one run to the next: zsh alone, on the
/// same command, gives `st=2` in most runs and `st=0` in some. rush always counts the
/// file. So for these commands a difference is run again with zsh, and it is a failure
/// only if zsh never gives the result of rush. A recursive walk that meets such entries
/// varies in the warnings that it prints, too.
fn compare_with_a_racing_zsh(env: &Env, case: &Case) -> Option<String> {
    let difference = compare(env, case, "C").err()?;
    let (rush, _) = env.run(RUSH, case, "C");
    let zsh_can = (0..100).any(|_| {
        let (zsh, _) = env.run(ZSH, case, "C");
        zsh.stdout == rush.stdout
            && sorted(&zsh.stderr) == sorted(&rush.stderr)
            && zsh.code == rush.code
    });
    (!zsh_can).then_some(difference)
}

/// With no output to show (`/dev/null` or `-q`) ugrep still reads and warns about the
/// files after a match, except with `-l` or `-L` without `-r`: then the first file that
/// is selected ends the search.
#[test]
fn search_with_a_file_that_cannot_be_read() {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("agent-search-unreadable", &claude, false);
    let dir = env.fx.dir.join("main/min");
    for (file, text) in [
        ("ok", "needle\n"),
        ("no", "needle\n"),
        ("none", "x\n"),
        ("t/a", "needle\n"),
        ("t/no", "needle\n"),
        ("t/locked/f", "needle\n"),
    ] {
        write(&dir, file, text.as_bytes());
    }
    let closed = ["no", "t/no", "t/locked"];
    for name in closed {
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o0)).unwrap();
    }
    // an operand that cannot be read, or a folder that has such an entry
    let holds_closed = |operand: &str| {
        let folder = format!("{operand}/");
        closed
            .iter()
            .any(|c| *c == operand || c.starts_with(&folder))
    };
    let mut failures = Vec::new();
    let files = [
        "ok no",
        "no ok",
        "none ok no",
        "none no",
        "ok missing",
        "-r ok no",
        "-r no ok",
        "ok t/locked",
        "t/locked ok",
    ];
    for flags in ["", "-n", "-c", "-l", "-L", "-q", "-s", "-ql", "-ls"] {
        for f in files {
            let (flags, f) = match f.strip_prefix("-r ") {
                Some(f) => (format!("{flags} -r"), f),
                None => (flags.to_string(), f),
            };
            for to in ["", " > /dev/null", " > /dev/null 2>&1"] {
                let cmd = format!("cd min && grep {flags} needle {f}{to}; echo st=$?");
                let case = Case { tree: "main", cmd };
                // no lines are shown, and a file cannot be read: see `compare_with_a_racing_zsh`
                let quiet = flags.contains('q') || !to.is_empty();
                let unreadable = f.split(' ').any(holds_closed);
                failures.extend(if quiet && unreadable {
                    compare_with_a_racing_zsh(&env, &case)
                } else {
                    compare(&env, &case, "C").err()
                });
            }
        }
    }
    // the walk of `t` meets the closed entries in an order that changes from run to run
    assert!(holds_closed("t"));
    let case = Case {
        tree: "main",
        cmd: "grep -l -r needle min/t > /dev/null; echo st=$?".to_string(),
    };
    failures.extend(compare_with_a_racing_zsh(&env, &case));
    // without `-r` the first selected file ends the search: zsh gives one result
    let case = Case {
        tree: "main",
        cmd: "grep -l needle min/t min/ok > /dev/null; echo st=$?".to_string(),
    };
    failures.extend(compare(&env, &case, "C").err());
    for name in closed {
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(
        failures.is_empty(),
        "{} differences\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// A reason to give the search to zsh that rush meets in a folder, after files that
/// give more output than one piece, must not run the search twice (#44).
mod folder_that_rush_cannot_take {
    use super::*;

    #[derive(Clone, Copy, Debug)]
    enum Trigger {
        SymlinkRules,
        NewlineName,
        RulesNotUtf8,
        RulesUnreadable,
        RulesUnreadForm,
        TooDeep,
    }

    fn plant(dir: &Path, trigger: Trigger) {
        match trigger {
            Trigger::SymlinkRules => {
                write(dir, "rules", b"*.skip\n");
                symlink("rules", dir.join(".gitignore")).unwrap();
            }
            Trigger::NewlineName => write(dir, "bad\nname", b"needle newline\n"),
            Trigger::RulesNotUtf8 => write(dir, ".gitignore", b"\xff\n*.skip\n"),
            Trigger::RulesUnreadable => {
                write(dir, ".gitignore", b"*.skip\n");
                std::fs::set_permissions(
                    dir.join(".gitignore"),
                    std::fs::Permissions::from_mode(0o0),
                )
                .unwrap();
            }
            Trigger::RulesUnreadForm => write(dir, ".gitignore", b"a{b,c}\n"),
            Trigger::TooDeep => write(dir, &("d/".repeat(105) + "f"), b"needle\n"),
        }
    }

    /// A tree with a large file, then the folders `a`, `m` and `z`, one of them with the
    /// trigger.
    fn tree(env: &Env, name: &str, trigger: Trigger, at: &str) {
        let top = env.fx.dir.join("main").join(name);
        write(
            &top,
            "0big",
            "needle in a long list\n".repeat(3000).as_bytes(),
        );
        for folder in ["a", "m", "z"] {
            write(&top, &format!("{folder}/f.txt"), b"needle here\n");
            write(&top, &format!("{folder}/g.md"), b"needle there\n");
        }
        plant(&top.join(at), trigger);
    }

    fn check(tag: &str, trigger: Trigger) {
        let claude = match claude() {
            Some(c) => c,
            None => return,
        };
        let env = Env::new(tag, &claude, false);
        let mut failures = Vec::new();
        for at in ["a", "m", "z"] {
            let name = format!("t-{at}");
            tree(&env, &name, trigger, at);
            for cmd in [
                "grep -r needle T | wc -l",
                "grep -r needle T",
                "grep -rn needle T | wc -l",
                "grep -r needle T | head -1",
                // `pipefail` with a `grep' is for zsh before anything runs. With
                // `head` too its warnings differ from run to run, so there is no
                // such case here.
                "set -o pipefail; grep -r needle T | wc -l; echo st=$?",
                "grep -rl needle T; echo st=$?",
                "grep -rc needle T; echo st=$?",
                "grep -rq needle T; echo st=$?",
                "grep -r --include=*.txt needle T; echo st=$?",
                "grep -r needle T 2>&1 | wc -l",
            ] {
                let case = Case {
                    tree: "main",
                    cmd: cmd.replace('T', &name),
                };
                // see `compare_with_a_racing_zsh`
                failures.extend(if cmd.contains("-rq") {
                    compare_with_a_racing_zsh(&env, &case)
                } else {
                    compare(&env, &case, "C").err()
                });
            }
        }
        for at in ["a", "m", "z"] {
            let rules = env.fx.dir.join(format!("main/t-{at}/{at}/.gitignore"));
            let _ = std::fs::set_permissions(rules, std::fs::Permissions::from_mode(0o644));
        }
        assert!(
            failures.is_empty(),
            "{} differences\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn a_symbolic_link_as_gitignore() {
        check("rerun-link", Trigger::SymlinkRules);
    }

    #[test]
    fn a_file_name_with_a_newline() {
        check("rerun-newline", Trigger::NewlineName);
    }

    #[test]
    fn a_gitignore_that_is_not_utf8() {
        check("rerun-latin", Trigger::RulesNotUtf8);
    }

    #[test]
    fn a_gitignore_that_cannot_be_read() {
        check("rerun-closed", Trigger::RulesUnreadable);
    }

    #[test]
    fn a_gitignore_line_that_rush_does_not_read() {
        check("rerun-form", Trigger::RulesUnreadForm);
    }

    #[test]
    fn a_tree_that_is_too_deep() {
        check("rerun-deep", Trigger::TooDeep);
    }
}

/// The status of a search with `-q` counts what is after the match, and a folder that
/// rush cannot take is not left out of that (#45).
#[test]
fn quiet_search_with_a_name_with_a_newline_and_a_closed_file() {
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("rerun-quiet", &claude, false);
    let top = env.fx.dir.join("main/min");
    write(&top, "a/f", b"needle\n");
    write(&top, "z/bad\nname", b"x\n");
    write(&top, "z/closed", b"needle\n");
    std::fs::set_permissions(top.join("z/closed"), std::fs::Permissions::from_mode(0o0)).unwrap();
    let case = Case {
        tree: "main",
        cmd: "grep -rq needle min; echo st=$?".to_string(),
    };
    let difference = compare_with_a_racing_zsh(&env, &case);
    std::fs::set_permissions(top.join("z/closed"), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(difference.is_none(), "{}", difference.unwrap());
}

/// rush writes while it reads the files: the output is not kept until the end. The
/// reader takes one line and then changes the last file. The output is far larger than
/// the pipe, so rush waits for the reader and has not read that file yet.
#[test]
fn a_large_output_is_a_stream() {
    use std::io::{BufRead, BufReader, Read};
    let claude = match claude() {
        Some(c) => c,
        None => return,
    };
    let env = Env::new("rerun-stream", &claude, false);
    let top = env.fx.dir.join("main/min");
    for i in 0..20 {
        write(
            &top,
            &format!("d/f{i:02}"),
            "needle early\n".repeat(5000).as_bytes(),
        );
    }
    write(&top, "d/z-last", b"needle before\n");
    let inv = format!(
        "source {} 2>/dev/null || true && eval 'grep -r needle min' < /dev/null && pwd -P >| {}",
        env.snapshot.display(),
        env.fx.dir.join("cwd-out").display()
    );
    let mut child = common::command(RUSH)
        .args(["--agent-prefix", &inv])
        .current_dir(env.fx.dir.join("main"))
        .env("HOME", &env.fx.dir)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    assert_eq!(first, "min/d/f00:needle early\n");
    write(&top, "d/z-last", b"needle after\n");
    let mut rest = String::new();
    out.read_to_string(&mut rest).unwrap();
    assert!(child.wait().unwrap().success());
    assert!(rest.ends_with("min/d/z-last:needle after\n"));
    assert_eq!(rest.lines().count(), 20 * 5000);
}

// ---------- the matrix ----------

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

const PATTERNS: &[&str] = &[
    "zzz_none",
    "only_a",
    "only_b",
    "only_s",
    "only_deep",
    "both",
    "line",
    "ONLY_B",
    "only_[b]",
    "only.b",
    "on+ly_b",
    "onlyy*_b",
    "^only_b",
    "only_b$",
    "nonl$",
    "only_nonl",
    "only_space",
    "only_md",
    "only_hidden",
    "only_dot",
    "only_bin",
    "only_crlf",
    "crlf$",
    "only_bom",
    "^only_bom",
    "only_u",
    "only_latin",
    "only_ctl",
    "only_long",
    "only_kelvin",
    "only_cjk",
    "測試",
    ".+",
    "only_a\\.*",
    "only_bb*",
    "nonl *",
    "foo.*",
    "only_[a-z]*",
    "only_de\\?p",
    "only_git",
    "only_venv",
    "only_nm",
    "foo.bar",
    "foo\\.bar",
    "only_a|zzz_none",
    "zzz_none\\|only_deep",
    "(only_deep)",
    "only_s|only_md",
    "only_a\\|only_b$",
    "^only_s\\|both\\|nonl$",
    "kelvin",
    "some",
    "Only_A",
    "more",
    "x",
    "second",
];

const IGNORE_PATTERNS: &[&str] = &[
    "zzz_none",
    "only_ign",
    "only_keep",
    "only_build",
    "only_anch",
    "only_subanch",
    "only_subx",
    "only_gg",
    "only_cache",
    "only_logs",
    "only_fine",
    "only_nmd",
    "only_omd",
    "only_othermd",
    "only_buildfile",
    "both",
    "only_comment",
];

const MULTI_FLAGS: &[&str] = &[
    "", "-n", "-l", "-L", "-q", "-h", "-H", "-i", "-il", "-s", "-sq", "-lm1", "-o", "-w", "-x",
    "-A1", "-n -C1", "-B2", "-E", "-F", "-c", "-v", "-lv", "-nH", "-qi", "-no", "-m 1", "-lq",
    "-Lv", "-vL", "-vc", "-nw", "-cw", "-lw", "-wi",
];

const MULTI_FILES: &[&str] = &[
    "a.txt b.txt",
    "b.txt a.txt",
    "a.txt b.txt empty.txt nonl.txt",
    "a.txt missing.txt",
    "missing1 missing2",
    "missing1 b.txt nope",
    "*.txt",
    "b*.txt",
    "'sp ace.txt' 中文.txt",
    "a.txt link.txt",
    "b.txt a.txt/x",
    "bin.dat a.txt",
    "crlf.txt a.txt",
    "bom.txt b.txt",
    "latin.txt b.txt",
    "*.zzz",
    "missing1 b.txt empty.txt",
    "ctl.txt empty.txt",
    "long.txt b.txt",
    "kelvin.txt b.txt",
    "sub/s.txt sub/s.md sub/deep/d.txt",
    "sub/*",
    "a.txt sub",
    "a.txt a.txt",
    "./b.txt sub/../a.txt",
    "a.txt /dev/null",
    "empty.txt",
    "b.txt",
    "missing1",
    "a.txt -",
    "sub/s.txt dirlink/s.md broken",
];

const TREE_FLAGS: &[&str] = &[
    "-r",
    "-rn",
    "-rl",
    "-rq",
    "-rh",
    "-rH",
    "-ri",
    "-rw",
    "-ro",
    "-r -A1",
    "-rn -C1",
    "-rm1",
    "-rc",
    "-R",
    "-rs",
    "-rlq",
    "-rin",
    "-rE",
    "-rF",
    "-rlw",
    "-rx",
    "-rsq",
    "-r -n -B1",
    "-rnw",
    "-rwc",
    "-rLv",
];

const TREE_ROOTS: &[&str] = &[
    "",
    ".",
    "./",
    "sub",
    "sub/",
    "./sub",
    "sub/.",
    "a.txt",
    "sub a.txt",
    "sub missing",
    "missing",
    "sub .",
    "sub/deep sub/s.txt",
    "dirlink",
    "sub/deep/../deep",
    "link.txt",
];

const FILTERS: &[&str] = &[
    "",
    "",
    "",
    "--include='*.txt'",
    "--include='*.md'",
    "--exclude='*.txt'",
    "--exclude-dir=sub",
    "--include='*.txt' --exclude-dir=deep",
    "--include='s*'",
    "--exclude-dir='.*'",
    "--include='*.md' --include='*.txt'",
    "--exclude='s*' --exclude='*.dat'",
    "--include=.dot",
];

const IGNORE_ROOTS: &[&str] = &[
    "",
    ".",
    "sub",
    "sub/deep",
    "other",
    "build",
    "fine sub",
    "igfile.txt",
    "gg",
    "./",
];

const ENDS: &[&str] = &[
    "",
    "",
    "",
    " 2>&1",
    "; echo st=$?",
    " 2>/dev/null",
    " | head -1",
    " && echo yes",
    " | cat",
    " > /dev/null; echo st=$?",
];

const RANDOM_TREES: usize = 60;

fn matrix_seed() -> u64 {
    std::env::var("GREP_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
}

fn matrix_cases(multi: usize, tree: usize, ignore: usize, random: usize) -> Vec<Case> {
    let seed = matrix_seed();
    let mut r = Random(seed);
    let mut cases = Vec::new();
    for _ in 0..multi {
        let cmd = format!("grep {} -- {}", r.pick(MULTI_FLAGS), "");
        let flags = cmd.trim_end_matches(" -- ").to_string();
        let cmd = format!(
            "{flags} '{}' {}{}",
            r.pick(PATTERNS),
            r.pick(MULTI_FILES),
            r.pick(ENDS)
        );
        cases.push(Case { tree: "main", cmd });
    }
    for _ in 0..tree {
        let cmd = format!(
            "grep {} {} '{}' {}{}",
            r.pick(TREE_FLAGS),
            r.pick(FILTERS),
            r.pick(PATTERNS),
            r.pick(TREE_ROOTS),
            r.pick(ENDS)
        );
        cases.push(Case { tree: "main", cmd });
    }
    for _ in 0..ignore {
        let cmd = format!(
            "grep {} {} '{}' {}{}",
            r.pick(TREE_FLAGS),
            r.pick(FILTERS),
            r.pick(IGNORE_PATTERNS),
            r.pick(IGNORE_ROOTS),
            r.pick(ENDS)
        );
        cases.push(Case {
            tree: "ignore",
            cmd,
        });
    }
    for _ in 0..ignore / 2 {
        let pattern = r.pick(&[
            "only_taken",
            "only_plain",
            "only_hg",
            "only_dirsub",
            "zzz_none",
        ]);
        let root = r.pick(&[
            "",
            ".",
            "back",
            "dirs",
            "back dirs",
            "back/taken.txt",
            "back/.hg/h",
        ]);
        let cmd = format!(
            "grep {} {} '{pattern}' {root}{}",
            r.pick(TREE_FLAGS),
            r.pick(FILTERS),
            r.pick(ENDS)
        );
        cases.push(Case { tree: "taken", cmd });
    }
    for flags in [
        "", "-n", "-l", "-q", "-r", "-rn", "-rl", "-rq", "-s", "-rs", "-c", "-h", "-v", "-vc",
        "-rvc", "-rvl", "-rvL", "-rvq", "-rvn", "-rvlc",
    ] {
        for files in [
            "ok.txt closed.txt",
            "no/no.txt ok.txt",
            "ok.txt missing",
            ".",
            "fifo",
            "no",
            "fifo/f.txt ok.txt",
            "wide",
            "wide/utf16.txt ok.txt",
        ] {
            for pattern in ["only_ok", "zzz_none", "both", "only_fifo", "only_u"] {
                cases.push(Case {
                    tree: "odd",
                    cmd: format!("grep {flags} {pattern} {files}; echo st=$?"),
                });
            }
        }
    }
    // no output to show, and a file or a folder that cannot be read, before and after
    // the file that matches
    for flags in [
        "", "-n", "-c", "-l", "-L", "-q", "-s", "-ql", "-qL", "-ls", "-o", "-h", "-m1", "-v",
    ] {
        for files in [
            "ok.txt closed.txt",
            "closed.txt ok.txt",
            "ok.txt no/no.txt",
            "no/no.txt ok.txt",
            "ok.txt no",
            "no ok.txt",
            "wide/utf16.txt ok.txt closed.txt",
            "closed.txt ok.txt missing",
            "-r ok.txt closed.txt",
            "-r ok.txt no",
        ] {
            for pattern in ["only_ok", "both", "zzz_none"] {
                for to in ["", " > /dev/null", " > /dev/null 2>&1"] {
                    cases.push(Case {
                        tree: "odd",
                        cmd: format!(
                            "grep {flags} {} {pattern} {}{to}; echo st=$?",
                            if files.starts_with("-r ") { "-r" } else { "" },
                            files.trim_start_matches("-r ")
                        ),
                    });
                }
            }
        }
    }
    for _ in 0..random {
        let flags = r.pick(&["-rl", "-rl", "-rn", "-rc", "-rvc", "-rvl", "-rvL"]);
        let filter = r.pick(&[
            "",
            "",
            "",
            "--exclude='*.log'",
            "--exclude-dir=d",
            "--exclude='a*' --exclude-dir=e",
            "--include='*.txt'",
        ]);
        let t = format!("t{}", r.below(RANDOM_TREES));
        let cmd = match r.below(6) {
            0 => format!("grep {flags} {filter} only_x {t}"),
            1 => format!("grep {flags} {filter} only_x ./{t}/"),
            2 => format!("cd {t} && grep {flags} {filter} only_x"),
            3 => format!("cd {t} && grep {flags} {filter} only_x ."),
            4 => format!("cd {t} && grep {flags} {filter} only_x ./d"),
            _ => format!("cd {t} && grep {flags} {filter} only_x d"),
        };
        cases.push(Case {
            tree: "random",
            cmd,
        });
    }
    cases
}

#[test]
#[ignore]
fn search_matrix() {
    let claude = claude().expect("the matrix needs ~/.local/bin/claude");
    let size = |n: &str, d: usize| {
        std::env::var(n)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(d)
    };
    let cases = matrix_cases(
        size("GREP_MULTI", 2500),
        size("GREP_TREE", 3000),
        size("GREP_IGNORE", 700),
        size("GREP_RANDOM", 1500),
    );
    let next = AtomicUsize::new(0);
    let (by_rush, by_zsh) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let failures = Mutex::new(Vec::new());
    let reasons = Mutex::new(std::collections::BTreeMap::<String, usize>::new());
    std::thread::scope(|scope| {
        for t in 0..4 {
            let (next, by_rush, by_zsh, failures, cases, claude) =
                (&next, &by_rush, &by_zsh, &failures, &cases, &claude);
            let reasons = &reasons;
            scope.spawn(move || {
                let env = Env::new(&format!("agent-matrix-{t}"), claude, false);
                random_ignore_trees(&env.fx.dir.join("random"), matrix_seed(), RANDOM_TREES);
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(case) = cases.get(i / 2) else { break };
                    let locale = ["C", "en_US.UTF-8"][i % 2];
                    // in a walk, what ugrep warns about after a match depends on which of
                    // its threads is first: such a case is run again
                    let mut result = compare(&env, case, locale);
                    for _ in 0..6 {
                        if result.is_ok() || case.tree != "odd" {
                            break;
                        }
                        result = compare(&env, case, locale);
                    }
                    match result {
                        Ok(By::Rush) => by_rush.fetch_add(1, Ordering::Relaxed),
                        Ok(By::Zsh) => {
                            let trace = std::fs::read_to_string(env.fx.dir.join("trace-out"))
                                .unwrap_or_default();
                            let why = trace
                                .lines()
                                .find(|l| l.starts_with("zsh\t") || l.starts_with("grep\tzsh"))
                                .unwrap_or("")
                                .to_string();
                            *reasons.lock().unwrap().entry(why).or_default() += 1;
                            by_zsh.fetch_add(1, Ordering::Relaxed)
                        }
                        Err(e) => {
                            failures.lock().unwrap().push(e);
                            0
                        }
                    };
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    println!(
        "{} runs: {} by rush, {} by zsh, {} differences",
        cases.len() * 2,
        by_rush.into_inner(),
        by_zsh.into_inner(),
        failures.len()
    );
    for (why, n) in reasons.into_inner().unwrap() {
        println!("{n:6}  {why}");
    }
    for f in failures.iter().take(40) {
        println!("{f}");
    }
    assert!(failures.is_empty());
}
