//! What stands between this machine and a working receiver, and what fixes it: the
//! problems list of the home screen ([`findings`]) and `carplay check` ([`run`]), from the
//! same data. Changes nothing.

use std::fmt;
use std::path::Path;

use crate::config::{self, Config, IdentitySource};
use crate::privilege::{self, GROUP, Privilege, ProgramFile};
use crate::system::{self, Package};

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The receiver cannot work (or cannot reach iPhones) until it is fixed.
    Error,
    /// Something works less well, or may fail.
    Warning,
}

/// What fixes a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    /// `carplay setup` fixes it (as root: the Fix button runs it through pkexec, or the
    /// user runs [`setup_command`] in a terminal).
    Setup,
    /// The user runs this command, for example to install a package.
    Command(String),
}

/// One problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Stable identifier, for example `needs-setup` or `rfkill-wifi`.
    pub id: &'static str,
    pub severity: Severity,
    /// One short sentence.
    pub title: String,
    /// What is wrong and why it matters.
    pub detail: String,
    /// `None` when only the user can fix it (a hardware switch, a busy port) and
    /// `detail` says how.
    pub fix: Option<Fix>,
}

impl Finding {
    fn error(id: &'static str, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            id,
            severity: Severity::Error,
            title: title.into(),
            detail: detail.into(),
            fix: None,
        }
    }

    fn warning(id: &'static str, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            ..Self::error(id, title, detail)
        }
    }

    fn fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.title, self.detail)
    }
}

/// Ids of the findings about privileges: without these fixed nothing on the network side
/// can start.
pub const PRIVILEGE_IDS: [&str; 4] = ["needs-setup", "nosuid", "group", "restart"];

/// Ids of the findings that keep the network from starting: the privilege ones, and
/// Wi-Fi switched off, no access point program, no usable interface (each only when the
/// network this computer is on cannot be used instead), NetworkManager not letting go of
/// the interface, `wifi.mode = "shared"` with a network that cannot be used. With a
/// window, the receiver waits on the home screen while one of these is shown.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const NETWORK_BLOCKERS: [&str; 9] = [
    PRIVILEGE_IDS[0],
    PRIVILEGE_IDS[1],
    PRIVILEGE_IDS[2],
    PRIVILEGE_IDS[3],
    "rfkill-wifi",
    "ap-program",
    "wifi",
    "networkmanager",
    SHARED_NETWORK_ID,
];

/// Id of the finding that the host's network cannot be used in shared mode (no name or
/// password, a network CarPlay refuses, no address).
pub const SHARED_NETWORK_ID: &str = "shared-network";

/// Id of the warning that the receiver uses the network this computer is on, because the
/// computer cannot run a network of the receiver's own (`wifi.mode = "auto"`).
pub const FALLBACK_ID: &str = "network-fallback";

/// Every problem found, most important first. Safe to call while the receiver runs (it
/// leaves out `carplay check`'s test of port 7000, which the running receiver holds).
/// Reads files and runs `nmcli` and `iptables --version`, so call it off the UI thread.
pub fn findings(config: &Config) -> Vec<Finding> {
    gather(config, false)
        .into_iter()
        .filter_map(|item| match item {
            Item::Problem(finding) => Some(finding),
            Item::Ok { .. } => None,
        })
        .collect()
}

/// The terminal command that applies the [`Fix::Setup`] fixes of `findings`.
pub fn setup_command(findings: &[Finding]) -> String {
    privilege::setup_command(needs_console(findings))
}

/// Whether `carplay setup` should also give console access (`--console`).
pub fn needs_console(findings: &[Finding]) -> bool {
    findings
        .iter()
        .any(|f| f.id == "console-access" && f.fix == Some(Fix::Setup))
}

/// One line of `carplay check`.
#[derive(Debug)]
enum Item {
    Ok { what: &'static str, detail: String },
    Problem(Finding),
}

/// Prints the report; returns `true` if nothing is an error.
pub fn run(config: &Config, config_path: Option<&Path>) -> bool {
    let mut items = vec![Item::Ok {
        what: "configuration",
        detail: config_path.map_or_else(
            || "none found; using defaults".to_owned(),
            |p| p.display().to_string(),
        ),
    }];
    items.extend(gather(config, true));
    let mut failed = false;
    let mut setup = Vec::new();
    for item in &items {
        match item {
            Item::Ok { what, detail } => println!("ok    {what:<14} {detail}"),
            Item::Problem(finding) => {
                let tag = match finding.severity {
                    Severity::Error => {
                        failed = true;
                        "FAIL"
                    }
                    Severity::Warning => "warn",
                };
                println!("{tag}  {}", finding.title);
                println!("      {}", finding.detail);
                match &finding.fix {
                    Some(Fix::Setup) => {
                        println!("      fix: carplay setup");
                        setup.push(finding.clone());
                    }
                    Some(Fix::Command(command)) => println!("      fix: {command}"),
                    None => {}
                }
            }
        }
    }
    println!();
    if !setup.is_empty() {
        println!(
            "`carplay setup` fixes what is marked so (once, as root): {}",
            setup_command(&setup)
        );
    }
    if failed {
        println!("Some checks failed; fix them and run `carplay check` again.");
    } else {
        let program = privilege::shell_word(&privilege::current_exe());
        if config::is_root() {
            println!(
                "Ready. Start the receiver with `{program}` (as root, or as a user after setup)."
            );
        } else {
            println!("Ready. Start the receiver with `{program}`.");
        }
    }
    !failed
}

#[derive(Debug, Default)]
struct Items(Vec<Item>);

impl Items {
    fn ok(&mut self, what: &'static str, detail: impl Into<String>) {
        self.0.push(Item::Ok {
            what,
            detail: detail.into(),
        });
    }

