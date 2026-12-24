//! Issue 031: a line with a byte that is not valid in the character set of the locale.
//! `/usr/bin/grep` is the reference for each form, as a filter of standard input, in
//! joined pipelines and on files. The lines are all short sequences of a few parts, so
//! an invalid byte comes before, at and after each place where a match can end.
#![cfg(target_os = "macos")]
mod common;

use common::{Fixture, RUSH};
use std::fs;
use std::path::Path;
use std::process::{Output, Stdio};

const UTF8: &str = "en_US.UTF-8";

/// Flags and pattern, as the shell reads them.
const FORMS: &[&str] = &[
    "t",
    "-v t",
    "-c t",
    "-cv t",
    "-q t",
    "-qv t",
    "-n t",
    "-nv t",
    "-i T",
    "-ic T",
    "-F t",
    "-Fv t",
    "-Fc t",
    "-Fq t",
    "-Fn ta",
    "-Fi TA",
    "-l t",
    "-lv t",
    "-o t",
    "-oc t",
    "-oq t",
    "-on ta",
    "-n -e ta -e a",
    "-on -e ta -e a",
    "-F -e ta -e aa",
    "-H t",
    "-n é",
    "-Fc é",
    "-o é",
    "-n -A1 ta",
    "-n -B1 ta",
    "-n -C1 tat",
    "-n '^t'",
    "-n 'a$'",
    "-n 't.a'",
    "-on 't.a'",
    "-n 't*'",
    "-n '.*a'",
    "-on 'a.*t'",
    "-n '[^t]a'",
    "-n '[at]t'",
    "-nE 't|aa'",
    "-onE 'a|ta'",
    "-nE '(ta)+'",
    "-onE '(ta)+'",
    "-nE 'a{2,3}'",
    "-cE '^$|a'",
    "-c .",
    "-cv .",
    "-o .",
];

/// The forms for the paths that share their search with a path that runs all `FORMS`.
const SOME: &[&str] = &[
    "t",
    "-v t",
    "-c t",
    "-q t",
    "-n t",
    "-F t",
    "-Fv ta",
    "-Fq ta",
    "-l t",
    "-on ta",
    "-n -A1 ta",
    "-n 't.a'",
    "-cE '^t|aa'",
];

/// Each sequence of one to `max` parts, one to a line.
fn lines(parts: &[&[u8]], max: usize) -> Vec<u8> {
    let mut all: Vec<Vec<u8>> = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..max {
        let to = all.len();
        for i in from..to {
            for p in parts {
                all.push([&all[i], *p].concat());
            }
        }
        from = to;
    }
    all.join(&b'\n')
}

fn run(dir: &Path, shell: &str, locale: &str, strict: bool, script: &str) -> Output {
    let mut p = common::command(shell);
    common::isolated(&mut p)
        .args(["-c", script])
        .current_dir(dir)
        .env("HOME", dir)
        .env("PWD", dir)
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", locale)
        .stdin(Stdio::null());
    if strict {
        p.env("RUSH_TOOL_STRICT", "1");
    }
    p.output().unwrap()
}

