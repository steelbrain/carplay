//! BlueZ implementation (Linux only).

mod adapter;
mod agent;
mod profiles;
mod stream;
mod watch;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bluer::agent::AgentHandle;
use bluer::rfcomm::ProfileHandle;
use bluer::{Adapter, Address, ErrorKind, Session};
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio::task::JoinHandle;

pub use stream::{Iap2Connection, Iap2Stream};

use self::adapter::{Restore, Saved, is_bluez_error, map_err};
use self::profiles::Dials;
use crate::device::is_apple_vendor;
use crate::{
    AdapterRestore, BluetoothConfig, BluetoothEvent, CARPLAY_SERVICE_UUID, Error, IAP2_DEVICE_UUID,
    IAP2_SERVICE_UUID, PairedDevice, format_address,
};

/// Queue depth of the connection channel returned by [`Bluetooth::start`].
const CONNECTION_QUEUE: usize = 4;

/// Queue depth of each [`Bluetooth::events`] receiver; slower receivers miss events.
const EVENT_QUEUE: usize = 64;

/// How long [`Bluetooth::shutdown`] waits for BlueZ to drop our records.
const UNREGISTER_WAIT: Duration = Duration::from_secs(2);

/// Upper bound for [`Bluetooth::connect_iap2`]: paging (about 5 s), an SDP query if BlueZ
/// has not resolved the phone's services yet, and the RFCOMM connect.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for the socket after BlueZ reports the dial complete. BlueZ delivers it
/// before it replies, so this only guards against surprises.
const DIAL_DELIVERY_WAIT: Duration = Duration::from_secs(5);

/// The running Bluetooth side of the receiver: adapter powered and profiles registered
/// (the pairing agent only while a pairing window is open).
///
/// Created by [`Bluetooth::start`]. Call [`Bluetooth::shutdown`] to unregister everything
/// and put the adapter back the way it was; dropping it does the same on a best-effort
/// basis (see the crate docs).
pub struct Bluetooth {
    adapter: Adapter,
    address: [u8; 6],
    channel: u8,
    alias: String,
    events: broadcast::Sender<BluetoothEvent>,
    dials: Arc<Dials>,
    /// The open pairing window, if any.
    window: Mutex<Option<Window>>,
    /// Whether devices that pair now are marked trusted.
    trust_new: Arc<AtomicBool>,
    /// `None` once torn down.
    live: Option<Live>,
}

/// Resources that are released on shutdown.
struct Live {
    /// Keeps the D-Bus connection (and the objects it serves) alive.
    session: Session,
    carplay: ProfileHandle,
    server_task: JoinHandle<()>,
    client_task: JoinHandle<()>,
    watch_task: JoinHandle<()>,
    restore: Restore,
}

/// An open pairing window.
struct Window {
    /// Our agent, registered for the window only.
    agent: Option<AgentHandle>,
    /// What opening the window changed.
    restore: Restore,
    /// The discoverable and pairable timeout last set, in seconds.
    timeout: u32,
}

impl Window {
    /// Records a renewal for `secs` that set the timeouts to `timeout` (`secs` or one more).
    /// The guard follows, so closing still puts back timeouts of a different length.
    fn renewed(&mut self, secs: u32, timeout: u32) {
        self.timeout = timeout;
        if let Some(guard) = self.restore.guard.as_mut() {
            guard.timeout = secs;
        }
    }
}

impl fmt::Debug for Bluetooth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bluetooth")
            .field("adapter", &self.adapter.name())
            .field("address", &format_address(self.address))
            .field("iap2_channel", &self.channel)
            .field("running", &self.live.is_some())
            .finish_non_exhaustive()
    }
}

