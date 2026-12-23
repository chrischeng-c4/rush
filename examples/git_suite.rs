//! 用官方 git 2.54.0 的測試套件測 rush（028 第 7.2 節）。
//! `cargo run --example git_suite -- prepare`
//! `cargo run --example git_suite -- run <命令或腳本>... [--jobs N] [--out 檔案] [--control]`
//! `--control` 用 `/bin/sh` 代替 rush：這時的失敗來自這個工具，不是 rush。

#[path = "../tests/common/mod.rs"]
mod common;

#[path = "../tests/git_suite/runner.rs"]
mod runner;

fn fail(message: &str) -> ! {
    eprintln!("git_suite: {message}");
    std::process::exit(2);
}

fn main() {
    runner::act_as_git();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("prepare") => {
            if let Err(e) = runner::prepare() {
                fail(&e);
            }
        }
        Some("run") => run(&args[1..]),
        _ => {
            fail("usage: prepare | run <command or script>... [--jobs N] [--out FILE] [--control]")
        }
    }
}

fn run(args: &[String]) {
    let (mut wanted, mut jobs, mut out, mut control) = (Vec::new(), 6usize, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--jobs" => {
                jobs = it
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or_else(|| fail("--jobs needs a number"));
            }
            "--control" => control = true,
            "--out" => out = it.next().cloned(),
            _ => wanted.push(a.clone()),
        }
    }
    let suite = runner::suite();
    let mut scripts: Vec<(String, Vec<String>)> = Vec::new();
    for (_, script) in &suite {
        if scripts.iter().any(|(s, _)| s == script) {
            continue;
        }
        let tested: Vec<String> = suite
            .iter()
            .filter(|(_, s)| s == script)
            .map(|(c, _)| c.clone())
            .collect();
        let number = script.split('-').next().unwrap_or_default();
        if wanted
            .iter()
            .any(|w| w == "all" || w == script || w == number || tested.contains(w))
        {
            scripts.push((script.clone(), tested));
        }
    }
    if scripts.is_empty() {
        fail("no script of tests/git_suite/suite.tsv matches");
    }
    let cache = runner::cache();
    let git = cache.join("inst/bin/git");
    if runner::version_of(&git).as_deref() != Some(runner::VERSION) {
        fail(&format!(
            "{} is not git {}: run `prepare` first",
            git.display(),
            runner::VERSION
        ));
    }
    let me = std::env::current_exe().expect("current_exe");
    // target/<profile>/examples/git_suite -> target/<profile>/rush
    let rush = me
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("rush"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| fail("rush is not built: run `cargo build` first"));
    let rush = if control { "/bin/sh".into() } else { rush };
    let work = cache.join(format!("run-{}", std::process::id()));
    let paths = runner::Paths::new(cache, rush, work.clone(), &me).unwrap_or_else(|e| fail(&e));
    eprintln!("{}", runner::HEADER);
    let reports = runner::run(&paths, &scripts, jobs);
    let mut text = format!("{}\n", runner::HEADER);
    for r in &reports {
        text.push_str(&runner::row(r));
        text.push('\n');
    }
    if let Some(out) = out {
        std::fs::write(&out, &text).unwrap_or_else(|e| fail(&format!("{out}: {e}")));
    }
    let sum = |f: fn(&runner::Report) -> usize| reports.iter().map(f).sum::<usize>();
    println!(
        "{} scripts, {} by rush; {} tests: {} passed, {} failed, {} skipped, {} fail in official git too; tested commands: {} calls, {} handed to official git, {} run inside it; others: {} calls, {} handed",
        reports.len(),
        reports.iter().filter(|r| r.by_rush()).count(),
        sum(|r| r.total),
        sum(|r| r.passed),
        sum(|r| r.failed.len()),
        sum(|r| r.skipped),
        sum(|r| r.official_failed),
        sum(|r| r.calls),
        sum(|r| r.handed),
        sum(|r| r.inner),
        sum(|r| r.other_calls),
        sum(|r| r.other_handed)
    );
    println!("output: {}", work.display());
    if runner::stopped() {
        fail("interrupted: the results are not complete");
    }
}
