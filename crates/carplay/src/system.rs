//! What is installed and running on this machine, for `carplay check` and `carplay setup`.
//! Everything here only reads.

use std::path::{Path, PathBuf};
use std::process::Command;

use carplay_net::program::is_executable;

/// The polkit rule `carplay setup` installs (polkit 0.106 and later).
pub const POLKIT_RULE_PATH: &str = "/etc/polkit-1/rules.d/50-carplay.rules";
/// The same grant for polkit 0.105 (Ubuntu 22.04), which reads `.pkla` files instead.
pub const POLKIT_PKLA_PATH: &str = "/etc/polkit-1/localauthority/50-local.d/50-carplay.pkla";
/// Where polkit 0.105 keeps local authority files.
pub const POLKIT_LOCALAUTHORITY_DIR: &str = "/etc/polkit-1/localauthority";
/// Recreates iptables' lock file readable by everyone at boot (legacy iptables only).
pub const TMPFILES_PATH: &str = "/etc/tmpfiles.d/carplay.conf";
/// iptables' lock file (legacy backend).
pub const XTABLES_LOCK: &str = "/run/xtables.lock";

/// The polkit actions members of the `carplay` group are granted.
pub const POLKIT_ACTIONS: &[&str] = &[
    // `nmcli device set IFACE managed no|yes` (the access point's interface).
    "org.freedesktop.NetworkManager.network-control",
    // firewalld: put the access point's interface in the trusted zone and back.
    "org.fedoraproject.FirewallD1.config",
    "org.fedoraproject.FirewallD1.config.info",
    "org.fedoraproject.FirewallD1.info",
];

/// Directories searched for programs after `PATH` and the sbin directories (sudo and
/// pkexec reset `PATH`).
const BIN_DIRS: [&str; 3] = ["/usr/bin", "/bin", "/usr/local/bin"];

/// Finds an executable `name` in `PATH`, then in `/usr/sbin`, `/sbin` and `/usr/local/sbin`
/// (`carplay_net::program::locate`, as the receiver finds the programs it runs), then in
/// `/usr/bin`, `/bin` and `/usr/local/bin`.
pub fn find_program(name: &str) -> Option<PathBuf> {
    carplay_net::program::locate(name).or_else(|| {
        BIN_DIRS
            .iter()
            .map(|dir| Path::new(dir).join(name))
            .find(|candidate| is_executable(candidate))
    })
}

/// A host firewall that is switched on and that the receiver opens with the permissions
/// from setup (`carplay_net::firewall`), found without root: firewalld running, ufw
/// switched on in its configuration, or the iptables or ip6tables service active. `None`
/// when none of these is. Rules written in nftables itself are not one: the receiver
/// cannot open them at all (`check`'s `nftables` warning).
pub fn host_firewall() -> Option<&'static str> {
    if process_running("firewalld") {
        return Some("firewalld");
    }
    if std::fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|conf| ufw_enabled(&conf)) {
        return Some("ufw");
    }
    ["iptables", "ip6tables"]
        .into_iter()
        .find(|unit| unit_active(unit))
}

/// Whether systemd reports `unit` active.
pub fn unit_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether ufw's configuration switches it on (`ENABLED=yes`). The `ufw` service is active
/// whether or not it is, so the service says nothing.
fn ufw_enabled(conf: &str) -> bool {
    conf.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .any(|(key, value)| {
            key.trim() == "ENABLED" && value.trim().trim_matches('"').eq_ignore_ascii_case("yes")
        })
}

/// Whether a process whose `comm` is `name` runs (any user).
pub fn process_running(name: &str) -> bool {
    processes().any(|(comm, _)| comm == name)
}

/// `(comm, real uid)` of every process.
pub fn processes() -> impl Iterator<Item = (String, Option<u32>)> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .filter_map(|e| {
            let comm = std::fs::read_to_string(e.path().join("comm")).ok()?;
            let uid = std::fs::read_to_string(e.path().join("status"))
                .ok()
                .and_then(|status| {
                    status
                        .lines()
                        .find_map(|l| l.strip_prefix("Uid:"))
                        .and_then(|ids| ids.split_whitespace().next()?.parse().ok())
                });
            Some((comm.trim_end().to_owned(), uid))
        })
}