impl Bluetooth {
    /// Sets up the adapter and starts serving iAP2 over RFCOMM.
    ///
    /// In order: connects to BlueZ, picks the adapter, puts back `cfg.repair` if it names
    /// that adapter, powers it on, and registers the iAP2 server profile with its SDP
    /// record, the iAP2 client profile used by [`connect_iap2`](Self::connect_iap2), and
    /// the CarPlay record. The alias, Class of Device, pairing agent and discoverability
    /// wait for [`open_pairing_window`](Self::open_pairing_window). If a step fails, the
    /// steps before it are undone before the error is returned.
    ///
    /// Every RFCOMM connection a phone opens to the iAP2 channel arrives on the returned
    /// receiver. Connections that arrive after the receiver is dropped are rejected.
    ///
    /// # Errors
    ///
    /// See [`Error`]; each variant's message says how to fix the problem.
    pub async fn start(
        cfg: BluetoothConfig,
    ) -> Result<(Self, mpsc::Receiver<Iap2Connection>), Error> {
        cfg.validate()?;
        let session = Session::new().await.map_err(|e| Error::SystemBus {
            source: Box::new(e),
        })?;
        let adapter = adapter::open(&session, cfg.adapter.as_deref()).await?;
        let address = adapter
            .address()
            .await
            .map_err(|e| map_err("read the adapter address", e))?
            .0;
        // What a crashed run's pairing window left; kept pending if it cannot all go back.
        let mut pending = None;
        if let Some(repair) = cfg
            .repair
            .as_ref()
            .filter(|r| r.applies_to(adapter.name(), address))
        {
            tracing::info!(
                adapter = adapter.name(),
                "putting back adapter settings left by a pairing window"
            );
            let restore = Restore::from_public(repair);
            if let Err(e) = restore.apply(&adapter).await {
                tracing::warn!(error = %e, "could not fully put back the adapter settings; will retry");
                pending = Some(Window {
                    agent: None,
                    restore,
                    timeout: 0,
                });
            }
        }
        let saved = Saved::read(&adapter).await?;
        let mut restore = Restore::default();
        let dials = Arc::new(Dials::default());
        let trust_new = Arc::new(AtomicBool::new(false));
        match setup(&session, &adapter, &saved, &mut restore, &dials, &trust_new).await {
            Ok((parts, connections)) => {
                tracing::info!(
                    adapter = adapter.name(),
                    address = %format_address(parts.address),
                    channel = parts.channel,
                    "iAP2 Bluetooth service running"
                );
                let bt = Self {
                    adapter,
                    address: parts.address,
                    channel: parts.channel,
                    alias: cfg.alias,
                    events: parts.events,
                    dials,
                    window: Mutex::new(pending),
                    trust_new,
                    live: Some(Live {
                        session,
                        carplay: parts.carplay,
                        server_task: parts.server_task,
                        client_task: parts.client_task,
                        watch_task: parts.watch_task,
                        restore,
                    }),
                };
                Ok((bt, connections))
            }
            Err(e) => {
                if let Err(undo) = restore.apply(&adapter).await {
                    tracing::warn!(error = %undo, "could not fully undo adapter changes");
                }
                Err(e)
            }
        }
    }

    /// The adapter's public address, most significant byte first (`AA:BB:CC:DD:EE:FF` is
    /// `[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]`). The iAP2 identification message carries it.
    pub fn address(&self) -> [u8; 6] {
        self.address
    }

    /// The RFCOMM channel the iAP2 server listens on (and that the SDP record names).
    pub fn iap2_channel(&self) -> u8 {
        self.channel
    }

    /// The adapter name, such as `hci0`.
    pub fn adapter_name(&self) -> &str {
        self.adapter.name()
    }

    /// Subscribes to pairing and connection events.
    ///
    /// Each call returns an independent receiver that sees events from now on. A receiver
    /// that falls more than 64 events behind gets `RecvError::Lagged` and skips ahead.
    pub fn events(&self) -> broadcast::Receiver<BluetoothEvent> {
        self.events.subscribe()
    }

