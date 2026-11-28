//! Lets traffic in on the receiver's interface while the receiver runs.
//!
//! Hosts with a firewall (ufw on Ubuntu, firewalld on Fedora) drop inbound DHCP, mDNS
//! queries and the CarPlay ports on a new interface. [`FirewallHole::open`] admits
//! everything arriving on the access point interface, and only that interface:
//!
//! - **firewalld** (if running): the interface is moved to the `trusted` zone in the
//!   runtime configuration only; closing moves it back to its previous zone.
//! - **iptables / ip6tables** (legacy or nf_tables backend, which is what ufw drives): an
//!   `ACCEPT` rule for the interface, tagged with a comment, is inserted at the top of
//!   `INPUT`; closing deletes it. Rules a crashed run left on the interface, in either
//!   mode (below), are removed first.
//!
//! On a network the receiver shares with the host (the iPhone and the receiver both clients
//! of the user's router), the interface is the host's own uplink, so trusting all of it
//! would open every port to the whole LAN. [`FirewallHole::open_port`] admits only the
//! AirPlay control port (TCP) on that interface, and [`FirewallHole::admit`] then admits
//! everything from each phone that connects (the session's media streams use ephemeral
//! ports):
//!
//! - **firewalld**: the port is opened in the interface's zone (the default zone if the
//!   interface has none), at run time only; firewalld cannot narrow a port to one interface,
//!   so it is open on every interface of that zone. Each phone's address is added as a
//!   source of the `trusted` zone, which firewalld does not tie to an interface either: the
//!   phone is admitted on every interface. A port or source that was already there is left
//!   alone, on open and on close.
//! - **iptables / ip6tables**: `ACCEPT` rules for TCP to the port on the interface, and for
//!   each phone's address on the interface (in the tool of the address's family), tagged
//!   with the same comment. Rules a crashed run left on that interface, in either mode, are
//!   removed first; rules on other interfaces (another receiver on the same host) are not
//!   touched.
//!
//! firewalld keeps its run-time configuration until it restarts or reloads, so a receiver
//! that is killed (`SIGKILL`, a power cut) leaves its zone, port and sources there. A hole
//! hands what it changed in firewalld ([`FirewalldChanges`]) to the caller's recorder before
//! each change and after each undo; the caller keeps it on disk and, at the next start,
//! takes it out with [`undo_firewalld`] before it opens a new hole. iptables needs no
//! record: its tagged rules are found and removed at the next start, as above, also when
//! that start opens firewalld instead (firewalld's nftables backend keeps iptables' rules).
//!
//! A reload or restart of firewalld while the hole is open drops those changes too, and the
//! phone loses the receiver. [`FirewallHole::reloaded`] hears of it on the system bus, and
//! [`FirewallHole::reapply`] makes them again. When firewalld starts while a hole holds
//! iptables rules, the same two make the hole in firewalld as well, as it would have been
//! made with firewalld running, and keep the iptables rules that are still there: firewalld's
//! nftables backend leaves iptables' tables alone, so their drops still apply, and its
//! iptables backend flushes them, rules and drops.
//!
//! A firewall written directly in nftables with its own drop policy is not opened: only
//! firewalld and iptables are looked for, and neither a firewalld zone nor an iptables rule
//! overrides another nftables table's drop. When the host's nftables rules drop what the
//! receiver admits in either ([`nftables_blocks_inbound`]; with firewalld running, which the
//! receiver then opens alone, iptables' own rules count among them), the receiver logs a
//! warning that says so (with iptables, instead of reporting the interface open). With
//! neither tool installed, the receiver logs that it found no supported firewall tool.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Output;

use tokio::process::Command;

use crate::{Error, Result, iface, program};

mod reloads;

use reloads::Reloads;

/// Comment that marks the rules this module inserts.
const RULE_COMMENT: &str = "carplay-receiver";

/// What a [`FirewallHole`] changed in firewalld's run-time configuration and has not undone
/// yet. Only what the receiver itself changed is listed: an interface that was in the
/// `trusted` zone already, a port that was open already or a phone that was trusted already
/// is not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FirewalldChanges {
    /// The interface moved into the `trusted` zone (the receiver's own access point).
    pub trusted_interface: Option<String>,
    /// The zone that interface was in before; `None` for none.
    pub previous_zone: Option<String>,
    /// The zone [`FirewalldChanges::port`] was opened in (a network shared with the host).
    pub port_zone: Option<String>,
    /// The TCP port opened in [`FirewalldChanges::port_zone`].
    pub port: Option<u16>,
    /// Addresses added as sources of the `trusted` zone (the phones admitted).
    pub trusted_sources: Vec<IpAddr>,
}

impl FirewalldChanges {
    /// Whether it lists nothing.
    pub fn is_empty(&self) -> bool {
        self.trusted_interface.is_none() && self.port.is_none() && self.trusted_sources.is_empty()
    }
}

/// Receives a hole's [`FirewalldChanges`]: before each firewalld change (with that change
/// in), and after each undo and each change that failed (`None` once nothing is left). It is
/// not called for iptables.
type Recorder = Box<dyn FnMut(Option<&FirewalldChanges>) + Send + Sync>;

/// What iptables and ip6tables are always given: wait up to 2 s for the xtables lock that
/// the legacy backend takes. Without it, a command run while another program (Docker,
/// fail2ban, a firewall service) holds the lock fails at once with status 4. The
/// nf_tables backend takes no lock and accepts the option. The time is attached
/// (`--wait=2`, not `-w 2`), so no version can read it as a separate argument.
const XTABLES_WAIT: &str = "--wait=2";

/// What was changed, so it can be undone.
pub struct FirewallHole {
    interface: String,
    change: Change,
    /// Kept up to date with what is changed in firewalld.
    record: Recorder,
    /// The host's nftables rules drop what the iptables rules accept.
    nftables_drop: bool,
    /// Nothing is left for `Drop` to undo.
    closed: bool,
    /// firewalld's reloads, restarts and start, heard on the system bus.
    reloads: Option<Reloads>,
    /// The iptables rules made before firewalld started, beside the changes in firewalld
    /// in `change` (an `Iptables` or `IptablesPort` change).
    iptables: Option<Change>,
}

impl std::fmt::Debug for FirewallHole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FirewallHole")
            .field("interface", &self.interface)
            .field("change", &self.change)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    /// The interface was moved into firewalld's `trusted` zone from `previous`.
    Firewalld { previous: Option<String> },
    /// ACCEPT rules were inserted with these tools.
    Iptables { tools: Vec<&'static str> },
    /// Shared network, firewalld: `port` open in `zone`, the interface's, by the receiver
    /// if `opened` (else it was open already), and `peers` added to the `trusted` zone.
    FirewalldPort {
        zone: String,
        port: u16,
        opened: bool,
        peers: Vec<IpAddr>,
    },
    /// Shared network, iptables: a rule for `port` in each of `tools`, and one per peer in
    /// the tool of its family.
    IptablesPort {
        tools: Vec<&'static str>,
        port: u16,
        peers: Vec<IpAddr>,
    },
}

impl FirewallHole {
    /// Admits inbound traffic on `interface`. Returns `Ok(None)` when no supported firewall
    /// tool is installed (nothing to do, or nothing this module can change), or none that
    /// can be used (each one that fails is logged). `record` receives what is changed in
    /// firewalld ([`FirewalldChanges`]) for as long as the hole is open.
    pub async fn open(
        interface: &str,
        record: impl FnMut(Option<&FirewalldChanges>) + Send + Sync + 'static,
    ) -> Result<Option<Self>> {
        iface::validate_name(interface)?;
        // Before anything is changed, so that firewalld reloading, restarting or starting
        // after the change is heard.
        let reloads = Reloads::watch().await;
        if firewalld_running().await {
            remove_iptables_leftovers(interface).await;
            let previous = firewalld_text(&["--get-zone-of-interface", interface]).await;
            let change = Change::Firewalld {
                previous: previous.clone(),
            };
            let mut hole = Self::new(interface, change, record);
            if previous.as_deref() != Some("trusted") {
                hole.reloads = reloads;
            }
            hole.sync_record();
            let change_arg = format!("--change-interface={interface}");
            if let Err(err) = checked("firewall-cmd", &["--zone=trusted", &change_arg]).await {
                hole.forget();
                return Err(err);
            }
            tracing::info!(
                interface,
                ?previous,
                "firewalld: interface in the trusted zone"
            );
            if let Some(chain) = nftables_drop(interface, true).await {
                warn_nftables_drop(interface, &chain);
            }
            return Ok(Some(hole));
        }
        let mut tools = Vec::new();
        for tool in ["iptables", "ip6tables"] {
            let Some(listing) = input_listing(tool).await else {
                continue;
            };
            remove_leftovers(tool, &listing, interface).await;
            if let Err(err) = checked(tool, &rule_args("-I", interface)).await {
                undo(interface, &Change::Iptables { tools }).await;
                return Err(err);
            }
            tools.push(tool);
        }
        if let Some(chain) = nftables_drop(interface, false).await {
            warn_nftables_drop(interface, &chain);
        } else if tools.is_empty() {
            tracing::debug!(
                interface,
                "no firewalld or usable iptables; leaving the firewall alone"
            );
        } else {
            tracing::info!(
                interface,
                ?tools,
                "firewall: accepting inbound traffic on the interface"
            );
        }
        if tools.is_empty() {
            return Ok(None);
        }
        let mut hole = Self::new(interface, Change::Iptables { tools }, record);
        hole.reloads = reloads;
        Ok(Some(hole))
    }

    /// For a network shared with the host: admits only TCP `port` arriving on `interface`.
    /// Phones that connect are admitted with [`FirewallHole::admit`]. Returns `Ok(None)`
    /// when no supported firewall tool is installed, or none that can be used (logged).
    /// `record` receives what is changed in firewalld ([`FirewalldChanges`]) for as long as
    /// the hole is open.
    pub async fn open_port(
        interface: &str,
        port: u16,
        record: impl FnMut(Option<&FirewalldChanges>) + Send + Sync + 'static,
    ) -> Result<Option<Self>> {
        iface::validate_name(interface)?;
        // Before anything is changed, so that firewalld reloading, restarting or starting
        // after the change is heard. Phones are added later, and a reload can drop the port,
        // so this hole may change firewalld even if the port is open already.
        let reloads = Reloads::watch().await;
        if firewalld_running().await {
            remove_iptables_leftovers(interface).await;
            let zone = no_zone(interface_zone(interface).await)?;
            let opened = !succeeds(&port_args(&zone, "--query-port", port)).await;
            let change = Change::FirewalldPort {
                zone: zone.clone(),
                port,
                opened,
                peers: Vec::new(),
            };
            let mut hole = Self::new(interface, change, record);
            hole.reloads = reloads;
            if opened {
                hole.sync_record();
                if let Err(err) =
                    checked("firewall-cmd", &port_args(&zone, "--add-port", port)).await
                {
                    hole.forget();
                    return Err(err);
                }
                tracing::info!(
                    interface,
                    zone,
                    port,
                    "firewalld: port open in the interface's zone (run time only)"
                );
            } else {
                tracing::info!(interface, zone, port, "firewalld: port already open");
            }
            if let Some(chain) = nftables_drop(interface, true).await {
                warn_nftables_drop(interface, &chain);
            }
            return Ok(Some(hole));
        }
        let mut tools = Vec::new();
        for tool in ["iptables", "ip6tables"] {
            let Some(listing) = input_listing(tool).await else {
                continue;
            };
            remove_leftovers(tool, &listing, interface).await;
            if let Err(err) = checked(tool, &port_rule_args("-I", interface, port)).await {
                let change = Change::IptablesPort {
                    tools,
                    port,
                    peers: Vec::new(),
                };
                undo(interface, &change).await;
                return Err(err);
            }
            tools.push(tool);
        }
        let nftables = nftables_drop(interface, false).await;
        if let Some(chain) = &nftables {
            warn_nftables_drop(interface, chain);
        } else if tools.is_empty() {
            tracing::debug!(
                interface,
                "no firewalld or usable iptables; leaving the firewall alone"
            );
        } else {
            tracing::info!(
                interface,
                port,
                ?tools,
                "firewall: accepting TCP to the port on the interface"
            );
        }
        if tools.is_empty() {
            return Ok(None);
        }
        let change = Change::IptablesPort {
            tools,
            port,
            peers: Vec::new(),
        };
        let mut hole = Self::new(interface, change, record);
        hole.nftables_drop = nftables.is_some();
        hole.reloads = reloads;
        Ok(Some(hole))
    }

    /// Admits everything `peer` sends on the interface (with firewalld, on every interface),
    /// until [`FirewallHole::release`] or [`FirewallHole::close`]. For a hole made by
    /// [`FirewallHole::open_port`]; with [`FirewallHole::open`] the whole interface is open
    /// already and this does nothing. Admitting a peer twice does nothing.
    pub async fn admit(&mut self, peer: IpAddr) -> Result<()> {
        let peer = canonical(peer);
        let result = if matches!(self.change, Change::FirewalldPort { .. }) {
            self.admit_firewalld(peer).await
        } else {
            // Nothing for an access point's hole, which admits all of the interface.
            admit_iptables(&self.interface, &mut self.change, peer, self.nftables_drop).await
        };
        // The iptables rules kept beside firewalld, whose tables may still drop the phone.
        let kept = match &mut self.iptables {
            Some(change) => admit_iptables(&self.interface, change, peer, self.nftables_drop).await,
            None => Ok(()),
        };
        result.and(kept)
    }

    /// [`FirewallHole::admit`] in firewalld (a [`Change::FirewalldPort`]).
    async fn admit_firewalld(&mut self, peer: IpAddr) -> Result<()> {
        if let Change::FirewalldPort { peers, .. } = &self.change
            && peers.contains(&peer)
        {
            return Ok(());
        }
        let source = peer.to_string();
        if succeeds(&source_args("--query-source", &source)).await {
            tracing::debug!(%peer, "firewalld: phone already trusted");
            return Ok(());
        }
        // Recorded before it is added, so that a run killed in between still has it taken
        // out at the next start.
        self.set_peer(peer, true);
        if let Err(err) = checked("firewall-cmd", &source_args("--add-source", &source)).await {
            self.set_peer(peer, false);
            return Err(err);
        }
        tracing::info!(%peer, "firewalld: phone's address in the trusted zone");
        Ok(())
    }