    fn problem(&mut self, finding: Finding) {
        self.0.push(Item::Problem(finding));
    }
}

/// Runs every check; `standalone` adds the ones that only make sense before the receiver
/// starts.
fn gather(config: &Config, standalone: bool) -> Vec<Item> {
    let mut items = Items::default();
    check_privileges(&mut items);
    check_identity(&mut items, config);
    check_state(&mut items, config);
    let (plan, shared, listen) = platform::check_network(&mut items, config);
    if shared {
        #[cfg(target_os = "linux")]
        let firewall = system::host_firewall();
        #[cfg(not(target_os = "linux"))]
        let firewall = None;
        relax_privileges_for_shared(&mut items, firewall);
    }
    platform::check_network_permissions(&mut items, plan.as_ref(), shared);
    platform::check_nftables(&mut items, listen.as_deref(), shared);
    if config.bluetooth.enabled {
        check_bluetooth(&mut items, config);
    }
    if standalone {
        check_port(&mut items, listen.as_deref());
    }
    check_display(&mut items, config);
    items.0
}

/// On the network this computer is on the receiver runs no access point and no DHCP
/// server, so it starts without the network permissions. With a host firewall switched on
/// that it opens with them (`firewall`, [`system::host_firewall`]), what it then cannot do
/// is a warning, not a blocker: let the iPhone through. With none, nothing it needs is
/// missing (only the Bluetooth car icon), so it is not a problem at all and the home screen
/// shows no banner; nftables rules of the host's own, which it cannot open either way, have
/// their own warning ([`nftables_finding`]).
fn relax_privileges_for_shared(items: &mut Items, firewall: Option<&str>) {
    let mut noted = false;
    items.0.retain_mut(|item| {
        let Item::Problem(finding) = item else {
            return true;
        };
        if !PRIVILEGE_IDS.contains(&finding.id) {
            return true;
        }
        match firewall {
            Some(firewall) => {
                finding.id = "permissions-shared";
                finding.severity = Severity::Warning;
                finding.detail = format!(
                    "{} On the network this computer is on the receiver starts without them, \
                     since it runs no access point or DHCP; but {firewall} is on, and without \
                     them the receiver cannot let the iPhone through it or set the Bluetooth \
                     car icon.",
                    finding.detail
                );
                true
            }
            None if noted => false,
            None => {
                noted = true;
                *item = Item::Ok {
                    what: "permissions",
                    detail: "not set up, and not needed on the network this computer is on: no \
                             access point or DHCP server runs, and no host firewall that the \
                             receiver opens (firewalld, ufw, the iptables service) is on (setup \
                             would add the Bluetooth car icon)"
                        .to_owned(),
                };
                true
            }
        }
    });
}

/// `carplay check`'s lines about the receiver's own access point: where it would run, its
/// regulatory country and channel with the reasons, the program, the radio. Problems are
/// errors; `instead` (why the network this computer is on cannot be used either) is added
/// to the first.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn own_ap_items(items: &mut Items, own_ap: &crate::network::OwnAp, instead: Option<&str>) {
    let first_problem = items.0.len();
    match &own_ap.plan {
        Ok(plan) => {
            items.ok(
                "Wi-Fi",
                format!("{} ({}, channel {})", plan.summary, plan.band, plan.channel),
            );
            if let Some(country) = &plan.country {
                items.ok("country", crate::network::country_text(country));
            }
            items.ok(
                "channel",
                format!("{} ({}): {}", plan.channel, plan.band, plan.channel_reason),
            );
        }
        Err(reason) => items.problem(Finding::error(
            "wifi",
            "No Wi-Fi interface can be used",
            reason.clone(),
        )),
    }
    match &own_ap.program {
        Ok(program) => items.ok("AP program", program.clone()),
        Err(backend) => items.problem(ap_program_finding(*backend)),
    }
    if let Some(off) = &own_ap.radio_off {
        items.problem(rfkill_finding("wlan", &off.radio, off.hard));
    }
    if let Some(instead) = instead
        && let Some(Item::Problem(finding)) = items.0[first_problem..]
            .iter_mut()
            .find(|item| matches!(item, Item::Problem(_)))
    {
        let stop = if finding.detail.ends_with('.') {
            ""
        } else {
            "."
        };
        finding.detail = format!("{}{stop} {instead}", finding.detail);
    }
}

/// The warning that the receiver uses the network this computer is on, and why, with the
/// fix of the first reason that has one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn fallback_finding(
    shared: &crate::shared::Shared,
    fallback: &[crate::network::Blocker],
) -> Finding {
    use crate::network::Blocker;
    let reasons: Vec<String> = fallback.iter().map(ToString::to_string).collect();
    let fix = fallback.iter().find_map(|blocker| match blocker {
        Blocker::Program(backend) => ap_program_finding(*backend).fix,
        Blocker::RadioOff(off) => rfkill_finding("wlan", &off.radio, off.hard).fix,
        Blocker::Interface(_) | Blocker::Failed(_) => None,
    });
    Finding {
        fix,
        ..Finding::warning(
            FALLBACK_ID,
            shared.fallback_title(),
            format!(
                "This computer cannot run a Wi-Fi network of the receiver's own: {}. {}",
                reasons.join("; "),
                shared.fallback_sentence()
            ),
        )
    }
}

/// `carplay check`'s lines for the network `choice` (from `network::choose`, with
/// `own_ap` as read): the receiver's own access point, the network this computer is on
/// with the warning why, or the problems leading with what the own network lacks. Returns
/// the access point's plan, and whether the receiver uses the network this computer is on
/// (`wifi.mode = "shared"` even when that fails: no access point is needed then).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn network_items(
    items: &mut Items,
    config: &Config,
    own_ap: &crate::network::OwnAp,
    choice: anyhow::Result<crate::network::Choice>,
) -> (Option<crate::network::Plan>, bool, Option<String>) {
    use crate::network::{Choice, NoNetwork};
    if config.wifi.mode == config::WifiMode::Shared {
        // No access point: no AP program or AP-capable radio needed.
        let listen = match choice {
            Ok(Choice::Shared { shared, .. }) => {
                items.ok("network", shared.summary());
                Some(shared.interface)
            }
            Ok(Choice::OwnAp(_)) => None,
            Err(err) => {
                items.problem(shared_finding(&err));
                None
            }
        };
        return (None, true, listen);
    }
    match choice {
        Ok(Choice::OwnAp(plan)) => {
            own_ap_items(items, own_ap, None);
            let listen = plan.interface.clone();
            (Some(plan), false, Some(listen))
        }
        Ok(Choice::Shared { shared, fallback }) => {
            // What works of the receiver's own network, then the network used instead.
            let mut own = Items::default();
            own_ap_items(&mut own, own_ap, None);
            items.0.extend(
                own.0
                    .into_iter()
                    .filter(|item| matches!(item, Item::Ok { .. })),
            );
            items.ok("network", shared.summary());
            items.problem(fallback_finding(&shared, &fallback));
            (None, true, Some(shared.interface))
        }
        Err(err) => {
            let instead = err.downcast_ref::<NoNetwork>().and_then(|no| {
                no.shared.as_ref().map(|shared| {
                    format!(
                        "The network this computer is on cannot be used instead: {}.",
                        crate::shared::plain_reason(shared)
                    )
                })
            });
            own_ap_items(items, own_ap, instead.as_deref());
            (None, false, None)
        }
    }
}

