//! Turns BlueZ device property changes into [`BluetoothEvent`]s.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bluer::{Adapter, AdapterEvent, Address, DeviceEvent, DeviceProperty, Session, SessionEvent};
use futures::stream::{AbortHandle, BoxStream, SelectAll, Stream, StreamExt, abortable};
use tokio::sync::broadcast;

use crate::{BluetoothEvent, format_address};

/// Watches every device of `adapter` until the task is aborted. While `trust_new` is set, a
/// device that pairs is marked trusted before its `Paired` event goes out.
///
/// bluer ends the adapter's event stream when the adapter goes away (unplugged, or its
/// controller re-enumerated after a reset or resume). bluetoothd keeps the agent and the
/// profiles and sets them up again on an adapter that comes back, so the watch waits for
/// the adapter to come back under the same name and then watches it again.
pub(super) async fn run(
    session: Session,
    adapter: Adapter,
    events: broadcast::Sender<BluetoothEvent>,
    trust_new: Arc<AtomicBool>,
) {
    // Subscribed before the adapter's own events, so a return in between is not missed.
    let mut adapters = match session.events().await {
        Ok(stream) => Some(Box::pin(stream)),
        Err(e) => {
            tracing::warn!(error = %e, "cannot watch for the Bluetooth adapter coming back");
            None
        }
    };
    let mut gone = false;
    loop {
        let adapter_events = match adapter.events().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::warn!(error = %e, "cannot watch Bluetooth devices; no device events");
                return;
            }
        };
        // Checked after subscribing, so a removal from here on ends the stream.
        if is_present(&session, &adapter).await {
            if std::mem::take(&mut gone) {
                tracing::info!(
                    adapter = adapter.name(),
                    "Bluetooth adapter is back; watching its devices again"
                );
            }
            watch_devices(&adapter, adapter_events, &events, &trust_new).await;
            continue;
        }
        if !std::mem::replace(&mut gone, true) {
            tracing::info!(
                adapter = adapter.name(),
                "Bluetooth adapter gone; waiting for it to come back"
            );
        }
        let Some(adapters) = adapters.as_mut() else {
            return;
        };
        // Then checked again: an event can be older than the last check.
        loop {
            match adapters.next().await {
                Some(SessionEvent::AdapterAdded(name)) if name == adapter.name() => break,
                Some(_) => {}
                None => return,
            }
        }
    }
}

/// Whether BlueZ lists `adapter`. If BlueZ cannot be asked, it counts as present, so a slow
/// reply does not stop the watch (a subscription to an absent adapter still sees the
/// devices it gets when it comes back).
async fn is_present(session: &Session, adapter: &Adapter) -> bool {
    session
        .adapter_names()
        .await
        .map_or(true, |names| names.iter().any(|n| n == adapter.name()))
}