    /// Stops admitting `peer` (admitted with [`FirewallHole::admit`]), for example when
    /// its session ends: on a shared network the address may later belong to another
    /// device. Nothing happens for an address that was not admitted here.
    pub async fn release(&mut self, peer: IpAddr) -> Result<()> {
        let peer = canonical(peer);
        let mut result = Ok(());
        let mut released = false;
        if let Some((tool, args, query)) = peer_undo(&self.interface, &self.change, peer) {
            match undo_one(tool, &args, query.as_deref()).await {
                Ok(()) => {
                    self.set_peer(peer, false);
                    released = true;
                }
                Err(err) => result = Err(err),
            }
        }
        if let Some(change) = &mut self.iptables
            && let Some((tool, args, _)) = peer_undo(&self.interface, change, peer)
        {
            match checked(tool, &args).await {
                Ok(()) => {
                    set_peer(change, peer, false);
                    released = true;
                }
                Err(err) => result = result.and(Err(err)),
            }
        }
        if released {
            tracing::info!(interface = self.interface, %peer, "firewall: phone no longer admitted");
        }
        result
    }

    /// Undoes [`FirewallHole::open`] or [`FirewallHole::open_port`] and every
    /// [`FirewallHole::admit`]. A change firewalld dropped meanwhile (it reloaded, restarted
    /// or stopped) has nothing left to undo. If something in firewalld could not be undone,
    /// all of it stays recorded.
    pub async fn close(mut self) -> Result<()> {
        let mut result = Ok(());
        for (tool, args, query) in self.undo_commands() {
            if let Err(err) = undo_one(tool, &args, query.as_deref()).await {
                tracing::warn!(%err, "firewall restore");
                if result.is_ok() {
                    result = Err(err);
                }
            }
        }
        if result.is_ok() {
            match &self.change {
                Change::Firewalld { .. } => {
                    tracing::info!(
                        interface = self.interface,
                        "firewalld: interface zone restored"
                    );
                }
                Change::FirewalldPort { .. } => {
                    tracing::info!(
                        interface = self.interface,
                        "firewalld: port and phones removed"
                    );
                }
                Change::Iptables { .. } | Change::IptablesPort { .. } => {
                    tracing::info!(interface = self.interface, "firewall: rules removed");
                }
            }
            self.forget();
        }
        self.closed = true;
        result
    }

    /// Waits until firewalld reloads or restarts, which drops what the hole changed there, or
    /// starts; [`FirewallHole::reapply`] then makes it again, or makes it there for the first
    /// time. Waits for ever for a hole for an interface that was in the `trusted` zone
    /// already, and when firewalld cannot be heard (no system bus, logged). Cancelling the
    /// wait loses nothing.
    pub async fn reloaded(&mut self) {
        if let Some(reloads) = &mut self.reloads {
            if reloads.next().await.is_some() {
                return;
            }
            self.reloads = None;
        }
        std::future::pending::<()>().await;
    }

    /// Makes again what the hole changed in firewalld where it is missing now, after
    /// [`FirewallHole::reloaded`]: the interface in the `trusted` zone, or the port and each
    /// phone's address, as they were made (and recorded) before. The port is opened in the
    /// zone the interface is in now, which a reload can change (a new default zone), also if
    /// it was open already before the hole and the reload took it out; it is the receiver's
    /// (recorded, and taken out on close) unless it is open there already. Logs in one line
    /// what it made, or that nothing was missing. Every change is tried; `Err` is the first
    /// that failed, for the caller to report.
    ///
    /// A hole that holds iptables rules, once firewalld runs, is made in firewalld as
    /// [`FirewallHole::open`] or [`FirewallHole::open_port`] would have made it (each phone
    /// admitted so far, too), recorded as they record it, and keeps the iptables rules that
    /// iptables still has.
    pub async fn reapply(&mut self) -> Result<()> {
        let started = matches!(
            self.change,
            Change::Iptables { .. } | Change::IptablesPort { .. }
        );
        if started {
            if !firewalld_running().await {
                return Ok(());
            }
            self.move_to_firewalld().await?;
        }
        let mut missing = Vec::new();
        match self.change.clone() {
            // Trusted already before the hole: nothing of the receiver's.
            Change::Firewalld { previous } if previous.as_deref() == Some("trusted") => {
                return Ok(());
            }
            Change::Firewalld { .. } => {
                let trusted = firewalld_text(&["--get-zone-of-interface", &self.interface])
                    .await
                    .as_deref()
                    == Some("trusted");
                if !trusted {
                    missing.push(vec![
                        "--zone=trusted".to_owned(),
                        format!("--change-interface={}", self.interface),
                    ]);
                }
            }
            Change::FirewalldPort {
                zone,
                port,
                opened,
                peers,
            } => {
                for peer in &peers {
                    let source = peer.to_string();
                    if !succeeds(&source_args("--query-source", &source)).await {
                        missing.push(source_args("--add-source", &source));
                    }
                }
                let now = interface_zone(&self.interface)
                    .await
                    .unwrap_or_else(|| zone.clone());
                let open = succeeds(&port_args(&now, "--query-port", port)).await;
                // In another zone, the reload took the receiver's port out of the old one.
                let ours = !open || (opened && now == zone);
                if now != zone || ours != opened {
                    // Recorded before it is opened.
                    self.change = Change::FirewalldPort {
                        zone: now.clone(),
                        port,
                        opened: ours,
                        peers,
                    };
                    self.sync_record();
                }
                if !open {
                    missing.push(port_args(&now, "--add-port", port));
                }
            }
            Change::Iptables { .. } | Change::IptablesPort { .. } => return Ok(()),
        }
        let mut made = Vec::new();
        let mut result = Ok(());
        for args in missing {
            match checked("firewall-cmd", &args).await {
                Ok(()) => made.push(args.join(" ")),
                Err(err) => {
                    if result.is_ok() {
                        result = Err(err);
                    }
                }
            }
        }
        // A failure is the caller's to report.
        if started {
            let kept = match &self.iptables {
                Some(Change::Iptables { tools } | Change::IptablesPort { tools, .. }) => {
                    tools.clone()
                }
                _ => Vec::new(),
            };
            tracing::info!(
                interface = self.interface,
                changes = made.join(", "),
                iptables_kept = ?kept,
                "firewalld started; the receiver's changes made there too"
            );
        } else if !made.is_empty() {
            tracing::info!(
                interface = self.interface,
                changes = made.join(", "),
                "firewalld reloaded or restarted, which dropped the receiver's changes there; \
                 made again"
            );
        } else if result.is_ok() {
            tracing::info!(
                interface = self.interface,
                "firewalld reloaded or restarted; the receiver's changes there are in place"
            );
        }
        result
    }

    fn new(
        interface: &str,
        change: Change,
        record: impl FnMut(Option<&FirewalldChanges>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            interface: interface.to_owned(),
            change,
            record: Box::new(record),
            nftables_drop: false,
            closed: false,
            reloads: None,
            iptables: None,
        }
    }

    /// For [`FirewallHole::reapply`] once firewalld runs: turns the hole's iptables change
    /// into the firewalld one `open` or `open_port` would have made, with each phone
    /// admitted so far that firewalld does not trust yet, and records it; `reapply` then
    /// makes it. The iptables rules stay beside it where iptables still has them.
    async fn move_to_firewalld(&mut self) -> Result<()> {
        let firewalld = match &self.change {
            Change::Iptables { .. } => Change::Firewalld {
                previous: firewalld_text(&["--get-zone-of-interface", &self.interface]).await,
            },
            Change::IptablesPort { port, peers, .. } => {
                let zone = no_zone(interface_zone(&self.interface).await)?;
                let mut untrusted = Vec::new();
                for peer in peers {
                    if !succeeds(&source_args("--query-source", &peer.to_string())).await {
                        untrusted.push(*peer);
                    }
                }
                // `reapply` opens the port, as the receiver's unless it is open already.
                Change::FirewalldPort {
                    zone,
                    port: *port,
                    opened: false,
                    peers: untrusted,
                }
            }
            Change::Firewalld { .. } | Change::FirewalldPort { .. } => return Ok(()),
        };
        let iptables = std::mem::replace(&mut self.change, firewalld);
        self.iptables = iptables_left(&self.interface, iptables).await;
        self.sync_record();
        Ok(())
    }

    /// The commands that undo everything the hole changed: in firewalld or iptables, and
    /// in iptables beside firewalld.
    fn undo_commands(&self) -> Vec<Undo> {
        let mut undo = undo_commands(&self.interface, &self.change);
        if let Some(change) = &self.iptables {
            undo.extend(undo_commands(&self.interface, change));
        }
        undo
    }

    /// Hands what is changed in firewalld now to the recorder.
    fn sync_record(&mut self) {
        let changes = firewalld_changes(&self.interface, &self.change);
        (self.record)(changes.as_ref());
    }

    /// Adds `peer` to the phones admitted (`admitted`) or takes it out, and records that.
    fn set_peer(&mut self, peer: IpAddr, admitted: bool) {
        set_peer(&mut self.change, peer, admitted);
        if matches!(self.change, Change::FirewalldPort { .. }) {
            self.sync_record();
        }
    }

    /// Records that nothing is left to undo, and keeps `Drop` from undoing anything.
    fn forget(&mut self) {
        if firewalld_changes(&self.interface, &self.change).is_some() {
            (self.record)(None);
        }
        self.closed = true;
    }
}

impl Drop for FirewallHole {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // Not closed explicitly: undo synchronously, best effort.
        let mut undone = true;
        for (tool, args, _) in self.undo_commands() {
            undone &= command(tool)
                .args(&args)
                .stdin(std::process::Stdio::null())
                .output()
                .is_ok_and(|o| o.status.success());
        }
        if undone {
            self.forget();
        }
    }
}

/// What `change` on `interface` holds of the receiver's own changes in firewalld: `None` for
/// iptables, and when nothing was changed (the interface was trusted already, the port open
/// already, and no phone added).
fn firewalld_changes(interface: &str, change: &Change) -> Option<FirewalldChanges> {
    let changes = match change {
        Change::Firewalld { previous } if previous.as_deref() != Some("trusted") => {
            FirewalldChanges {
                trusted_interface: Some(interface.to_owned()),
                previous_zone: previous.clone(),
                ..FirewalldChanges::default()
            }
        }
        Change::FirewalldPort {
            zone,
            port,
            opened,
            peers,
        } => FirewalldChanges {
            port_zone: opened.then(|| zone.clone()),
            port: opened.then_some(*port),
            trusted_sources: peers.clone(),
            ..FirewalldChanges::default()
        },
        _ => return None,
    };
    (!changes.is_empty()).then_some(changes)
}

/// Adds `peer` to the phones `change` admits (`admitted`) or takes it out.
fn set_peer(change: &mut Change, peer: IpAddr, admitted: bool) {
    if let Change::FirewalldPort { peers, .. } | Change::IptablesPort { peers, .. } = change {
        peers.retain(|p| *p != peer);
        if admitted {
            peers.push(peer);
        }
    }
}

/// [`FirewallHole::admit`] in iptables: a rule for `peer` in the tool of its family, if
/// `change` (an [`Change::IptablesPort`]) uses that tool. `nftables_drop`: the host's
/// nftables rules drop what the rule accepts.
async fn admit_iptables(
    interface: &str,
    change: &mut Change,
    peer: IpAddr,
    nftables_drop: bool,
) -> Result<()> {
    let Change::IptablesPort { tools, peers, .. } = &*change else {
        return Ok(());
    };
    if peers.contains(&peer) {
        return Ok(());
    }
    let tool = family_tool(peer);
    if !tools.contains(&tool) {
        tracing::debug!(%peer, tool, "not available; leaving the phone's traffic to the host firewall");
        return Ok(());
    }
    checked(tool, &peer_rule_args("-I", interface, peer)).await?;
    set_peer(change, peer, true);
    if nftables_drop {
        tracing::debug!(interface, %peer, "firewall: rule for the phone's traffic added; the host's nftables rules still drop it");
    } else {
        tracing::info!(interface, %peer, "firewall: accepting the phone's traffic on the interface");
    }
    Ok(())
}

/// What of `change` (an iptables one, on `interface`) iptables still has, by tool: when
/// firewalld starts, its iptables backend flushes iptables' chains, and its nftables backend
/// leaves them as they are. `None` when nothing is left.
async fn iptables_left(interface: &str, change: Change) -> Option<Change> {
    let (Change::Iptables { tools } | Change::IptablesPort { tools, .. }) = &change else {
        return None;
    };
    let mut kept = Vec::new();
    for tool in tools {
        let listing = input_listing(tool).await;
        if listing.is_some_and(|listing| !leftover_rules(&listing, interface).is_empty()) {
            kept.push(*tool);
        }
    }
    if kept.is_empty() {
        return None;
    }
    Some(match change {
        Change::IptablesPort { port, peers, .. } => Change::IptablesPort {
            peers: peers
                .into_iter()
                .filter(|peer| kept.contains(&family_tool(*peer)))
                .collect(),
            tools: kept,
            port,
        },
        _ => Change::Iptables { tools: kept },
    })
}

/// The zone from [`interface_zone`], or the error for none.
fn no_zone(zone: Option<String>) -> Result<String> {
    zone.ok_or_else(|| Error::Command {
        command: "firewall-cmd --get-default-zone".to_owned(),
        detail: "no zone for the interface and no default zone".to_owned(),
    })
}

/// Takes out the firewalld changes a run recorded ([`FirewalldChanges`]) and did not undo,
/// for example because it was killed: each phone and the port while they are still there,
/// and the interface while it is still in the `trusted` zone (back to the zone it was in).
/// Does nothing while firewalld is not running, since it drops its run-time changes when it
/// stops. Every change is tried; `Err` is the first that failed.
pub async fn undo_firewalld(changes: &FirewalldChanges) -> Result<()> {
    if changes.is_empty() || !firewalld_running().await {
        return Ok(());
    }
    let mut commands = Vec::new();
    for source in &changes.trusted_sources {
        let source = canonical(*source).to_string();
        if succeeds(&source_args("--query-source", &source)).await {
            commands.push(source_args("--remove-source", &source));
        }
    }
    if let (Some(zone), Some(port)) = (&changes.port_zone, changes.port)
        && succeeds(&port_args(zone, "--query-port", port)).await
    {
        commands.push(port_args(zone, "--remove-port", port));
    }
    // The record is the caller's file: a name that is not an interface name is not used.
    let mut result = Ok(());
    if let Some(interface) = &changes.trusted_interface {
        if let Err(err) = iface::validate_name(interface) {
            result = Err(err);
        } else if firewalld_text(&["--get-zone-of-interface", interface])
            .await
            .as_deref()
            == Some("trusted")
        {
            let change = Change::Firewalld {
                previous: changes.previous_zone.clone(),
            };
            commands.extend(
                undo_commands(interface, &change)
                    .into_iter()
                    .map(|(_, a, _)| a),
            );
        }
    }
    for args in commands {
        match checked("firewall-cmd", &args).await {
            Ok(()) => tracing::info!(
                change = args.join(" "),
                "firewalld: an earlier run's change taken out"
            ),
            Err(err) => {
                tracing::warn!(%err, "firewalld: an earlier run's change could not be taken out");
                if result.is_ok() {
                    result = Err(err);
                }
            }
        }
    }
    result
}