    /// Makes the adapter visible as the receiver for `open_for`, so a new iPhone can pair:
    /// Class of Device Car Audio (best effort), alias set to the configured name, our
    /// pairing agent registered as the default agent, and pairable and discoverable with
    /// BlueZ timeouts of `open_for` (whole seconds, at least 1), so BlueZ ends both by
    /// itself even if this process dies. Devices that pair while the window is open are
    /// marked trusted.
    ///
    /// Before it changes anything it calls `record` with everything it may change and the
    /// values to put back (see [`AdapterRestore`]); store that, so the next start can repair
    /// the adapter if this process dies. If a window is already open, its timers restart
    /// at `open_for` and nothing else changes.
    ///
    /// Returns whether a window is open now (`false` only after shutdown).
    ///
    /// Cancel-safe: if the future is dropped part way, what it changed is put back by
    /// [`close_pairing_window`](Self::close_pairing_window) or
    /// [`shutdown`](Self::shutdown).
    ///
    /// # Errors
    ///
    /// If BlueZ rejects a step. The steps before it are undone first; what could not be
    /// undone stays in [`pending_restore`](Self::pending_restore).
    pub async fn open_pairing_window(
        &self,
        open_for: Duration,
        record: impl FnOnce(&AdapterRestore),
    ) -> Result<bool, Error> {
        let Some(live) = self.live.as_ref() else {
            return Ok(false);
        };
        let secs = u32::try_from(open_for.as_secs()).unwrap_or(u32::MAX).max(1);
        let mut window = self.window.lock().await;
        if let Some(open) = window.as_mut()
            && open.agent.is_some()
        {
            // A different value, so bluetoothd sees a change and restarts the timers.
            let timeout = if open.timeout == secs {
                secs.saturating_add(1)
            } else {
                secs
            };
            adapter::rearm(&self.adapter, timeout).await?;
            open.renewed(secs, timeout);
            tracing::info!(seconds = timeout, "pairing window extended");
            return Ok(true);
        }

        // Plan everything first and keep it under the lock before changing anything, so an
        // interrupted open or a failed undo is put back later.
        let saved = Saved::read(&self.adapter).await?;
        let class = adapter::read_class(&self.adapter).await;
        let timeout = if saved.discoverable_timeout == secs || saved.pairable_timeout == secs {
            secs.saturating_add(1)
        } else {
            secs
        };
        let planned = Restore {
            power_off: false,
            alias: (saved.alias != self.alias).then(|| saved.alias_to_restore()),
            pairable: Some((saved.pairable, saved.pairable_timeout)),
            discoverable: Some((saved.discoverable, saved.discoverable_timeout)),
            class: class.filter(|c| !c.is_car_audio()),
            // Opening and renewing alternate between `secs` and one more.
            guard: Some(adapter::Guard {
                alias: self.alias.clone(),
                timeout: secs,
            }),
        };
        // Left over from a window whose close or undo failed: its values are the originals.
        let planned = match window.take() {
            Some(left) => left.restore.merged_with(planned),
            None => planned,
        };
        record(&planned.to_public(self.adapter.name(), self.address));
        let open = window.insert(Window {
            agent: None,
            restore: planned,
            timeout,
        });

        let opened = async {
            // Only from the class the plan holds, so every change has its value to put back.
            if let Some(class) = class {
                adapter::set_car_audio_class(&self.adapter, class).await;
            }
            if self.adapter.alias().await.ok().as_deref() != Some(self.alias.as_str()) {
                self.adapter
                    .set_alias(self.alias.clone())
                    .await
                    .map_err(|e| map_err("set the adapter alias", e))?;
            }
            open.agent = Some(
                live.session
                    .register_agent(agent::build(&self.adapter, &self.events))
                    .await
                    .map_err(|e| map_err("register the pairing agent", e))?,
            );
            self.trust_new.store(true, Ordering::Relaxed);
            adapter::open_window(&self.adapter, timeout).await
        }
        .await;
        if let Err(e) = opened {
            self.trust_new.store(false, Ordering::Relaxed);
            drop(open.agent.take());
            let undo = open.restore.apply(&self.adapter).await;
            match undo {
                Ok(()) => *window = None,
                Err(undo) => {
                    tracing::warn!(error = %undo, "could not fully undo the pairing window");
                }
            }
            return Err(e);
        }
        tracing::info!(
            adapter = self.adapter.name(),
            alias = self.alias,
            seconds = timeout,
            "pairing window open"
        );
        Ok(true)
    }

