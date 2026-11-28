//! The running SoftAP: start sequence, supervision of the AP program (hostapd or
//! wpa_supplicant), and cleanup.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;

use super::ctrl::{CtrlSocket, is_terminating, parse_event, parse_status};
use super::hostapd_conf::{Layout, Width};
use super::phy::BandInfo;
use super::preflight::Daemon;
use super::rundir::{RunDir, stop_process};
use super::{ApConfig, ApEvent, hostapd_conf, nm, preflight, wpa_supplicant_conf};
use crate::iface::{self, Ipv4Cidr};
use crate::netlink::Netlink;
use crate::nl80211::Nl80211;
use crate::wifi::{InterfaceKind, virtual_interface_address};
use crate::{Error, MacAddr, Result, sysctl};

/// Lines of the AP program's output kept for error messages.
const LOG_TAIL_LINES: usize = 30;
/// How long the output of an AP program that has exited is read to its end, so a failed
/// start is judged and reported with its last lines.
const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// Output of hostapd and wpa_supplicant (2.10) naming a cause of a failed start that a
/// narrower channel leaves as it is: the primary channel refused (regulatory rules or the
/// hardware), the band (`hw_mode`) missing, the driver not set up on the interface (another
/// program holding it, for example), the control socket in use, a passphrase of the wrong
/// length.
const NOT_THE_WIDTH: &[&str] = &[
    // "Frequency 5180 (primary) not allowed for AP mode, flags: 0x...", then "Primary
    // frequency not allowed"; "Primary frequency not present".
    "(primary) not allowed for AP mode",
    "Primary frequency not",
    "Hardware does not support configured mode",
    // hostapd: "nl80211 driver initialization failed."
    "driver initialization failed",
    // wpa_supplicant.
    "Failed to initialize driver interface",
    "ctrl_iface exists and seems to be in use",
    // hostapd: "invalid WPA passphrase length"; wpa_supplicant: "Invalid passphrase length".
    "passphrase length",
];
/// What wpa_supplicant (2.10) prints when it could not start the AP. It stays up as a Wi-Fi
/// client and tries the same network with the same config again only on its next network
/// pick, which fails the same way, so a wide start ends there rather than at the timeout.
const AP_START_FAILED: &[&str] = &[
    "Failed to start AP functionality",
    "Failed to initialize AP interface",
];
/// How long the AP program gets to exit after SIGTERM before SIGKILL.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for the kernel's IPv6 link-local address (DAD takes about 1 s).
const LINK_LOCAL_TIMEOUT: Duration = Duration::from_secs(4);
const EEXIST: i32 = 17;
const EADDRNOTAVAIL: i32 = 99;

/// A running SoftAP.
///
/// Created by [`AccessPoint::start`]. [`AccessPoint::shutdown`] stops the AP program and
/// undoes every change `start` made; dropping the value does the same on a best-effort basis
/// without waiting.
#[derive(Debug)]
pub struct AccessPoint {
    interface: String,
    bssid: MacAddr,
    events: broadcast::Sender<ApEvent>,
    stop: Option<oneshot::Sender<()>>,
    supervisor: Option<JoinHandle<()>>,
    monitor: Option<JoinHandle<()>>,
    cleanup: Option<Cleanup>,
}

impl AccessPoint {
    /// Brings up the access point.
    ///
    /// In order: preflight checks; a private runtime directory; with
    /// [`ApConfig::parent`] the virtual interface is created; NetworkManager releases the
    /// interface if it manages it; IPv6 is enabled on the interface; the interface is set
    /// up and given `address/prefix_len`; the AP program is started and must report the AP
    /// enabled within the start timeout; the interface gets an IPv6 link-local address. If
    /// any step fails, the steps already done are undone before the error is returned.
    ///
    /// The program starts at the widest channel the hardware and the regulatory domain allow.
    /// If that is wider than 20 MHz and the program exits or the timeout passes (or
    /// wpa_supplicant, which stays up, reports that it could not start the AP), for a
    /// reason a narrower channel may change (a driver refusing the HT40 side, the VHT80
    /// centre or a capability flag), it is stopped, the runtime directory and the interface
    /// are put back, and it is started once more on the same channel at 20 MHz with no
    /// HT40, VHT or capability options, with the same timeout.
    pub async fn start(config: ApConfig) -> Result<Self> {
        let pre = preflight::run(&config).await?;
        let interface = config.interface.clone();
        let daemon = pre.daemon;
        let mut cleanup = Cleanup::new(interface.clone(), pre.ifindex.unwrap_or(0));

        let base = config.runtime_dir.clone();
        let name = interface.clone();
        let run_dir = tokio::task::spawn_blocking(move || RunDir::acquire(base.as_deref(), &name))
            .await
            .map_err(|e| Error::io("acquiring runtime directory", std::io::Error::other(e)))??;
        cleanup.run_dir = Some(run_dir.clone());

        if let Some(parent) = &config.parent {
            cleanup.udev_rule = nm::UnmanagedRule::install(&interface)?;
            cleanup.ifindex = create_virtual_interface(&interface, parent, &run_dir)?;
            cleanup.created = true;
            nm::release_new(&interface).await?;
        } else if nm::release(&interface).await? {
            // Recorded before waiting, so a timeout still hands the interface back.
            cleanup.nm_restore = true;
            nm::wait_released(&interface).await?;
        }
        cleanup.enable_ipv6()?;
        cleanup.bring_up()?;
        cleanup.add_ipv4(Ipv4Cidr {
            address: config.address,
            prefix_len: config.prefix_len,
        })?;

        let hardware = pre.phy.as_ref().and_then(|p| p.band(config.band));
        let wide = hostapd_conf::layout(&config, hardware);
        let mut runs = ProgramRuns {
            config: &config,
            daemon,
            program: &pre.daemon_path,
            hardware,
            run_dir: &run_dir,
            cleanup: &mut cleanup,
        };
        let (Running { child, status }, layout) =
            match start_program(&mut runs, wide, daemon, &interface).await {
                Ok(started) => started,
                Err(Failed::Setup(e)) => return Err(e),
                Err(Failed::Program { error, output }) => {
                    return Err(annotate(daemon, &error, &output, &pre.hints));
                }
            };

        let monitor_socket = CtrlSocket::connect(
            &run_dir.ctrl_socket(&interface),
            run_dir.client_socket("events"),
        )
        .map_err(|e| {
            Error::io(
                format!("connecting to {}'s control socket", daemon.name()),
                e,
            )
        })?;
        monitor_socket
            .attach()
            .await
            .map_err(|e| Error::io(format!("attaching to {} events", daemon.name()), e))?;

        let mac = iface::mac_address(&interface)?;
        let bssid = status
            .get("bssid[0]")
            .or_else(|| status.get("bssid"))
            .and_then(|b| crate::mac::parse(b))
            .unwrap_or(mac);
        cleanup.ensure_link_local(mac).await?;

        let (events, _) = broadcast::channel(64);
        let monitor = tokio::spawn(monitor_events(
            monitor_socket,
            events.clone(),
            interface.clone(),
            daemon,
        ));
        let (stop, stop_rx) = oneshot::channel();
        let supervisor = tokio::spawn(supervise(
            child,
            stop_rx,
            events.clone(),
            interface.clone(),
            daemon,
        ));
        tracing::info!(
            %interface,
            program = daemon.name(),
            bssid = %crate::mac::format(&bssid),
            channel = config.channel,
            width_mhz = layout.width_mhz(),
            freq = status.get("freq").map_or("?", String::as_str),
            address = %format!("{}/{}", config.address, config.prefix_len),
            "access point enabled"
        );
        Ok(Self {
            interface,
            bssid,
            events,
            stop: Some(stop),
            supervisor: Some(supervisor),
            monitor: Some(monitor),
            cleanup: Some(cleanup),
        })
    }