/// Whether `firewall-cmd` runs with `args` and succeeds (for a query: answers yes).
async fn succeeds(args: &[String]) -> bool {
    run("firewall-cmd", args)
        .await
        .is_ok_and(|o| o.status.success())
}

/// A command that undoes a change: the tool, its arguments, and for firewalld the query
/// (`firewall-cmd` arguments) that answers yes while the change is still there.
type Undo = (&'static str, Vec<String>, Option<Vec<String>>);

/// The command that stops admitting `peer`, if it was admitted.
fn peer_undo(interface: &str, change: &Change, peer: IpAddr) -> Option<Undo> {
    match change {
        Change::FirewalldPort { peers, .. } if peers.contains(&peer) => {
            let source = peer.to_string();
            Some((
                "firewall-cmd",
                source_args("--remove-source", &source),
                Some(source_args("--query-source", &source)),
            ))
        }
        Change::IptablesPort { peers, .. } if peers.contains(&peer) => Some((
            family_tool(peer),
            peer_rule_args("-D", interface, peer),
            None,
        )),
        _ => None,
    }
}

/// The commands that undo `change` on `interface`, in order (phones before the port).
fn undo_commands(interface: &str, change: &Change) -> Vec<Undo> {
    match change {
        Change::Firewalld { previous } => vec![(
            "firewall-cmd",
            match previous {
                Some(zone) => vec![
                    format!("--zone={zone}"),
                    format!("--change-interface={interface}"),
                ],
                None => vec![
                    "--zone=trusted".into(),
                    format!("--remove-interface={interface}"),
                ],
            },
            Some(vec![
                "--zone=trusted".into(),
                format!("--query-interface={interface}"),
            ]),
        )],
        Change::Iptables { tools } => tools
            .iter()
            .map(|tool| (*tool, rule_args("-D", interface), None))
            .collect(),
        Change::FirewalldPort {
            zone,
            port,
            opened,
            peers,
        } => peers
            .iter()
            .filter_map(|peer| peer_undo(interface, change, *peer))
            .chain(opened.then(|| {
                (
                    "firewall-cmd",
                    port_args(zone, "--remove-port", *port),
                    Some(port_args(zone, "--query-port", *port)),
                )
            }))
            .collect(),
        Change::IptablesPort { tools, port, peers } => peers
            .iter()
            .filter_map(|peer| peer_undo(interface, change, *peer))
            .chain(
                tools
                    .iter()
                    .map(|tool| (*tool, port_rule_args("-D", interface, *port), None)),
            )
            .collect(),
    }
}

/// Runs `tool` with `args`, which undo a change. When that fails, `query` (for firewalld)
/// asks whether the change is still there: firewalld drops its run-time changes when it
/// reloads, restarts or stops, and a change that is gone has nothing left to undo
/// (`firewall-cmd` refuses to take out an interface or a source that is not in the zone).
async fn undo_one(tool: &str, args: &[String], query: Option<&[String]>) -> Result<()> {
    let result = checked(tool, args).await;
    if let (Err(err), Some(query)) = (&result, query)
        && !succeeds(query).await
    {
        tracing::debug!(%err, "firewalld: the change was gone already");
        return Ok(());
    }
    result
}

/// Runs the commands that undo `change` on `interface`, logging failures: what an
/// [`FirewallHole::open`] or [`FirewallHole::open_port`] that failed part way had done.
async fn undo(interface: &str, change: &Change) {
    for (tool, args, _) in undo_commands(interface, change) {
        if let Err(err) = checked(tool, &args).await {
            tracing::warn!(%err, "firewall: undoing a change that was not completed");
        }
    }
}

/// `INPUT` rule arguments: `action` (`-I` inserts at the top, `-D` deletes) for `matches`,
/// tagged with [`RULE_COMMENT`], accepting.
fn input_rule(action: &str, matches: &[&str]) -> Vec<String> {
    let mut args = vec![action.to_owned(), "INPUT".to_owned()];
    if action == "-I" {
        args.push("1".to_owned());
    }
    args.extend(matches.iter().map(|m| (*m).to_owned()));
    args.extend(["-m", "comment", "--comment", RULE_COMMENT, "-j", "ACCEPT"].map(str::to_owned));
    args
}

fn rule_args(action: &str, interface: &str) -> Vec<String> {
    input_rule(action, &["-i", interface])
}

fn port_rule_args(action: &str, interface: &str, port: u16) -> Vec<String> {
    input_rule(
        action,
        &["-i", interface, "-p", "tcp", "--dport", &port.to_string()],
    )
}

fn peer_rule_args(action: &str, interface: &str, peer: IpAddr) -> Vec<String> {
    input_rule(action, &["-i", interface, "-s", &peer.to_string()])
}

/// `firewall-cmd` arguments for `port`/tcp in `zone`: `--add-port`, `--remove-port` or
/// `--query-port`.
fn port_args(zone: &str, action: &str, port: u16) -> Vec<String> {
    vec![format!("--zone={zone}"), format!("{action}={port}/tcp")]
}

/// `firewall-cmd` arguments for `source` in the `trusted` zone: `--add-source`,
/// `--remove-source` or `--query-source`.
fn source_args(action: &str, source: &str) -> Vec<String> {
    vec!["--zone=trusted".to_owned(), format!("{action}={source}")]
}

/// IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`, as a dual-stack socket reports IPv4
/// peers) as plain IPv4.
fn canonical(peer: IpAddr) -> IpAddr {
    match peer {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(peer, IpAddr::V4),
        IpAddr::V4(_) => peer,
    }
}

fn family_tool(peer: IpAddr) -> &'static str {
    match peer {
        IpAddr::V4(_) => "iptables",
        IpAddr::V6(_) => "ip6tables",
    }
}

/// Delete commands for the rules in `listing` (the output of `iptables -S INPUT`) that this
/// module inserted on `interface`: `-A INPUT` lines with `-i <interface>` and the
/// [`RULE_COMMENT`] comment. Lines with quoted arguments are skipped (ours have none).
fn leftover_rules(listing: &str, interface: &str) -> Vec<Vec<String>> {
    listing
        .lines()
        .filter(|line| !line.contains('"'))
        .filter_map(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let has = |pair: [&str; 2]| tokens.windows(2).any(|w| w == pair);
            let ours = tokens.get(..2) == Some(&["-A", "INPUT"][..])
                && has(["-i", interface])
                && has(["--comment", RULE_COMMENT]);
            ours.then(|| {
                std::iter::once("-D")
                    .chain(tokens[1..].iter().copied())
                    .map(str::to_owned)
                    .collect()
            })
        })
        .collect()
}

async fn firewalld_running() -> bool {
    run("firewall-cmd", &["--state"])
        .await
        .is_ok_and(|o| o.status.success())
}

/// The trimmed output of a successful `firewall-cmd` query, if not empty.
async fn firewalld_text(args: &[&str]) -> Option<String> {
    run("firewall-cmd", args)
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// The firewalld zone `interface`'s traffic is in: its own, or else the default zone.
async fn interface_zone(interface: &str) -> Option<String> {
    match firewalld_text(&["--get-zone-of-interface", interface]).await {
        Some(zone) => Some(zone),
        None => firewalld_text(&["--get-default-zone"]).await,
    }
}

/// `tool`'s `INPUT` chain in `-S` form; `None` if the tool is not installed, or is but
/// cannot list it (logged: no permission, the xtables lock held past [`XTABLES_WAIT`], no
/// kernel support). Listing changes nothing.
async fn input_listing(tool: &str) -> Option<String> {
    const ARGS: [&str; 2] = ["-S", "INPUT"];
    let err = match run(tool, &ARGS).await {
        Ok(output) if output.status.success() => {
            return Some(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => Error::io(format!("running {tool}"), err),
        Ok(output) => command_error(tool, &ARGS, &output),
    };
    tracing::warn!(
        tool,
        %err,
        "installed but not usable; the firewall is left as it is, which may keep phones out"
    );
    None
}

/// The host's nftables chain that drops what the receiver admits on `interface` in
/// firewalld or iptables, named `table <family> <name>, chain <name>`; `None` when there is
/// none, or when `nft` is not installed or cannot list the rules (it needs `CAP_NET_ADMIN`).
/// `firewalld`: firewalld runs, so the receiver opens it rather than iptables.
///
/// A packet must pass every base chain on the input hook, and an accept ends only the chain
/// it is in (with the chains that jumped there): a firewalld zone, or the receiver's rule at
/// the top of iptables-nft's `INPUT` chain, does not override another table's drop. The
/// chains the receiver opens are left out: without firewalld, iptables-nft's `INPUT` (`ip`
/// and `ip6` table `filter`); with it, firewalld's own table (`inet firewalld`), and
/// iptables-nft's `INPUT` only where firewalld's iptables backend keeps its zones there (its
/// `INPUT_direct` chain is in the same table). Each other input chain of an `ip`, `ip6` or
/// `inet` table that is not dormant is followed for all of the interface's traffic: rules
/// that match nothing but the interface (`iifname` or `iif`, by name, wildcard, set, negated
/// or by verdict map), apart from counters and logging, decide it, and a `jump` or `goto` is
/// followed into its chain. Rules that match only some of the traffic (a port, an address,
/// `ct state`, a rate limit) are passed over: a chain that drops by policy is reported even
/// if its rules happen to accept what the phone sends.
pub fn nftables_blocks_inbound(interface: &str, firewalld: bool) -> Option<String> {
    let output = command("nft")
        .args(NFT_LIST)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    dropping_chain(&output.stdout, interface, firewalld)
}

/// [`nftables_blocks_inbound`], run without blocking.
async fn nftables_drop(interface: &str, firewalld: bool) -> Option<String> {
    let output = run("nft", &NFT_LIST).await.ok()?;
    if !output.status.success() {
        return None;
    }
    dropping_chain(&output.stdout, interface, firewalld)
}

/// The ruleset in JSON (libnftables-json(5)).
const NFT_LIST: [&str; 3] = ["-j", "list", "ruleset"];

/// Logs that `chain` (from [`nftables_blocks_inbound`]) drops what the receiver admits on
/// `interface`.
fn warn_nftables_drop(interface: &str, chain: &str) {
    tracing::warn!(
        interface,
        chain,
        "the host's nftables rules drop inbound traffic on the interface, and the receiver \
         does not open them (it opens firewalld while firewalld runs, or else iptables, and \
         neither overrides a drop in another table); phones may not connect until those \
         rules accept traffic on {interface}"
    );
}

/// The input chain in `listing` (the output of `nft -j list ruleset`) that drops what the
/// receiver admits on `interface`; see [`nftables_blocks_inbound`].
fn dropping_chain(listing: &[u8], interface: &str, firewalld: bool) -> Option<String> {
    let listing: serde_json::Value = serde_json::from_slice(listing)
        .inspect_err(|err| tracing::debug!(%err, "nft listed rules that are not JSON"))
        .ok()?;
    let ruleset = Ruleset::read(listing.get("nftables")?.as_array()?);
    let mut known = HashMap::new();
    ruleset.chains.iter().enumerate().find_map(|(at, chain)| {
        let iptables_input = matches!(chain.family, "ip" | "ip6")
            && chain.table == "filter"
            && chain.name == "INPUT";
        let receivers = if firewalld {
            chain.table == "firewalld"
                || (iptables_input
                    && ruleset
                        .index
                        .contains_key(&(chain.family, chain.table, "INPUT_direct")))
        } else {
            iptables_input
        };
        let filters = matches!(chain.family, "ip" | "ip6" | "inet")
            && chain.hook == Some("input")
            && !ruleset.dormant.contains(&(chain.family, chain.table));
        if receivers || !filters {
            return None;
        }
        let drops = match ruleset.outcome(at, interface, &mut known, 0) {
            Outcome::Accept => false,
            Outcome::Drop => true,
            Outcome::Continue => chain.policy_drop,
        };
        drops.then(|| {
            format!(
                "table {} {}, chain {}",
                chain.family, chain.table, chain.name
            )
        })
    })
}

/// How deep jumps are followed: the kernel's limit (`NFT_JUMP_STACK_SIZE`).
const JUMP_DEPTH: usize = 16;

/// What an `nft -j list ruleset` listing holds, as far as input chains need it.
#[derive(Default)]
struct Ruleset<'a> {
    /// Tables whose chains do not run (`flags dormant`), by family and name.
    dormant: Vec<(&'a str, &'a str)>,
    /// Every chain, in listing order.
    chains: Vec<Chain<'a>>,
    /// Each chain's position in `chains`, by family, table and name.
    index: HashMap<(&'a str, &'a str, &'a str), usize>,
    /// The elements of each named set and map, by family, table and name.
    sets: HashMap<(&'a str, &'a str, &'a str), &'a [serde_json::Value]>,
}

struct Chain<'a> {
    family: &'a str,
    table: &'a str,
    name: &'a str,
    /// The hook of a base chain.
    hook: Option<&'a str>,
    policy_drop: bool,
    /// Each rule's statements.
    rules: Vec<&'a [serde_json::Value]>,
}

/// What a chain does with all of an interface's traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Accept,
    Drop,
    /// Neither: on to the next rule after a jump, or the policy of a base chain.
    Continue,
}

/// A rule's verdict.
enum Action<'a> {
    Accept,
    /// Drop or reject.
    Drop,
    Return,
    Jump(&'a str),
    Goto(&'a str),
}

impl<'a> Ruleset<'a> {
    fn read(items: &'a [serde_json::Value]) -> Self {
        use serde_json::Value;
        let text = |object: &'a Value, key: &str| object.get(key).and_then(Value::as_str);
        let named = |object: &'a Value, table: &str| {
            Some((
                text(object, "family")?,
                text(object, table)?,
                text(object, "name")?,
            ))
        };
        let mut ruleset = Self::default();
        for item in items {
            if let Some(table) = item.get("table") {
                let flags = table.get("flags");
                let dormant = flags.and_then(Value::as_str) == Some("dormant")
                    || flags
                        .and_then(Value::as_array)
                        .is_some_and(|f| f.iter().any(|f| f.as_str() == Some("dormant")));
                if dormant
                    && let (Some(family), Some(name)) = (text(table, "family"), text(table, "name"))
                {
                    ruleset.dormant.push((family, name));
                }
            } else if let Some(chain) = item.get("chain")
                && let Some((family, table, name)) = named(chain, "table")
            {
                ruleset
                    .index
                    .insert((family, table, name), ruleset.chains.len());
                ruleset.chains.push(Chain {
                    family,
                    table,
                    name,
                    hook: text(chain, "hook"),
                    policy_drop: text(chain, "policy") == Some("drop"),
                    rules: Vec::new(),
                });
            } else if let Some(set) = item.get("set").or_else(|| item.get("map"))
                && let Some(key) = named(set, "table")
            {
                let elements = set.get("elem").and_then(Value::as_array);
                ruleset
                    .sets
                    .insert(key, elements.map_or(&[][..], Vec::as_slice));
            }
        }
        // Rules after every chain, wherever the listing puts them.
        for rule in items.iter().filter_map(|item| item.get("rule")) {
            let (Some(family), Some(table), Some(chain), Some(expr)) = (
                text(rule, "family"),
                text(rule, "table"),
                text(rule, "chain"),
                rule.get("expr").and_then(Value::as_array),
            ) else {
                continue;
            };
            if let Some(&at) = ruleset.index.get(&(family, table, chain)) {
                ruleset.chains[at].rules.push(expr);
            }
        }
        ruleset
    }

    /// What chain `at` does with all of `interface`'s traffic, following jumps `depth`
    /// deep so far. `known` keeps each chain's outcome; a chain being followed counts as
    /// [`Outcome::Continue`] there, so a loop (which nft refuses) ends.
    fn outcome(
        &self,
        at: usize,
        interface: &str,
        known: &mut HashMap<usize, Outcome>,
        depth: usize,
    ) -> Outcome {
        if let Some(&outcome) = known.get(&at) {
            return outcome;
        }
        if depth > JUMP_DEPTH {
            return Outcome::Continue;
        }
        known.insert(at, Outcome::Continue);
        let chain = &self.chains[at];
        let follow = |target: &str, known: &mut HashMap<usize, Outcome>| {
            self.index
                .get(&(chain.family, chain.table, target))
                .map_or(Outcome::Continue, |&next| {
                    self.outcome(next, interface, known, depth + 1)
                })
        };
        let mut outcome = Outcome::Continue;
        for rule in &chain.rules {
            outcome = match self.action(chain, rule, interface) {
                None => continue,
                Some(Action::Accept) => Outcome::Accept,
                Some(Action::Drop) => Outcome::Drop,
                Some(Action::Return) => Outcome::Continue,
                Some(Action::Jump(target)) => match follow(target, known) {
                    Outcome::Continue => continue,
                    decided => decided,
                },
                // What falls through the chain gone to ends this one too.
                Some(Action::Goto(target)) => follow(target, known),
            };
            break;
        }
        known.insert(at, outcome);
        outcome
    }

    /// The verdict `rule` (its statements, in `chain`) gives all of `interface`'s traffic;
    /// `None` when it matches only some of that traffic or none of it, or is not
    /// understood.
    fn action(
        &self,
        chain: &Chain<'a>,
        rule: &'a [serde_json::Value],
        interface: &str,
    ) -> Option<Action<'a>> {
        use serde_json::Value;
        let on_interface = |key: Option<&Value>| {
            matches!(
                key.and_then(|k| k.get("meta")?.get("key")?.as_str()),
                Some("iifname" | "iif")
            )
        };
        for statement in rule {
            let (kind, body) = only_entry(statement)?;
            match kind {
                "counter" | "log" => {}
                // iptables-nft's `-m comment`, and its `-j REJECT`, which nft lists as an
                // iptables target.
                "xt" if body.get("name").and_then(Value::as_str) == Some("comment") => {}
                "xt" if body.get("type").and_then(Value::as_str) == Some("target")
                    && body.get("name").and_then(Value::as_str) == Some("REJECT") =>
                {
                    return Some(Action::Drop);
                }
                "match" if on_interface(body.get("left")) => {
                    let names = self.elements(chain, body.get("right")?)?;
                    let named = names
                        .iter()
                        .filter_map(element_name)
                        .any(|name| names_interface(name, interface));
                    let matches = match body.get("op")?.as_str()? {
                        "==" | "in" => named,
                        "!=" => !named,
                        _ => return None,
                    };
                    if !matches {
                        return None;
                    }
                }
                "vmap" if on_interface(body.get("key")) => {
                    // Entries such as `["wlan0", {"jump": {"target": "wifi"}}]`; an interface
                    // without one is not matched.
                    let entries = self.elements(chain, body.get("data")?)?;
                    let verdict = entries.iter().find_map(|entry| {
                        let [key, verdict] = entry.as_array()?.as_slice() else {
                            return None;
                        };
                        let named =
                            element_name(key).is_some_and(|n| names_interface(n, interface));
                        named.then_some(verdict)
                    })?;
                    let (kind, body) = only_entry(verdict)?;
                    return verdict_action(kind, body);
                }
                _ => return verdict_action(kind, body),
            }
        }
        None
    }

    /// The elements `value` names: an anonymous set (`{"set": [...]}`), a named set or
    /// map of `chain`'s table (`"@name"`), or one value.
    fn elements(
        &self,
        chain: &Chain<'a>,
        value: &'a serde_json::Value,
    ) -> Option<&'a [serde_json::Value]> {
        match value.as_str() {
            Some(text) => match text.strip_prefix('@') {
                Some(set) => self.sets.get(&(chain.family, chain.table, set)).copied(),
                None => Some(std::slice::from_ref(value)),
            },
            None => value.get("set")?.as_array().map(Vec::as_slice),
        }
    }
}