/// `wifi.mode = "shared"` with a network that cannot be used.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn shared_finding(err: &anyhow::Error) -> Finding {
    use carplay_iap2::shared_network::SharedNetworkError as E;
    let reason = err
        .downcast_ref::<crate::shared::Refused>()
        .map(|refused| &refused.reason);
    let title = match reason {
        Some(E::NoSsid | E::NoPassphrase(_)) => {
            "The shared network's name or password is not known"
        }
        Some(E::SsidNotText(_) | E::SsidLength(_) | E::Passphrase { .. }) => {
            "The shared network's name or password cannot be used"
        }
        Some(_) => "This network cannot be used for CarPlay",
        None => "The host's network cannot be used",
    };
    Finding::error(SHARED_NETWORK_ID, title, format!("{err:#}."))
}

/// Rules of the host's own in nftables that drop or reject the iPhone's traffic, by a
/// chain's policy or by a rule. The receiver opens only firewalld (while it runs) or else
/// iptables (`carplay_net::firewall`), and an accept there does not override a drop in
/// another table or chain, so it cannot open them, with or without setup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum NftablesDrop {
    /// This input chain drops what the receiver admits in firewalld or iptables, named as
    /// `carplay_net::firewall::nftables_blocks_inbound` names it (`table inet filter,
    /// chain input`).
    Chain(String),
    /// The nftables service is on, but its rules could not be listed, for this reason.
    Unread(String),
}

/// The warning for `drop`, where the iPhone reaches the receiver on `interface`: through
/// the receiver's own network, or (`shared`) the network this computer is on. `firewalld`:
/// firewalld runs, so the receiver opens it and leaves iptables alone.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn nftables_finding(
    drop: &NftablesDrop,
    interface: Option<&str>,
    shared: bool,
    firewalld: bool,
) -> Finding {
    let on = interface.map_or_else(|| "its interface".to_owned(), str::to_owned);
    let allow = if shared {
        format!("TCP port 7000 and then the iPhone's traffic on {on}")
    } else {
        format!("inbound traffic on {on} (DHCP, mDNS and the CarPlay ports)")
    };
    let cannot = if firewalld {
        "The receiver cannot change these rules, with or without setup: with firewalld \
         running it opens only firewalld, and an accept in firewalld does not override a drop \
         in another table or chain, iptables' INPUT chain included."
    } else {
        "The receiver cannot change these rules, with or without setup: it opens only \
         iptables' INPUT chain, and an accept there does not override a drop in another \
         table or chain."
    };
    match drop {
        NftablesDrop::Chain(chain) => Finding::warning(
            "nftables",
            "This computer's nftables rules will drop the iPhone",
            format!(
                "The rules in {chain} drop or reject inbound traffic on {on}. {cannot} For \
                 CarPlay, accept {allow} in those rules yourself."
            ),
        ),
        NftablesDrop::Unread(reason) => Finding::warning(
            "nftables",
            "This computer's nftables rules may drop the iPhone",
            format!(
                "The nftables service is on, but its rules could not be read ({reason}). If \
                 they drop or reject inbound traffic on {on}, they drop the iPhone. {cannot} \
                 If so, accept {allow} in those rules yourself."
            ),
        ),
    }
}

fn check_privileges(items: &mut Items) {
    match privilege::current() {
        Privilege::Root => items.ok("privileges", "running as root"),
        Privilege::Capabilities => items.ok(
            "privileges",
            format!(
                "running as {} with {}",
                privilege::user_name().unwrap_or_default(),
                privilege::needed_text()
            ),
        ),
        Privilege::NotInGroup { user } => {
            items.problem(group_finding(&user, &privilege::current_exe()));
        }
        Privilege::Missing => items.problem(missing_finding(
            privilege::program_file(),
            &privilege::current_exe(),
        )),
    }
}

/// The program at `program` has the capabilities, but `user` may not keep them.
fn group_finding(user: &str, program: &Path) -> Finding {
    Finding::error(
        "group",
        format!("{user} may not use the network permissions"),
        format!(
            "{} has the network capabilities, but they are kept only for members of the \
             {GROUP} group, and {user} is not one.",
            program.display()
        ),
    )
    .fix(Fix::Setup)
}

/// This process runs without the network capabilities; `file` is what its program file,
/// at `program`, gives.
fn missing_finding(file: ProgramFile, program: &Path) -> Finding {
    let shown = program.display();
    match file {
        ProgramFile::NoCapabilities => Finding::error(
            "needs-setup",
            "Network permissions are not set up",
            format!(
                "The access point, DHCP and the Bluetooth car icon need CAP_NET_ADMIN, \
                 CAP_NET_RAW and CAP_NET_BIND_SERVICE. Run `sudo {} setup` once: it gives them \
                 to this program file, {shown}. A new build, or a copy of the file, has none \
                 until setup runs on it.",
                privilege::shell_word(program)
            ),
        )
        .fix(Fix::Setup),
        ProgramFile::Capable => Finding::error(
            "restart",
            "Restart the receiver to use the network permissions",
            format!(
                "Setup is done: {shown} has them, but this process started without them. If it \
                 still has none when started again, something keeps the kernel from applying \
                 file capabilities to it: no_new_privs, a debugger, or a container's capability \
                 bounding set."
            ),
        ),
        ProgramFile::Nosuid => Finding::error(
            "nosuid",
            "The network permissions cannot work where this program is",
            format!(
                "{shown} is on a file system mounted nosuid, where the kernel ignores file \
                 capabilities. {}",
                privilege::MOVE_HINT
            ),
        ),
    }
}

fn check_identity(items: &mut Items, config: &Config) {
    let (identity, source) = match config.load_identity() {
        Ok(loaded) => loaded,
        Err(err) => {
            items.problem(Finding::error(
                "identity",
                "The MFi identity cannot be used",
                format!("{err:#}"),
            ));
            return;
        }
    };
    let common_name = identity.common_name().to_owned();
    let signer = carplay_mfi::SoftwareCoprocessor::new(identity);
    let signed = carplay_mfi::Coprocessor::sign_digest(&signer, &[0x5a; 32]);
    let development = source == IdentitySource::Embedded
        && carplay_mfi::embedded::SOURCE == carplay_mfi::embedded::EmbeddedSource::Development;
    let detail = format!(
        "{source} (CN {common_name}; key matches; signing {})",
        if signed.is_ok() { "works" } else { "FAILED" }
    );
    if signed.is_err() {
        items.problem(Finding::error(
            "identity",
            "The MFi identity cannot sign",
            detail,
        ));
    } else if development {
        items.problem(Finding::warning(
            "identity-development",
            "Development MFi identity",
            format!(
                "{detail}. iPhones refuse it; use a build with a real identity (for \
                 development, identity_dir loads one from a directory)."
            ),
        ));
    } else {
        items.ok("MFi identity", detail);
    }
    if let IdentitySource::Dir(dir) = &source {
        check_private(items, &dir.join(carplay_mfi::PRIVATE_KEY_FILE_NAME));
    }
}