    /// The interface the AP runs on.
    pub fn interface(&self) -> &str {
        &self.interface
    }

    /// The AP's BSSID (normally the interface's MAC address).
    pub fn bssid(&self) -> MacAddr {
        self.bssid
    }

    /// Subscribes to station and AP program events from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<ApEvent> {
        self.events.subscribe()
    }

    /// Whether the AP program is still running.
    pub fn is_running(&self) -> bool {
        self.supervisor.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Stops the AP program (SIGTERM, then SIGKILL after 5 s), then deletes the virtual
    /// interface if it created one, or else removes the addresses and sysctl changes made
    /// by [`AccessPoint::start`], restores the link state and hands the interface back to
    /// NetworkManager if it was managed; then deletes the runtime directory. Every step is
    /// attempted; the error lists the ones that failed.
    pub async fn shutdown(mut self) -> Result<()> {
        // Detach from events first: the AP program reports AP-DISABLED while it stops,
        // which is expected here and not worth an event.
        if let Some(monitor) = self.monitor.take() {
            monitor.abort();
            let _ = monitor.await;
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.await;
        }
        let Some(mut cleanup) = self.cleanup.take() else {
            return Ok(());
        };
        // The AP program has exited; nothing left to signal.
        cleanup.daemon = None;
        let failures = tokio::task::spawn_blocking(move || cleanup.run())
            .await
            .unwrap_or_else(|e| vec![format!("cleanup task failed: {e}")]);
        tracing::info!(interface = %self.interface, "access point stopped");
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Error::Command {
                command: format!("cleanup of `{}`", self.interface),
                detail: failures.join("; "),
            })
        }
    }
}

impl Drop for AccessPoint {
    fn drop(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            monitor.abort();
        }
        // Dropping `stop` tells the supervisor to stop the AP program; `cleanup` (if still
        // here) then signals it itself and undoes the interface changes synchronously.
        self.stop.take();
        if let Some(mut cleanup) = self.cleanup.take() {
            tracing::warn!(interface = %self.interface, "access point dropped without shutdown(); cleaning up");
            cleanup.run();
        }
    }
}

/// Undo log for everything `start` changed. Runs on drop, so an early return from `start`
/// rolls back automatically.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent entry in the undo log"
)]
struct Cleanup {
    interface: String,
    ifindex: u32,
    /// The AP program's PID and name.
    daemon: Option<(u32, &'static str)>,
    /// The AP program ran; if it died without restoring the interface type, cleanup does.
    daemon_started: bool,
    /// The interface is a virtual one created by `start`; deleting it undoes the rest.
    created: bool,
    /// Keeps NetworkManager off the virtual interface.
    udev_rule: Option<nm::UnmanagedRule>,
    nm_restore: bool,
    /// Original sysctl values, in the order they were changed.
    sysctls: Vec<(PathBuf, String)>,
    set_down: bool,
    added_v4: Option<Ipv4Cidr>,
    added_v6: Option<Ipv6Addr>,
    /// Link-local addresses present before we enabled IPv6 address generation. Set only if
    /// we changed it; any other link-local address is ours to remove.
    link_local_before: Option<Vec<Ipv6Addr>>,
    run_dir: Option<RunDir>,
}

impl Cleanup {
    fn new(interface: String, ifindex: u32) -> Self {
        Self {
            interface,
            ifindex,
            daemon: None,
            daemon_started: false,
            created: false,
            udev_rule: None,
            nm_restore: false,
            sysctls: Vec::new(),
            set_down: false,
            added_v4: None,
            added_v6: None,
            link_local_before: None,
            run_dir: None,
        }
    }

    /// Enables IPv6 on the interface and kernel link-local generation (`addr_gen_mode` 0)
    /// if it is off, as NetworkManager leaves it (mode 1) on interfaces it has managed.
    fn enable_ipv6(&mut self) -> Result<()> {
        let disable = sysctl::ipv6_conf(&self.interface, "disable_ipv6");
        let Ok(value) = sysctl::read(&disable) else {
            tracing::warn!(interface = %self.interface, "no IPv6 sysctls; is IPv6 disabled in the kernel?");
            return Ok(());
        };
        let before = iface::ipv6_link_local_addresses(&self.interface)?;
        if value != "0" {
            self.write_sysctl(disable, value, "0")?;
        }
        let gen_mode = sysctl::ipv6_conf(&self.interface, "addr_gen_mode");
        if let Ok(mode) = sysctl::read(&gen_mode)
            && mode == "1"
        {
            self.write_sysctl(gen_mode, mode, "0")?;
        }
        if !self.sysctls.is_empty() {
            self.link_local_before = Some(before);
        }
        Ok(())
    }

