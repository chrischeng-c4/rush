//! 找出真正的 `gh`／`glab`：跳過 rush 的 shim 和解析後是 rush 本身的檔案。

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn real(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// 啟動 `candidate` 會回到 rush：它在 shim 目錄，或解析後就是 rush。
pub fn is_rush(candidate: &Path, shim_dir: Option<&str>, myself: Option<&Path>) -> bool {
    let shim_dir = shim_dir
        .filter(|d| !d.is_empty())
        .and_then(|d| real(Path::new(&*crate::raw::os(d))));
    if shim_dir.is_some() && candidate.parent().and_then(real) == shim_dir {
        return true;
    }
    let same_file =
        myself.is_some_and(
            |path| match (std::fs::metadata(candidate), std::fs::metadata(path)) {
                (Ok(candidate), Ok(current)) => {
                    candidate.dev() == current.dev() && candidate.ino() == current.ino()
                }
                _ => false,
            },
        );
    let myself = myself.and_then(real);
    same_file || (myself.is_some() && real(candidate) == myself)
}

/// 依 `path`（呼叫端的 `PATH`）找 `name`。相對的項目以 `cwd` 為起點。
/// `shim_dir` 是 `RUSH_SHIM_DIR`，`myself` 是目前的執行檔。
pub fn find(
    name: &str,
    path: &str,
    cwd: &Path,
    shim_dir: Option<&str>,
    myself: Option<&Path>,
) -> Option<String> {
    path.split(':').find_map(|entry| {
        let candidate = cwd
            .join(&*crate::raw::os(if entry.is_empty() { "." } else { entry }))
            .join(name);
        let meta = std::fs::metadata(&candidate).ok()?;
        let path = std::ffi::CString::new(candidate.as_os_str().as_bytes()).ok()?;
        let runs = meta.is_file() && unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0;
        (runs && !is_rush(&candidate, shim_dir, myself)).then(|| crate::raw::os_string(candidate))
    })
}

#[cfg(target_os = "macos")]
/// The caller's program for a stored login (issue 341). An invalid named program
/// gives no login. A request without the field uses the daemon's own PATH.
pub fn login_program(req: &crate::ipc::Json, name: &str) -> Option<String> {
    let shim_dir = crate::raw::var("RUSH_SHIM_DIR");
    let myself = std::env::current_exe().ok();
    if let Some(named) = req.get("program") {
        let named = named.as_str()?;
        let path = Path::new(named);
        return (!crate::raw::has(named)
            && path.is_absolute()
            && path.file_name().is_some_and(|f| f == name)
            && path.is_file()
            && crate::shell::forge_original(named, "")
            && !is_rush(path, shim_dir.as_deref(), myself.as_deref()))
        .then(|| named.to_string());
    }
    find(
        name,
        &crate::raw::var("PATH").unwrap_or_default(),
        &std::env::current_dir().ok()?,
        shim_dir.as_deref(),
        myself.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn program(path: &Path, mode: u32) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn rush_and_its_shims_are_not_the_original() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let mut template = std::env::temp_dir()
            .join("rush-original-XXXXXX")
            .as_os_str()
            .as_bytes()
            .to_vec();
        template.push(0);
        assert!(!unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) }.is_null());
        template.pop();
        let root = PathBuf::from(std::ffi::OsString::from_vec(template));
        let myself = root.join("app/rush");
        program(&myself, 0o755);
        std::fs::create_dir_all(root.join("link")).unwrap();
        symlink(&myself, root.join("link/gh")).unwrap();
        std::fs::create_dir_all(root.join("same-file")).unwrap();
        std::fs::hard_link(&myself, root.join("same-file/gh")).unwrap();
        std::fs::create_dir_all(root.join("chain")).unwrap();
        symlink(root.join("link/gh"), root.join("chain/gh")).unwrap();
        program(&root.join("shims/gh"), 0o755);
        program(&root.join("plain/gh"), 0o644);
        // Other execute bits do not give the owner execute permission.
        program(&root.join("restricted/gh"), 0o641);
        std::fs::create_dir_all(root.join("dir/gh")).unwrap();
        program(&root.join("real/gh"), 0o755);

        let entry = |name: &str| root.join(name).display().to_string();
        let shims = format!("{}/", entry("shims"));
        let path = ["link", "chain", "shims", "plain", "dir", "real"]
            .map(entry)
            .join(":");
        let found = find("gh", &path, &root, Some(&shims), Some(&myself));
        assert_eq!(found, Some(entry("real/gh")));
        // Relative entries start at the caller's directory.
        let found = find("gh", "link:real", &root, None, Some(&myself));
        assert_eq!(found, Some(entry("real/gh")));
        let same_file_first = ["same-file", "real"].map(entry).join(":");
        let hardlink = find("gh", &same_file_first, &root, Some(&shims), Some(&myself));
        let restricted = if unsafe { libc::geteuid() } != 0 {
            let restricted_first = ["restricted", "real"].map(entry).join(":");
            find("gh", &restricted_first, &root, Some(&shims), Some(&myself))
        } else {
            Some(entry("real/gh"))
        };
        assert_eq!(
            [hardlink, restricted],
            [Some(entry("real/gh")), Some(entry("real/gh"))]
        );
        let without = ["link", "chain", "shims", "same-file"].map(entry).join(":");
        assert_eq!(
            find("gh", &without, &root, Some(&shims), Some(&myself)),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