#[cfg(unix)]
fn check_private(items: &mut Items, key: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Ok(meta) = std::fs::metadata(key)
        && meta.permissions().mode() & 0o077 != 0
    {
        items.problem(
            Finding::warning(
                "key-file-mode",
                "The MFi private key is readable by other users",
                key.display().to_string(),
            )
            .fix(Fix::Command(format!(
                "chmod 600 {}",
                privilege::shell_word(key)
            ))),
        );
    }
}

#[cfg(not(unix))]
fn check_private(_items: &mut Items, _key: &Path) {}

/// Reads the state without opening it: `State::open` would take the group's access to
/// root's state directory away again (`carplay setup` gives it) and can write the file.
fn check_state(items: &mut Items, config: &Config) {
    let dir = config.state_dir();
    match crate::state::paired_count(&dir) {
        Ok(Some(count)) => items.ok(
            "state",
            format!(
                "{} ({count} paired iPhone(s))",
                dir.join(crate::state::STATE_FILE_NAME).display()
            ),
        ),
        Ok(None) => items.ok("state", format!("{} (created on first run)", dir.display())),
        Err(err) => items.problem(Finding::error(
            "state",
            "The pairing state cannot be read",
            format!("{err:#}"),
        )),
    }
}

fn check_bluetooth(items: &mut Items, config: &Config) {
    let adapters: Vec<String> = std::fs::read_dir("/sys/class/bluetooth")
        .map(|dir| {
            let mut names: Vec<String> = dir
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("hci") && !n.contains(':'))
                .collect();
            names.sort();
            names
        })
        .unwrap_or_default();
    let wanted = config.bluetooth.adapter.clone();
    match (&wanted, adapters.is_empty()) {
        (_, true) => items.problem(Finding::warning(
            "bluetooth-adapter",
            "No Bluetooth adapter",
            "iPhones that have not joined the receiver's Wi-Fi before cannot connect.",
        )),
        (Some(name), false) if !adapters.contains(name) => items.problem(Finding::error(
            "bluetooth-adapter",
            format!("Bluetooth adapter {name} not found"),
            format!(
                "Found: {}. Set bluetooth.adapter to one of them.",
                adapters.join(", ")
            ),
        )),
        _ => items.ok("Bluetooth", adapters.join(", ")),
    }
    let adapter = wanted.or_else(|| adapters.first().cloned());
    if let Some(adapter) = &adapter {
        check_radio_rfkill(items, "bluetooth", adapter);
    }
    let distro = system::distro();
    if system::process_running("bluetoothd") {
        items.ok("bluetoothd", "running");
    } else if system::bluetoothd_installed() {
        items.problem(
            Finding::warning(
                "bluetoothd",
                "The Bluetooth service is not running",
                "New iPhones pair over Bluetooth; setup starts and enables bluetooth.service.",
            )
            .fix(Fix::Setup),
        );
    } else {
        items.problem(
            Finding::warning(
                "bluetoothd",
                "BlueZ is not installed",
                "New iPhones pair over Bluetooth, through BlueZ's bluetoothd.",
            )
            .fix(Fix::Command(system::install_command(
                distro,
                &[Package::Bluez],
            ))),
        );
    }
    match system::find_program("btmgmt") {
        Some(path) => items.ok("btmgmt", path.display().to_string()),
        None => items.problem(
            Finding::warning(
                "btmgmt",
                "btmgmt is not installed",
                "It shows the receiver as a car in the iPhone's Bluetooth list (the Class of \
                 Device).",
            )
            .fix(Fix::Command(system::install_command(
                distro,
                &[Package::Btmgmt],
            ))),
        ),
    }
}

/// rfkill for the radio `device` (`phy0`, `hci0`) of `kind` (`wlan`, `bluetooth`); with an
/// empty `device`, any radio of that kind.
fn check_radio_rfkill(items: &mut Items, kind: &str, device: &str) {
    let blocked = system::rfkill_switches()
        .into_iter()
        .filter(|s| s.kind == kind && (device.is_empty() || s.name == device))
        .find(|s| s.soft || s.hard);
    if let Some(switch) = blocked {
        items.problem(rfkill_finding(kind, &switch.name, switch.hard));
    }
}

/// Radio `name` of `kind` (`wlan`, `bluetooth`) is switched off, in hardware if `hard`.
fn rfkill_finding(kind: &str, name: &str, hard: bool) -> Finding {
    let (id, what, severity) = if kind == "wlan" {
        ("rfkill-wifi", "Wi-Fi", Severity::Error)
    } else {
        ("rfkill-bluetooth", "Bluetooth", Severity::Warning)
    };
    let finding = if hard {
        Finding::error(
            id,
            format!("{what} is switched off"),
            format!(
                "{name} is blocked in hardware: turn it on with the wireless switch or key, or \
                 in the firmware settings."
            ),
        )
    } else {
        Finding::error(
            id,
            format!("{what} is turned off"),
            format!("{name} is blocked in software (rfkill, airplane mode); setup unblocks it."),
        )
        .fix(Fix::Setup)
    };
    Finding {
        severity,
        ..finding
    }
}

/// No program to run the access point for `backend` (hostapd, or wpa_supplicant).
fn ap_program_finding(backend: config::WifiBackend) -> Finding {
    let install = Fix::Command(system::install_command(
        system::distro(),
        &[Package::WpaSupplicant],
    ));
    let (missing, fix) = match backend {
        config::WifiBackend::Auto => (
            "hostapd or wpa_supplicant runs the access point; neither is installed.",
            Some(install),
        ),
        config::WifiBackend::Hostapd => (
            "wifi.backend is \"hostapd\"; install it, or set wifi.backend = \"auto\".",
            None,
        ),
        config::WifiBackend::WpaSupplicant => (
            "wifi.backend is \"wpa_supplicant\", which is not installed.",
            Some(install),
        ),
    };
    Finding {
        fix,
        ..Finding::error("ap-program", "No access point program", missing)
    }
}