/// Watches every device of `adapter` until `adapter_events` ends.
async fn watch_devices(
    adapter: &Adapter,
    adapter_events: impl Stream<Item = AdapterEvent>,
    events: &broadcast::Sender<BluetoothEvent>,
    trust_new: &AtomicBool,
) {
    let mut adapter_events = std::pin::pin!(adapter_events);
    let mut watcher = Watcher {
        adapter,
        streams: SelectAll::new(),
        handles: HashMap::new(),
        seen: HashMap::new(),
    };
    match adapter.device_addresses().await {
        Ok(addrs) => {
            for addr in addrs {
                if let Some(now) = watcher.watch(addr).await {
                    watcher.seen.insert(addr, now);
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "cannot list known Bluetooth devices"),
    }
    let send = |ev: BluetoothEvent| {
        let adapter = adapter.clone();
        let events = events.clone();
        let trust = trust_new.load(Ordering::Relaxed);
        async move {
            if trust
                && let BluetoothEvent::Paired { peer } = ev
                && let Err(e) = super::adapter::trust(&adapter, peer).await
            {
                tracing::warn!(peer = %format_address(peer), error = %e, "could not mark the phone trusted");
            }
            tracing::info!("{ev}");
            let _ = events.send(ev);
        }
    };

    // bluer reports objects, not devices: every interface BlueZ adds to a device's object
    // (MediaControl1, Battery1, ...) arrives as `DeviceAdded`, and every interface it
    // removes arrives as `DeviceRemoved` and also ends that object's property stream.
    loop {
        tokio::select! {
            ev = adapter_events.next() => match ev {
                Some(AdapterEvent::DeviceAdded(addr)) if watcher.is_watching(addr) => {}
                Some(AdapterEvent::DeviceAdded(addr)) => {
                    if let Some(now) = watcher.watch(addr).await {
                        // A device that connects to us appears with Connected already
                        // true; report that, but not an existing pairing.
                        let before = Seen { paired: now.paired, connected: Some(false) };
                        for ev in watcher.resync(addr, before, now) {
                            send(ev).await;
                        }
                    }
                }
                Some(AdapterEvent::DeviceRemoved(addr)) => {
                    let before = watcher.unwatch(addr);
                    // Still there means only an interface went away: subscribe again and
                    // report what changed in between.
                    if let Some(now) = watcher.watch(addr).await {
                        let before = before.unwrap_or(now);
                        for ev in watcher.resync(addr, before, now) {
                            send(ev).await;
                        }
                    }
                }
                Some(AdapterEvent::PropertyChanged(_)) => {}
                None => {
                    tracing::debug!("adapter event stream ended");
                    return;
                }
            },
            Some((addr, ev)) = watcher.streams.next(), if !watcher.streams.is_empty() => {
                if let Some(ev) = watcher.translate(addr, &ev) {
                    send(ev).await;
                }
            }
        }
    }
}

struct Watcher<'a> {
    adapter: &'a Adapter,
    streams: SelectAll<BoxStream<'static, (Address, DeviceEvent)>>,
    handles: HashMap<Address, AbortHandle>,
    /// Last known flags per device. BlueZ can signal the same value more than once (seen
    /// with BlueZ 5.88: `Paired` again about a second after pairing, `Connected=false`
    /// twice on disconnect), and events report changes only.
    seen: HashMap<Address, Seen>,
}

impl Watcher<'_> {
    fn is_watching(&self, addr: Address) -> bool {
        self.handles.contains_key(&addr)
    }

    /// Subscribes to `addr`'s property changes and returns its current flags, or `None`
    /// (and no subscription) if BlueZ has no such device. Does not touch `seen`.
    async fn watch(&mut self, addr: Address) -> Option<Seen> {
        self.unwatch(addr);
        let device = self.adapter.device(addr).ok()?;
        let stream = match device.events().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::debug!(peer = %format_address(addr.0), error = %e, "cannot watch device");
                return None;
            }
        };
        let (stream, handle) = abortable(stream.map(move |ev| (addr, ev)));
        // Read the flags after subscribing, so a change in between is not lost.
        let Ok(connected) = device.is_connected().await else {
            handle.abort();
            return None;
        };
        self.streams.push(stream.boxed());
        self.handles.insert(addr, handle);
        Some(Seen {
            paired: device.is_paired().await.ok(),
            connected: Some(connected),
        })
    }

    /// Stops watching `addr`; returns its last known flags.
    fn unwatch(&mut self, addr: Address) -> Option<Seen> {
        if let Some(handle) = self.handles.remove(&addr) {
            handle.abort();
        }
        self.seen.remove(&addr)
    }

    /// Records `now` as `addr`'s state and returns the events for what differs from
    /// `before`.
    fn resync(&mut self, addr: Address, before: Seen, now: Seen) -> Vec<BluetoothEvent> {
        let (state, events) = changes(addr.0, before, now);
        self.seen.insert(addr, state);
        events
    }

    /// The event for a property change, if it is a change that is reported.
    fn translate(&mut self, addr: Address, ev: &DeviceEvent) -> Option<BluetoothEvent> {
        let (flag, value) = match ev {
            DeviceEvent::PropertyChanged(DeviceProperty::Paired(v)) => (Flag::Paired, *v),
            DeviceEvent::PropertyChanged(DeviceProperty::Connected(v)) => (Flag::Connected, *v),
            DeviceEvent::PropertyChanged(_) => return None,
        };
        if !self.seen.entry(addr).or_default().update(flag, value) {
            return None;
        }
        event_for(addr.0, flag, value)
    }
}