    fn write_sysctl(&mut self, path: PathBuf, old: String, new: &str) -> Result<()> {
        sysctl::write(&path, new)
            .map_err(|e| Error::io(format!("writing {new} to {}", path.display()), e))?;
        tracing::debug!(path = %path.display(), %old, %new, "changed sysctl");
        self.sysctls.push((path, old));
        Ok(())
    }

    fn bring_up(&mut self) -> Result<()> {
        if iface::is_up(&self.interface)? {
            return Ok(());
        }
        netlink()?
            .set_link_up(self.ifindex, true)
            .map_err(|e| match e.raw_os_error() {
                Some(132) => Error::RfkillBlocked {
                    interface: self.interface.clone(),
                    hard: false,
                },
                _ => Error::io(format!("bringing `{}` up", self.interface), e),
            })?;
        self.set_down = true;
        Ok(())
    }

    fn add_ipv4(&mut self, cidr: Ipv4Cidr) -> Result<()> {
        if let Some(existing) = iface::ipv4_addresses(&self.interface)?
            .into_iter()
            .find(|c| c.address == cidr.address)
        {
            if existing.prefix_len == cidr.prefix_len {
                tracing::info!(interface = %self.interface, %cidr, "address already assigned; leaving it in place");
            } else {
                tracing::warn!(interface = %self.interface, %existing, wanted = %cidr, "address already assigned with a different prefix; leaving it");
            }
            return Ok(());
        }
        match netlink()?.add_address(
            self.ifindex,
            IpAddr::V4(cidr.address),
            cidr.prefix_len,
            false,
        ) {
            Ok(()) => {
                self.added_v4 = Some(cidr);
                Ok(())
            }
            Err(e) if e.raw_os_error() == Some(EEXIST) => Ok(()),
            Err(e) => Err(Error::io(
                format!("adding {cidr} to `{}`", self.interface),
                e,
            )),
        }
    }

