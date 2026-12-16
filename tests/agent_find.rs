//! Issue 021. The known Claude wrapper dispatches BFS, with additional
//! exclusions on macOS. Never replace a user-defined function by name.
mod common;

use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

const WRAPPER: &str = include_str!("fixtures/claude_find_function.txt");
const JOBS: &str = r" ! \builtin jobs -Z \_ 2>/dev/null;";

struct FindEnv {
    fx: Fixture,
    body: String,
}

impl FindEnv {
    fn new(name: &str, older: bool) -> Self {
        let fx = Fixture::new(name);
        let d = &fx.dir;
        for sub in [
            "shell-snapshots",
            "Library/Containers",
            "Library/Group Containers",
            "data/nested",
        ] {
            fs::create_dir_all(d.join(sub)).unwrap();
        }
        symlink(RUSH, d.join("zsh")).unwrap();
        fs::write(d.join("data/one file.json"), "{\"name\":\"amy\"}\n").unwrap();
        fs::write(d.join("data/nested/中文.json"), "{\"name\":\"bob\"}\n").unwrap();
        let mut body = WRAPPER
            .replace("@HOME@", d.to_str().unwrap())
            .replace("@PARENT@", d.parent().unwrap().to_str().unwrap())
            .replace("@CLAUDE1@", &format!("'{}/first binary'", d.display()))
            .replace("@CLAUDE2@", d.join("second").to_str().unwrap());
        if older {
            body = body.replace(JOBS, "");
        }
        let this = Self { fx, body };
        this.snapshot(&this.body);
        this
    }