/// One script runs all the forms; `GREP` in a template is the command with a form.
/// `plain` is a template that gives the same with fewer programs, for the reference. The
/// parts of the output are compared one by one, so that a failure names its form.
fn check_as(dir: &Path, locale: &str, strict: bool, forms: &[&str], template: &str, plain: &str) {
    let script = |grep: &str, template: &str| {
        let mut text = String::new();
        for f in forms {
            let cmd = template.replace("GREP", &format!("{grep} {f}"));
            text.push_str(&format!("{cmd}; echo \"@@ $?\"\n"));
        }
        text
    };
    let want = run(
        dir,
        "/bin/zsh",
        locale,
        false,
        &script("/usr/bin/grep", plain),
    );
    let got = run(dir, RUSH, locale, strict, &script("grep", template));
    let split = |o: &Output| -> Vec<String> {
        let text: String = o
            .stdout
            .iter()
            .flat_map(|b| match b {
                b'\n' => vec!['\n'],
                b => std::ascii::escape_default(*b).map(char::from).collect(),
            })
            .collect();
        text.split_inclusive("@@ ").map(str::to_string).collect()
    };
    let (want_parts, got_parts) = (split(&want), split(&got));
    let mut bad = Vec::new();
    for (i, form) in forms.iter().enumerate() {
        // the status is at the start of the next part
        let one = |p: &[String]| {
            let status = p
                .get(i + 1)
                .and_then(|t| t.lines().next())
                .map(str::to_string);
            let body: Vec<String> = p
                .get(i)
                .map(|t| {
                    t.lines()
                        .skip(usize::from(i > 0))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            (body, status)
        };
        let (w, g) = (one(&want_parts), one(&got_parts));
        if w != g {
            let first = w.0.iter().zip(&g.0).find(|(a, b)| a != b);
            bad.push(format!(
                "{form}: lines {} != {}, status {:?} != {:?}, first {first:?}",
                g.0.len(),
                w.0.len(),
                g.1,
                w.1
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{locale} {template}: {} of {} forms differ (rush != grep)\n{}\n{}",
        bad.len(),
        forms.len(),
        bad.join("\n"),
        String::from_utf8_lossy(&got.stderr)
    );
    assert_eq!(want_parts.len(), forms.len() + 1, "{want:?}");
    assert_eq!(got.stderr, want.stderr, "{locale} {template}");
}

fn check(dir: &Path, locale: &str, strict: bool, forms: &[&str], template: &str) {
    check_as(dir, locale, strict, forms, template, template);
}

const PARTS: &[&[u8]] = &[b"t", b"a", b" ", b"\xe9", b"\xc3\xa9"];

fn fixture(name: &str) -> Fixture {
    let fx = Fixture::new(name);
    let w = |n: &str, data: &[u8]| fs::write(fx.dir.join(n), data).unwrap();
    w("in", &[lines(PARTS, 4), b"\n".to_vec()].concat());
    // other bytes that are not UTF-8: a part of a character, a surrogate, a long form,
    // a value above U+10FFFF
    w(
        "odd",
        &lines(
            &[
                b"t",
                b"a",
                b"\xe4\xbd",
                b"\xed\xa0\x80",
                b"\xc0\x80",
                b"\xf5",
                b"\xff",
            ],
            3,
        ),
    );
    // the last line has no newline
    w("end", b"ok t\nt\xe9");
    w("latin", b"t\xe9\nxt\nt abc \xe9\n");
    w("ascii", b"t\nxt\nok\n");
    fs::create_dir(fx.dir.join("tree")).unwrap();
    w("tree/latin", b"t\xe9\nxt\nt abc \xe9\n");
    fx
}

#[test]
fn standard_input() {
    let fx = fixture("031-stdin");
    check(&fx.dir, UTF8, true, FORMS, "GREP < in");
    check(&fx.dir, UTF8, true, SOME, "GREP < odd");
    check(&fx.dir, UTF8, true, SOME, "GREP < end");
    check(&fx.dir, "C", true, SOME, "GREP < in");
    check(&fx.dir, "C", true, SOME, "GREP < end");
}

#[test]
fn pipelines() {
    let fx = fixture("031-pipe");
    // the status is that of the last command
    let plain = "GREP < in; true";
    check_as(&fx.dir, UTF8, false, FORMS, "cat in | GREP | cat", plain);
    check_as(&fx.dir, "C", false, SOME, "cat in | GREP | cat", plain);
    check_as(&fx.dir, UTF8, false, SOME, "GREP < in | cat", plain);
    for (template, plain) in [
        ("/bin/cat in | GREP", "GREP < in"),
        ("cat odd | GREP", "GREP < odd"),
        ("set -o pipefail; cat end | GREP | cat", "GREP < end"),
    ] {
        check_as(&fx.dir, UTF8, false, SOME, template, plain);
    }
}

/// The pipeline stays in the process: no byte sends a part of it to another program.
#[test]
fn pipelines_stay_joined() {
    let fx = fixture("031-joined");
    let trace = fx.dir.join("trace");
    let out = common::isolated(&mut common::command(RUSH))
        .args(["-c", "cat latin | grep -n t | cat"])
        .current_dir(&fx.dir)
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", UTF8)
        .env("RUSH_TOOL_STRICT", "1")
        .env("RUSH_FUSE_TRACE", &trace)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"2:xt\n3:t abc \xe9\n", "{out:?}");
    assert_eq!(fs::read_to_string(trace).unwrap(), "fused\tcat|grep|cat\n");
}

#[test]
fn files_and_folders() {
    let fx = fixture("031-files");
    let deep: Vec<String> = SOME.iter().map(|f| format!("-r {f}")).collect();
    let deep: Vec<&str> = deep.iter().map(String::as_str).collect();
    for locale in [UTF8, "C"] {
        for template in ["GREP latin", "GREP ascii latin", "GREP latin | cat"] {
            check(&fx.dir, locale, false, SOME, template);
        }
        check(
            &fx.dir,
            locale,
            false,
            &["t", "-c t", "-v t"],
            "GREP latin missing ascii",
        );
        check(&fx.dir, locale, false, &deep, "GREP tree");
    }
}

/// A named set has letters that are not ASCII, so rush alone would miss a match.
#[test]
fn named_sets() {
    let fx = fixture("031-sets");
    let forms = [
        "-n '[[:alpha:]]'",
        "-c '[[:alpha:]]a'",
        "-v 't[[:alpha:]]'",
        "-on 't[[:alpha:]]'",
        "-onE '[[:alnum:]]+t'",
        "-nE '[^[:alpha:]]a|^[[:space:]]'",
        "-iq 'T[[:lower:]]a'",
    ];
    check(&fx.dir, UTF8, true, &forms, "GREP < in");
    check(&fx.dir, "C", true, &forms, "GREP < in");
    check_as(
        &fx.dir,
        UTF8,
        false,
        &forms,
        "cat in | GREP | cat",
        "GREP < in; true",
    );
}

/// With `-i` a set also has the characters that fold to its letters: the Kelvin sign is
/// `k` and the long s is `s`.
#[test]
fn sets_without_case() {
    let fx = fixture("031-fold");
    let parts: &[&[u8]] = &[b"k", b"S", b" ", b"\xe2\x84\xaa", b"\xc5\xbf", b"\xe9"];
    fs::write(fx.dir.join("fold"), lines(parts, 3)).unwrap();
    let forms = [
        "-ni '[k]'",
        "-ciE '[j-l] '",
        "-cvi '[k]'",
        "-ni '[^k]s'",
        "-oni '[s]'",
        "-n '[k]'",
        "-ni k",
        "-Fni s",
    ];
    check(&fx.dir, UTF8, true, &forms, "GREP < fold");
    check(&fx.dir, "C", true, &forms, "GREP < fold");
}

/// With a NUL in the first 32 KB, `grep` takes each byte for one character.
#[test]
fn input_with_a_nul() {
    let fx = fixture("031-nul");
    let w = |n: &str, data: Vec<u8>| fs::write(fx.dir.join(n), data).unwrap();
    w("nul", [b"b\0\n".to_vec(), lines(PARTS, 3)].concat());
    for (name, before) in [("near", 32766), ("far", 32767)] {
        let mut text = b"b\n".repeat(before / 2);
        text.resize(before, b'b');
        text.extend_from_slice(b"b\0\nt\xe9\nta\xe9\n");
        w(name, text);
    }
    check(&fx.dir, UTF8, true, FORMS, "GREP < nul");
    check(&fx.dir, UTF8, true, SOME, "GREP < near");
    check(&fx.dir, UTF8, true, SOME, "GREP < far");
    check(&fx.dir, "C", true, SOME, "GREP < nul");
    check_as(
        &fx.dir,
        UTF8,
        false,
        SOME,
        "cat nul | GREP | cat",
        "GREP < nul; true",
    );
}

/// In these character sets the second byte of a character can be an ASCII letter.
#[test]
fn other_character_sets() {
    let fx = fixture("031-other");
    fs::write(
        fx.dir.join("sjis"),
        b"\x83t\nt\x83t\n\x83\ntat\x83\n\x83ta\nt a \x83\n\x82\xa0ta\n",
    )
    .unwrap();
    let forms = ["t", "-v t", "-c t", "-q t", "-n t", "-i T", "-F ta"];
    for locale in ["ja_JP.SJIS", "en_US.ISO8859-1", "no_SUCH.UTF-8"] {
        check(&fx.dir, locale, true, &forms, "GREP < sjis");
        check(&fx.dir, locale, true, &forms, "GREP < latin");
        // this pattern goes to the program in some of these locales
        check(&fx.dir, locale, false, &["-n é"], "GREP < sjis");
        check_as(
            &fx.dir,
            locale,
            false,
            &forms,
            "cat sjis | GREP | cat",
            "GREP < sjis; true",
        );
    }
}