/// The one key and its value of a JSON object such as `{"accept": null}`.
fn only_entry(value: &serde_json::Value) -> Option<(&str, &serde_json::Value)> {
    let object = value.as_object()?;
    let mut entries = object.iter();
    let (kind, body) = entries.next()?;
    entries.next().is_none().then_some((kind.as_str(), body))
}

/// The verdict statement `kind` (with its `body`); `None` for any other statement.
fn verdict_action<'a>(kind: &str, body: &'a serde_json::Value) -> Option<Action<'a>> {
    let target = || body.get("target")?.as_str();
    Some(match kind {
        "accept" => Action::Accept,
        "drop" | "reject" => Action::Drop,
        "return" => Action::Return,
        "jump" => Action::Jump(target()?),
        "goto" => Action::Goto(target()?),
        _ => return None,
    })
}

/// A set element as text: `"wlan0"`, or one with options (`{"elem": {"val": "wlan0"}}`).
fn element_name(element: &serde_json::Value) -> Option<&str> {
    element
        .as_str()
        .or_else(|| element.get("elem")?.get("val")?.as_str())
}

/// Whether nft's interface name `name` names `interface`: the same, or a wildcard
/// (`wl*`, every name that starts with `wl`).
fn names_interface(name: &str, interface: &str) -> bool {
    match name.strip_suffix('*') {
        Some(prefix) if !prefix.ends_with('\\') => interface.starts_with(prefix),
        _ => name == interface,
    }
}

/// Removes the rules a run that crashed left on `interface` (in `listing`, from
/// [`input_listing`]), whichever mode it ran in: the access point's rule, or a shared
/// network's port and phone rules.
async fn remove_leftovers(tool: &str, listing: &str, interface: &str) {
    for args in leftover_rules(listing, interface) {
        if let Err(err) = checked(tool, &args).await {
            tracing::warn!(tool, %err, "could not remove a rule left by an earlier run");
        }
    }
}

/// [`remove_leftovers`] in iptables and ip6tables, for a hole opened in firewalld: a run
/// that was killed while its hole held iptables rules (firewalld started under it, or only
/// after the run) left them, and firewalld's nftables backend keeps them. A tool that is
/// not installed or cannot list its chain is passed over without a word, since firewalld is
/// what the receiver opens.
async fn remove_iptables_leftovers(interface: &str) {
    for tool in ["iptables", "ip6tables"] {
        if let Ok(output) = run(tool, &["-S", "INPUT"]).await
            && output.status.success()
        {
            let listing = String::from_utf8_lossy(&output.stdout);
            remove_leftovers(tool, &listing, interface).await;
        }
    }
}

/// The program to run for `tool`: the first executable `tool` in `PATH`, then in the sbin
/// directories, which Debian leaves out of a normal user's `PATH` ([`program::locate`]);
/// the bare name if there is none, which then fails to run as not found; in tests, a fake.
fn program(tool: &str) -> std::ffi::OsString {
    #[cfg(test)]
    if let Some(dir) = tests::FAKE_TOOLS.with(|dir| dir.borrow().clone()) {
        return dir.join(tool).into_os_string();
    }
    program::locate(tool).map_or_else(|| tool.into(), PathBuf::into_os_string)
}

/// The command that runs `tool`, before its own arguments ([`XTABLES_WAIT`] for iptables
/// and ip6tables).
fn command(tool: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program(tool));
    if matches!(tool, "iptables" | "ip6tables") {
        command.arg(XTABLES_WAIT);
    }
    command
}

async fn run<S: AsRef<OsStr>>(tool: &str, args: &[S]) -> std::io::Result<Output> {
    Command::from(command(tool))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
}

async fn checked<S: AsRef<OsStr>>(tool: &str, args: &[S]) -> Result<()> {
    let output = run(tool, args)
        .await
        .map_err(|e| Error::io(format!("running {tool}"), e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(command_error(tool, args, &output))
    }
}

/// The error for `tool` `args` that ran and failed with `output`.
fn command_error<S: AsRef<OsStr>>(tool: &str, args: &[S], output: &Output) -> Error {
    let line = std::iter::once(tool.to_owned())
        .chain(
            args.iter()
                .map(|a| a.as_ref().to_string_lossy().into_owned()),
        )
        .collect::<Vec<_>>()
        .join(" ");
    Error::Command {
        command: line,
        detail: format!(
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Duration;

    use super::*;

    const PHONE_V4: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    const PHONE_V6: IpAddr =
        IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0x1c2, 0x3ff, 0xfe04, 0x506));

    thread_local! {
        /// The directory of fake tools that [`program`] runs on this thread.
        pub(super) static FAKE_TOOLS: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// A fake iptables / ip6tables that keeps its `INPUT` chain in `<tool>.rules` beside
    /// itself, in `-S` form: `-S` lists it, `-I INPUT 1 <rule>` puts the rule first, and
    /// `-D INPUT <rule>` removes its first copy or fails. A command line that matches the
    /// shell pattern in `<tool>.fail` fails. Like legacy iptables, it first takes the
    /// xtables lock (`xtables.lock` beside it, after touching `lock-tried`):
    /// `--wait=<seconds>` waits for it, and without it a lock someone else holds fails
    /// with status 4.
    const FAKE_IPTABLES: &str = r#"#!/bin/sh
tool=$(basename "$0")
dir=$(dirname "$0")
rules="$dir/$tool.rules"
touch "$rules" "$dir/lock-tried"
exec 9>>"$dir/xtables.lock"
case "$1" in
  --wait=*) flock -w "${1#--wait=}" 9 || exit 4; shift ;;
  *) flock -n 9 || { echo "Another app is currently holding the xtables lock." >&2; exit 4; } ;;
esac
if [ -f "$dir/$tool.fail" ]; then
  pattern=$(cat "$dir/$tool.fail")
  case "$*" in $pattern) echo "$tool: refused" >&2; exit 1 ;; esac
fi
case "$1" in
  -S) echo "-P INPUT ACCEPT"; cat "$rules" ;;
  -I) shift 3; { echo "-A INPUT $*"; cat "$rules"; } > "$rules.new"; mv "$rules.new" "$rules" ;;
  -D) shift 2; spec="-A INPUT $*"; found=""; : > "$rules.new"
      while IFS= read -r line; do
        if [ -z "$found" ] && [ "$line" = "$spec" ]; then found=1
        else printf '%s\n' "$line" >> "$rules.new"; fi
      done < "$rules"
      mv "$rules.new" "$rules"
      [ -n "$found" ] || exit 1 ;;
  *) exit 2 ;;
esac
"#;

    /// A fake firewall-cmd. firewalld runs while `firewalld.running` is beside it (else it
    /// exits 252, as firewall-cmd does then), with its run-time configuration in
    /// `firewalld.rules`, one `<zone> <interface|port|source> <value>` line each, and its
    /// default zone in `firewalld.default` (`public` without it). It takes `--zone=<zone>`
    /// first, then one of the options the module uses. Each command line is appended to
    /// `firewall-cmd.log`; one that matches the shell pattern in `firewall-cmd.fail` fails.
    /// As firewall-cmd 2.3.1 does, it refuses to remove an interface or a source that is
    /// not in the zone (`UNKNOWN_INTERFACE`, `ZONE_CONFLICT`, `UNKNOWN_SOURCE`) and to add a
    /// source another zone has (`ZONE_CONFLICT`), and removes a port that is not open with
    /// only a warning.
    const FAKE_FIREWALL_CMD: &str = r#"#!/bin/sh
dir=$(dirname "$0")
rules="$dir/firewalld.rules"
[ -f "$dir/firewalld.running" ] || { echo "FirewallD is not running" >&2; exit 252; }
touch "$rules"
echo "$*" >> "$dir/firewall-cmd.log"
if [ -f "$dir/firewall-cmd.fail" ]; then
  pattern=$(cat "$dir/firewall-cmd.fail")
  case "$*" in $pattern) echo "Error: refused" >&2; exit 1 ;; esac