    /// Closes the pairing window: puts back the alias, class, pairable and discoverable
    /// state as they were before it opened (each only if it still has the window's value)
    /// and unregisters the agent. Also retries what an earlier close or undo could not put
    /// back. Does nothing if there is neither.
    ///
    /// # Errors
    ///
    /// The first error from putting the settings back; every step is still attempted, and
    /// what failed stays in [`pending_restore`](Self::pending_restore) for the next close
    /// or shutdown.
    pub async fn close_pairing_window(&self) -> Result<(), Error> {
        let mut window = self.window.lock().await;
        let Some(open) = window.as_mut() else {
            self.trust_new.store(false, Ordering::Relaxed);
            return Ok(());
        };
        let was_open = open.agent.is_some();
        let result = open.restore.apply(&self.adapter).await;
        self.trust_new.store(false, Ordering::Relaxed);
        drop(open.agent.take());
        if result.is_ok() {
            *window = None;
        }
        if was_open {
            tracing::info!(adapter = self.adapter.name(), "pairing window closed");
        }
        result
    }

    /// Adapter settings a pairing window changed and that have not been put back yet: while
    /// a window is open, or after a close or undo failed. Keep this stored until it is
    /// `None` (see [`AdapterRestore`]).
    pub async fn pending_restore(&self) -> Option<AdapterRestore> {
        self.window
            .lock()
            .await
            .as_ref()
            .map(|w| w.restore.to_public(self.adapter.name(), self.address))
    }

    /// Marks a paired device trusted, so BlueZ accepts its connections without asking a
    /// pairing agent. Devices that pair during a pairing window are trusted already; this
    /// is for phones paired before.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDevice`] if BlueZ does not know the device, [`Error::NotPaired`] if
    /// it is not paired, [`Error::Bluez`] if setting the flag fails.
    pub async fn trust(&self, peer: [u8; 6]) -> Result<(), Error> {
        let device = self.known_device(peer).await?;
        if !device
            .is_paired()
            .await
            .map_err(|e| map_err("read the device's pairing state", e))?
        {
            return Err(Error::NotPaired {
                peer: format_address(peer),
            });
        }
        adapter::trust(&self.adapter, peer)
            .await
            .map(drop)
            .map_err(|e| map_err("mark the device trusted", e))
    }

    /// Dials the phone's iAP2 service (UUID [`IAP2_DEVICE_UUID`]) and returns the
    /// connection.
    ///
    /// This is how the head unit reconnects to a phone it paired with before: the phone
    /// does not reconnect by itself. BlueZ pages the phone, looks up its iAP2 channel over
    /// SDP, and connects RFCOMM. Takes a few seconds, or up to 30 s if the phone is out of
    /// range.
    ///
    /// # Errors
    ///
    /// - [`Error::UnknownDevice`] / [`Error::NotPaired`]: the phone has to pair first.
    /// - [`Error::Iap2Unavailable`]: the phone's records do not list the iAP2 service.
    /// - [`Error::AlreadyConnected`]: an iAP2 channel to the phone is already open, or
    ///   another `connect_iap2` to it is in progress.
    /// - [`Error::Connect`]: anything else, typically the phone is out of range or has
    ///   Bluetooth off.
    pub async fn connect_iap2(&self, peer: [u8; 6]) -> Result<Iap2Connection, Error> {
        let shown = format_address(peer);
        let device = self.known_device(peer).await?;
        match device.is_paired().await {
            Ok(true) => {}
            Ok(false) => return Err(Error::NotPaired { peer: shown }),
            Err(e) => return Err(map_err("read the device's pairing state", e)),
        }
        let Some(mut pending) = self.dials.register(Address(peer)) else {
            return Err(Error::AlreadyConnected { peer: shown });
        };
        tracing::info!(peer = %shown, "dialing the phone's iAP2 service");
        let dial = tokio::time::timeout(DIAL_TIMEOUT, device.connect_profile(&IAP2_DEVICE_UUID));
        match dial.await {
            Err(_) => Err(Error::Connect {
                peer: shown,
                source: format!("no connection after {} s", DIAL_TIMEOUT.as_secs()).into(),
            }),
            Ok(Err(e)) => Err(dial_error(shown, e)),
            Ok(Ok(())) => match tokio::time::timeout(DIAL_DELIVERY_WAIT, &mut pending.rx).await {
                Ok(Ok(conn)) => Ok(conn),
                _ => Err(Error::Connect {
                    peer: shown,
                    source: "BlueZ reported the iAP2 profile connected but handed over no socket"
                        .into(),
                }),
            },
        }
    }