    fn snapshot(&self, body: &str) {
        fs::write(
            self.fx.dir.join("shell-snapshots/snapshot-zsh-find.sh"),
            format!("{body}\nexport PATH='/usr/bin:/bin'\n"),
        )
        .unwrap();
    }
    fn fake(&self, name: &str, status: i32) {
        let bin = self.fx.dir.join(name);
        fs::write(
            &bin,
            format!("#!/bin/sh\nprintf '%s\\n' '{name}' \"$@\"\nexit {status}\n"),
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn compare(&self, cmd: &str, expected: &str, locale: &str) {
        self.compare_routes(cmd, &[expected], locale);
    }

    fn compare_routes(&self, cmd: &str, expected: &[&str], locale: &str) {
        let d = &self.fx.dir;
        let cwd = d.join("cwd");
        let trace = d.join("trace");
        let inv = format!(
            "source {}/shell-snapshots/snapshot-zsh-find.sh 2>/dev/null || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            d.display(),
            cmd.replace('\'', "'\"'\"'"),
            cwd.display()
        );
        let run = |program: &Path, flag: &str| {
            let _ = fs::remove_file(&cwd);
            let _ = fs::remove_file(&trace);
            let out = common::isolated(&mut Command::new(program))
                .args([flag, &inv])
                .current_dir(d)
                .env("PATH", "/usr/bin:/bin")
                .env("LC_ALL", locale)
                .env("HOME", d)
                .env("ZDOTDIR", d)
                .env("TMPDIR", d)
                .env("PWD", d)
                .env("RUSH_DAEMON_DIR", d.join("disabled"))
                .env("RUSH_AGENT_TRACE", &trace)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            (
                out.status.code(),
                out.stdout,
                out.stderr,
                fs::read(&cwd).ok(),
            )
        };
        let want = run(Path::new("/bin/zsh"), "-c");
        for (bin, flag) in [
            (Path::new(RUSH).to_path_buf(), "--agent-prefix"),
            (d.join("zsh"), "-c"),
        ] {
            let got = run(&bin, flag);
            assert_eq!(got, want, "{locale}: {cmd}");
            let log = fs::read_to_string(&trace).unwrap();
            let routes: Vec<_> = log.lines().map(|l| l.split('\t').next().unwrap()).collect();
            assert_eq!(routes, expected, "{cmd}: {log}");
        }
    }
}

#[test]
fn find_uses_verified_programs_and_rechecks_availability_on_cache_hits() {
    for older in [true, false] {
        let f = FindEnv::new("find-programs", older);
        f.fake("second", 0);
        f.compare("find data -type f -name '*.json'", "rush", "C");
        f.fake("first binary", 0);
        f.compare("find data -type f -print0 | cat", "rush", "C");
        f.compare("find . -maxdepth 1 -type d", "rush", "C");
        f.compare("find data -name '*Containers*' -print", "rush", "C");
        f.fake("first binary", 130);
        f.compare("find data -name '*.json'", "rush", "C");
        fs::remove_file(f.fx.dir.join("first binary")).unwrap();
        fs::remove_file(f.fx.dir.join("second")).unwrap();
        f.compare(
            "find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | sort",
            "rush",
            "C",
        );
    }
}

#[test]
fn command_substitution_must_still_use_the_snapshot_find_function() {
    let f = FindEnv::new("find-capture", false);
    f.fake("second", 0);
    f.compare("echo \"$(find data -type f)\"", "rush", "C");
    f.fake("second", 130);
    f.compare("files=$(find data -print)", "rush", "en_US.UTF-8");
}

#[test]
fn unknown_find_or_unverified_expressions_stay_in_zsh() {
    let f = FindEnv::new("find-unknown", false);
    f.compare("find data/* -type f", "zsh", "C");
    f.compare("root=data; find \"$root\" -print", "zsh", "C");
    f.compare("find -name '*.json'", "zsh", "C");
    f.compare("find data -print -name '*.json'", "zsh", "C");
    f.compare("trap 'find data -type f' EXIT; true", "zsh", "C");
    f.compare("find data -type f -o -type d", "zsh", "C");
    f.snapshot(&f.body.replace("-S dfs", "-S bfs"));
    f.compare("find data -type f", "zsh", "C");
    f.snapshot("function find {\n  printf 'custom\\n'\n}");
    f.compare("find data -type f", "zsh", "C");
    f.snapshot(&format!("function find {{\n  echo custom\n}}\n{}", f.body));
    f.compare("find data -type f", "zsh", "C");
}

fn with_both_wrappers(name: &str) -> FindEnv {
    let f = FindEnv::new(name, false);
    let dir = &f.fx.dir;
    let grep = include_str!("fixtures/claude_grep_function.txt")
        .replace("@HOME@", dir.to_str().unwrap())
        .replace("@PARENT@", dir.parent().unwrap().to_str().unwrap())
        .replace(
            "@BASE@",
            &format!("/{}", dir.file_name().unwrap().to_str().unwrap()),
        )
        .replace("@CLAUDE1@", &format!("'{}/first binary'", dir.display()))
        .replace("@CLAUDE2@", dir.join("second").to_str().unwrap());
    f.snapshot(&format!(
        "setopt nocaseglob numericglobsort\n{}\n{grep}",
        f.body
    ));
    // Stand in for Claude's multicall binary. Require its actual leading
    // flags and delegate the small read-only fixture to the native tools.
    let helper = dir.join("second");
    fs::write(
        &helper,
        r#"#!/bin/sh
case "$1" in
    -S)
        [ "$2 $3 $4" = "dfs -regextype findutils-default" ] || exit 91
        shift 4
        exec /usr/bin/find "$@"
        ;;
    -G)
        [ "$2 $3 $4 $5" = "--ignore-files --hidden -I --encoding=UTF-8" ] || exit 92
        shift 11
        if [ "$1" = "-J1" ]; then shift 2; fi
        exec /usr/bin/grep "$@"
        ;;
    *) exit 93 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["Item2.JSON", "Item10.json"] {
        fs::write(
            dir.join("data").join(name),
            format!("{{\"name\":\"alpha-{name}\"}}\n"),
        )
        .unwrap();
    }
    f
}

