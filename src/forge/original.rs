//! 找出真正的 `gh`／`glab`：跳過 rush 的 shim 和解析後是 rush 本身的檔案。

use std::path::Path;

/// 依 `path`（呼叫端的 `PATH`）找 `name`。相對的項目以 `cwd` 為起點。
/// `shim_dir` 是 `RUSH_SHIM_DIR`，`myself` 是目前的執行檔。
pub fn find(
    _name: &str,
    _path: &str,
    _cwd: &Path,
    _shim_dir: Option<&str>,
    _myself: Option<&Path>,
) -> Option<String> {
    None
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
        let root = std::env::temp_dir().join(format!("rush-original-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let myself = root.join("app/rush");
        program(&myself, 0o755);
        std::fs::create_dir_all(root.join("link")).unwrap();
        symlink(&myself, root.join("link/gh")).unwrap();
        std::fs::create_dir_all(root.join("chain")).unwrap();
        symlink(root.join("link/gh"), root.join("chain/gh")).unwrap();
        program(&root.join("shims/gh"), 0o755);
        program(&root.join("plain/gh"), 0o644);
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
        let without = ["link", "chain", "shims"].map(entry).join(":");
        assert_eq!(
            find("gh", &without, &root, Some(&shims), Some(&myself)),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