/// Where distributions put bluetoothd.
const BLUETOOTHD_PATHS: [&str; 4] = [
    "/usr/lib/bluetooth/bluetoothd",
    "/usr/libexec/bluetooth/bluetoothd",
    "/usr/sbin/bluetoothd",
    "/usr/lib/bluez/bluetooth/bluetoothd",
];

/// Whether BlueZ's daemon is installed.
pub fn bluetoothd_installed() -> bool {
    BLUETOOTHD_PATHS.iter().any(|p| is_executable(Path::new(p)))
        || find_program("bluetoothd").is_some()
}

/// Whether NetworkManager is installed.
pub fn networkmanager_installed() -> bool {
    find_program("NetworkManager").is_some() || find_program("nmcli").is_some()
}

/// Whether firewalld is installed.
pub fn firewalld_installed() -> bool {
    find_program("firewalld").is_some() || find_program("firewall-cmd").is_some()
}

/// Whether `iptables` is the legacy (not nf_tables) backend, which takes a lock file in
/// `/run`. `None` without iptables.
pub fn iptables_legacy() -> Option<bool> {
    let program = find_program("iptables")?;
    let output = Command::new(program).arg("--version").output().ok()?;
    is_legacy_iptables(&String::from_utf8_lossy(&output.stdout))
}

/// `iptables v1.8.7 (legacy)` and releases before 1.8 (no backend named) are legacy;
/// `iptables v1.8.13 (nf_tables)` is not.
fn is_legacy_iptables(version: &str) -> Option<bool> {
    let version = version.trim();
    if version.is_empty() {
        None
    } else {
        Some(version.contains("(legacy)") || !version.contains("(nf_tables)"))
    }
}

/// One rfkill switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rfkill {
    /// `/sys/class/rfkill/rfkillN`.
    pub path: PathBuf,
    /// `wlan` or `bluetooth`.
    pub kind: String,
    /// The device, e.g. `phy0` or `hci0`.
    pub name: String,
    pub soft: bool,
    pub hard: bool,
}

/// The Wi-Fi and Bluetooth rfkill switches.
pub fn rfkill_switches() -> Vec<Rfkill> {
    rfkill_switches_in(Path::new("/sys/class/rfkill"))
}

fn rfkill_switches_in(root: &Path) -> Vec<Rfkill> {
    let read = |dir: &Path, name: &str| {
        std::fs::read_to_string(dir.join(name))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    let mut switches: Vec<Rfkill> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter_map(|path| {
            let kind = read(&path, "type");
            if kind != "wlan" && kind != "bluetooth" {
                return None;
            }
            Some(Rfkill {
                name: read(&path, "name"),
                soft: read(&path, "soft") == "1",
                hard: read(&path, "hard") == "1",
                kind,
                path,
            })
        })
        .collect();
    switches.sort_by(|a, b| a.path.cmp(&b.path));
    switches
}

/// A package the receiver needs at run time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Package {
    /// wpa_supplicant (or hostapd) runs the access point.
    WpaSupplicant,
    /// bluetoothd.
    Bluez,
    /// btmgmt, for the car class of device.
    Btmgmt,
    /// iw, for the hardware checks and handing an interface back.
    Iw,
}

/// The Linux distribution family, from `/etc/os-release`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Distro {
    Debian,
    Fedora,
    Arch,
    Suse,
    Other,
}

/// The distribution family of this machine.
pub fn distro() -> Distro {
    std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .map_or(Distro::Other, |text| parse_os_release(&text))
}

fn parse_os_release(text: &str) -> Distro {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim_matches('"').to_ascii_lowercase())
            .unwrap_or_default()
    };
    let ids = format!("{} {}", field("ID"), field("ID_LIKE"));
    let has = |name: &str| ids.split_whitespace().any(|id| id == name);
    if has("debian") || has("ubuntu") || has("raspbian") {
        Distro::Debian
    } else if has("fedora") || has("rhel") || has("centos") {
        Distro::Fedora
    } else if has("arch") {
        Distro::Arch
    } else if has("suse") || has("opensuse") {
        Distro::Suse
    } else {
        Distro::Other
    }
}

