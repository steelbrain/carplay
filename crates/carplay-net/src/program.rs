//! Finding the programs this crate runs (hostapd, wpa_supplicant, `iw`, iptables,
//! ip6tables, `nft`).

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

/// Directories searched after `PATH`. The programs above are installed in `/usr/sbin` or
/// `/sbin`, which Debian leaves out of a normal user's `PATH` (`/etc/profile`).
const SBIN_DIRS: [&str; 3] = ["/usr/sbin", "/sbin", "/usr/local/sbin"];

/// The first executable `name` in `PATH`, then in `/usr/sbin`, `/sbin` and
/// `/usr/local/sbin`.
pub fn locate(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    search(name, &path, &SBIN_DIRS)
}

/// Whether `path` is a file with an execute bit set.
pub fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The first executable `name` in the directories of `path` (a `PATH` value), then in
/// `extra`.
fn search(name: &str, path: &OsStr, extra: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(path)
        .chain(extra.iter().map(PathBuf::from))
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_found_in_sbin_when_path_lacks_it() {
        let root = std::env::temp_dir().join(format!("carplay-net-program-{}", std::process::id()));
        let (bin, sbin) = (root.join("bin"), root.join("sbin"));
        for dir in [&bin, &sbin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let install = |path: &PathBuf, mode: u32| {
            std::fs::write(path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let sbin_dir = sbin.to_str().unwrap();
        // As Debian sets it for a normal user: no sbin directory in PATH.
        let path = std::env::join_paths([&bin, &PathBuf::from("/nonexistent")]).unwrap();
        install(&sbin.join("iw"), 0o755);
        install(&sbin.join("iptables"), 0o755);
        assert_eq!(search("iw", &path, &[sbin_dir]), Some(sbin.join("iw")));
        assert_eq!(
            search("iptables", &path, &[sbin_dir]),
            Some(sbin.join("iptables"))
        );
        // PATH comes first; a file that is not executable is passed over, and so is a
        // directory.
        install(&bin.join("iw"), 0o755);
        install(&bin.join("hostapd"), 0o644);
        std::fs::create_dir_all(sbin.join("ip6tables")).unwrap();
        assert_eq!(search("iw", &path, &[sbin_dir]), Some(bin.join("iw")));
        assert_eq!(search("hostapd", &path, &[sbin_dir]), None);
        assert_eq!(search("ip6tables", &path, &[sbin_dir]), None);
        assert!(is_executable(&bin.join("iw")));
        assert!(!is_executable(&bin.join("hostapd")));
        assert!(!is_executable(&root.join("missing")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