    /// Paired devices that look like iPhones: their SDP records list the iPhone iAP2
    /// service, or their Device ID names Apple as the vendor. Connected devices come first,
    /// then by address.
    ///
    /// BlueZ does not record when a device was last used, so to dial "the last phone" at
    /// startup, remember its address (for example the Bluetooth identifier the phone sends
    /// in iAP2 message 0x4E0E) and pick it from this list.
    ///
    /// # Errors
    ///
    /// Only if BlueZ cannot list the adapter's devices. Devices that disappear while being
    /// read are skipped.
    pub async fn paired_devices(&self) -> Result<Vec<PairedDevice>, Error> {
        let addrs = self
            .adapter
            .device_addresses()
            .await
            .map_err(|e| map_err("list Bluetooth devices", e))?;
        let mut out = Vec::new();
        for addr in addrs {
            let Ok(device) = self.adapter.device(addr) else {
                continue;
            };
            if !device.is_paired().await.unwrap_or(false) {
                continue;
            }
            let iap2 = device
                .uuids()
                .await
                .ok()
                .flatten()
                .is_some_and(|uuids| uuids.contains(&IAP2_DEVICE_UUID));
            let apple = device
                .modalias()
                .await
                .ok()
                .flatten()
                .is_some_and(|m| is_apple_vendor(&m.source, m.vendor));
            if !iap2 && !apple {
                continue;
            }
            let name = device
                .alias()
                .await
                .unwrap_or_else(|_| format_address(addr.0));
            let connected = device.is_connected().await.unwrap_or(false);
            out.push(PairedDevice::new(addr.0, name, connected, iap2));
        }
        out.sort_by_key(|d| (!d.connected, d.address));
        Ok(out)
    }

    /// Disconnects the device completely (BlueZ `Device1.Disconnect`): every profile,
    /// including open iAP2 channels, and the baseband link. Succeeds if it was not
    /// connected.
    ///
    /// The CarPlay session asks for this once the phone runs CarPlay over Wi-Fi.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDevice`] if BlueZ does not know the device, [`Error::Bluez`] if the
    /// disconnect fails.
    pub async fn disconnect(&self, peer: [u8; 6]) -> Result<(), Error> {
        let device = self.known_device(peer).await?;
        tracing::info!(peer = %format_address(peer), "disconnecting Bluetooth device");
        match device.disconnect().await {
            Ok(()) => Ok(()),
            Err(e) if is_bluez_error(&e, "NotConnected") => Ok(()),
            Err(e) if e.kind == ErrorKind::NotFound => Err(Error::UnknownDevice {
                peer: format_address(peer),
            }),
            Err(e) => Err(map_err("disconnect the device", e)),
        }
    }

    /// Forgets a paired device (BlueZ `Adapter1.RemoveDevice`): BlueZ disconnects it,
    /// deletes its link keys and drops it from the adapter, so it must pair again to
    /// connect. Succeeds if BlueZ does not know the device.
    ///
    /// The phone keeps its own record of the pairing until the user removes it there.
    ///
    /// # Errors
    ///
    /// [`Error::PermissionDenied`] or [`Error::Bluez`] if BlueZ refuses.
    pub async fn remove_device(&self, peer: [u8; 6]) -> Result<(), Error> {
        tracing::info!(peer = %format_address(peer), "removing the Bluetooth pairing");
        match self.adapter.remove_device(Address(peer)).await {
            Ok(()) => Ok(()),
            Err(e) if matches!(e.kind, ErrorKind::NotFound | ErrorKind::DoesNotExist) => Ok(()),
            Err(e) => Err(map_err("remove the device", e)),
        }
    }