    /// Waits for a usable (post-DAD) link-local address; if the kernel does not create one,
    /// adds the EUI-64 address without DAD.
    async fn ensure_link_local(&mut self, mac: MacAddr) -> Result<()> {
        let deadline = Instant::now() + LINK_LOCAL_TIMEOUT;
        loop {
            if iface::has_usable_link_local(&self.interface) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let address = iface::eui64_link_local(&mac);
        tracing::info!(interface = %self.interface, %address, "kernel did not configure an IPv6 link-local address; adding one");
        match netlink()?.add_address(self.ifindex, IpAddr::V6(address), 64, true) {
            Ok(()) => {
                self.added_v6 = Some(address);
                Ok(())
            }
            Err(e) if e.raw_os_error() == Some(EEXIST) => Ok(()),
            Err(e) => Err(Error::io(
                format!(
                    "adding IPv6 link-local {address} to `{}` (needed for CarPlay over IPv6)",
                    self.interface
                ),
                e,
            )),
        }
    }

    /// Switches the interface back to station (managed) mode if it is still in AP mode,
    /// which happens when the AP program is killed instead of stopping cleanly. The type is
    /// read over nl80211, so `iw` (optional, see preflight) is needed only to change it.
    fn restore_station_mode(&self, nl: Option<&mut Netlink>) -> std::result::Result<(), String> {
        let kind = Nl80211::open()
            .and_then(|mut nl80211| nl80211.interface(self.ifindex))
            .map_err(|e| format!("reading the type of `{}`: {e}", self.interface))?
            .kind;
        if kind != InterfaceKind::AccessPoint {
            return Ok(());
        }
        // The bare name when `iw` is nowhere, which then fails to run as not found.
        let iw_path = crate::program::locate("iw").unwrap_or_else(|| PathBuf::from("iw"));
        let iw = |args: &[&str]| std::process::Command::new(&iw_path).args(args).output();
        tracing::info!(interface = %self.interface, "interface still in AP mode; switching it back to managed");
        let set_managed = || {
            iw(&["dev", &self.interface, "set", "type", "managed"])
                .is_ok_and(|o| o.status.success())
        };
        if set_managed() {
            return Ok(());
        }
        // Most drivers change the interface type only while the link is down.
        let nl = nl.ok_or_else(|| "no netlink socket to reset the interface type".to_owned())?;
        let was_up = iface::is_up(&self.interface).unwrap_or(true);
        nl.set_link_up(self.ifindex, false)
            .map_err(|e| format!("setting `{}` down to change its type: {e}", self.interface))?;
        let changed = set_managed();
        if was_up {
            nl.set_link_up(self.ifindex, true)
                .map_err(|e| format!("setting `{}` up again: {e}", self.interface))?;
        }
        if changed {
            Ok(())
        } else {
            Err(format!(
                "`iw dev {} set type managed` failed",
                self.interface
            ))
        }
    }

    /// Puts the interface back as the AP program found it, after a start that failed and
    /// before the next: an interface taken over is in station mode again (a program killed
    /// at the deadline leaves it in AP mode), and the link is up, as `start` set it.
    /// Returns the failures.
    fn reset_interface(&mut self) -> Vec<String> {
        let mut failures = Vec::new();
        let mut nl = Netlink::open()
            .map_err(|e| failures.push(format!("opening netlink: {e}")))
            .ok();
        if !self.created
            && let Err(e) = self.restore_station_mode(nl.as_mut())
        {
            failures.push(e);
        }
        match iface::is_up(&self.interface) {
            Ok(true) => {}
            Ok(false) => {
                if let Some(nl) = nl.as_mut()
                    && let Err(e) = nl.set_link_up(self.ifindex, true)
                {
                    failures.push(format!("bringing `{}` up: {e}", self.interface));
                }
            }
            Err(e) => failures.push(e.to_string()),
        }
        failures
    }

    /// Undoes everything recorded, continuing past failures. Returns the failures.
    fn run(&mut self) -> Vec<String> {
        let mut failures = Vec::new();
        if let Some((pid, name)) = self.daemon.take()
            && let Ok(pid) = i32::try_from(pid)
        {
            stop_process(pid, name, Duration::from_secs(2));
        }
        if std::mem::take(&mut self.created) {
            self.delete_created(&mut failures);
        } else {
            self.restore(&mut failures);
        }
        // After the interface is gone, so NetworkManager does not pick it up in between.
        if let Some(rule) = self.udev_rule.take()
            && let Err(e) = rule.remove()
        {
            failures.push(e);
        }
        if let Some(dir) = self.run_dir.take()
            && let Err(e) = dir.remove()
        {
            failures.push(format!("removing {}: {e}", dir.path().display()));
        }
        for failure in &failures {
            tracing::warn!(interface = %self.interface, "cleanup: {failure}");
        }
        failures
    }

    /// Deletes the virtual interface, which takes its addresses, sysctls and link state
    /// with it.
    fn delete_created(&mut self, failures: &mut Vec<String>) {
        self.daemon_started = false;
        self.sysctls.clear();
        self.link_local_before = None;
        self.added_v4 = None;
        self.added_v6 = None;
        self.set_down = false;
        match Nl80211::open().and_then(|mut nl| nl.del_interface(self.ifindex)) {
            Ok(()) => tracing::info!(interface = %self.interface, "deleted the virtual interface"),
            Err(e) => failures.push(format!(
                "deleting virtual interface `{}`: {e}",
                self.interface
            )),
        }
    }

    /// Undoes the changes to an interface that was taken over.
    fn restore(&mut self, failures: &mut Vec<String>) {
        let mut nl = match Netlink::open() {
            Ok(nl) => Some(nl),
            Err(e) => {
                failures.push(format!("opening netlink: {e}"));
                None
            }
        };
        if std::mem::take(&mut self.daemon_started)
            && let Err(e) = self.restore_station_mode(nl.as_mut())
        {
            failures.push(e);
        }
        let mut del = |addr: IpAddr, prefix: u8, failures: &mut Vec<String>| {
            if let Some(nl) = nl.as_mut() {
                match nl.del_address(self.ifindex, addr, prefix) {
                    Ok(()) => {
                        tracing::debug!(interface = %self.interface, %addr, "removed address");
                    }
                    Err(e) if e.raw_os_error() == Some(EADDRNOTAVAIL) => {}
                    Err(e) => failures.push(format!("removing {addr}/{prefix}: {e}")),
                }
            }
        };
        if let Some(v6) = self.added_v6.take() {
            del(IpAddr::V6(v6), 64, failures);
        }
        if let Some(before) = self.link_local_before.take() {
            for addr in iface::ipv6_link_local_addresses(&self.interface).unwrap_or_default() {
                if !before.contains(&addr) {
                    del(IpAddr::V6(addr), 64, failures);
                }
            }
        }
        if let Some(v4) = self.added_v4.take() {
            del(IpAddr::V4(v4.address), v4.prefix_len, failures);
        }
        for (path, value) in self.sysctls.drain(..).rev() {
            if let Err(e) = sysctl::write(&path, &value) {
                failures.push(format!("restoring {}: {e}", path.display()));
            }
        }
        if std::mem::take(&mut self.set_down)
            && let Some(nl) = nl.as_mut()
            && let Err(e) = nl.set_link_up(self.ifindex, false)
        {
            failures.push(format!("setting `{}` down: {e}", self.interface));
        }
        if std::mem::take(&mut self.nm_restore)
            && let Err(e) = nm::restore_blocking(&self.interface)
        {
            failures.push(e);
        }
    }
}

/// Creates the virtual AP interface `name` on the radio of `parent` and returns its index.
/// Its address is chosen by [`virtual_interface_address`] from the radio's addresses, so
/// it does not clash with the parent or other interfaces on the radio.
fn create_virtual_interface(name: &str, parent: &str, run_dir: &RunDir) -> Result<u32> {
    if iface::exists(name) {
        return Err(Error::InterfaceBusy(format!(
            "an interface named `{name}` already exists; choose another name for the access \
             point's virtual interface, or delete it (`sudo iw dev {name} del`)"
        )));
    }
    let mut nl = Nl80211::open().map_err(|e| Error::io("opening nl80211", e))?;
    let parent_info = nl
        .interface(iface::index(parent)?)
        .map_err(|e| Error::io(format!("reading Wi-Fi details of `{parent}`"), e))?;
    let phy = iface::phy_name(parent)?;
    let sys = Path::new("/sys/class/ieee80211").join(&phy);
    let read_macs = |file: &str| -> Vec<MacAddr> {
        std::fs::read_to_string(sys.join(file))
            .unwrap_or_default()
            .lines()
            .filter_map(crate::mac::parse)
            .collect()
    };
    let permanent = read_macs("macaddress")
        .first()
        .copied()
        .or(parent_info.mac)
        .ok_or_else(|| Error::InvalidConfig(format!("{phy} has no MAC address")))?;
    let in_use = nl
        .addresses_in_use(parent_info.wiphy)
        .map_err(|e| Error::io(format!("listing the interfaces on {phy}"), e))?;
    let mac = virtual_interface_address(permanent, &read_macs("addresses"), &in_use);
    // Recorded first, so a crash right after creating it still gets it deleted.
    run_dir.write_created_interface(name)?;
    let index = nl
        .new_interface(
            parent_info.wiphy,
            name,
            InterfaceKind::AccessPoint,
            Some(mac),
        )
        .map_err(|e| Error::io(format!("creating virtual interface `{name}` on {phy}"), e))?;
    tracing::info!(
        interface = name,
        %parent,
        %phy,
        mac = %crate::mac::format(&mac),
        "created a virtual interface for the access point"
    );
    Ok(index)
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.run();
    }
}

fn netlink() -> Result<Netlink> {
    Netlink::open().map_err(|e| Error::io("opening a netlink socket", e))
}

/// The last lines the AP program printed, for error messages.
#[derive(Debug, Clone)]
struct LogTail {
    lines: Arc<Mutex<VecDeque<String>>>,
    daemon: Daemon,
}

impl LogTail {
    fn new(daemon: Daemon) -> Self {
        Self {
            lines: Arc::default(),
            daemon,
        }
    }

