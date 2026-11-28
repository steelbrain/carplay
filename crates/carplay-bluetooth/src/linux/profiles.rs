//! The three BlueZ profiles, RFCOMM channel selection, and connection delivery.
//!
//! - iAP2 server (`...caff`): our SDP record and RFCOMM listener; the phone dials it,
//!   typically right after the first pairing.
//! - iAP2 client (`...cafe`): lets `Device1.ConnectProfile` dial the phone's iAP2 service
//!   (BlueZ does the SDP lookup and the RFCOMM connect, then hands over the socket).
//! - CarPlay (`EC884348-...`): a record without a listener, only so the UUID reaches EIR.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bluer::rfcomm::{Profile, ProfileHandle, ReqError, Role};
use bluer::{Address, ErrorKind, Session};
use futures::StreamExt;
use tokio::sync::{mpsc, oneshot};

use super::adapter::map_err;
use super::{Iap2Connection, Iap2Stream};
use crate::record::{
    CARPLAY_SERVICE_NAME, DEFAULT_SERVICE_NAME, candidate_channels, carplay_service_record,
    iap2_service_record,
};
use crate::{CARPLAY_SERVICE_UUID, Error, IAP2_DEVICE_UUID, IAP2_SERVICE_UUID, format_address};

/// Whether nothing listens on RFCOMM `channel` of the adapter with address `addr`.
///
/// bluetoothd binds its profile servers to the adapter's own address, and the kernel only
/// reports a conflict for the same (address, channel) pair, so the probe binds that pair.
pub(super) fn channel_is_free(addr: Address, channel: u8) -> Result<bool, Error> {
    let socket = bluer::rfcomm::Socket::new().map_err(|source| Error::Io {
        operation: "create an RFCOMM socket (is the `rfcomm` kernel module available?)",
        source,
    })?;
    match socket.bind(bluer::rfcomm::SocketAddr::new(addr, channel)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => Ok(false),
        Err(source) => Err(Error::Io {
            operation: "bind an RFCOMM socket to probe for a free channel",
            source,
        }),
    }
}

/// The first free channel in [`candidate_channels`] order.
pub(super) fn pick_free_channel(addr: Address, adapter: &str) -> Result<u8, Error> {
    for channel in candidate_channels() {
        if channel_is_free(addr, channel)? {
            return Ok(channel);
        }
    }
    Err(Error::NoFreeChannel {
        adapter: adapter.to_owned(),
    })
}

/// Registers the iAP2 server: SDP record plus RFCOMM listener on `channel`.
pub(super) async fn register_server(
    session: &Session,
    channel: u8,
) -> Result<ProfileHandle, Error> {
    let profile = Profile {
        uuid: IAP2_SERVICE_UUID,
        name: Some(DEFAULT_SERVICE_NAME.to_owned()),
        role: Some(Role::Server),
        channel: Some(u16::from(channel)),
        // Pairing comes first; BlueZ asks the agent to authorize, which accepts iAP2.
        require_authentication: Some(true),
        require_authorization: Some(true),
        service_record: Some(iap2_service_record(channel, DEFAULT_SERVICE_NAME)?),
        ..Profile::default()
    };
    register(session, profile, "register the iAP2 server profile").await
}

/// Registers the client side for the phone's iAP2 service, used by `connect_iap2`.
pub(super) async fn register_client(session: &Session) -> Result<ProfileHandle, Error> {
    let profile = Profile {
        uuid: IAP2_DEVICE_UUID,
        name: Some("iAP2 client".to_owned()),
        role: Some(Role::Client),
        require_authentication: Some(true),
        // Only dial when asked, not whenever the phone connects for another profile.
        auto_connect: Some(false),
        ..Profile::default()
    };
    register(session, profile, "register the iAP2 client profile").await
}

/// Registers the CarPlay record (no listener) so its UUID is advertised in EIR.
pub(super) async fn register_carplay(session: &Session) -> Result<ProfileHandle, Error> {
    let profile = Profile {
        uuid: CARPLAY_SERVICE_UUID,
        name: Some(CARPLAY_SERVICE_NAME.to_owned()),
        role: Some(Role::Server),
        service_record: Some(carplay_service_record(CARPLAY_SERVICE_NAME)?),
        ..Profile::default()
    };
    register(session, profile, "register the CarPlay record").await
}