#[test]
fn shared_claude_helpers_preserve_globs_and_json_pipelines_without_installed_cli() {
    let f = with_both_wrappers("find-both-wrappers");
    for locale in ["C", "en_US.UTF-8"] {
        f.compare(
            "cd data && find . -type f -print0 | xargs -0 jq -r .name | grep '^a' | sort",
            "rush",
            locale,
        );
        f.compare(
            "cd data && jq -r .name item*.json | grep '^a'",
            "rush",
            locale,
        );
        f.compare("cd data && grep -l name **/*.json | sort", "rush", locale);
        f.compare("trap 'grep name data/Item2.JSON' EXIT; true", "zsh", locale);
    }
}

// Exercise shell routing even on a runner without Claude. The fixture helper
// checks the wrapper flags and runs BSD grep. The ugrep differential suite
// remains a separate check on machines with the real Claude binary.
#[test]
fn snapshot_grep_distinguishes_shared_input_and_pipeline_status() {
    let f = with_both_wrappers("023-grep-barriers");
    for cmd in [
        "grep -q foo < f.txt && echo found",
        "grep -m1 foo <<< foo",
        "grep -q name < data/Item10.json; cat f.txt",
        "cd data && grep -vq missing Item10.json",
        "cd data && grep -cw name Item10.json",
        "cd data && grep -vc name Item10.json",
        "cd data && grep name Item10.json Item2.JSON > /dev/null",
        "cd data && grep -l name Item10.json Item2.JSON | sort",
        "cd data && find . -mindepth 1 -maxdepth 2 -type f -print0 | xargs -0 jq -r .name | sort",
    ] {
        f.compare(cmd, "rush", "C");
    }
    for cmd in [
        "(grep -m1 foo; wc -l) < f.txt",
        "grep -q foo; echo $?",
        "set -o pipefail; cat f.txt | grep -q foo",
        "cd data && grep '.+' Item10.json",
        "cd data && grep '\\bname' Item10.json",
        "cd data && grep -vq name Item10.json Item2.JSON",
        "cd data && for i in 1 2; do grep name *.json; done",
        "cd data\ngrep name *.json",
    ] {
        f.compare(cmd, "zsh", "C");
    }
}

#[test]
fn snapshot_grep_delegates_only_the_unverified_input() {
    let f = with_both_wrappers("023-grep-handoff");
    let d = f.fx.dir.join("data");
    fs::write(d.join("crlf"), "foo\r\nbar\r\n").unwrap();
    fs::write(d.join("unicode"), "中文foo\n").unwrap();
    fs::write(d.join("dollar$"), "foo\n").unwrap();
    for cmd in [
        "cd data && x=$(grep -c foo < crlf); echo \"$x\"",
        "cd data && grep -v foo crlf unicode > /dev/null",
        "cd data && grep foo 'dollar$'",
        "cd data && export EXAMPLE=1 && cat unicode | grep -i foo | wc -l",
        "cd data && (echo foo; sleep 0.25; echo food) | grep -c foo",
    ] {
        f.compare_routes(cmd, &["rush", "grep"], "C");
    }
    // More than a pipe buffer in both directions. The consumer must receive
    // the buffered prefix and the remaining bytes exactly once.
    fs::write(d.join("large"), "foo\r\nbar\n".repeat(65536)).unwrap();
    f.compare_routes(
        "cd data && cat large | grep foo | wc -l",
        &["rush", "grep"],
        "C",
    );
}

#[test]
fn find_uses_real_claude_bfs_for_json_pipelines_when_installed() {
    let Some(exe) = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .map(|p| p.join(".local/bin/claude"))
        .filter(|p| p.is_file())
    else {
        common::skipped("Claude's bundled bfs is unavailable");
        return;
    };
    let f = FindEnv::new("find-real-bfs", false);
    symlink(exe, f.fx.dir.join("second")).unwrap();
    for locale in ["C", "en_US.UTF-8"] {
        for cmd in [
            "find data -type f -name '*.json'",
            "find data -mindepth 1 -maxdepth 2 -type f -print0 | xargs -0 jq -r '.name' | grep '^a'",
            "find data -type f -print0",
            "find data -name '*.none' -print0 | xargs -0 echo",
            "find missing -name '*.json'",
        ] {
            f.compare(cmd, "rush", locale);
        }
    }
}