    fn push(&self, line: String) {
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() == LOG_TAIL_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    fn lines(&self) -> Vec<String> {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().cloned().collect()
    }

    /// Whether a line kept contains one of `texts`.
    fn contains_any(&self, texts: &[&str]) -> bool {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines
            .iter()
            .any(|line| texts.iter().any(|text| line.contains(text)))
    }
}

/// `error` with the program's last lines and the preflight's hints, as the error of `start`.
fn annotate(daemon: Daemon, error: &Error, output: &[String], hints: &[String]) -> Error {
    let mut message = error.to_string();
    message.push_str(&output_tail(daemon, output));
    for hint in hints {
        message.push_str("\nhint: ");
        message.push_str(hint);
    }
    Error::ApProgram(message)
}

/// The program's last lines on lines of their own after a heading, or nothing.
fn output_tail(daemon: Daemon, output: &[String]) -> String {
    let mut text = String::new();
    if !output.is_empty() {
        let _ = write!(text, "\n{} output (last lines):", daemon.name());
        for line in output {
            text.push_str("\n  ");
            text.push_str(line);
        }
    }
    text
}

/// A start of the AP program that did not enable the access point.
#[derive(Debug)]
enum Failed {
    /// Before the program ran (its config, starting it); returned as it is.
    Setup(Error),
    /// The program ran and did not enable the AP: it exited, or the start timeout passed.
    Program {
        error: Error,
        /// Its last lines.
        output: Vec<String>,
    },
}

impl From<Error> for Failed {
    fn from(error: Error) -> Self {
        Self::Setup(error)
    }
}

/// Whether a start that failed at `wide` is tried once more on the same channel at 20 MHz
/// with no HT40, VHT or capability options, of which a driver may refuse one: when `wide`
/// is wider than 20 MHz, the program ran and exited or did not enable the AP in time, and
/// its output names no cause a narrower channel leaves as it is ([`NOT_THE_WIDTH`]). A
/// missing program, a busy interface and a bad passphrase found before it ran are setup
/// failures, not tried again either.
fn retry_at_20mhz(failed: &Failed, wide: Layout) -> bool {
    let Failed::Program { error, output } = failed else {
        return false;
    };
    wide.width_mhz() > 20
        && matches!(error, Error::ApProgram(_) | Error::Timeout(_))
        && !output
            .iter()
            .any(|line| NOT_THE_WIDTH.iter().any(|cause| line.contains(cause)))
}

/// Starts of the AP program, for [`start_program`].
trait Attempts {
    /// What a start that enabled the AP hands on.
    type Started;

    /// Writes the program's config for `width`, starts it and waits for it to enable the
    /// AP. A program that does not is stopped before this returns. With `end_early`, the
    /// wait also ends when wpa_supplicant reports it could not start the AP
    /// ([`AP_START_FAILED`]); otherwise it lasts until the start timeout.
    async fn run(&mut self, width: Width, end_early: bool) -> Result<Self::Started, Failed>;

    /// Puts back what a failed start left, before the next one.
    fn reset(&mut self);
}

/// Starts the AP program at the widest channel, `wide`, and when that fails in a way a
/// narrower channel may fix ([`retry_at_20mhz`]), once more at 20 MHz. Returns what started
/// and the layout it runs at, or the last failure. Only a start wider than 20 MHz ends
/// early, so the last one waits the full timeout as before.
async fn start_program<A: Attempts>(
    attempts: &mut A,
    wide: Layout,
    daemon: Daemon,
    interface: &str,
) -> Result<(A::Started, Layout), Failed> {
    let failed = match attempts.run(Width::Widest, wide.width_mhz() > 20).await {
        Ok(started) => return Ok((started, wide)),
        Err(failed) => failed,
    };
    if !retry_at_20mhz(&failed, wide) {
        return Err(failed);
    }
    if let Failed::Program { error, output } = &failed {
        tracing::warn!(
            %interface,
            program = daemon.name(),
            "{} did not start the access point at {} MHz ({error}); trying once more at \
             20 MHz without the HT40 and VHT options{}",
            daemon.name(),
            wide.width_mhz(),
            output_tail(daemon, output),
        );
    }
    attempts.reset();
    let started = attempts.run(Width::Twenty, false).await?;
    tracing::info!(%interface, program = daemon.name(), "the access point runs at 20 MHz");
    Ok((started, Layout::TWENTY))
}

/// An AP program that enabled the AP, and its STATUS reply.
#[derive(Debug)]
struct Running {
    child: Child,
    status: HashMap<String, String>,
}

/// The AP program's starts in [`AccessPoint::start`].
#[derive(Debug)]
struct ProgramRuns<'a> {
    config: &'a ApConfig,
    daemon: Daemon,
    program: &'a Path,
    hardware: Option<&'a BandInfo>,
    run_dir: &'a RunDir,
    cleanup: &'a mut Cleanup,
}

impl Attempts for ProgramRuns<'_> {
    type Started = Running;

    async fn run(&mut self, width: Width, end_early: bool) -> Result<Running, Failed> {
        let ctrl_dir = self.run_dir.ctrl_dir();
        let (conf, conf_name) = match self.daemon {
            Daemon::Hostapd => (
                hostapd_conf::render_for_group(
                    self.config,
                    &ctrl_dir,
                    self.hardware,
                    nix::unistd::getegid().as_raw(),
                    width,
                )?,
                "hostapd.conf",
            ),
            Daemon::WpaSupplicant => (
                wpa_supplicant_conf::render(self.config, &ctrl_dir, self.hardware, width)?,
                "wpa_supplicant.conf",
            ),
        };
        self.run_dir.write_file(conf_name, &conf)?;

        let interface = &self.config.interface;
        let log = LogTail::new(self.daemon);
        let (mut child, output) = spawn_daemon(
            self.daemon,
            self.program,
            interface,
            &self.run_dir.file(conf_name),
            &log,
        )?;
        self.cleanup.daemon_started = true;
        if let Some(pid) = child.id() {
            self.cleanup.daemon = Some((pid, self.daemon.name()));
            self.run_dir.write_daemon_pid(pid)?;
        }
        let timeout = self.config.effective_start_timeout();
        let gave_up = (end_early && self.daemon == Daemon::WpaSupplicant).then_some(&log);
        match wait_enabled(
            &mut child,
            self.daemon,
            self.run_dir,
            interface,
            timeout,
            gave_up,
        )
        .await
        {
            Ok(status) => Ok(Running { child, status }),
            Err(error) => {
                terminate(&mut child).await;
                // It has exited; its last lines say why.
                let _ = tokio::time::timeout(OUTPUT_DRAIN_TIMEOUT, async {
                    for pump in output {
                        let _ = pump.await;
                    }
                })
                .await;
                Err(Failed::Program {
                    error,
                    output: log.lines(),
                })
            }
        }
    }