/// The package that holds `package` on `distro`.
fn package_name(distro: Distro, package: Package) -> &'static str {
    match (distro, package) {
        (Distro::Debian, Package::WpaSupplicant) => "wpasupplicant",
        (_, Package::WpaSupplicant) => "wpa_supplicant",
        (Distro::Arch, Package::Btmgmt) => "bluez-utils",
        (_, Package::Bluez | Package::Btmgmt) => "bluez",
        (_, Package::Iw) => "iw",
    }
}

/// The command that installs `packages` on `distro`.
pub fn install_command(distro: Distro, packages: &[Package]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for &package in packages {
        let name = package_name(distro, package);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let names = names.join(" ");
    match distro {
        Distro::Debian => format!("sudo apt install {names}"),
        Distro::Fedora => format!("sudo dnf install {names}"),
        Distro::Arch => format!("sudo pacman -S --needed {names}"),
        Distro::Suse => format!("sudo zypper install {names}"),
        Distro::Other => format!("install these with your package manager: {names}"),
    }
}

/// The packages missing on this machine.
pub fn missing_packages() -> Vec<Package> {
    let mut missing = Vec::new();
    if find_program("hostapd").is_none() && find_program("wpa_supplicant").is_none() {
        missing.push(Package::WpaSupplicant);
    }
    if !bluetoothd_installed() {
        missing.push(Package::Bluez);
    }
    if find_program("btmgmt").is_none() {
        missing.push(Package::Btmgmt);
    }
    if find_program("iw").is_none() {
        missing.push(Package::Iw);
    }
    missing
}

/// The polkit rule granting [`POLKIT_ACTIONS`] to members of `group`.
pub fn polkit_rule(group: &str) -> String {
    let actions = POLKIT_ACTIONS
        .iter()
        .map(|a| format!("        \"{a}\""))
        .collect::<Vec<_>>()
        .join(",\n");
    format!(
        "// Installed by `carplay setup`: members of the {group} group may let the CarPlay\n\
         // receiver hand its Wi-Fi interface over from NetworkManager and open firewalld\n\
         // on it. Remove this file to take that back.\n\
         polkit.addRule(function(action, subject) {{\n    \
         var actions = [\n{actions}\n    ];\n    \
         if (actions.indexOf(action.id) >= 0 && subject.isInGroup(\"{group}\")) {{\n        \
         return polkit.Result.YES;\n    \
         }}\n\
         }});\n"
    )
}

/// The same grant as a `.pkla` file for polkit 0.105.
pub fn polkit_pkla(group: &str) -> String {
    format!(
        "# Installed by `carplay setup` (see {POLKIT_RULE_PATH}).\n\
         [carplay receiver]\n\
         Identity=unix-group:{group}\n\
         Action={}\n\
         ResultAny=yes\n\
         ResultInactive=yes\n\
         ResultActive=yes\n",
        POLKIT_ACTIONS.join(";")
    )
}

/// The tmpfiles.d entry that keeps iptables' lock file readable by everyone: legacy
/// iptables opens it read-only, so read access is all a normal user needs.
pub fn tmpfiles_entry() -> String {
    format!(
        "# Installed by `carplay setup`: legacy iptables run by the CarPlay receiver as a\n\
         # normal user (with CAP_NET_ADMIN) must be able to open its lock file.\n\
         f {XTABLES_LOCK} 0644 root root -\n\
         z {XTABLES_LOCK} 0644 root root -\n"
    )
}

/// Whether the polkit grant is installed (either form).
pub fn polkit_rule_installed() -> bool {
    Path::new(POLKIT_RULE_PATH).exists() || Path::new(POLKIT_PKLA_PATH).exists()
}

/// NetworkManager's answer for `permission` (`yes`, `no`, `auth`) for this process, if
/// NetworkManager runs.
pub fn networkmanager_permission(permission: &str) -> Option<String> {
    let output = Command::new(find_program("nmcli")?)
        .args(["-t", "-f", "PERMISSION,VALUE", "general", "permissions"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix(permission)?.strip_prefix(':'))
        .map(str::to_owned)
}

/// NetworkManager's state for `interface` (`10 (unmanaged)`, `100 (connected)`, ...),
/// if NetworkManager runs and knows it.
pub fn networkmanager_device_state(interface: &str) -> Option<String> {
    let output = Command::new(find_program("nmcli")?)
        .args(["-t", "-g", "GENERAL.STATE", "device", "show", interface])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {

    #[test]
    fn ufw_counts_only_when_its_configuration_switches_it_on() {
        assert!(ufw_enabled("# comment\nENABLED=yes\nLOGLEVEL=low\n"));
        assert!(ufw_enabled("ENABLED = \"YES\"\n"));
        // The laptop's: installed, service active, but switched off.
        assert!(!ufw_enabled("ENABLED=no\nLOGLEVEL=low\n"));
        assert!(!ufw_enabled("#ENABLED=yes\n"));
        assert!(!ufw_enabled(""));
    }

    use super::*;

    #[test]
    fn distributions() {
        assert_eq!(
            parse_os_release("ID=ubuntu\nID_LIKE=debian\n"),
            Distro::Debian
        );
        assert_eq!(
            parse_os_release("ID=raspbian\nID_LIKE=debian\n"),
            Distro::Debian
        );
        assert_eq!(parse_os_release("ID=fedora\n"), Distro::Fedora);
        assert_eq!(
            parse_os_release("NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n"),
            Distro::Arch
        );
        assert_eq!(
            parse_os_release("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n"),
            Distro::Suse
        );
        assert_eq!(parse_os_release("ID=gentoo\n"), Distro::Other);
    }

    #[test]
    fn install_commands() {
        let all = [
            Package::WpaSupplicant,
            Package::Bluez,
            Package::Btmgmt,
            Package::Iw,
        ];
        assert_eq!(
            install_command(Distro::Debian, &all),
            "sudo apt install wpasupplicant bluez iw"
        );
        assert_eq!(
            install_command(Distro::Fedora, &all),
            "sudo dnf install wpa_supplicant bluez iw"
        );
        assert_eq!(
            install_command(Distro::Arch, &all),
            "sudo pacman -S --needed wpa_supplicant bluez bluez-utils iw"
        );
        assert_eq!(
            install_command(Distro::Arch, &[Package::Btmgmt]),
            "sudo pacman -S --needed bluez-utils"
        );
    }

    #[test]
    fn iptables_backends() {
        assert_eq!(
            is_legacy_iptables("iptables v1.8.13 (nf_tables)\n"),
            Some(false)
        );
        assert_eq!(is_legacy_iptables("iptables v1.8.7 (legacy)\n"), Some(true));
        assert_eq!(is_legacy_iptables("iptables v1.6.1\n"), Some(true));
        assert_eq!(is_legacy_iptables(""), None);
    }

    #[test]
    fn polkit_files() {
        let rule = polkit_rule("carplay");
        assert!(rule.contains("subject.isInGroup(\"carplay\")"));
        assert!(rule.contains("\"org.freedesktop.NetworkManager.network-control\""));
        assert!(rule.ends_with("});\n"));
        let pkla = polkit_pkla("carplay");
        assert!(pkla.contains("Identity=unix-group:carplay\n"));
        assert!(pkla.contains(
            "Action=org.freedesktop.NetworkManager.network-control;org.fedoraproject.FirewallD1.config;"
        ));
    }

    #[test]
    fn reads_rfkill_switches() {
        let root = std::env::temp_dir().join(format!("carplay-rfkill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (idx, kind, name, soft, hard) in [
            (0, "bluetooth", "hci0", "1", "0"),
            (1, "wlan", "phy0", "0", "1"),
            (2, "wwan", "modem", "1", "0"),
        ] {
            let dir = root.join(format!("rfkill{idx}"));
            std::fs::create_dir_all(&dir).unwrap();
            for (file, value) in [
                ("type", kind),
                ("name", name),
                ("soft", soft),
                ("hard", hard),
            ] {
                std::fs::write(dir.join(file), format!("{value}\n")).unwrap();
            }
        }
        let switches = rfkill_switches_in(&root);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(switches.len(), 2);
        assert_eq!(
            (
                switches[0].kind.as_str(),
                switches[0].soft,
                switches[0].hard
            ),
            ("bluetooth", true, false)
        );
        assert_eq!(
            (
                switches[1].name.as_str(),
                switches[1].soft,
                switches[1].hard
            ),
            ("phy0", false, true)
        );
    }
}