    /// Closes the pairing window if one is open (which puts back the adapter's alias,
    /// class, pairable and discoverable state and unregisters the agent), unregisters the
    /// profiles, then powers the adapter off again if `start` powered it on.
    ///
    /// Open [`Iap2Stream`]s stay open; drop them to close the RFCOMM channels.
    ///
    /// # Errors
    ///
    /// Returns the first error from restoring adapter properties; the remaining steps are
    /// still attempted.
    pub async fn shutdown(mut self) -> Result<(), Error> {
        let window_result = self.close_pairing_window().await;
        let Some(live) = self.live.take() else {
            return window_result;
        };
        live.watch_task.abort();
        live.server_task.abort();
        live.client_task.abort();
        // The profile handles live inside the tasks; once a task has ended its handle is
        // dropped, which makes bluer unregister the profile.
        let _ = live.server_task.await;
        let _ = live.client_task.await;
        drop(live.carplay);
        wait_for_records_removed(&self.adapter).await;
        let result = live.restore.apply(&self.adapter).await;
        tracing::info!(
            adapter = self.adapter.name(),
            "iAP2 Bluetooth service stopped"
        );
        window_result.and(result)
    }

    /// A proxy for `peer`, or [`Error::UnknownDevice`] if BlueZ has no such device.
    async fn known_device(&self, peer: [u8; 6]) -> Result<bluer::Device, Error> {
        let unknown = || Error::UnknownDevice {
            peer: format_address(peer),
        };
        let known = self
            .adapter
            .device_addresses()
            .await
            .map_err(|e| map_err("list Bluetooth devices", e))?;
        if !known.contains(&Address(peer)) {
            return Err(unknown());
        }
        self.adapter.device(Address(peer)).map_err(|_| unknown())
    }
}

impl Drop for Bluetooth {
    fn drop(&mut self) {
        let Some(live) = self.live.take() else {
            return;
        };
        live.watch_task.abort();
        live.server_task.abort();
        live.client_task.abort();
        drop(live.carplay);
        let session = live.session;
        let restore = live.restore;
        let window = self.window.get_mut().take();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            tracing::warn!(
                "Bluetooth dropped without shutdown(); restoring adapter state in the background"
            );
            let adapter = self.adapter.clone();
            runtime.spawn(async move {
                if let Some(window) = window {
                    drop(window.agent);
                    if let Err(e) = window.restore.apply(&adapter).await {
                        tracing::warn!(error = %e, "could not restore the adapter after the pairing window");
                    }
                }
                if let Err(e) = restore.apply(&adapter).await {
                    tracing::warn!(error = %e, "could not restore adapter state");
                }
                drop(session);
            });
        } else {
            tracing::warn!(
                "Bluetooth dropped outside a Tokio runtime; adapter state was not restored"
            );
        }
    }
}

/// What `setup` hands back to `start`.
struct SetupParts {
    address: [u8; 6],
    channel: u8,
    events: broadcast::Sender<BluetoothEvent>,
    carplay: ProfileHandle,
    server_task: JoinHandle<()>,
    client_task: JoinHandle<()>,
    watch_task: JoinHandle<()>,
}