#[test]
fn coverage_distinguishes_native_bfs_from_shell_fallback() {
    let f = FindEnv::new("find-dry", false);
    let d = &f.fx.dir;
    let inv = format!(
        "source {}/shell-snapshots/snapshot-zsh-find.sh 2>/dev/null || true && \
         eval 'find data -print0 | xargs -0 jq -r .name' < /dev/null && pwd -P >| {}/cwd",
        d.display(),
        d.display(),
    );
    let coverage = |whole: bool| {
        let out = common::run_in(d, RUSH, &["--agent-coverage", &inv], None, &[]);
        assert_eq!(out.code, 0);
        assert!(out.stdout.starts_with("route=rush\nreason=ok\n"));
        assert!(out.stdout.contains(&format!("fusible={whole}\n")));
        assert!(out
            .stdout
            .contains(&format!("fusible_edges={}\n", usize::from(whole))));
        assert!(out
            .stdout
            .contains("cmd=xargs\tform=xargs -0 -r\tstatus=in-process"));
        assert!(!out.stdout.contains(d.to_str().unwrap()));
        assert!(!d.join("cwd").exists());
        out.stdout
    };
    assert!(coverage(false).contains("cmd=find\tform=find -print0\tstatus=external"));
    f.snapshot("# no find function");
    assert!(coverage(true).contains("cmd=find\tform=find -print0\tstatus=in-process"));
}

#[test]
fn known_grep_accepts_finite_text_and_preserves_its_native_fallback() {
    let f = with_both_wrappers("023-grep-stdin");
    let dir = &f.fx.dir;
    let snap = dir.join("shell-snapshots/snapshot-zsh-find.sh");
    for (cmd, group, nested) in [
        (
            "cd data && jq -r .name item*.json | grep '^a' | sort",
            "jq|grep|sort",
            false,
        ),
        (
            "cd data && find . -type f -print0 | xargs -0 jq -r .name | grep '^a' | sort",
            "xargs|grep|sort",
            false,
        ),
        (
            "cd data && cat Item2.JSON | grep name | wc -c",
            "cat|grep|wc",
            false,
        ),
        (
            "cd data && printf 'a\\nb\\n' | grep '^a' | wc -l",
            "printf|grep|wc",
            false,
        ),
        (
            "cd data && echo nope | grep absent | sort",
            "echo|grep|sort",
            false,
        ),
        ("cd data && cat nonl | grep abc | wc -l", "", true),
        ("cd data && cat crlf | grep abc | sort", "", true),
        ("cd data && cat bom | grep abc | wc -l", "", true),
        ("cd data && cat unicode | grep -i abc | wc -l", "", true),
        ("cd data && printf 'x\\0y\\n' | grep x | wc -l", "", true),
    ] {
        let inputs = [
            ("nonl", "abc"),
            ("crlf", "abc\r\n"),
            ("bom", "\u{feff}abc\n"),
            ("unicode", "中文abc\n"),
        ];
        if nested {
            for (name, content) in inputs {
                fs::write(dir.join("data").join(name), content).unwrap();
            }
        }
        let cmd = cmd.replace('\'', "'\"'\"'");
        let inv = format!(
            "source {} 2>/dev/null || true && eval '{}' < /dev/null && pwd -P >| {}/cwd",
            snap.display(),
            cmd,
            dir.display()
        );
        let trace = dir.join("trace");
        let fused = dir.join("fused");
        let run = |exe, flag| {
            let mut c = Command::new(exe);
            common::isolated(&mut c)
                .args([flag, inv.as_str()])
                .current_dir(dir)
                .env("PATH", "/usr/bin:/bin")
                .env("LC_ALL", "C")
                .env("HOME", dir)
                .env("ZDOTDIR", dir)
                .env("PWD", dir)
                .env("TMPDIR", dir)
                .env("RUSH_DAEMON_DIR", dir.join("disabled"))
                .env("RUSH_FUSE_TRACE", &fused)
                .env("RUSH_AGENT_TRACE", &trace)
                .stdin(Stdio::null())
                .output()
                .unwrap()
        };
        let expected = run("/bin/zsh", "-c");
        fs::write(&trace, "").unwrap();
        fs::write(&fused, "").unwrap();
        let got = run(RUSH, "--agent-prefix");
        assert_eq!(got, expected, "{cmd}");
        let routes = fs::read_to_string(trace).unwrap();
        assert!(routes.starts_with("rush\t"), "{cmd}: {routes}");
        assert_eq!(
            routes.lines().count(),
            1 + usize::from(nested),
            "{cmd}: {routes}"
        );
        let groups = fs::read_to_string(fused).unwrap();
        let expected = if group.is_empty() {
            String::new()
        } else {
            format!("fused\t{group}\n")
        };
        assert_eq!(groups, expected, "{cmd} {routes}");
    }
}