fi
zone=public
case "$1" in --zone=*) zone=${1#--zone=}; shift ;; esac
keep() { grep -v -x -F "$1" "$rules" > "$rules.new"; mv "$rules.new" "$rules"; }
# The zone that has interface or source $2 ($1 is the kind), if any.
zone_of() { awk -v k="$1" -v v="$2" '$2 == k && $3 == v { print $1; exit }' "$rules"; }
case "$1" in
  --state) echo running ;;
  --get-default-zone) cat "$dir/firewalld.default" 2>/dev/null || echo public ;;
  --get-zone-of-interface)
    found=$(zone_of interface "$2")
    [ -n "$found" ] || { echo "no zone"; exit 2; }
    echo "$found" ;;
  --change-interface=*)
    awk -v i="${1#*=}" '!($2 == "interface" && $3 == i)' "$rules" > "$rules.new"
    mv "$rules.new" "$rules"; echo "$zone interface ${1#*=}" >> "$rules" ;;
  --remove-interface=*)
    found=$(zone_of interface "${1#*=}")
    [ -n "$found" ] || { echo "Error: UNKNOWN_INTERFACE" >&2; exit 17; }
    [ "$found" = "$zone" ] || { echo "Error: ZONE_CONFLICT" >&2; exit 18; }
    keep "$zone interface ${1#*=}" ;;
  --add-source=*)
    found=$(zone_of source "${1#*=}")
    [ -z "$found" ] || [ "$found" = "$zone" ] || { echo "Error: ZONE_CONFLICT" >&2; exit 18; }
    [ -n "$found" ] || echo "$zone source ${1#*=}" >> "$rules" ;;
  --remove-source=*)
    [ "$(zone_of source "${1#*=}")" = "$zone" ] || { echo "Error: UNKNOWN_SOURCE" >&2; exit 30; }
    keep "$zone source ${1#*=}" ;;
  --add-*=*) kind=${1%%=*}; line="$zone ${kind#--add-} ${1#*=}"
    grep -q -x -F "$line" "$rules" || echo "$line" >> "$rules" ;;
  --remove-*=*) kind=${1%%=*}; keep "$zone ${kind#--remove-} ${1#*=}" ;;
  --query-*=*) kind=${1%%=*}
    if grep -q -x -F "$zone ${kind#--query-} ${1#*=}" "$rules"; then echo yes; else echo no; exit 1; fi ;;
  *) exit 2 ;;
