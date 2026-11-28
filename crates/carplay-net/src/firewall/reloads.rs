//! firewalld's reloads, restarts and start, heard on the system bus.
//!
//! firewalld drops its run-time configuration when it reloads (`firewall-cmd --reload` or
//! `--complete-reload`, `SIGHUP`, and also `--set-default-zone` and `--set-log-denied`,
//! which reload it) and when it restarts. Each reload ends with its `Reloaded` signal; a
//! start or restart shows as its bus name gaining an owner (`NameOwnerChanged`), which
//! happens before it loads its configuration, but it answers calls only after that.

use std::sync::Arc;

use dbus::Message;
use dbus::channel::MatchingReceiver as _;
use dbus::message::{MatchRule, MessageType};
use dbus::nonblock::SyncConnection;
use tokio::sync::mpsc;

/// firewalld's bus name, and the interface of its `Reloaded` signal.
const FIREWALLD: &str = "org.fedoraproject.FirewallD1";
/// The bus's own name and interface, which `NameOwnerChanged` comes from.
const BUS: &str = "org.freedesktop.DBus";

/// What the bus is asked to send: firewalld's `Reloaded`, and its name changing owner.
const MATCHES: [&str; 2] = [
    "type='signal',sender='org.fedoraproject.FirewallD1',path='/org/fedoraproject/FirewallD1',\
     interface='org.fedoraproject.FirewallD1',member='Reloaded'",
    "type='signal',sender='org.freedesktop.DBus',path='/org/freedesktop/DBus',\
     interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.fedoraproject.FirewallD1'",
];

/// A connection to the system bus that hears when firewalld drops its run-time changes, or
/// starts. Dropping it closes the connection.
pub(super) struct Reloads {
    /// One item for each signal that says so.
    signals: mpsc::UnboundedReceiver<()>,
    /// Reads and writes the connection; it ends only when the connection is lost.
    io: tokio::task::JoinHandle<dbus_tokio::connection::IOResourceError>,
    /// Keeps the connection, with the receivers that send to `signals`.
    _connection: Arc<SyncConnection>,
}

impl Reloads {
    /// Starts listening, before the caller changes anything in the firewall, so that no
    /// reload, restart or start after the change goes unheard. `None` (logged) without a
    /// system bus.
    pub(super) async fn watch() -> Option<Self> {
        match Self::connect().await {
            Ok(reloads) => Some(reloads),
            Err(err) => {
                tracing::debug!(
                    %err,
                    "cannot listen on the system bus for firewalld reloading, restarting or \
                     starting; the receiver will not make its firewall changes there again \
                     then"
                );
                None
            }
        }
    }

    async fn connect() -> Result<Self, dbus::Error> {
        // Connecting blocks (it runs the bus's `Hello`).
        let (resource, connection) =
            tokio::task::spawn_blocking(dbus_tokio::connection::new_system_sync)
                .await
                .map_err(|err| dbus::Error::new_failed(&err.to_string()))??;
        let io = tokio::spawn(resource);
        let (sender, signals) = mpsc::unbounded_channel();
        for (interface, member) in [(FIREWALLD, "Reloaded"), (BUS, "NameOwnerChanged")] {
            let sender = sender.clone();
            connection.start_receive(
                MatchRule::new_signal(interface, member),
                Box::new(move |message, _| {
                    if drops_changes(&message) {
                        let _ = sender.send(());
                    }
                    true
                }),
            );
        }
        let reloads = Self {
            signals,
            io,
            _connection: connection.clone(),
        };
        for rule in MATCHES {
            connection.add_match_no_cb(rule).await?;
        }
        Ok(reloads)
    }