#[test]
fn pipeline_launches_one_native_bfs_directly_and_maps_its_status() {
    let f = FindEnv::new("023-parent", false);
    let d = &f.fx.dir;
    let helper = d.join("second");
    fs::write(&helper, "#!/bin/sh\nprintf '%s\\n' \"$PPID\"\nexit 130\n").unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    for (cmd, code) in [
        ("find data -print0 | cat | sort", 0),
        ("set -o pipefail; find data -print0 | cat | sort", 2),
        ("set -o pipefail; find data -print0 | cat | /bin/cat", 2),
        (
            "set -o pipefail; find data -print0 | cat | (cat; exit 9)",
            9,
        ),
    ] {
        let inv = format!("source {}/shell-snapshots/snapshot-zsh-find.sh 2>/dev/null || true && eval '{cmd}' < /dev/null && pwd -P >| {}/cwd",d.display(), d.display());
        let child = common::isolated(&mut Command::new(RUSH))
            .args(["--agent-prefix", &inv])
            .current_dir(d)
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("HOME", d)
            .env("PWD", d)
            .env("TMPDIR", d)
            .env("ZDOTDIR", d)
            .env("RUSH_DAEMON_DIR", d.join("disabled"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{cmd}: {out:?}");
        assert_eq!(
            out.stdout,
            format!("{pid}\n").as_bytes(),
            "{cmd}: expected direct child"
        );
        assert!(out.stderr.is_empty(), "{cmd}: {out:?}");
    }
}

#[test]
fn coverage_is_conservative_about_live_or_unknown_snapshot_grep_sources() {
    let f = with_both_wrappers("023-snapshot-coverage");
    let d = &f.fx.dir;
    let path = d.join("shell-snapshots/snapshot-zsh-find.sh");
    for (cmd, whole, edges) in [
        (
            "find data -print0 | xargs -0 jq -r .name | grep abc | sort",
            false,
            2,
        ),
        ("jq -r .name data/*.json | grep abc | sort", true, 2),
        ("printf abc | grep abc", true, 1),
        ("cat | grep abc | wc -l", false, 0),
        ("cat f.txt | grep abc | wc -l", true, 2),
        ("grep abc f.txt | wc -l", false, 0),
        ("cat f.txt | grep abc | grep def | sort", false, 1),
        ("jq . | grep abc | sort", false, 0),
    ] {
        let inv = format!(
            "source {} 2>/dev/null || true && eval '{cmd}' < /dev/null && pwd -P >| {}/cwd",
            path.display(),
            d.display()
        );
        let report = common::run_in(d, RUSH, &["--agent-coverage", &inv], None, &[]);
        assert!(
            report
                .stdout
                .contains(&format!("fusible={whole}\nfusible_edges={edges}\n")),
            "{cmd}: {}",
            report.stdout
        );
        assert!(!report.stdout.contains("abc"));
    }
    assert!(!d.join("cwd").exists());
}