esac
"#;

    /// Fake iptables, ip6tables and firewall-cmd (firewalld not running until
    /// [`FakeTools::firewalld`]) in a new directory, run instead of the real ones on this
    /// thread until dropped.
    struct FakeTools {
        dir: PathBuf,
    }

    impl FakeTools {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("carplay-net-firewall-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for (tool, script) in [
                ("iptables", FAKE_IPTABLES),
                ("ip6tables", FAKE_IPTABLES),
                ("firewall-cmd", FAKE_FIREWALL_CMD),
            ] {
                let path = dir.join(tool);
                std::fs::write(&path, script).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            FAKE_TOOLS.with(|fake| *fake.borrow_mut() = Some(dir.clone()));
            Self { dir }
        }

        /// `tool`'s `INPUT` rules, in `-S` form.
        fn rules(&self, tool: &str) -> Vec<String> {
            std::fs::read_to_string(self.dir.join(format!("{tool}.rules")))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        fn set_rules(&self, tool: &str, rules: &[&str]) {
            let text: String = rules.iter().flat_map(|rule| [rule, "\n"]).collect();
            std::fs::write(self.dir.join(format!("{tool}.rules")), text).unwrap();
        }

        /// Holds the xtables lock, as another program would, until a fake has tried to take
        /// it; lets it go 100 ms later. Join the handle to wait for that.
        fn hold_lock_until_tried(&self) -> std::thread::JoinHandle<()> {
            let tried = self.dir.join("lock-tried");
            let _ = std::fs::remove_file(&tried);
            let lock = std::fs::File::create(self.dir.join("xtables.lock")).unwrap();
            lock.lock().unwrap();
            std::thread::spawn(move || {
                for _ in 0..500 {
                    if tried.exists() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_millis(100));
                drop(lock);
            })
        }

        /// Makes `tool` fail the command lines that match `pattern` (none for `None`).
        fn fail(&self, tool: &str, pattern: Option<&str>) {
            let path = self.dir.join(format!("{tool}.fail"));
            match pattern {
                Some(pattern) => std::fs::write(path, pattern).unwrap(),
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }

        /// Starts the fake firewalld with `rules` and `default_zone`, or reloads it to
        /// them (what is not in them is dropped, as a reload drops run-time changes).
        fn firewalld(&self, rules: &[&str], default_zone: &str) {
            std::fs::write(self.dir.join("firewalld.running"), "").unwrap();
            std::fs::write(self.dir.join("firewalld.default"), default_zone).unwrap();
            let text: String = rules.iter().flat_map(|rule| [rule, "\n"]).collect();
            std::fs::write(self.dir.join("firewalld.rules"), text).unwrap();
        }

        /// The fake firewalld's run-time configuration, sorted.
        fn firewalld_rules(&self) -> Vec<String> {
            let mut rules: Vec<String> = std::fs::read_to_string(self.dir.join("firewalld.rules"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect();
            rules.sort();
            rules
        }

        /// The firewall-cmd command lines run since the last call.
        fn firewall_cmd_log(&self) -> Vec<String> {
            let path = self.dir.join("firewall-cmd.log");
            let log = std::fs::read_to_string(&path).unwrap_or_default();
            let _ = std::fs::remove_file(path);
            log.lines().map(str::to_owned).collect()
        }
    }

    impl Drop for FakeTools {
        fn drop(&mut self) {
            FAKE_TOOLS.with(|fake| fake.borrow_mut().take());
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Every scenario is in this one test, so the fakes are written once, before anything
    /// runs them (a script that is open for writing while another thread forks cannot be
    /// run: `ETXTBSY`).
    #[tokio::test]
    async fn rules_are_removed_on_close_and_when_opening_fails() {
        const NONE: [&str; 0] = [];
        let fakes = FakeTools::new();
        let tools = ["iptables", "ip6tables"];
        let ap_rule = "-A INPUT -i wlan0 -m comment --comment carplay-receiver -j ACCEPT";

        // A crashed run's copies give way to one rule per tool, removed on close.
        fakes.set_rules("iptables", &[ap_rule, ap_rule]);
        let hole = FirewallHole::open("wlan0", |_| {}).await.unwrap().unwrap();
        for tool in tools {
            assert_eq!(fakes.rules(tool), [ap_rule], "{tool}");
        }
        hole.close().await.unwrap();
        for tool in tools {
            assert_eq!(fakes.rules(tool), NONE, "{tool}");
        }

        // A shared-network run on the same interface crashed: its port and phone rules go
        // too. Another interface's rule (another receiver) and the user's own stay.
        let other = "-A INPUT -i enp2s0 -m comment --comment carplay-receiver -j ACCEPT";
        let users = "-A INPUT -i wlan0 -p tcp -m tcp --dport 22 -j ACCEPT";
        let port = "-A INPUT -i wlan0 -p tcp -m tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT";
        fakes.set_rules(
            "iptables",
            &[
                port,
                "-A INPUT -s 192.168.1.50/32 -i wlan0 -m comment --comment carplay-receiver -j ACCEPT",
                other,
                users,
            ],
        );
        fakes.set_rules("ip6tables", &[port]);
        let hole = FirewallHole::open("wlan0", |_| {}).await.unwrap().unwrap();
        assert_eq!(fakes.rules("iptables"), [ap_rule, other, users]);
        assert_eq!(fakes.rules("ip6tables"), [ap_rule]);
        hole.close().await.unwrap();
        assert_eq!(fakes.rules("iptables"), [other, users]);
        assert_eq!(fakes.rules("ip6tables"), NONE);
        fakes.set_rules("iptables", &[]);

        // Legacy iptables while another program holds the xtables lock for a moment: the
        // tools wait for it, so neither counts as missing nor leaves its rule behind.
        let release = fakes.hold_lock_until_tried();
        let hole = FirewallHole::open("wlan0", |_| {}).await.unwrap().unwrap();
        release.join().unwrap();
        for tool in tools {
            assert_eq!(fakes.rules(tool), [ap_rule], "{tool}");
        }
        let release = fakes.hold_lock_until_tried();
        hole.close().await.unwrap();
        release.join().unwrap();
        for tool in tools {
            assert_eq!(fakes.rules(tool), NONE, "{tool}");
        }

        // iptables is installed but cannot list its chain (no permission, say): it is passed
        // over with a warning, and ip6tables still gets its rule.
        fakes.fail("iptables", Some("-S*"));
        let hole = FirewallHole::open("wlan0", |_| {}).await.unwrap().unwrap();
        assert_eq!(fakes.rules("iptables"), NONE);
        assert_eq!(fakes.rules("ip6tables"), [ap_rule]);
        hole.close().await.unwrap();
        assert_eq!(fakes.rules("ip6tables"), NONE);
        fakes.fail("iptables", None);

        // ip6tables refuses the rule: opening fails and takes iptables' rule out again.
        fakes.fail("ip6tables", Some("-I*"));
        assert!(FirewallHole::open("wlan0", |_| {}).await.is_err());
        assert!(
            FirewallHole::open_port("enp2s0", 7000, |_| {})
                .await
                .is_err()
        );
        for tool in tools {
            assert_eq!(fakes.rules(tool), NONE, "{tool}");
        }
        fakes.fail("ip6tables", None);

        // Shared network: the port, then each phone once. A released phone's rule goes at
        // once; the rest go when the hole is dropped without `close`.
        let mut hole = FirewallHole::open_port("enp2s0", 7000, |_| {})
            .await
            .unwrap()
            .unwrap();
        hole.admit(PHONE_V4).await.unwrap();
        hole.admit(PHONE_V4).await.unwrap();
        hole.admit(PHONE_V6).await.unwrap();
        assert_eq!(fakes.rules("iptables").len(), 2);
        assert_eq!(fakes.rules("ip6tables").len(), 2);
        hole.release(PHONE_V4).await.unwrap();
        assert_eq!(fakes.rules("iptables").len(), 1);
        drop(hole);
        for tool in tools {
            assert_eq!(fakes.rules(tool), NONE, "{tool}");
        }

        made_again_after_firewalld_reloads(&fakes).await;
    }

    /// The fake firewalld reloads while a hole is open, dropping its changes: `reapply`
    /// makes again what is missing, recorded as before.
    async fn made_again_after_firewalld_reloads(fakes: &FakeTools) {
        use std::sync::{Arc, Mutex};
        let recorded: Arc<Mutex<Option<FirewalldChanges>>> = Arc::default();
        let recorder = || {
            let recorded = recorded.clone();
            move |changes: Option<&FirewalldChanges>| {
                *recorded.lock().unwrap() = changes.cloned();
            }
        };
        let last = || recorded.lock().unwrap().clone();
        let changes = |log: Vec<String>| -> Vec<String> {
            log.into_iter()
                .filter(|line| !line.contains("--query-") && !line.contains("--get-"))
                .collect()
        };

        // The access point's interface, from `home`. With nothing missing, nothing is made.
        fakes.firewalld(&["home interface wlan0"], "public");
        let mut hole = FirewallHole::open("wlan0", recorder())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fakes.firewalld_rules(), ["trusted interface wlan0"]);
        let opened = last();
        fakes.firewall_cmd_log();
        hole.reapply().await.unwrap();
        assert_eq!(changes(fakes.firewall_cmd_log()), Vec::<String>::new());
        // A reload goes back to the permanent configuration.
        fakes.firewalld(&["home interface wlan0"], "public");
        hole.reapply().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["trusted interface wlan0"]);
        assert_eq!(last(), opened);
        hole.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["home interface wlan0"]);
        assert_eq!(last(), None);

        // A network shared with the host: the port in the default zone, and a phone.
        fakes.firewalld(&[], "public");
        let mut hole = FirewallHole::open_port("enp2s0", 7000, recorder())
            .await
            .unwrap()
            .unwrap();
        hole.admit(PHONE_V4).await.unwrap();
        let open = ["public port 7000/tcp", "trusted source 192.168.1.50"];
        assert_eq!(fakes.firewalld_rules(), open);
        let opened = last();
        fakes.firewalld(&[], "public");
        hole.reapply().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), open);
        assert_eq!(last(), opened);
        // A reload to a new default zone: the port follows the interface there.
        fakes.firewalld(&[], "home");
        hole.reapply().await.unwrap();
        assert_eq!(
            fakes.firewalld_rules(),
            ["home port 7000/tcp", "trusted source 192.168.1.50"]
        );
        assert_eq!(last().unwrap().port_zone.as_deref(), Some("home"));
        // To a zone where the port is open already: no longer the receiver's, and left
        // there on close. A change that fails is reported; the others are still made.
        fakes.firewalld(&["work port 7000/tcp"], "work");
        fakes.fail("firewall-cmd", Some("*--add-source*"));
        assert!(hole.reapply().await.is_err());
        fakes.fail("firewall-cmd", None);
        assert_eq!(
            last(),
            Some(FirewalldChanges {
                trusted_sources: vec![PHONE_V4],
                ..FirewalldChanges::default()
            })
        );
        hole.reapply().await.unwrap();
        assert_eq!(
            fakes.firewalld_rules(),
            ["trusted source 192.168.1.50", "work port 7000/tcp"]
        );
        hole.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["work port 7000/tcp"]);
        assert_eq!(last(), None);

        // The port open already in the interface's zone, which a reload changes: it is
        // opened in the new one, as the receiver's, and the other stays on close.
        fakes.firewalld(&["public port 7000/tcp"], "public");
        let mut hole = FirewallHole::open_port("enp2s0", 7000, recorder())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(last(), None);
        fakes.firewalld(&["public port 7000/tcp"], "home");
        hole.reapply().await.unwrap();
        assert_eq!(
            fakes.firewalld_rules(),
            ["home port 7000/tcp", "public port 7000/tcp"]
        );
        assert_eq!(
            last(),
            Some(FirewalldChanges {
                port_zone: Some("home".into()),
                port: Some(7000),
                ..FirewalldChanges::default()
            })
        );
        hole.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["public port 7000/tcp"]);
        assert_eq!(last(), None);

        // iptables makes nothing again, and hears no reloads.
        std::fs::remove_file(fakes.dir.join("firewalld.running")).unwrap();
        let mut hole = FirewallHole::open("wlan0", |_| {}).await.unwrap().unwrap();
        hole.reapply().await.unwrap();
        let wait = tokio::time::timeout(Duration::from_millis(50), hole.reloaded());
        assert!(wait.await.is_err());
        hole.close().await.unwrap();

        nothing_left_after_firewalld_drops_changes(fakes, &recorded).await;
    }

    /// firewalld drops the hole's changes (it reloads, restarts or stops) and the hole is
    /// closed, or a phone released, before they are made again: what is gone is not
    /// reported as left behind, and a released phone is not made again.
    async fn nothing_left_after_firewalld_drops_changes(
        fakes: &FakeTools,
        recorded: &std::sync::Arc<std::sync::Mutex<Option<FirewalldChanges>>>,
    ) {
        let recorder = || {
            let recorded = recorded.clone();
            move |changes: Option<&FirewalldChanges>| {
                *recorded.lock().unwrap() = changes.cloned();
            }
        };
        let last = || recorded.lock().unwrap().clone();

        // The access point's interface, from no zone: a reload, then close.
        fakes.firewalld(&[], "public");
        let hole = FirewallHole::open("wlan0", recorder())
            .await
            .unwrap()
            .unwrap();
        assert!(last().is_some());
        fakes.firewalld(&[], "public");
        hole.close().await.unwrap();
        assert_eq!(last(), None);

        // A shared network's port and phone: a reload, the phone's session ends, the hole
        // hears of the reload and closes.
        let mut hole = FirewallHole::open_port("enp2s0", 7000, recorder())
            .await
            .unwrap()
            .unwrap();
        hole.admit(PHONE_V4).await.unwrap();
        fakes.firewalld(&[], "public");
        hole.release(PHONE_V4).await.unwrap();
        assert_eq!(last().unwrap().trusted_sources, Vec::<IpAddr>::new());
        hole.reapply().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["public port 7000/tcp"]);
        hole.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), Vec::<String>::new());
        assert_eq!(last(), None);

        // firewalld stops, which drops them all.
        let mut hole = FirewallHole::open_port("enp2s0", 7000, recorder())
            .await
            .unwrap()
            .unwrap();
        hole.admit(PHONE_V4).await.unwrap();
        std::fs::remove_file(fakes.dir.join("firewalld.running")).unwrap();
        hole.close().await.unwrap();
        assert_eq!(last(), None);

        // What firewalld still has and refuses to take out is still reported, and stays
        // recorded.
        fakes.firewalld(&[], "public");
        let hole = FirewallHole::open("wlan0", recorder())
            .await
            .unwrap()
            .unwrap();
        fakes.fail("firewall-cmd", Some("*--remove-interface*"));
        assert!(hole.close().await.is_err());
        fakes.fail("firewall-cmd", None);
        assert_eq!(fakes.firewalld_rules(), ["trusted interface wlan0"]);
        assert!(last().is_some());
        std::fs::remove_file(fakes.dir.join("firewalld.running")).unwrap();

        *recorded.lock().unwrap() = None;
        firewalld_starting_under_iptables_holes(fakes, recorded).await;
    }

    /// firewalld starts while holes hold iptables rules: they are made in firewalld too, as
    /// with firewalld running from the start, and recorded; the iptables rules iptables
    /// still has (firewalld's nftables backend leaves them) are kept, and taken out on
    /// close, while those firewalld flushed (its iptables backend) are not looked for.
    async fn firewalld_starting_under_iptables_holes(
        fakes: &FakeTools,
        recorded: &std::sync::Arc<std::sync::Mutex<Option<FirewalldChanges>>>,
    ) {
        const NONE: [&str; 0] = [];
        let recorder = || {
            let recorded = recorded.clone();
            move |changes: Option<&FirewalldChanges>| {
                *recorded.lock().unwrap() = changes.cloned();
            }
        };
        let last = || recorded.lock().unwrap().clone();
        let stop = || {
            let _ = std::fs::remove_file(fakes.dir.join("firewalld.running"));
        };
        let ap_rule = "-A INPUT -i wlan0 -m comment --comment carplay-receiver -j ACCEPT";
        let port_rule = "-A INPUT -i enp2s0 -p tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT";
        let phone_rule = |peer: IpAddr| {
            format!("-A INPUT -i enp2s0 -s {peer} -m comment --comment carplay-receiver -j ACCEPT")
        };

        // The access point's: its rules stay (nftables backend).
        stop();
        let mut hole = FirewallHole::open("wlan0", recorder())
            .await
            .unwrap()
            .unwrap();
        hole.reapply().await.unwrap();
        assert_eq!(last(), None);
        fakes.firewalld(&["home interface wlan0"], "public");
        hole.reapply().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["trusted interface wlan0"]);
        assert_eq!(
            last(),
            Some(FirewalldChanges {
                trusted_interface: Some("wlan0".into()),
                previous_zone: Some("home".into()),
                ..FirewalldChanges::default()
            })
        );
        for tool in ["iptables", "ip6tables"] {
            assert_eq!(fakes.rules(tool), [ap_rule], "{tool}");
        }
        hole.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["home interface wlan0"]);
        for tool in ["iptables", "ip6tables"] {
            assert_eq!(fakes.rules(tool), NONE, "{tool}");
        }
        assert_eq!(last(), None);

        // A shared network's, with two phones: firewalld flushes iptables (its iptables
        // backend). Phones are then admitted and released in firewalld alone.
        stop();
        let mut hole = FirewallHole::open_port("enp2s0", 7000, recorder())
            .await
            .unwrap()
            .unwrap();
        hole.admit(PHONE_V4).await.unwrap();
        hole.admit(PHONE_V6).await.unwrap();
        fakes.firewalld(&[], "public");
        fakes.set_rules("iptables", &[]);
        fakes.set_rules("ip6tables", &[]);
        hole.reapply().await.unwrap();
        assert_eq!(
            fakes.firewalld_rules(),
            [
                "public port 7000/tcp",
                "trusted source 192.168.1.50",
                "trusted source fe80::1c2:3ff:fe04:506"
            ]
        );
        assert_eq!(
            last(),
            Some(FirewalldChanges {
                port_zone: Some("public".into()),
                port: Some(7000),
                trusted_sources: vec![PHONE_V4, PHONE_V6],
                ..FirewalldChanges::default()
            })
        );
        let other: IpAddr = "192.168.1.51".parse().unwrap();
        hole.admit(other).await.unwrap();
        hole.release(PHONE_V4).await.unwrap();
        assert_eq!(fakes.rules("iptables"), NONE);
        hole.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), NONE);
        assert_eq!(fakes.rules("iptables"), NONE);
        assert_eq!(last(), None);

        // Again with the rules kept (nftables backend), and the first phone trusted in
        // firewalld already: that one is not the receiver's there, but its iptables rule
        // is. Phones are admitted and released in both.
        stop();
        let mut hole = FirewallHole::open_port("enp2s0", 7000, recorder())
            .await
            .unwrap()
            .unwrap();
        hole.admit(PHONE_V4).await.unwrap();
        fakes.firewalld(&["trusted source 192.168.1.50"], "public");
        hole.reapply().await.unwrap();
        assert_eq!(
            fakes.firewalld_rules(),
            ["public port 7000/tcp", "trusted source 192.168.1.50"]
        );
        assert_eq!(
            last(),
            Some(FirewalldChanges {
                port_zone: Some("public".into()),
                port: Some(7000),
                ..FirewalldChanges::default()
            })
        );
        assert_eq!(
            fakes.rules("iptables"),
            [phone_rule(PHONE_V4).as_str(), port_rule]
        );
        hole.admit(PHONE_V6).await.unwrap();
        assert_eq!(
            fakes.rules("ip6tables"),
            [phone_rule(PHONE_V6).as_str(), port_rule]
        );
        assert_eq!(last().unwrap().trusted_sources, [PHONE_V6]);
        hole.release(PHONE_V4).await.unwrap();
        assert_eq!(fakes.rules("iptables"), [port_rule]);
        hole.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), ["trusted source 192.168.1.50"]);
        for tool in ["iptables", "ip6tables"] {
            assert_eq!(fakes.rules(tool), NONE, "{tool}");
        }
        assert_eq!(last(), None);

        // A run killed while its holes held iptables rules (firewalld started under them, or
        // only after the run) left the rules, which firewalld's nftables backend keeps: the
        // next holes, opened in firewalld, take them out on their own interfaces.
        let other = "-A INPUT -i enp3s0 -m comment --comment carplay-receiver -j ACCEPT";
        let phone = phone_rule(PHONE_V4);
        fakes.set_rules("iptables", &[ap_rule, &phone, port_rule, other]);
        fakes.set_rules("ip6tables", &[ap_rule, port_rule]);
        fakes.firewalld(&[], "public");
        let ap = FirewallHole::open("wlan0", |_| {}).await.unwrap().unwrap();
        let shared = FirewallHole::open_port("enp2s0", 7000, |_| {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fakes.rules("iptables"), [other]);
        assert_eq!(fakes.rules("ip6tables"), NONE);
        ap.close().await.unwrap();
        shared.close().await.unwrap();
        assert_eq!(fakes.firewalld_rules(), NONE);
        fakes.set_rules("iptables", &[]);
        stop();
    }

    fn joined(args: &[String]) -> String {
        args.join(" ")
    }

    #[test]
    fn rule_arguments() {
        assert_eq!(
            rule_args("-I", "wlan0").join(" "),
            "-I INPUT 1 -i wlan0 -m comment --comment carplay-receiver -j ACCEPT"
        );
        assert_eq!(
            rule_args("-D", "wlan0").join(" "),
            "-D INPUT -i wlan0 -m comment --comment carplay-receiver -j ACCEPT"
        );
    }

    #[test]
    fn releasing_a_phone_undoes_only_its_own_rule() {
        let iptables = Change::IptablesPort {
            tools: vec!["iptables", "ip6tables"],
            port: 7000,
            peers: vec![PHONE_V4],
        };
        let (tool, args, query) = peer_undo("enp2s0", &iptables, PHONE_V4).unwrap();
        assert_eq!((tool, query), ("iptables", None));
        assert_eq!(
            joined(&args),
            "-D INPUT -i enp2s0 -s 192.168.1.50 -m comment --comment carplay-receiver -j ACCEPT"
        );
        assert_eq!(peer_undo("enp2s0", &iptables, PHONE_V6), None);
        let firewalld = Change::FirewalldPort {
            zone: "public".into(),
            port: 7000,
            opened: true,
            peers: vec![PHONE_V6],
        };
        let (tool, args, query) = peer_undo("wlan0", &firewalld, PHONE_V6).unwrap();
        assert_eq!(tool, "firewall-cmd");
        assert_eq!(
            joined(&args),
            "--zone=trusted --remove-source=fe80::1c2:3ff:fe04:506"
        );
        assert_eq!(
            joined(&query.unwrap()),
            "--zone=trusted --query-source=fe80::1c2:3ff:fe04:506"
        );
        assert_eq!(
            peer_undo(
                "wlan0",
                &Change::Iptables {
                    tools: vec!["iptables"]
                },
                PHONE_V4
            ),
            None
        );
    }

    #[test]
    fn shared_network_rule_arguments() {
        assert_eq!(
            joined(&port_rule_args("-I", "enp2s0", 7000)),
            "-I INPUT 1 -i enp2s0 -p tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT"
        );
        assert_eq!(
            joined(&port_rule_args("-D", "enp2s0", 7000)),
            "-D INPUT -i enp2s0 -p tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT"
        );
        assert_eq!(
            joined(&peer_rule_args("-I", "enp2s0", PHONE_V4)),
            "-I INPUT 1 -i enp2s0 -s 192.168.1.50 -m comment --comment carplay-receiver -j ACCEPT"
        );
        assert_eq!(
            joined(&peer_rule_args("-D", "wlan0", PHONE_V6)),
            "-D INPUT -i wlan0 -s fe80::1c2:3ff:fe04:506 -m comment --comment carplay-receiver -j ACCEPT"
        );
        assert_eq!(
            joined(&port_args("public", "--add-port", 7000)),
            "--zone=public --add-port=7000/tcp"
        );
        assert_eq!(
            joined(&port_args("home", "--remove-port", 7001)),
            "--zone=home --remove-port=7001/tcp"
        );
        assert_eq!(
            joined(&port_args("public", "--query-port", 7000)),
            "--zone=public --query-port=7000/tcp"
        );
        assert_eq!(
            joined(&source_args("--add-source", "192.168.1.50")),
            "--zone=trusted --add-source=192.168.1.50"
        );
        assert_eq!(
            joined(&source_args("--remove-source", "fe80::1")),
            "--zone=trusted --remove-source=fe80::1"
        );
    }

    #[test]
    fn peers_use_the_tool_of_their_family() {
        let mapped = IpAddr::V6(Ipv4Addr::new(192, 168, 1, 50).to_ipv6_mapped());
        assert_eq!(canonical(mapped), PHONE_V4);
        assert_eq!(canonical(PHONE_V6), PHONE_V6);
        assert_eq!(family_tool(PHONE_V4), "iptables");
        assert_eq!(family_tool(PHONE_V6), "ip6tables");
    }

    #[test]
    fn undo_removes_phones_then_the_port() {
        let undo = undo_commands(
            "enp2s0",
            &Change::IptablesPort {
                tools: vec!["iptables", "ip6tables"],
                port: 7000,
                peers: vec![PHONE_V4, PHONE_V6],
            },
        );
        let lines: Vec<String> = undo
            .iter()
            .map(|(tool, args, query)| {
                assert_eq!(*query, None);
                format!("{tool} {}", joined(args))
            })
            .collect();
        assert_eq!(
            lines,
            [
                "iptables -D INPUT -i enp2s0 -s 192.168.1.50 -m comment --comment carplay-receiver -j ACCEPT",
                "ip6tables -D INPUT -i enp2s0 -s fe80::1c2:3ff:fe04:506 -m comment --comment carplay-receiver -j ACCEPT",
                "iptables -D INPUT -i enp2s0 -p tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT",
                "ip6tables -D INPUT -i enp2s0 -p tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT",
            ]
        );
        let firewalld = undo_commands(
            "enp2s0",
            &Change::FirewalldPort {
                zone: "public".into(),
                port: 7000,
                opened: true,
                peers: vec![PHONE_V4],
            },
        );
        assert_eq!(
            firewalld,
            [
                (
                    "firewall-cmd",
                    source_args("--remove-source", "192.168.1.50"),
                    Some(source_args("--query-source", "192.168.1.50"))
                ),
                (
                    "firewall-cmd",
                    port_args("public", "--remove-port", 7000),
                    Some(port_args("public", "--query-port", 7000))
                ),
            ]
        );
        // A port that was open before stays open.
        let kept = undo_commands(
            "enp2s0",
            &Change::FirewalldPort {
                zone: "public".into(),
                port: 7000,
                opened: false,
                peers: vec![],
            },
        );
        assert_eq!(kept.len(), 0, "{kept:?}");
        // The access point's interface goes back to its zone, or out of `trusted`; the
        // change is there while it is in `trusted`.
        let in_trusted = Some(vec![
            "--zone=trusted".to_owned(),
            "--query-interface=wlan0".to_owned(),
        ]);
        assert_eq!(
            undo_commands("wlan0", &Change::Firewalld { previous: None }),
            [(
                "firewall-cmd",
                vec![
                    "--zone=trusted".to_owned(),
                    "--remove-interface=wlan0".to_owned()
                ],
                in_trusted.clone()
            )]
        );
        assert_eq!(
            undo_commands(
                "wlan0",
                &Change::Firewalld {
                    previous: Some("home".into())
                }
            ),
            [(
                "firewall-cmd",
                vec![
                    "--zone=home".to_owned(),
                    "--change-interface=wlan0".to_owned()
                ],
                in_trusted
            )]
        );
        assert_eq!(
            undo_commands(
                "wlan0",
                &Change::Iptables {
                    tools: vec!["iptables"]
                }
            ),
            [("iptables", rule_args("-D", "wlan0"), None)]
        );
    }

    #[test]
    fn finds_rules_left_on_the_interface_only() {
        let listing = "\
-P INPUT ACCEPT
-A INPUT -i wlan0 -m comment --comment carplay-receiver -j ACCEPT
-A INPUT -s 192.168.1.50/32 -i enp2s0 -m comment --comment carplay-receiver -j ACCEPT
-A INPUT -i enp2s0 -p tcp -m tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT
-A INPUT -i enp2s0 -p tcp -m tcp --dport 22 -j ACCEPT
-A INPUT -i enp2s0 -m comment --comment \"carplay-receiver other\" -j ACCEPT
-A INPUT -i enp2s0 -m comment --comment carplay-receiver-old -j ACCEPT
-A FORWARD -i enp2s0 -m comment --comment carplay-receiver -j ACCEPT
-A INPUT -i enp2s0.5 -m comment --comment carplay-receiver -j ACCEPT
";
        let found: Vec<String> = leftover_rules(listing, "enp2s0")
            .iter()
            .map(|args| joined(args))
            .collect();
        assert_eq!(
            found,
            [
                "-D INPUT -s 192.168.1.50/32 -i enp2s0 -m comment --comment carplay-receiver -j ACCEPT",
                "-D INPUT -i enp2s0 -p tcp -m tcp --dport 7000 -m comment --comment carplay-receiver -j ACCEPT",
            ]
        );
        assert_eq!(leftover_rules(listing, "wlan0"), [rule_args("-D", "wlan0")]);
        assert_eq!(leftover_rules("", "enp2s0").len(), 0);
    }

    /// `nft -j list ruleset` (nftables 1.1.3) after loading Arch's default `nftables.conf`, a
    /// table whose input chain rejects everything by a rule, a netdev table, and the
    /// receiver's rule added with iptables-nft (and ip6tables' `INPUT` set to policy drop,
    /// as ufw sets it).
    const NFT_DROP_POLICIES: &[u8] = include_bytes!("../testdata/nft-drop-policies.json");
    /// A policy-drop chain that accepts `wlan0` by a rule, with a named set, comments, and
    /// a bridge table.
    const NFT_ACCEPTS_INTERFACE: &[u8] = include_bytes!("../testdata/nft-accepts-interface.json");
    /// One case in each table: jumps and gotos to other chains, verdict maps, anonymous and
    /// named sets and maps, `!=`, wildcards, `log` and `counter`, rules for established
    /// traffic only, two input chains in one table, rules in order, other hooks and
    /// families, a dormant table. A table named `drop_…` drops what `wlan0` sends, one named
    /// `pass_…` does not: what the kernel (6.x, in a container) did with a UDP datagram over
    /// loopback with each table loaded alone, `wlan0` renamed `lo` (but `drop_iif_lo`,
    /// whose `iif` needs an interface that exists). Then `filter` tables named like
    /// iptables-nft's.
    const NFT_CHAINS: &[u8] = include_bytes!("../testdata/nft-chains.json");
    /// firewalld 2.3.1's own table (its nftables backend), with `wlan0` in the `trusted`
    /// zone, 7000/tcp open in `public` and a source in `trusted`; then a table of the
    /// host's own, `inet filter`, whose input chain drops by policy.
    const NFT_FIREWALLD: &[u8] = include_bytes!("../testdata/nft-firewalld.json");
    /// iptables-nft 1.8.11's `ip filter` table after `iptables -P INPUT DROP`, and after
    /// `iptables -A INPUT -i lo -j REJECT`: with firewalld 2.3.1 running (nftables backend),
    /// the kernel dropped a UDP datagram over loopback with either.
    const NFT_IPTABLES_DROP: &[u8] = include_bytes!("../testdata/nft-iptables-drop.json");
    const NFT_IPTABLES_REJECT: &[u8] = include_bytes!("../testdata/nft-iptables-reject.json");
    /// The `ip filter` table of firewalld 2.3.1 with its iptables backend (iptables-nft):
    /// `cptest0` in the `trusted` zone, `cptest1` in `public` with 7000/tcp open, and a
    /// source in `trusted`.
    const NFT_FIREWALLD_IPTABLES: &[u8] = include_bytes!("../testdata/nft-firewalld-iptables.json");

    /// The tables (family and name) in `listing`, in order.
    fn nft_tables(listing: &[u8]) -> Vec<(String, String)> {
        let listing: serde_json::Value = serde_json::from_slice(listing).unwrap();
        listing["nftables"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item.get("table"))
            .map(|t| {
                (
                    t["family"].as_str().unwrap().into(),
                    t["name"].as_str().unwrap().into(),
                )
            })
            .collect()
    }

    /// `listing` with only the tables `keep` keeps (by family and name).
    fn nft_only(listing: &[u8], keep: impl Fn(&str, &str) -> bool) -> Vec<u8> {
        let mut listing: serde_json::Value = serde_json::from_slice(listing).unwrap();
        listing["nftables"].as_array_mut().unwrap().retain(|item| {
            let Some((kind, object)) = only_entry(item) else {
                return true;
            };
            let table = if kind == "table" { "name" } else { "table" };
            match (object.get("family"), object.get(table)) {
                (Some(family), Some(name)) => {
                    keep(family.as_str().unwrap(), name.as_str().unwrap())
                }
                _ => true,
            }
        });
        serde_json::to_vec(&listing).unwrap()
    }

    /// `first`'s items and then `second`'s, as one listing.
    fn nft_join(first: &[u8], second: &[u8]) -> Vec<u8> {
        let mut listing: serde_json::Value = serde_json::from_slice(first).unwrap();
        let second: serde_json::Value = serde_json::from_slice(second).unwrap();
        let items = second["nftables"].as_array().unwrap().iter().cloned();
        listing["nftables"].as_array_mut().unwrap().extend(items);
        serde_json::to_vec(&listing).unwrap()
    }

    /// [`dropping_chain`] for the iptables path.
    fn dropping(listing: &[u8], interface: &str) -> Option<String> {
        dropping_chain(listing, interface, false)
    }

    #[test]
    fn finds_the_nftables_chain_that_drops_inbound_traffic() {
        // Arch's policy drop, outside iptables-nft's tables.
        assert_eq!(
            dropping(NFT_DROP_POLICIES, "wlan0").as_deref(),
            Some("table inet filter, chain input")
        );
        // Without it: the next table's input chain ends in a reject that matches anything.
        let without = nft_only(NFT_DROP_POLICIES, |f, n| (f, n) != ("inet", "filter"));
        assert_eq!(
            dropping(&without, "wlan0").as_deref(),
            Some("table inet other, chain inp")
        );
        // Only iptables-nft's own chains (where the receiver's rule goes) and other hooks
        // and families: nothing.
        let rest = nft_only(NFT_DROP_POLICIES, |f, _| f != "inet");
        assert_eq!(dropping(&rest, "wlan0"), None);
        // A chain that accepts the interface first lets it through; for another interface
        // its policy drops. Sets, comments and the bridge table do not confuse the reading.
        assert_eq!(dropping(NFT_ACCEPTS_INTERFACE, "wlan0"), None);
        assert_eq!(
            dropping(NFT_ACCEPTS_INTERFACE, "enp2s0").as_deref(),
            Some("table inet filter, chain input")
        );
        // What is not a listing: nothing.
        assert_eq!(dropping(b"", "wlan0"), None);
        assert_eq!(dropping(b"{\"nftables\": 3}", "wlan0"), None);
    }

    #[test]
    fn follows_jumps_verdict_maps_and_sets() {
        let tables = nft_tables(NFT_CHAINS);
        let mut cases = 0;
        for (family, name) in &tables {
            let table = nft_only(NFT_CHAINS, |f, n| {
                (f, n) == (family.as_str(), name.as_str())
            });
            let found = dropping(&table, "wlan0");
            if name.starts_with("drop_") {
                let prefix = format!("table {family} {name}, chain ");
                assert!(
                    found.as_deref().is_some_and(|c| c.starts_with(&prefix)),
                    "{name}: {found:?}"
                );
            } else if name.starts_with("pass_") {
                assert_eq!(found, None, "{name}");
            } else {
                continue;
            }
            cases += 1;
        }
        assert_eq!(cases, 26);
        let table = |name: &str| nft_only(NFT_CHAINS, |_, n| n == name);
        // The input chain is named, also when a chain it jumps to drops; of two input
        // chains, the one that drops.
        assert_eq!(
            dropping(&table("drop_jump"), "wlan0").as_deref(),
            Some("table inet drop_jump, chain input")
        );
        assert_eq!(
            dropping(&table("drop_later_chain"), "wlan0").as_deref(),
            Some("table inet drop_later_chain, chain late")
        );
        // Another interface takes the other entries of the same maps and sets.
        assert_eq!(dropping(&table("drop_named_map"), "eth0"), None);
        assert_eq!(dropping(&table("drop_negated"), "eth0"), None);
        assert!(dropping(&table("pass_vmap"), "eth0").is_some());
        assert!(dropping(&table("pass_jumps"), "eth0").is_some());
        assert!(dropping(&table("pass_sets"), "wlan1").is_some());
        assert_eq!(dropping(&table("drop_iif_lo"), "lo"), None);
        // A user's own chain in a table named like iptables-nft's is still the user's;
        // iptables-nft's `INPUT` (ip and ip6, where the receiver's rule goes) is not.
        let filter = |family: &str| nft_only(NFT_CHAINS, |f, n| (f, n) == (family, "filter"));
        assert_eq!(
            dropping(&filter("ip"), "wlan0").as_deref(),
            Some("table ip filter, chain input")
        );
        assert_eq!(dropping(&filter("ip6"), "wlan0"), None);
        assert_eq!(
            dropping(&filter("inet"), "wlan0").as_deref(),
            Some("table inet filter, chain INPUT")
        );
        // All of them at once: the first that drops.
        assert_eq!(
            dropping(NFT_CHAINS, "wlan0").as_deref(),
            Some("table inet drop_jump, chain input")
        );
    }

    #[test]
    fn firewalld_is_followed_or_left_out() {
        let own = nft_only(NFT_FIREWALLD, |_, name| name == "firewalld");
        // `filter_INPUT` ends in a reject, after a jump to the zones' chains, where `wlan0`
        // (in the trusted zone) is accepted.
        assert_eq!(dropping(&own, "wlan0"), None);
        assert_eq!(
            dropping(&own, "eth0").as_deref(),
            Some("table inet firewalld, chain filter_INPUT")
        );
        // With firewalld running, which the receiver opens, its table is left out, and
        // another table's drop is still found.
        assert_eq!(dropping_chain(&own, "eth0", true), None);
        for interface in ["wlan0", "eth0"] {
            assert_eq!(
                dropping_chain(NFT_FIREWALLD, interface, true).as_deref(),
                Some("table inet filter, chain input"),
                "{interface}"
            );
        }
        assert_eq!(
            dropping(NFT_FIREWALLD, "wlan0").as_deref(),
            Some("table inet filter, chain input")
        );

        // With firewalld running, iptables-nft's `INPUT` holds no rule of the receiver's,
        // so its drop, by policy or by `-j REJECT`, is found beside firewalld's table.
        // Without firewalld the receiver's rule goes at its top, and it is left out.
        for (listing, interface) in [(NFT_IPTABLES_DROP, "wlan0"), (NFT_IPTABLES_REJECT, "lo")] {
            let both = nft_join(&own, listing);
            assert_eq!(
                dropping_chain(&both, interface, true).as_deref(),
                Some("table ip filter, chain INPUT"),
                "{interface}"
            );
            assert_eq!(dropping_chain(&both, interface, false), None, "{interface}");
        }
        let reject = nft_join(&own, NFT_IPTABLES_REJECT);
        assert_eq!(dropping_chain(&reject, "wlan0", true), None);

        // firewalld's iptables backend keeps its zones in iptables-nft's `INPUT`, which
        // ends in a reject: with firewalld running it is left out, as firewalld's own table
        // is. Followed, it accepts the trusted zone's interface and rejects the other.
        for interface in ["cptest0", "cptest1"] {
            assert_eq!(
                dropping_chain(NFT_FIREWALLD_IPTABLES, interface, true),
                None,
                "{interface}"
            );
        }
        let mut followed: serde_json::Value =
            serde_json::from_slice(NFT_FIREWALLD_IPTABLES).unwrap();
        followed["nftables"].as_array_mut().unwrap().retain(|item| {
            item.get("chain")
                .is_none_or(|c| c["name"].as_str() != Some("INPUT_direct"))
        });
        let followed = serde_json::to_vec(&followed).unwrap();
        assert_eq!(dropping_chain(&followed, "cptest0", true), None);
        assert_eq!(
            dropping_chain(&followed, "cptest1", true).as_deref(),
            Some("table ip filter, chain INPUT")
        );
    }

    #[test]
    fn interface_names_and_wildcards() {
        assert!(names_interface("wlan0", "wlan0"));
        assert!(!names_interface("wlan0", "wlan0x"));
        assert!(names_interface("wl*", "wlan0"));
        assert!(names_interface("*", "wlan0"));
        assert!(!names_interface("wl*", "eth0"));
        // An escaped star is not a wildcard.
        assert!(!names_interface("wl\\*", "wlan0"));
    }

    /// Keeps the tests against a real firewalld from running at once: they reload, stop and
    /// start it.
    static REAL_FIREWALLD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Runs `script` with `sh -c`, and checks that it succeeds.
    fn sh(script: &str) {
        let status = std::process::Command::new("sh")
            .args(["-c", script])
            .status()
            .unwrap();
        assert!(status.success(), "{script}");
    }

    /// Stops firewalld and waits until it is gone.
    const STOP_FIREWALLD: &str =
        "pkill -x firewalld; while pgrep -x firewalld >/dev/null; do sleep 0.1; done";

    /// Against a real firewalld, as root in a throwaway container (it changes firewalld's
    /// run-time configuration, and reloads and restarts firewalld, started without systemd):
    /// `cargo test -p carplay-net -- --ignored real_firewalld`.
    /// What a hole changes is recorded before it is made; a hole that is never closed (a
    /// killed run) leaves it in firewalld, and `undo_firewalld` takes it out; what was so
    /// before is neither recorded nor undone. A reload or restart drops what open holes
    /// changed; they hear of it, and make it again.
    #[tokio::test]
    #[ignore = "needs a running firewalld and root"]
    async fn real_firewalld_changes_are_recorded_and_undone() {
        use std::sync::{Arc, Mutex};
        let _alone = REAL_FIREWALLD.lock().await;
        let recorded: Arc<Mutex<Option<FirewalldChanges>>> = Arc::default();
        let recorder = || {
            let recorded = recorded.clone();
            move |changes: Option<&FirewalldChanges>| {
                *recorded.lock().unwrap() = changes.cloned();
            }
        };
        let last = || recorded.lock().unwrap().clone();
        let zone_of = |interface: &'static str| async move {
            firewalld_text(&["--get-zone-of-interface", interface]).await
        };
        let has = |args: Vec<String>| async move { succeeds(&args).await };
        let peer: IpAddr = "192.0.2.50".parse().unwrap();

        // The access point's interface, in no zone before; the run is killed.
        let hole = FirewallHole::open("cptest0", recorder())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(zone_of("cptest0").await.as_deref(), Some("trusted"));
        // firewalld's own table accepts its trusted zone (and drops another interface);
        // with firewalld running it is left out. Another table's drop is found either way.
        assert_eq!(nftables_blocks_inbound("cptest0", false), None);
        assert_eq!(
            nftables_blocks_inbound("cptest9", false).as_deref(),
            Some("table inet firewalld, chain filter_INPUT")
        );
        assert_eq!(nftables_blocks_inbound("cptest9", true), None);
        let nft = |args: &[&str]| assert!(command("nft").args(args).status().unwrap().success());
        nft(&["add", "table", "inet", "cptest"]);
        let chain = "{ type filter hook input priority 0; policy drop; }";
        nft(&["add", "chain", "inet", "cptest", "input", chain]);
        for firewalld in [false, true] {
            assert_eq!(
                nftables_blocks_inbound("cptest0", firewalld).as_deref(),
                Some("table inet cptest, chain input")
            );
        }
        nft(&["delete", "table", "inet", "cptest"]);
        std::mem::forget(hole);
        let left = last().unwrap();
        assert_eq!(left.trusted_interface.as_deref(), Some("cptest0"));
        undo_firewalld(&left).await.unwrap();
        assert_eq!(zone_of("cptest0").await, None);
        // Undoing again finds nothing to do.
        undo_firewalld(&left).await.unwrap();

        // From another zone, closed cleanly: back there, and the record cleared.
        checked(
            "firewall-cmd",
            &["--zone=home", "--change-interface=cptest0"],
        )
        .await
        .unwrap();
        let hole = FirewallHole::open("cptest0", recorder())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(last().unwrap().previous_zone.as_deref(), Some("home"));
        hole.close().await.unwrap();
        assert_eq!(last(), None);
        assert_eq!(zone_of("cptest0").await.as_deref(), Some("home"));
        checked(
            "firewall-cmd",
            &["--zone=home", "--remove-interface=cptest0"],
        )
        .await
        .unwrap();

        // Shared network: the port and a phone; the run is killed.
        let mut hole = FirewallHole::open_port("cptest1", 7000, recorder())
            .await
            .unwrap()
            .unwrap();
        hole.admit(peer).await.unwrap();
        hole.admit(PHONE_V6).await.unwrap();
        hole.release(PHONE_V6).await.unwrap();
        std::mem::forget(hole);
        let left = last().unwrap();
        assert_eq!(
            (
                left.port_zone.as_deref(),
                left.port,
                &left.trusted_sources[..]
            ),
            (Some("public"), Some(7000), &[peer][..])
        );
        assert!(has(port_args("public", "--query-port", 7000)).await);
        assert!(has(source_args("--query-source", "192.0.2.50")).await);
        undo_firewalld(&left).await.unwrap();
        assert!(!has(port_args("public", "--query-port", 7000)).await);
        assert!(!has(source_args("--query-source", "192.0.2.50")).await);
        // The caller forgets the record once it is undone.
        *recorded.lock().unwrap() = None;

        // A port open and a phone trusted before the run: not recorded, and left as they are.
        checked("firewall-cmd", &port_args("public", "--add-port", 7001))
            .await
            .unwrap();
        checked("firewall-cmd", &source_args("--add-source", "192.0.2.51"))
            .await
            .unwrap();
        let mut hole = FirewallHole::open_port("cptest1", 7001, recorder())
            .await
            .unwrap()
            .unwrap();
        hole.admit("192.0.2.51".parse().unwrap()).await.unwrap();
        assert_eq!(last(), None);
        hole.close().await.unwrap();
        assert!(has(port_args("public", "--query-port", 7001)).await);
        assert!(has(source_args("--query-source", "192.0.2.51")).await);
        checked("firewall-cmd", &port_args("public", "--remove-port", 7001))
            .await
            .unwrap();
        checked(
            "firewall-cmd",
            &source_args("--remove-source", "192.0.2.51"),
        )
        .await
        .unwrap();

        // firewalld reloads, then restarts, under an access point's hole and a shared
        // network's: each time the holes hear of it and make their changes again, recorded
        // as before.
        let mut ap = FirewallHole::open("cptest0", recorder())
            .await
            .unwrap()
            .unwrap();
        let opened = last();
        let mut shared = FirewallHole::open_port("cptest1", 7000, |_| {})
            .await
            .unwrap()
            .unwrap();
        shared.admit(peer).await.unwrap();
        let heard = Duration::from_secs(30);
        for restart in [false, true] {
            if restart {
                sh(&format!("{STOP_FIREWALLD}; firewalld"));
            } else {
                checked("firewall-cmd", &["--reload"]).await.unwrap();
            }
            tokio::time::timeout(heard, ap.reloaded()).await.unwrap();
            tokio::time::timeout(heard, shared.reloaded())
                .await
                .unwrap();
            assert_eq!(zone_of("cptest0").await, None, "restart: {restart}");
            assert!(!has(port_args("public", "--query-port", 7000)).await);
            ap.reapply().await.unwrap();
            shared.reapply().await.unwrap();
            assert_eq!(zone_of("cptest0").await.as_deref(), Some("trusted"));
            assert!(has(port_args("public", "--query-port", 7000)).await);
            assert!(has(source_args("--query-source", "192.0.2.50")).await);
            assert_eq!(last(), opened);
        }
        ap.close().await.unwrap();
        shared.close().await.unwrap();
        assert_eq!(zone_of("cptest0").await, None);
        assert!(!has(port_args("public", "--query-port", 7000)).await);
        assert!(!has(source_args("--query-source", "192.0.2.50")).await);
    }

    /// firewalld starts, in the same container as above, while an access point's hole and a
    /// shared network's hold iptables rules (as root, with iptables-nft): they hear of it,
    /// and are made in firewalld too, recorded. The iptables rules stay with firewalld's
    /// nftables backend, and are gone with its iptables backend (`FirewallBackend` in
    /// `/etc/firewalld/firewalld.conf`, read here, so the test runs with either).
    #[tokio::test]
    #[ignore = "needs firewalld, which it stops and starts, and root"]
    async fn real_firewalld_starting_takes_over_iptables_holes() {
        use std::sync::{Arc, Mutex};
        let _alone = REAL_FIREWALLD.lock().await;
        let recorded: Arc<Mutex<Option<FirewalldChanges>>> = Arc::default();
        let recorder = || {
            let recorded = recorded.clone();
            move |changes: Option<&FirewalldChanges>| {
                *recorded.lock().unwrap() = changes.cloned();
            }
        };
        let last = || recorded.lock().unwrap().clone();
        let has = |args: Vec<String>| async move { succeeds(&args).await };
        let ours = |interface: &'static str| async move {
            ["iptables", "ip6tables"].map(|tool| {
                let listing = command(tool).args(["-S", "INPUT"]).output().unwrap();
                let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
                leftover_rules(&listing, interface).len()
            })
        };
        let nftables = std::fs::read_to_string("/etc/firewalld/firewalld.conf")
            .unwrap()
            .lines()
            .all(|line| line.trim() != "FirewallBackend=iptables");
        let phone: IpAddr = "192.0.2.60".parse().unwrap();
        let later: IpAddr = "192.0.2.61".parse().unwrap();

        sh(STOP_FIREWALLD);
        let mut ap = FirewallHole::open("cptest2", recorder())
            .await
            .unwrap()
            .unwrap();
        let mut shared = FirewallHole::open_port("cptest3", 7002, |_| {})
            .await
            .unwrap()
            .unwrap();
        shared.admit(phone).await.unwrap();
        assert_eq!(ours("cptest2").await, [1, 1]);
        assert_eq!(ours("cptest3").await, [2, 1]);
        assert_eq!(last(), None);

        sh("firewalld");
        let heard = Duration::from_secs(30);
        tokio::time::timeout(heard, ap.reloaded()).await.unwrap();
        tokio::time::timeout(heard, shared.reloaded())
            .await
            .unwrap();
        ap.reapply().await.unwrap();
        shared.reapply().await.unwrap();
        let zone = firewalld_text(&["--get-zone-of-interface", "cptest2"]).await;
        assert_eq!(zone.as_deref(), Some("trusted"));
        assert!(has(port_args("public", "--query-port", 7002)).await);
        assert!(has(source_args("--query-source", "192.0.2.60")).await);
        assert_eq!(
            last(),
            Some(FirewalldChanges {
                trusted_interface: Some("cptest2".into()),
                ..FirewalldChanges::default()
            })
        );
        let kept = |rules: [usize; 2]| if nftables { rules } else { [0, 0] };
        assert_eq!(ours("cptest2").await, kept([1, 1]), "nftables: {nftables}");
        assert_eq!(ours("cptest3").await, kept([2, 1]), "nftables: {nftables}");
        // Phones admitted now go in firewalld, and in iptables while it has the rules.
        shared.admit(later).await.unwrap();
        assert!(has(source_args("--query-source", "192.0.2.61")).await);
        assert_eq!(ours("cptest3").await, kept([3, 1]));
        shared.release(phone).await.unwrap();
        assert!(!has(source_args("--query-source", "192.0.2.60")).await);
        assert_eq!(ours("cptest3").await, kept([2, 1]));

        ap.close().await.unwrap();
        shared.close().await.unwrap();
        assert_eq!(last(), None);
        assert_eq!(
            firewalld_text(&["--get-zone-of-interface", "cptest2"]).await,
            None
        );
        assert!(!has(port_args("public", "--query-port", 7002)).await);
        assert!(!has(source_args("--query-source", "192.0.2.61")).await);
        assert_eq!(ours("cptest2").await, [0, 0]);
        assert_eq!(ours("cptest3").await, [0, 0]);

        // The rules of a run killed after firewalld started go when the next hole is opened,
        // in firewalld.
        sh(
            "for tool in iptables ip6tables; do $tool -I INPUT 1 -i cptest2 \
              -m comment --comment carplay-receiver -j ACCEPT || exit 1; done",
        );
        let ap = FirewallHole::open("cptest2", |_| {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ours("cptest2").await, [0, 0]);
        ap.close().await.unwrap();
    }

    /// Signals that look like firewalld's `Reloaded` and its name gaining an owner, sent by a
    /// user other than root to everyone or to the hole's own connection, are not heard;
    /// firewalld's own reload is. In the same container as above, as root, with `setpriv`
    /// and `dbus-send`: `cargo test -p carplay-net -- --ignored real_firewalld`.
    #[tokio::test]
    #[ignore = "needs a running firewalld and root"]
    async fn real_firewalld_signals_from_other_users_are_not_heard() {
        let _alone = REAL_FIREWALLD.lock().await;
        let mut hole = FirewallHole::open("cptest4", |_| {})
            .await
            .unwrap()
            .unwrap();
        let unique = hole.reloads.as_ref().unwrap().unique_name();
        for destination in [None, Some(unique.as_str())] {
            let to = destination.map_or_else(String::new, |name| format!("--dest={name}"));
            sh(&format!(
                "setpriv --reuid=nobody --regid=nogroup --clear-groups sh -c '
                 dbus-send --system --type=signal {to} /org/fedoraproject/FirewallD1 \
                   org.fedoraproject.FirewallD1.Reloaded &&
                 dbus-send --system --type=signal {to} /org/freedesktop/DBus \
                   org.freedesktop.DBus.NameOwnerChanged string:org.fedoraproject.FirewallD1 \
                   string: string::1.99'"
            ));
        }
        let quiet = tokio::time::timeout(Duration::from_secs(2), hole.reloaded());
        assert!(quiet.await.is_err(), "a spoofed signal was heard");
        checked("firewall-cmd", &["--reload"]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(30), hole.reloaded())
            .await
            .unwrap();
        hole.reapply().await.unwrap();
        hole.close().await.unwrap();
    }

    #[test]
    fn only_the_receivers_own_firewalld_changes_are_recorded() {
        // The access point's interface, from its zone or none.
        assert_eq!(
            firewalld_changes(
                "carplay0",
                &Change::Firewalld {
                    previous: Some("public".into())
                }
            ),
            Some(FirewalldChanges {
                trusted_interface: Some("carplay0".into()),
                previous_zone: Some("public".into()),
                ..FirewalldChanges::default()
            })
        );
        assert_eq!(
            firewalld_changes("carplay0", &Change::Firewalld { previous: None })
                .unwrap()
                .previous_zone,
            None
        );
        // Trusted already: nothing of ours.
        assert_eq!(
            firewalld_changes(
                "carplay0",
                &Change::Firewalld {
                    previous: Some("trusted".into())
                }
            ),
            None
        );
        // Shared network: the port if it was opened here, and the phones added.
        let shared = |opened, peers| Change::FirewalldPort {
            zone: "home".into(),
            port: 7000,
            opened,
            peers,
        };
        assert_eq!(
            firewalld_changes("enp2s0", &shared(true, vec![PHONE_V4])),
            Some(FirewalldChanges {
                port_zone: Some("home".into()),
                port: Some(7000),
                trusted_sources: vec![PHONE_V4],
                ..FirewalldChanges::default()
            })
        );
        assert_eq!(
            firewalld_changes("enp2s0", &shared(false, vec![PHONE_V6])),
            Some(FirewalldChanges {
                trusted_sources: vec![PHONE_V6],
                ..FirewalldChanges::default()
            })
        );
        assert_eq!(firewalld_changes("enp2s0", &shared(false, vec![])), None);
        // iptables needs no record.
        let iptables = Change::IptablesPort {
            tools: vec!["iptables"],
            port: 7000,
            peers: vec![PHONE_V4],
        };
        assert_eq!(firewalld_changes("enp2s0", &iptables), None);
    }
}