async fn register(
    session: &Session,
    profile: Profile,
    operation: &'static str,
) -> Result<ProfileHandle, Error> {
    session.register_profile(profile).await.map_err(|e| {
        // BlueZ (`src/profile.c`) answers NotPermitted "UUID already registered" when
        // another process holds the UUID, and AlreadyExists for a repeated object path.
        let taken = e.kind == ErrorKind::AlreadyExists
            || (e.kind == ErrorKind::NotPermitted && e.message.contains("already registered"));
        if taken {
            Error::ProfileAlreadyRegistered
        } else {
            map_err(operation, e)
        }
    })
}

/// Outbound iAP2 connections waiting for BlueZ to deliver their socket.
#[derive(Debug, Default)]
pub(super) struct Dials {
    next_id: AtomicU64,
    waiting: Mutex<HashMap<Address, (u64, oneshot::Sender<Iap2Connection>)>>,
}

impl Dials {
    fn waiting(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<Address, (u64, oneshot::Sender<Iap2Connection>)>> {
        // The map stays consistent even if a holder panicked.
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a dial to `addr`; `None` if one is already waiting.
    pub(super) fn register(self: &Arc<Self>, addr: Address) -> Option<PendingDial> {
        let mut waiting = self.waiting();
        if waiting.contains_key(&addr) {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        waiting.insert(addr, (id, tx));
        Some(PendingDial {
            dials: Arc::clone(self),
            addr,
            id,
            rx,
        })
    }

    fn take(&self, addr: Address) -> Option<oneshot::Sender<Iap2Connection>> {
        self.waiting().remove(&addr).map(|(_, tx)| tx)
    }
}

/// A registered dial. Dropping it (for example when the caller's future is cancelled)
/// withdraws it, so a late connection goes to the general queue instead.
#[derive(Debug)]
pub(super) struct PendingDial {
    dials: Arc<Dials>,
    addr: Address,
    id: u64,
    pub(super) rx: oneshot::Receiver<Iap2Connection>,
}

impl Drop for PendingDial {
    fn drop(&mut self) {
        let mut waiting = self.dials.waiting();
        if waiting
            .get(&self.addr)
            .is_some_and(|(id, _)| *id == self.id)
        {
            waiting.remove(&self.addr);
        }
    }
}

/// Accepts every connection BlueZ hands to `profile`. A connection for a peer with a
/// waiting dial goes to that dial; everything else goes to `queue`, or is rejected when
/// nobody receives from `queue` any more.
pub(super) async fn accept_loop(
    mut profile: ProfileHandle,
    queue: mpsc::Sender<Iap2Connection>,
    dials: Option<Arc<Dials>>,
    direction: &'static str,
) {
    while let Some(req) = profile.next().await {
        let peer = req.device();
        let shown = format_address(peer.0);
        let waiter = dials.as_ref().and_then(|d| d.take(peer));
        if waiter.is_none() && queue.is_closed() {
            tracing::info!(peer = %shown, direction, "rejecting iAP2 connection: nobody is receiving");
            req.reject(ReqError::Rejected);
            continue;
        }
        let stream = match req.accept() {
            Ok(stream) => stream,
            Err(e) => {
                tracing::warn!(peer = %shown, direction, error = %e, "could not accept iAP2 connection");
                continue;
            }
        };
        tracing::info!(peer = %shown, direction, "iAP2 RFCOMM connection opened");
        let mut conn = Iap2Connection {
            peer: peer.0,
            stream: Iap2Stream::new(stream),
        };
        if let Some(waiter) = waiter {
            match waiter.send(conn) {
                Ok(()) => continue,
                // The dialer gave up meanwhile; deliver it like an incoming connection.
                Err(returned) => conn = returned,
            }
        }
        if queue.send(conn).await.is_err() {
            tracing::info!(peer = %shown, direction, "dropping iAP2 connection: nobody is receiving");
        }
    }
    tracing::debug!(direction, "BlueZ stopped delivering iAP2 connections");
}