/// Powers the adapter on and registers the profiles, recording in `restore` what it
/// changes. On error, the profile handles are dropped (which unregisters them) and the
/// caller undoes the property changes.
async fn setup(
    session: &Session,
    adapter: &Adapter,
    saved: &Saved,
    restore: &mut Restore,
    dials: &Arc<Dials>,
    trust_new: &Arc<AtomicBool>,
) -> Result<(SetupParts, mpsc::Receiver<Iap2Connection>), Error> {
    if !saved.powered {
        restore.power_off = true;
        adapter::power_on(adapter).await?;
    }
    let address = adapter
        .address()
        .await
        .map_err(|e| map_err("read the adapter address", e))?;

    // The profiles go in now, so a phone that finds the adapter in a pairing window sees
    // the records straight away.
    let (events, _) = broadcast::channel(EVENT_QUEUE);

    let channel = profiles::pick_free_channel(address, adapter.name())?;
    let server = profiles::register_server(session, channel).await?;
    let client = profiles::register_client(session).await?;
    let carplay = profiles::register_carplay(session).await?;

    // Nothing below can fail. Connection requests that arrived meanwhile wait in bluer's
    // queue (BlueZ waits up to 25 s for the reply).
    let (queue_tx, queue_rx) = mpsc::channel(CONNECTION_QUEUE);
    let parts = SetupParts {
        address: address.0,
        channel,
        watch_task: tokio::spawn(watch::run(
            session.clone(),
            adapter.clone(),
            events.clone(),
            Arc::clone(trust_new),
        )),
        server_task: tokio::spawn(profiles::accept_loop(
            server,
            queue_tx.clone(),
            None,
            "incoming",
        )),
        client_task: tokio::spawn(profiles::accept_loop(
            client,
            queue_tx,
            Some(Arc::clone(dials)),
            "outgoing",
        )),
        events,
        carplay,
    };
    Ok((parts, queue_rx))
}

/// Maps a failed `Device1.ConnectProfile` to an [`Error`].
fn dial_error(peer: String, err: bluer::Error) -> Error {
    match err.kind {
        // "br-connection-profile-unavailable": the phone's records lack the UUID.
        ErrorKind::NotAvailable => Error::Iap2Unavailable { peer },
        ErrorKind::AlreadyConnected => Error::AlreadyConnected { peer },
        ErrorKind::NotFound => Error::UnknownDevice { peer },
        _ => Error::Connect {
            peer,
            source: Box::new(err),
        },
    }
}

/// Waits until BlueZ no longer lists our UUIDs on the adapter, so the records are gone
/// before shutdown returns.
async fn wait_for_records_removed(adapter: &Adapter) {
    let deadline = tokio::time::Instant::now() + UNREGISTER_WAIT;
    loop {
        match adapter.uuids().await {
            Ok(Some(uuids))
                if uuids.contains(&IAP2_SERVICE_UUID) || uuids.contains(&CARPLAY_SERVICE_UUID) => {}
            _ => return,
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::warn!("BlueZ still lists our UUIDs after unregistering the profiles");
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn bluez_error_names_bluer_maps() {
        // bluer turns `org.bluez.Error.<Name>` into `ErrorKind::<Name>` when it has that
        // variant; only the other names need `is_bluez_error`.
        assert_eq!(
            "DoesNotExist".parse::<ErrorKind>().ok(),
            Some(ErrorKind::DoesNotExist)
        );
        assert!("NotConnected".parse::<ErrorKind>().is_err());
    }

    #[test]
    fn renewal_at_another_length_moves_the_guard() {
        let mut window = Window {
            agent: None,
            restore: Restore {
                guard: Some(adapter::Guard {
                    alias: "CarPlay".to_owned(),
                    timeout: 180,
                }),
                ..Restore::default()
            },
            timeout: 180,
        };
        window.renewed(300, 300);
        assert_eq!(window.timeout, 300);
        // Closing puts back only timeouts the guard calls the window's, and the stored
        // record carries the same value.
        let stored = window.restore.to_public("hci0", [1, 2, 3, 4, 5, 6]);
        assert_eq!(stored.window_timeout, Some(300));
        // Renewing at the same length alternates with one more, which the guard covers.
        window.renewed(300, 301);
        assert_eq!(window.timeout, 301);
        assert_eq!(window.restore.guard.map(|g| g.timeout), Some(300));
    }

    #[test]
    fn public_types_are_send_and_sync() {
        // The app shares `Bluetooth` between tasks (for example `Arc<Bluetooth>` to dial
        // and disconnect) and moves streams into tasks.
        assert_send_sync::<Bluetooth>();
        assert_send_sync::<Iap2Connection>();
        assert_send_sync::<Iap2Stream>();
    }
}