/// The receiver listens on port 7000 of its network's interface only, so a receiver on
/// another interface leaves it free. An interface the receiver creates when it starts (or
/// none known) is not there yet; loopback stands in for it, which still finds a listener
/// on every interface.
fn check_port(items: &mut Items, interface: Option<&str>) {
    let device = interface
        .filter(|name| Path::new("/sys/class/net").join(name).exists())
        .unwrap_or("lo");
    let result = match carplay_airplay::check_port(7000, Some(device)) {
        // Binding to an interface needs Linux 5.7 (or CAP_NET_RAW before): every interface.
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported
            ) =>
        {
            carplay_airplay::check_port(7000, None)
        }
        other => other,
    };
    let on = interface.map_or_else(String::new, |name| format!(" on {name}"));
    match result {
        Ok(()) => items.ok("port 7000", format!("free{on}")),
        Err(err) => items.problem(Finding::error(
            "port-7000",
            "Port 7000 is in use",
            format!("The receiver cannot use it{on} ({err}); is another AirPlay receiver running?"),
        )),
    }
}

fn check_display(items: &mut Items, config: &Config) {
    platform::check_audio_as_root(items);
    if !config.display.enabled {
        items.ok("display", "disabled (headless)");
        return;
    }
    let session = ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .find_map(|var| std::env::var(var).ok().map(|v| format!("{var}={v}")));
    match (session, std::env::var("SDL_VIDEODRIVER").ok()) {
        (_, Some(driver)) => {
            items.ok("display", format!("SDL_VIDEODRIVER={driver}"));
            if driver == "kmsdrm" {
                platform::check_console_access(items);
            }
        }
        (Some(session), None) => items.ok("display", session),
        // No desktop: SDL draws on the console (KMS/DRM) by itself and the window fills the
        // screen; what can stop it is access to the GPU and input devices.
        (None, None) => {
            items.ok("display", "console (KMS/DRM), no desktop session");
            platform::check_console_access(items);
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::Path;

    use carplay_net::ap::udev;
    use nix::unistd::{AccessFlags, access};

    use super::{Finding, Fix, Items, NftablesDrop};
    use crate::config::Config;
    use crate::network::{self, Plan};
    use crate::privilege::{self, GROUP, GroupMembership, Privilege};
    use crate::setup::CONSOLE_GROUPS;
    use crate::system;

    /// Which network the iPhone would use, decided as the receiver decides
    /// (`network::choose`), with what this computer has for the receiver's own. Returns
    /// the access point's plan, whether the receiver uses the network this computer is on,
    /// and the interface it would listen on.
    pub(super) fn check_network(
        items: &mut Items,
        config: &Config,
    ) -> (Option<Plan>, bool, Option<String>) {
        let own_ap = network::own_ap(config, None, None);
        let choice = network::choose(config, &own_ap);
        super::network_items(items, config, &own_ap, choice)
    }

    pub(super) fn check_network_permissions(items: &mut Items, plan: Option<&Plan>, shared: bool) {
        if crate::config::is_root() {
            return;
        }
        let user = privilege::user_name().unwrap_or_default();
        let in_group = privilege::group_membership(&user) == GroupMembership::Member;
        if let Some(plan) = plan
            && system::process_running("NetworkManager")
        {
            check_networkmanager(items, plan, &user);
        }
        if system::process_running("firewalld") && !(in_group && system::polkit_rule_installed()) {
            items.problem(
                Finding::error(
                    "firewalld",
                    "firewalld will not let phones in",
                    if shared {
                        format!(
                            "On the shared network the receiver opens its AirPlay port and \
                             admits the connected iPhone through firewalld while it runs. As \
                             {user} that needs the polkit rule setup installs for the {GROUP} \
                             group."
                        )
                    } else {
                        format!(
                            "Phones need DHCP, mDNS and the CarPlay ports on the access point; \
                             the receiver puts its interface in firewalld's trusted zone while \
                             it runs. As {user} that needs the polkit rule setup installs for \
                             the {GROUP} group."
                        )
                    },
                )
                .fix(Fix::Setup),
            );
        }
        if system::iptables_legacy() == Some(true) {
            let lock = Path::new(system::XTABLES_LOCK);
            let usable = if lock.exists() {
                access(lock, AccessFlags::R_OK).is_ok()
            } else {
                false
            };
            if !usable {
                items.problem(
                    Finding::warning(
                        "xtables-lock",
                        "iptables cannot be used as a normal user",
                        format!(
                            "Legacy iptables needs {} readable, to let phones through the \
                             firewall.",
                            system::XTABLES_LOCK
                        ),
                    )
                    .fix(Fix::Setup),
                );
            }
        }
    }

    /// The warning that the host's own nftables rules drop the iPhone, on either network
    /// (`shared`: the one this computer is on), arriving on `interface`.
    pub(super) fn check_nftables(items: &mut Items, interface: Option<&str>, shared: bool) {
        let firewalld = system::process_running("firewalld");
        if let Some(drop) = nftables_drop(interface.unwrap_or_default(), firewalld) {
            items.problem(super::nftables_finding(&drop, interface, shared, firewalld));
        }
    }

    /// Whether the host's own nftables rules drop what the receiver admits on `interface`,
    /// by the test the receiver makes when it opens the firewall
    /// (`carplay_net::firewall::nftables_blocks_inbound`), which leaves out firewalld's own
    /// table while firewalld runs (the receiver opens it). `nft` lists the rules only with
    /// `CAP_NET_ADMIN` (as root, or after setup); without it, the nftables service being on
    /// stands for them.
    fn nftables_drop(interface: &str, firewalld: bool) -> Option<NftablesDrop> {
        match privilege::current() {
            Privilege::Root | Privilege::Capabilities => {
                carplay_net::firewall::nftables_blocks_inbound(interface, firewalld)
                    .map(NftablesDrop::Chain)
            }
            Privilege::Missing | Privilege::NotInGroup { .. } => {
                let installed = system::find_program("nft").is_some();
                (installed && system::unit_active("nftables")).then(|| {
                    NftablesDrop::Unread(
                        "nft lists them only with CAP_NET_ADMIN, which this process does not \
                         have"
                            .to_owned(),
                    )
                })
            }
        }
    }

    fn check_networkmanager(items: &mut Items, plan: &Plan, user: &str) {
        match &plan.parent {
            None => {
                let managed = system::networkmanager_device_state(&plan.interface)
                    .is_some_and(|s| !s.starts_with("10 ") && !s.contains("unmanaged"));
                if !managed {
                    return;
                }
                let permission = system::networkmanager_permission(
                    "org.freedesktop.NetworkManager.network-control",
                )
                .unwrap_or_else(|| "unknown".to_owned());
                if permission != "yes" {
                    items.problem(
                        Finding::error(
                            "networkmanager",
                            format!("NetworkManager will not hand over {}", plan.interface),
                            format!(
                                "The access point takes over {}, which NetworkManager manages; \
                                 as {user} that needs its network-control permission (now: \
                                 {permission}). Setup grants it to the {GROUP} group.",
                                plan.interface
                            ),
                        )
                        .fix(Fix::Setup),
                    );
                }
            }
            Some(_) => {
                if !udev::persistent_rule_covers(
                    Path::new(udev::PERSISTENT_RULE_PATH),
                    &plan.interface,
                ) {
                    items.problem(
                        Finding::warning(
                            "networkmanager-udev",
                            format!("NetworkManager may take over {}", plan.interface),
                            format!(
                                "Without root the receiver cannot write its runtime udev rule \
                                 that keeps NetworkManager off its virtual interface; setup \
                                 installs a permanent one ({}).",
                                udev::PERSISTENT_RULE_PATH
                            ),
                        )
                        .fix(Fix::Setup),
                    );
                }
            }
        }
    }

    /// The GPU and input devices a console (kmsdrm) session needs.
    pub(super) fn check_console_access(items: &mut Items) {
        if crate::config::is_root() {
            return;
        }
        let first = |dir: &str, prefix: &str| -> Vec<std::path::PathBuf> {
            let mut found: Vec<_> = std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
                .map(|e| e.path())
                .collect();
            found.sort();
            found
        };
        let cards = first("/dev/dri", "card");
        let inputs = first("/dev/input", "event");
        let gpu = cards
            .iter()
            .any(|c| access(c.as_path(), AccessFlags::R_OK | AccessFlags::W_OK).is_ok());
        let input = inputs
            .iter()
            .any(|i| access(i.as_path(), AccessFlags::R_OK).is_ok());
        if (gpu || cards.is_empty()) && (input || inputs.is_empty()) {
            return;
        }
        let user = privilege::user_name().unwrap_or_default();
        let missing: Vec<&str> = [(!gpu, "the GPU (/dev/dri)"), (!input, "input devices")]
            .into_iter()
            .filter_map(|(missing, what)| missing.then_some(what))
            .collect();
        let configured = user_in_console_groups(&user);
        let finding = Finding::warning(
            "console-access",
            "No access to the screen and touch on the console",
            format!(
                "Drawing without a desktop session needs {} ({} groups).",
                missing.join(" and "),
                CONSOLE_GROUPS.join(", ")
            ),
        );
        items.problem(if configured {
            Finding {
                detail: format!(
                    "{} {user} was added to them; log out and back in.",
                    finding.detail
                ),
                ..finding
            }
        } else {
            finding.fix(Fix::Setup)
        });
    }

    fn user_in_console_groups(user: &str) -> bool {
        let Ok(Some(entry)) = nix::unistd::User::from_name(user) else {
            return false;
        };
        let Ok(name) = std::ffi::CString::new(user) else {
            return false;
        };
        let Ok(groups) = nix::unistd::getgrouplist(&name, entry.gid) else {
            return false;
        };
        ["video", "input"].into_iter().all(|g| {
            matches!(nix::unistd::Group::from_name(g), Ok(Some(group)) if groups.contains(&group.gid))
        })
    }

    /// As root, the user's PipeWire or PulseAudio is out of reach.
    pub(super) fn check_audio_as_root(items: &mut Items) {
        if !crate::config::is_root() {
            return;
        }
        let user_audio = system::processes().any(|(comm, uid)| {
            matches!(comm.as_str(), "pipewire" | "pulseaudio") && uid.is_some_and(|u| u != 0)
        });
        if user_audio {
            items.problem(Finding::warning(
                "audio-root",
                "Running as root",
                "Sound goes to root's audio, not to the desktop's PipeWire or PulseAudio \
                 session. Run the receiver as your user (after `carplay setup`).",
            ));
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::{Finding, Items};
    use crate::network::Plan;

    pub(super) fn check_network_permissions(
        _items: &mut Items,
        _plan: Option<&Plan>,
        _shared: bool,
    ) {
    }

    pub(super) fn check_nftables(_items: &mut Items, _interface: Option<&str>, _shared: bool) {}

    pub(super) fn check_network(
        items: &mut Items,
        _config: &crate::config::Config,
    ) -> (Option<Plan>, bool, Option<String>) {
        items.problem(Finding::error(
            "wifi",
            "The receiver runs on Linux only",
            "It drives the Wi-Fi hardware and BlueZ directly.",
        ));
        (None, false, None)
    }

    pub(super) fn check_console_access(_items: &mut Items) {}

    pub(super) fn check_audio_as_root(_items: &mut Items) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_setup_on_the_shared_network_only_an_active_firewall_is_a_problem() {
        let missing = || {
            let mut items = Items::default();
            items.problem(Finding::error(
                "needs-setup",
                "Network permissions are not set up",
                "Setup installs them.",
            ));
            items.problem(Finding::error(
                "group",
                "Not in the group",
                "Setup adds you.",
            ));
            items
        };
        // No host firewall: nothing the receiver needs is missing, so no banner.
        let mut items = missing();
        relax_privileges_for_shared(&mut items, None);
        assert_eq!(items.0.len(), 1, "one line, not one per finding");
        assert!(
            matches!(&items.0[0], Item::Ok { what: "permissions", detail } if detail.contains("no host firewall that the receiver opens"))
        );
        // ufw on: a warning that names it.
        let mut items = missing();
        relax_privileges_for_shared(&mut items, Some("ufw"));
        assert_eq!(items.0.len(), 2);
        for item in &items.0 {
            let Item::Problem(finding) = item else {
                panic!("still a problem")
            };
            assert_eq!(finding.id, "permissions-shared");
            assert_eq!(finding.severity, Severity::Warning);
            assert!(finding.detail.contains("ufw is on"), "{}", finding.detail);
        }
    }

    #[test]
    fn nftables_rules_are_a_warning_that_setup_does_not_fix() {
        let chain = NftablesDrop::Chain("table inet filter, chain input".into());
        let unread = NftablesDrop::Unread("Operation not permitted".into());
        for drop in [&chain, &unread] {
            for shared in [false, true] {
                for firewalld in [false, true] {
                    let finding = nftables_finding(drop, Some("wlan0"), shared, firewalld);
                    assert_eq!(
                        (finding.id, finding.severity, &finding.fix),
                        ("nftables", Severity::Warning, &None)
                    );
                    assert!(!NETWORK_BLOCKERS.contains(&finding.id));
                    assert!(
                        finding
                            .detail
                            .contains("cannot change these rules, with or without setup"),
                        "{}",
                        finding.detail
                    );
                    // What the receiver opens: firewalld while it runs, else iptables.
                    let opens = if firewalld {
                        "with firewalld running it opens only firewalld, and an accept in \
                         firewalld does not override a drop in another table or chain, \
                         iptables' INPUT chain included."
                    } else {
                        "it opens only iptables' INPUT chain, and an accept there does not \
                         override a drop in another table or chain."
                    };
                    assert!(finding.detail.contains(opens), "{}", finding.detail);
                    // A chain is reported for its policy or for a rule that drops or rejects.
                    assert!(
                        finding
                            .detail
                            .contains("drop or reject inbound traffic on wlan0"),
                        "{}",
                        finding.detail
                    );
                    assert!(!finding.detail.contains("by default"), "{}", finding.detail);
                    let allow = if shared {
                        "accept TCP port 7000 and then the iPhone's traffic on wlan0"
                    } else {
                        "accept inbound traffic on wlan0 (DHCP, mDNS and the CarPlay ports)"
                    };
                    assert!(finding.detail.contains(allow), "{}", finding.detail);
                }
            }
        }
        let seen = nftables_finding(&chain, None, false, false);
        assert_eq!(
            seen.title,
            "This computer's nftables rules will drop the iPhone"
        );
        assert!(
            seen.detail.starts_with(
                "The rules in table inet filter, chain input drop or reject inbound traffic \
                 on its interface."
            ),
            "{}",
            seen.detail
        );
        let guessed = nftables_finding(&unread, None, true, true);
        assert_eq!(
            guessed.title,
            "This computer's nftables rules may drop the iPhone"
        );
        assert!(
            guessed
                .detail
                .contains("could not be read (Operation not permitted)"),
            "{}",
            guessed.detail
        );
    }

    #[test]
    fn the_privilege_findings_speak_of_this_program_file() {
        let program = Path::new("/home/me/carplay/carplay");
        let setup = missing_finding(ProgramFile::NoCapabilities, program);
        assert_eq!(
            (setup.id, setup.severity, &setup.fix),
            ("needs-setup", Severity::Error, &Some(Fix::Setup))
        );
        assert!(
            setup
                .detail
                .contains("Run `sudo /home/me/carplay/carplay setup` once")
                && setup
                    .detail
                    .contains("to this program file, /home/me/carplay/carplay.")
                && setup.detail.contains("A new build"),
            "{}",
            setup.detail
        );
        let spaced = missing_finding(ProgramFile::NoCapabilities, Path::new("/home/me/my car"));
        assert!(
            spaced.detail.contains("`sudo '/home/me/my car' setup`"),
            "{}",
            spaced.detail
        );

        // Setup ran while this process ran: start again (the window does by itself).
        let restart = missing_finding(ProgramFile::Capable, program);
        assert_eq!((restart.id, &restart.fix), ("restart", &None));
        assert!(
            restart.detail.contains("/home/me/carplay/carplay has them"),
            "{}",
            restart.detail
        );

        // Setup cannot fix this one: the file has to move.
        let nosuid = missing_finding(ProgramFile::Nosuid, program);
        assert_eq!((nosuid.id, &nosuid.fix), ("nosuid", &None));
        assert!(
            nosuid
                .detail
                .starts_with("/home/me/carplay/carplay is on a file system mounted nosuid")
                && nosuid.detail.contains("~/.local/bin"),
            "{}",
            nosuid.detail
        );

        let group = group_finding("me", program);
        assert_eq!((group.id, &group.fix), ("group", &Some(Fix::Setup)));
        assert!(
            group.detail.starts_with(
                "/home/me/carplay/carplay has the network capabilities, but they are kept only \
                 for members of the carplay group, and me is not one."
            ),
            "{}",
            group.detail
        );

        // Each one keeps the network from starting, and none names a copy elsewhere.
        for finding in [&setup, &restart, &nosuid, &group] {
            assert!(PRIVILEGE_IDS.contains(&finding.id), "{}", finding.id);
            assert!(NETWORK_BLOCKERS.contains(&finding.id), "{}", finding.id);
            assert!(!finding.detail.contains("/usr/local"), "{}", finding.detail);
        }
    }

    #[test]
    fn console_flag_follows_the_finding() {
        let console = Finding::warning("console-access", "t", "d").fix(Fix::Setup);
        let other = Finding::error("needs-setup", "t", "d").fix(Fix::Setup);
        assert!(!needs_console(std::slice::from_ref(&other)));
        assert!(needs_console(&[other.clone(), console.clone()]));
        assert!(setup_command(&[other, console]).ends_with(" setup --console"));
    }

    mod network {
        use std::net::{IpAddr, Ipv4Addr};

        use carplay_iap2::shared_network::{HostNetwork, NetworkSecurity};
        use carplay_net::ap::Band;
        use carplay_net::radio::{Country, CountrySource};

        use super::super::*;
        use crate::config::WifiBackend;
        use crate::network::{OwnAp, Plan, decide};
        use crate::shared::Shared;

        /// A computer with a Wi-Fi interface but no program to run the access point.
        fn no_program() -> OwnAp {
            OwnAp {
                plan: Ok(Plan {
                    interface: "wlan0".into(),
                    parent: None,
                    band: Band::FiveGhz,
                    channel: 36,
                    channel_reason: "36 is open for an access point under DE".into(),
                    country: Some(Country {
                        code: "DE".into(),
                        source: CountrySource::TimeZone("Europe/Berlin".into()),
                    }),
                    summary: "using wlan0 for CarPlay's network".into(),
                }),
                program: Err(WifiBackend::Auto),
                radio_off: None,
                failed: None,
            }
        }

        /// The network this computer is on; no Bluetooth, so the iPhone cannot be asked.
        fn host(host: &HostNetwork) -> anyhow::Result<Shared> {
            Shared::choose(
                &no_bluetooth(),
                "wlan0",
                true,
                host,
                Some(Band::FiveGhz),
                [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 219))],
                &[],
            )
        }

        fn no_bluetooth() -> Config {
            toml::from_str("[bluetooth]\nenabled = false").unwrap()
        }

        fn home() -> HostNetwork {
            HostNetwork {
                ssid: Some(b"Home".to_vec()),
                channel: Some(149),
                security: Some(NetworkSecurity::WpaPersonal),
                passphrase: Some("correct horse".into()),
            }
        }

        fn problems(items: Items) -> Vec<Finding> {
            items
                .0
                .into_iter()
                .filter_map(|item| match item {
                    Item::Problem(finding) => Some(finding),
                    Item::Ok { .. } => None,
                })
                .collect()
        }

        #[test]
        fn the_fallback_does_not_block_and_says_why() {
            let config = Config::default();
            let own_ap = no_program();
            let choice = decide(config.wifi.mode, &own_ap, || host(&home()));
            let mut items = Items::default();
            let (plan, shared, _) = network_items(&mut items, &config, &own_ap, choice);
            assert!(plan.is_none() && shared);
            assert!(
                items
                    .0
                    .iter()
                    .any(|item| matches!(item, Item::Ok { what: "Wi-Fi", .. })),
                "what works is still listed"
            );
            let problems = problems(items);
            assert!(
                problems.iter().all(|f| !NETWORK_BLOCKERS.contains(&f.id)),
                "{problems:?}"
            );
            let [fallback] = problems.as_slice() else {
                panic!("{problems:?}");
            };
            assert_eq!(
                (fallback.id, fallback.severity),
                (FALLBACK_ID, Severity::Warning)
            );
            assert_eq!(
                fallback.title,
                "CarPlay uses this computer's network, \"Home\""
            );
            assert!(
                fallback
                    .detail
                    .contains("neither hostapd nor wpa_supplicant is installed"),
                "{}",
                fallback.detail
            );
            assert!(
                matches!(&fallback.fix, Some(Fix::Command(command)) if command.contains("wpa")),
                "{:?}",
                fallback.fix
            );
        }

        #[test]
        fn without_a_fallback_the_own_network_problem_leads() {
            let config = Config::default();
            let own_ap = no_program();
            // On Ethernet, with nothing set: no Wi-Fi network to hand the iPhone.
            let choice = decide(config.wifi.mode, &own_ap, || host(&HostNetwork::default()));
            let mut items = Items::default();
            let (plan, shared, _) = network_items(&mut items, &config, &own_ap, choice);
            assert!(plan.is_none() && !shared);
            let problems = problems(items);
            let [first] = problems.as_slice() else {
                panic!("{problems:?}");
            };
            assert_eq!((first.id, first.severity), ("ap-program", Severity::Error));
            assert!(NETWORK_BLOCKERS.contains(&first.id));
            assert!(
                first
                    .detail
                    .starts_with("hostapd or wpa_supplicant runs the access point")
                    && first.detail.ends_with(
                        "The network this computer is on cannot be used instead: this \
                         computer is connected by cable, not to a Wi-Fi network the iPhone \
                         can join."
                    ),
                "{}",
                first.detail
            );
            assert!(!first.detail.contains("wifi.shared"), "{}", first.detail);
        }

        #[test]
        fn a_working_own_network_is_listed_as_before() {
            let config = Config::default();
            let own_ap = OwnAp {
                program: Ok("hostapd (/usr/sbin/hostapd)".into()),
                ..no_program()
            };
            let choice = decide(config.wifi.mode, &own_ap, || {
                panic!("the network this computer is on is not needed")
            });
            let mut items = Items::default();
            let (plan, shared, _) = network_items(&mut items, &config, &own_ap, choice);
            assert_eq!(plan.map(|p| p.interface), Some("wlan0".to_owned()));
            assert!(!shared);
            let lines: Vec<(&str, &str)> = items
                .0
                .iter()
                .filter_map(|item| match item {
                    Item::Ok { what, detail } => Some((*what, detail.as_str())),
                    Item::Problem(_) => None,
                })
                .collect();
            assert_eq!(
                lines,
                [
                    (
                        "Wi-Fi",
                        "using wlan0 for CarPlay's network (5 GHz, channel 36)"
                    ),
                    ("country", "DE (the time zone, Europe/Berlin)"),
                    (
                        "channel",
                        "36 (5 GHz): 36 is open for an access point under DE"
                    ),
                    ("AP program", "hostapd (/usr/sbin/hostapd)"),
                ]
            );
            assert_eq!(problems(items), []);
        }
    }

    #[cfg(unix)]
    #[test]
    fn checking_the_state_changes_nothing() {
        use std::os::unix::fs::PermissionsExt as _;

        use crate::state::{STATE_FILE_NAME, State};

        let dir = std::env::temp_dir().join(format!(
            "carplay-check-state-{}",
            crate::state::random_uuid()
        ));
        drop(State::open(&dir).unwrap());
        // As `carplay setup` leaves root's state for the `carplay` group, written by a
        // version from before name codes.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
        let path = dir.join(STATE_FILE_NAME);
        let text = std::fs::read_to_string(&path).unwrap();
        let old: Vec<&str> = text
            .lines()
            .filter(|line| !line.starts_with("name_code"))
            .collect();
        assert!(old.len() < text.lines().count(), "{text}");
        let old = old.join("\n") + "\n";
        std::fs::write(&path, &old).unwrap();
        let config = Config {
            state_dir: Some(dir.clone()),
            ..Config::default()
        };

        let mut items = Items::default();
        check_state(&mut items, &config);
        assert!(
            matches!(&items.0[..], [Item::Ok { what: "state", detail }] if detail.ends_with("(0 paired iPhone(s))")),
            "{:?}",
            items.0
        );
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o750, "{mode:o}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);

        // A state that is not valid is a problem, as before.
        std::fs::write(&path, "pairing_id = 1\n").unwrap();
        let mut items = Items::default();
        check_state(&mut items, &config);
        assert!(
            matches!(&items.0[..], [Item::Problem(f)] if f.id == "state"),
            "{:?}",
            items.0
        );
        std::fs::remove_dir_all(&dir).unwrap();
        let mut items = Items::default();
        check_state(&mut items, &config);
        assert!(
            matches!(&items.0[..], [Item::Ok { detail, .. }] if detail.ends_with("(created on first run)")),
            "{:?}",
            items.0
        );
        assert!(!dir.exists(), "not created by a check");
    }

    #[test]
    fn findings_carry_their_fix() {
        let finding = Finding::warning("btmgmt", "t", "d").fix(Fix::Command("x".into()));
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(finding.fix, Some(Fix::Command("x".into())));
        assert_eq!(finding.to_string(), "t: d");
    }
}
