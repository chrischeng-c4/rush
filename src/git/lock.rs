//! The lock files of native git writes. The design is in
//! docs/issues/015-git-writes-and-network.md (issue 197).

use std::path::Path;

/// Stops after a lock was taken, so that a test can act while rush holds it. With
/// `RUSH_TEST_LOCK_PAUSE=<dir>`, rush writes `<dir>/ready` and waits for `<dir>/go`. A file
/// `<dir>/at` limits this to the locks with the name in it.
#[cfg(debug_assertions)]
pub(crate) fn pause_for_test(lock: &Path) {
    let Some(dir) = std::env::var_os("RUSH_TEST_LOCK_PAUSE") else {
        return;
    };
    let dir = Path::new(&dir);
    if std::fs::read_to_string(dir.join("at"))
        .is_ok_and(|name| lock.file_name() != Some(name.as_ref()))
    {
        return;
    }
    let _ = std::fs::write(dir.join("ready"), lock.as_os_str().as_encoded_bytes());
    // not for ever, if the test is gone
    for _ in 0..6000 {
        if dir.join("go").exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(not(debug_assertions))]
pub(crate) fn pause_for_test(_lock: &Path) {}