    /// Waits until firewalld has dropped its run-time changes, or started; signals that came
    /// in meanwhile count as one. `None` once the connection is lost (logged).
    pub(super) async fn next(&mut self) -> Option<()> {
        tokio::select! {
            signal = self.signals.recv() => {
                while self.signals.try_recv().is_ok() {}
                signal
            }
            lost = &mut self.io => {
                let err = lost.map_or_else(|err| err.to_string(), |err| err.to_string());
                tracing::warn!(
                    %err,
                    "lost the system bus; firewalld's reloads are no longer followed"
                );
                None
            }
        }
    }
}

#[cfg(test)]
impl Reloads {
    /// The connection's unique name on the bus, which a signal addressed to it names.
    #[allow(clippy::used_underscore_binding)] // Only kept, outside tests.
    pub(super) fn unique_name(&self) -> String {
        self._connection.unique_name().to_string()
    }
}

impl Drop for Reloads {
    fn drop(&mut self) {
        self.io.abort();
    }
}

/// Whether `message` says firewalld has dropped its run-time changes, or started: its
/// `Reloaded` signal, or its bus name gaining an owner (it started, or started again).
/// Losing its owner (it stopped) does not count: there is nothing to make again until it is
/// back.
///
/// Only a broadcast counts. The bus hands this connection the broadcasts of firewalld and
/// of the bus alone ([`MATCHES`] names their senders), but it delivers a signal addressed to
/// the connection from any client, and every user may send one (the system bus's default
/// policy allows signals): those would run `firewall-cmd`, and log a line, each time.
fn drops_changes(message: &Message) -> bool {
    if message.msg_type() != MessageType::Signal || message.destination().is_some() {
        return false;
    }
    match (message.interface().as_deref(), message.member().as_deref()) {
        (Some(FIREWALLD), Some("Reloaded")) => true,
        (Some(BUS), Some("NameOwnerChanged")) => matches!(
            message.read3::<&str, &str, &str>(),
            Ok((name, _, owner)) if name == FIREWALLD && !owner.is_empty()
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner_changed(name: &str, old: &str, new: &str) -> Message {
        Message::new_signal("/org/freedesktop/DBus", BUS, "NameOwnerChanged")
            .unwrap()
            .append3(name, old, new)
    }

    #[test]
    fn reloads_and_restarts_drop_changes() {
        let reloaded =
            Message::new_signal("/org/fedoraproject/FirewallD1", FIREWALLD, "Reloaded").unwrap();
        assert!(drops_changes(&reloaded));
        // A restart: the old owner goes, then the new one comes, with its configuration
        // still to load.
        assert!(!drops_changes(&owner_changed(FIREWALLD, ":1.1", "")));
        assert!(drops_changes(&owner_changed(FIREWALLD, "", ":1.31")));
        // Another name, another signal of firewalld's, a call, arguments of other types.
        assert!(!drops_changes(&owner_changed(
            "org.freedesktop.NetworkManager",
            "",
            ":1.5"
        )));
        let zone = Message::new_signal(
            "/org/fedoraproject/FirewallD1",
            "org.fedoraproject.FirewallD1.zone",
            "ZoneChanged",
        )
        .unwrap()
        .append2("trusted", "wlan0");
        assert!(!drops_changes(&zone));
        let call = Message::new_method_call(
            FIREWALLD,
            "/org/fedoraproject/FirewallD1",
            FIREWALLD,
            "Reloaded",
        )
        .unwrap();
        assert!(!drops_changes(&call));
        let odd = Message::new_signal("/org/freedesktop/DBus", BUS, "NameOwnerChanged")
            .unwrap()
            .append2(FIREWALLD, 7u32);
        assert!(!drops_changes(&odd));
        // The same signals addressed to the receiver's connection, as any user on the
        // system bus may send them (`dbus-send --dest=:1.21 ...` as `nobody` reached a
        // root listener with firewalld 2.3.1's bus policy).
        for mut spoofed in [reloaded, owner_changed(FIREWALLD, "", ":1.99")] {
            spoofed.set_destination(Some(":1.21".into()));
            assert!(!drops_changes(&spoofed));
        }
    }
}
