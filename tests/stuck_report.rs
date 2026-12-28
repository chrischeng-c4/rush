//! Issue 319: the report of a test that waited too long must itself end.

mod common;

use common::stuck::report;
use common::Fixture;
use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc::channel;
use std::time::Duration;

/// `/usr/bin/sample` can stay for ever, also for a `sleep`. A stand-in does the same here.
#[test]
fn a_sampler_that_does_not_end_does_not_hold_the_report() {
    let fx = Fixture::new("stuck-report");
    let (sampler, started) = (fx.dir.join("sample"), fx.dir.join("started"));
    let script = format!(
        "#!/bin/sh\necho $$ >>{}\nexec /bin/sleep 600\n",
        started.display()
    );
    std::fs::write(&sampler, script).unwrap();
    std::fs::set_permissions(&sampler, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (done, wait) = channel();
    let own = std::process::id().to_string();
    std::thread::spawn(move || {
        let mut said = String::new();
        let two = [own.clone(), own.clone()];
        // wide: on a busy machine `ps` and a new script can take many seconds
        let limit = Duration::from_secs(30);
        report(
            "pid,stat,command",
            &two,
            &two,
            Some(&sampler),
            limit,
            &mut |s| said.push_str(s),
        );
        let _ = done.send(said);
    });
    let said = wait.recv_timeout(Duration::from_secs(180));

    // the stand-ins of this run, also when the report did not come back
    let pids: Vec<libc::pid_t> = std::fs::read_to_string(&started)
        .unwrap()
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    // gone and reaped before the report came back
    let left: Vec<libc::pid_t> = pids
        .iter()
        .copied()
        .filter(|&pid| unsafe { libc::kill(pid, 0) } == 0)
        .collect();
    for &pid in &left {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    let said = said.expect("the report did not come back");
    assert_eq!(left, Vec::<libc::pid_t>::new(), "{said}");
    // the state of the processes is there, and no second sample was tried
    assert_eq!(pids.len(), 1, "{said}");
    assert!(said.contains("STAT"), "{said}");
    assert!(said.contains("sample 沒有結束"), "{said}");
}

/// `sample` can also fail at once, for example without the right to read the process.
#[test]
fn a_sampler_that_fails_is_named() {
    let own = std::process::id().to_string();
    let none = "no-such-program".as_ref();
    for sampler in ["/usr/bin/false".as_ref(), none] {
        let mut said = String::new();
        let one = std::slice::from_ref(&own);
        let limit = Duration::from_secs(30);
        report("pid,stat", one, one, Some(sampler), limit, &mut |s| {
            said.push_str(s)
        });
        assert!(said.contains("沒有取樣"), "{sampler:?}: {said}");
    }
}