/// A device flag that produces events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flag {
    Paired,
    Connected,
}

/// Last known value of each flag; `None` until known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Seen {
    paired: Option<bool>,
    connected: Option<bool>,
}

impl Seen {
    /// Records `value` for `flag`; returns whether it differs from the last known value.
    fn update(&mut self, flag: Flag, value: bool) -> bool {
        let slot = match flag {
            Flag::Paired => &mut self.paired,
            Flag::Connected => &mut self.connected,
        };
        let changed = *slot != Some(value);
        *slot = Some(value);
        changed
    }
}

/// Applies the known flags of `now` on top of `before`; returns the resulting state and the
/// events for the flags that changed.
fn changes(peer: [u8; 6], mut before: Seen, now: Seen) -> (Seen, Vec<BluetoothEvent>) {
    let mut events = Vec::new();
    for (flag, value) in [(Flag::Paired, now.paired), (Flag::Connected, now.connected)] {
        if let Some(value) = value
            && before.update(flag, value)
            && let Some(ev) = event_for(peer, flag, value)
        {
            events.push(ev);
        }
    }
    (before, events)
}

fn event_for(peer: [u8; 6], flag: Flag, value: bool) -> Option<BluetoothEvent> {
    match (flag, value) {
        (Flag::Paired, true) => Some(BluetoothEvent::Paired { peer }),
        // Unpairing is not reported; BlueZ usually removes the device right after.
        (Flag::Paired, false) => None,
        (Flag::Connected, true) => Some(BluetoothEvent::Connected { peer }),
        (Flag::Connected, false) => Some(BluetoothEvent::Disconnected { peer }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_values_are_suppressed() {
        let mut seen = Seen::default();
        assert!(seen.update(Flag::Paired, true));
        assert!(
            !seen.update(Flag::Paired, true),
            "a repeated Paired=true is no change"
        );
        assert!(seen.update(Flag::Connected, true));
        assert!(seen.update(Flag::Connected, false));
        assert!(!seen.update(Flag::Connected, false));
        assert!(seen.update(Flag::Connected, true));
    }

    #[test]
    fn seeded_state_suppresses_echo() {
        let mut seen = Seen {
            paired: Some(true),
            connected: Some(false),
        };
        assert!(!seen.update(Flag::Paired, true));
        assert!(seen.update(Flag::Connected, true));
    }

    #[test]
    fn resync_reports_only_differences() {
        let peer = [1, 2, 3, 4, 5, 6];
        let state = |paired, connected| Seen {
            paired: Some(paired),
            connected: Some(connected),
        };
        // A device that appears while connected (before = "not connected").
        let (s, evs) = changes(peer, state(false, false), state(false, true));
        assert_eq!(evs, [BluetoothEvent::Connected { peer }]);
        assert_eq!(s, state(false, true));
        // An interface came and went, nothing else changed.
        let (_, evs) = changes(peer, state(true, true), state(true, true));
        assert_eq!(evs, Vec::<BluetoothEvent>::new());
        // It disconnected while the subscription was being renewed.
        let (_, evs) = changes(peer, state(true, true), state(true, false));
        assert_eq!(evs, [BluetoothEvent::Disconnected { peer }]);
        // Unknown values leave the old state alone.
        let (s, evs) = changes(peer, state(true, true), Seen::default());
        assert_eq!(evs, Vec::<BluetoothEvent>::new());
        assert_eq!(s, state(true, true));
    }

    #[test]
    fn events_for_flags() {
        let peer = [1, 2, 3, 4, 5, 6];
        assert_eq!(
            event_for(peer, Flag::Paired, true),
            Some(BluetoothEvent::Paired { peer })
        );
        assert_eq!(event_for(peer, Flag::Paired, false), None);
        assert_eq!(
            event_for(peer, Flag::Connected, true),
            Some(BluetoothEvent::Connected { peer })
        );
        assert_eq!(
            event_for(peer, Flag::Connected, false),
            Some(BluetoothEvent::Disconnected { peer })
        );
    }
}