    fn reset(&mut self) {
        // `run` waited for the program to exit.
        self.cleanup.daemon = None;
        let mut failures = Vec::new();
        if let Err(e) = self.run_dir.clear_program_files() {
            failures.push(format!("clearing {}: {e}", self.run_dir.path().display()));
        }
        failures.extend(self.cleanup.reset_interface());
        for failure in failures {
            tracing::warn!(interface = %self.config.interface, "before the next start: {failure}");
        }
    }
}

/// Starts the AP program with its output read into `log`, by the tasks returned with it.
fn spawn_daemon(
    daemon: Daemon,
    binary: &Path,
    interface: &str,
    conf: &Path,
    log: &LogTail,
) -> Result<(Child, Vec<JoinHandle<()>>)> {
    let mut command = Command::new(binary);
    match daemon {
        Daemon::Hostapd => command.arg(conf),
        Daemon::WpaSupplicant => command
            .args(["-i", interface, "-D", "nl80211", "-c"])
            .arg(conf),
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Error::io(format!("starting {}", binary.display()), e))?;
    let mut pumps = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        pumps.push(tokio::spawn(pump_output(stdout, log.clone())));
    }
    if let Some(stderr) = child.stderr.take() {
        pumps.push(tokio::spawn(pump_output(stderr, log.clone())));
    }
    Ok((child, pumps))
}

async fn pump_output(stream: impl AsyncRead + Unpin, log: LogTail) {
    let mut lines = BufReader::new(stream).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::debug!(program = log.daemon.name(), "{line}");
        log.push(line);
    }
}

/// The program's state from a STATUS reply, and whether the AP is up: hostapd reports
/// `state=ENABLED`; wpa_supplicant reports `wpa_state=COMPLETED` with `mode=AP`.
fn ap_state(daemon: Daemon, status: &HashMap<String, String>) -> (String, bool) {
    match daemon {
        Daemon::Hostapd => {
            let state = status.get("state").cloned().unwrap_or_default();
            let up = state == "ENABLED";
            (state, up)
        }
        Daemon::WpaSupplicant => {
            let state = status.get("wpa_state").cloned().unwrap_or_default();
            let up = state == "COMPLETED" && status.get("mode").is_none_or(|m| m == "AP");
            (state, up)
        }
    }
}

/// Polls the program's STATUS until the AP is up, the program exits, or the timeout passes;
/// with `gave_up`, the program's output, also until it reports it could not start the AP
/// ([`AP_START_FAILED`]).
async fn wait_enabled(
    child: &mut Child,
    daemon: Daemon,
    run_dir: &RunDir,
    interface: &str,
    timeout: Duration,
    gave_up: Option<&LogTail>,
) -> Result<HashMap<String, String>> {
    let deadline = Instant::now() + timeout;
    let socket_path = run_dir.ctrl_socket(interface);
    let mut ctrl: Option<CtrlSocket> = None;
    let mut state = String::from("(no control socket yet)");
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| Error::io(format!("checking {}", daemon.name()), e))?
        {
            return Err(Error::ApProgram(format!(
                "{} exited during startup ({status})",
                daemon.name()
            )));
        }
        if ctrl.is_none() && socket_path.exists() {
            ctrl = CtrlSocket::connect(&socket_path, run_dir.client_socket("startup")).ok();
        }
        if let Some(socket) = &ctrl {
            match socket.request("STATUS", Duration::from_secs(1)).await {
                Ok(reply) => {
                    let status = parse_status(&reply);
                    let (now, up) = ap_state(daemon, &status);
                    if up {
                        return Ok(status);
                    }
                    if now != state {
                        if now == "DFS" {
                            tracing::info!(%interface, "checking the channel for radar (DFS)");
                        } else {
                            tracing::debug!(%interface, program = daemon.name(), state = %now, "state");
                        }
                        state = now;
                    }
                }
                Err(e) => {
                    tracing::debug!(error = %e, program = daemon.name(), "STATUS failed; reconnecting");
                    ctrl = None;
                }
            }
        }
        if gave_up.is_some_and(|log| log.contains_any(AP_START_FAILED)) {
            return Err(Error::ApProgram(format!(
                "{} reported that it could not start the AP",
                daemon.name()
            )));
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout(format!(
                "{} did not enable the AP within {} s (state: {state})",
                daemon.name(),
                timeout.as_secs()
            )));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn monitor_events(
    socket: CtrlSocket,
    events: broadcast::Sender<ApEvent>,
    interface: String,
    daemon: Daemon,
) {
    loop {
        let message = match socket.recv().await {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!(%interface, error = %e, program = daemon.name(), "event socket closed");
                return;
            }
        };
        tracing::trace!(%interface, program = daemon.name(), %message, "event");
        if let Some(event) = parse_event(&message) {
            match &event {
                ApEvent::StationConnected(mac) => {
                    tracing::info!(%interface, station = %crate::mac::format(mac), "station connected");
                }
                ApEvent::StationDisconnected(mac) => {
                    tracing::info!(%interface, station = %crate::mac::format(mac), "station disconnected");
                }
                ApEvent::Disabled => {
                    tracing::warn!(%interface, program = daemon.name(), "the AP was disabled");
                }
                ApEvent::ProgramExited { .. } => {}
            }
            let _ = events.send(event);
        } else if is_terminating(&message) {
            return;
        }
    }
}

async fn supervise(
    mut child: Child,
    mut stop: oneshot::Receiver<()>,
    events: broadcast::Sender<ApEvent>,
    interface: String,
    daemon: Daemon,
) {
    tokio::select! {
        status = child.wait() => {
            let code = status.ok().and_then(|s| s.code());
            tracing::error!(%interface, ?code, program = daemon.name(), "the AP program exited; the access point is down");
            let _ = events.send(ApEvent::ProgramExited { code });
        }
        _ = &mut stop => terminate(&mut child).await,
    }
}

async fn terminate(child: &mut Child) {
    if let Some(pid) = child.id().and_then(|p| i32::try_from(p).ok()) {
        let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
    }
    if tokio::time::timeout(STOP_TIMEOUT, child.wait())
        .await
        .is_err()
    {
        tracing::warn!("the AP program did not exit after SIGTERM; killing it");
        let _ = child.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::hostapd_conf::Ht40;
    use super::super::phy::parse_iw_phy_info;
    use super::*;

    const WIDE: Layout = Layout {
        ht40: Some(Ht40::Above),
        vht80_center: Some(42),
    };
    const REFUSAL: &str = "Driver does not support configured HT capability [SHORT-GI-40]";

    fn exited() -> Error {
        Error::ApProgram("hostapd exited during startup (exit status: 1)".into())
    }

    fn program_failed(error: Error, output: &[&str]) -> Failed {
        Failed::Program {
            error,
            output: output.iter().map(|line| (*line).to_owned()).collect(),
        }
    }

    fn not_found() -> Error {
        Error::io(
            "starting /usr/sbin/hostapd",
            std::io::Error::from(std::io::ErrorKind::NotFound),
        )
    }

    #[test]
    fn retries_at_20mhz_only_what_a_narrower_channel_may_change() {
        // A width or capability the driver refused, or no reason given.
        for output in [
            &[REFUSAL, "Interface initialization failed"][..],
            &["Driver does not support configured VHT capability [RXLDPC]"],
            &["Frequency 5200 (secondary) not allowed for AP mode, flags: 0x80 NO-IR"],
            &["No VHT higher bandwidth support for the selected channel 36"],
            &["Failed to set beacon parameters"],
            &[],
        ] {
            assert!(
                retry_at_20mhz(&program_failed(exited(), output), WIDE),
                "{output:?}"
            );
        }
        // wpa_supplicant stays up and the deadline passes.
        let timed_out = Error::Timeout("wpa_supplicant did not enable the AP within 30 s".into());
        assert!(retry_at_20mhz(&program_failed(timed_out, &[]), WIDE));
        let ht40 = Layout {
            ht40: Some(Ht40::Below),
            vht80_center: None,
        };
        assert!(retry_at_20mhz(&program_failed(exited(), &[]), ht40));

        // Causes the program names that a narrower channel leaves as they are.
        for line in [
            "Frequency 5180 (primary) not allowed for AP mode, flags: 0x80 NO-IR",
            "Primary frequency not allowed",
            "Primary frequency not present",
            "Hardware does not support configured mode",
            "nl80211 driver initialization failed.",
            "Failed to initialize driver interface",
            "ctrl_iface exists and seems to be in use - cannot override it",
            "Line 27: invalid WPA passphrase length 7 (expected 8..63)",
            "Line 12: Invalid passphrase length 7 (expected: 8..63) '\"1234567\"'.",
        ] {
            let failed = program_failed(exited(), &[line, "Interface initialization failed"]);
            assert!(!retry_at_20mhz(&failed, WIDE), "{line}");
        }
        // Failures before the program ran: missing, the interface busy, a bad passphrase.
        for error in [
            Error::ApProgramNotFound("hostapd was not found".into()),
            not_found(),
            Error::InterfaceBusy("hostapd (pid 7) is already running on `wlan0`".into()),
            Error::InvalidConfig("WPA2 passphrase must be 8 to 63 printable ASCII".into()),
        ] {
            assert!(!retry_at_20mhz(&Failed::Setup(error), WIDE));
        }
        // The program could not be checked; and a start that was at 20 MHz already.
        let unchecked = Error::io("checking hostapd", std::io::Error::other("ECHILD"));
        assert!(!retry_at_20mhz(&program_failed(unchecked, &[]), WIDE));
        assert!(!retry_at_20mhz(
            &program_failed(exited(), &[]),
            Layout::TWENTY
        ));
    }

    /// Scripted starts: each `run` records its width and takes the next outcome.
    #[derive(Debug)]
    struct FakeRuns {
        outcomes: VecDeque<Result<&'static str, Failed>>,
        calls: Vec<String>,
    }

    impl FakeRuns {
        fn new(outcomes: Vec<Result<&'static str, Failed>>) -> Self {
            Self {
                outcomes: outcomes.into(),
                calls: Vec::new(),
            }
        }

        async fn start(&mut self, wide: Layout) -> Result<(&'static str, Layout), Failed> {
            start_program(self, wide, Daemon::Hostapd, "wlan0").await
        }
    }

    impl Attempts for FakeRuns {
        type Started = &'static str;

        async fn run(&mut self, width: Width, end_early: bool) -> Result<&'static str, Failed> {
            let early = if end_early { ", ending early" } else { "" };
            self.calls.push(format!("run {width:?}{early}"));
            tokio::task::yield_now().await;
            self.outcomes
                .pop_front()
                .expect("no further start expected")
        }

        fn reset(&mut self) {
            self.calls.push("reset".to_owned());
        }
    }

    #[tokio::test]
    async fn a_refused_wide_channel_is_tried_once_more_at_20mhz() {
        let mut runs = FakeRuns::new(vec![
            Err(program_failed(exited(), &[REFUSAL])),
            Ok("narrow"),
        ]);
        assert_eq!(runs.start(WIDE).await.unwrap(), ("narrow", Layout::TWENTY));
        // Only the wide start ends early; the last one waits the full timeout.
        assert_eq!(
            runs.calls,
            ["run Widest, ending early", "reset", "run Twenty"]
        );

        // After a timeout too; when the second start fails as well, its failure is returned.
        let timed_out = Error::Timeout("wpa_supplicant did not enable the AP".into());
        let mut runs = FakeRuns::new(vec![
            Err(program_failed(timed_out, &["first"])),
            Err(program_failed(exited(), &["second"])),
        ]);
        match runs.start(WIDE).await {
            Err(Failed::Program { error, output }) => {
                assert!(matches!(error, Error::ApProgram(_)), "{error}");
                assert_eq!(output, ["second"]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            runs.calls,
            ["run Widest, ending early", "reset", "run Twenty"]
        );
    }

    #[tokio::test]
    async fn other_failures_and_working_starts_are_not_repeated() {
        let mut runs = FakeRuns::new(vec![Ok("wide")]);
        assert_eq!(runs.start(WIDE).await.unwrap(), ("wide", WIDE));
        assert_eq!(runs.calls, ["run Widest, ending early"]);

        let primary = program_failed(
            exited(),
            &["Frequency 5180 (primary) not allowed for AP mode, flags: 0x80 NO-IR"],
        );
        for (failed, wide, call) in [
            (primary, WIDE, "run Widest, ending early"),
            (Failed::Setup(not_found()), WIDE, "run Widest, ending early"),
            // A start at 20 MHz is the last, so it waits the full timeout.
            (program_failed(exited(), &[]), Layout::TWENTY, "run Widest"),
        ] {
            let mut runs = FakeRuns::new(vec![Err(failed)]);
            assert!(runs.start(wide).await.is_err());
            assert_eq!(runs.calls, [call]);
        }
    }

    /// Starts the fake program. A fork elsewhere in the test process can hold the new
    /// script open for a moment (ETXTBSY), so that start is tried again.
    async fn run_fake(
        runs: &mut ProgramRuns<'_>,
        width: Width,
        end_early: bool,
    ) -> Result<Running, Failed> {
        for _ in 0..20 {
            match runs.run(width, end_early).await {
                Err(Failed::Setup(Error::Io { source, .. }))
                    if source.raw_os_error() == Some(26) =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                other => return other,
            }
        }
        panic!("the fake program never started");
    }

    /// Starts the fake program at `width`, which exits, and returns its output.
    async fn output_of(runs: &mut ProgramRuns<'_>, width: Width) -> Vec<String> {
        match run_fake(runs, width, true).await {
            Err(Failed::Program { error, output }) => {
                assert!(
                    error.to_string().contains("exited during startup"),
                    "{error}"
                );
                output
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn wpa_supplicant_that_could_not_start_the_ap_ends_the_wide_start() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = std::env::temp_dir().join(format!("carplay-net-early-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // Says which config it got (the 20 MHz one has `vht=0`; the config is the last of
        // `-i <if> -D nl80211 -c <config>`), reports the AP failed, and stays up as
        // wpa_supplicant does.
        let program = base.join("fake-wpa_supplicant");
        std::fs::write(
            &program,
            "#!/bin/sh\n\
             if grep -q 'vht=0' \"$6\"; then echo narrow; else echo wide; fi\n\
             echo 'Failed to start AP functionality'\n\
             exec sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let phy = parse_iw_phy_info(include_str!("../../testdata/iw-phy-mt7902.txt"));
        let mut config = ApConfig::new("cp-test1", "CarPlay-Test", "correct horse");
        config.start_timeout = Duration::from_secs(2);
        let hardware = phy.band(config.band);
        let wide = hostapd_conf::layout(&config, hardware);
        let run_dir = RunDir::acquire(Some(&base), "cp-test1").unwrap();
        let mut cleanup = Cleanup::new("cp-test1".to_owned(), 0);
        // A created interface, so the reset between starts leaves the type alone.
        cleanup.created = true;
        let mut runs = ProgramRuns {
            config: &config,
            daemon: Daemon::WpaSupplicant,
            program: &program,
            hardware,
            run_dir: &run_dir,
            cleanup: &mut cleanup,
        };

        // The wide start ends within about a second of the line, not at the timeout.
        let started = Instant::now();
        match run_fake(&mut runs, Width::Widest, true).await {
            Err(Failed::Program { error, output }) => {
                assert!(
                    error.to_string().contains("could not start the AP"),
                    "{error}"
                );
                assert_eq!(output, ["wide", "Failed to start AP functionality"]);
            }
            other => panic!("{other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );

        // Through the sequence: the 20 MHz start follows at once and, as the last one,
        // waits the full timeout and reports the program's last lines.
        let started = Instant::now();
        match start_program(&mut runs, wide, Daemon::WpaSupplicant, "cp-test1").await {
            Err(Failed::Program { error, output }) => {
                assert!(matches!(error, Error::Timeout(_)), "{error}");
                assert_eq!(output, ["narrow", "Failed to start AP functionality"]);
            }
            other => panic!("{other:?}"),
        }
        let took = started.elapsed();
        assert!(took >= config.start_timeout, "{took:?}");
        assert!(
            took < config.start_timeout + Duration::from_secs(1),
            "{took:?}"
        );

        cleanup.daemon = None;
        cleanup.daemon_started = false;
        cleanup.created = false;
        drop(cleanup);
        run_dir.remove().unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[tokio::test]
    async fn a_program_that_exits_is_judged_on_its_last_lines() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = std::env::temp_dir().join(format!("carplay-net-runs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // Prints the width lines of its config (hostapd's argument) and a driver's refusal,
        // and exits.
        let program = base.join("fake-hostapd");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\ngrep -E '^(ht_capab|ieee80211ac|vht_)' \"$1\"\necho '{REFUSAL}'\nexit 1\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let phy = parse_iw_phy_info(include_str!("../../testdata/iw-phy-mt7902.txt"));
        let config = ApConfig::new("cp-test0", "CarPlay-Test", "correct horse");
        let hardware = phy.band(config.band);
        let run_dir = RunDir::acquire(Some(&base), "cp-test0").unwrap();
        let mut cleanup = Cleanup::new("cp-test0".to_owned(), 0);
        let mut runs = ProgramRuns {
            config: &config,
            daemon: Daemon::Hostapd,
            program: &program,
            hardware,
            run_dir: &run_dir,
            cleanup: &mut cleanup,
        };

        let wide = output_of(&mut runs, Width::Widest).await;
        assert!(
            wide.iter().any(|l| l.starts_with("ht_capab=[HT40+]")),
            "{wide:?}"
        );
        assert!(wide.iter().any(|l| l == "vht_oper_chwidth=1"), "{wide:?}");
        assert_eq!(wide.last().map(String::as_str), Some(REFUSAL));
        let lines: Vec<&str> = wide.iter().map(String::as_str).collect();
        let layout = hostapd_conf::layout(&config, hardware);
        assert!(retry_at_20mhz(&program_failed(exited(), &lines), layout));
        // The retry's config has none of those lines.
        assert_eq!(output_of(&mut runs, Width::Twenty).await, [REFUSAL]);

        // The fake changed no interface, so there is nothing to undo.
        cleanup.daemon = None;
        cleanup.daemon_started = false;
        drop(cleanup);
        run_dir.remove().unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }
}
