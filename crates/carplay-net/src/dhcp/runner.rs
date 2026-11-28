//! Tokio runner for [`DhcpEngine`] on a UDP socket bound to one interface.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;

use super::engine::{Destination, DhcpConfig, DhcpEngine, Lease, LeaseEvent};
use super::packet::{BOOTREQUEST, CLIENT_PORT, DhcpPacket, SERVER_PORT};
use crate::error::IoContext;
use crate::netlink::Netlink;
use crate::{Error, MacAddr, Result, iface};

/// How often leases and offers are checked for expiry.
const EXPIRY_TICK: Duration = Duration::from_secs(5);
/// Large enough for any DHCP message on a 1500-byte MTU link.
const RECV_BUFFER: usize = 1500;

/// A running DHCP server.
///
/// Dropping it stops the server; [`DhcpServer::shutdown`] does the same and waits for the
/// task to finish.
#[derive(Debug)]
pub struct DhcpServer {
    config: DhcpConfig,
    engine: Arc<Mutex<DhcpEngine>>,
    events: broadcast::Sender<LeaseEvent>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl DhcpServer {
    /// Binds UDP port 67 on `config.interface` (`SO_BINDTODEVICE`, `SO_BROADCAST`,
    /// `SO_REUSEADDR`) and starts serving. Must be called inside a tokio runtime.
    ///
    /// `config.server_ip` should already be assigned to the interface (for example by
    /// [`AccessPoint`](crate::ap::AccessPoint)); replies are sent from the interface's
    /// address.
    pub fn spawn(config: DhcpConfig) -> Result<Self> {
        let engine = DhcpEngine::new(&config)?;
        let ifindex = iface::index(&config.interface)?;
        if !iface::ipv4_addresses(&config.interface)?
            .iter()
            .any(|c| c.address == config.server_ip)
        {
            tracing::warn!(
                interface = %config.interface,
                server_ip = %config.server_ip,
                "DHCP server address is not assigned to the interface; replies may use another source address"
            );
        }
        let socket = bind_socket(&config.interface)?;
        let engine = Arc::new(Mutex::new(engine));
        let (events, _) = broadcast::channel(64);
        let (stop, stop_rx) = oneshot::channel();
        let task = tokio::spawn(serve(
            socket,
            Arc::clone(&engine),
            events.clone(),
            stop_rx,
            ifindex,
            config.interface.clone(),
        ));
        tracing::info!(
            interface = %config.interface,
            pool = %format!("{}-{}", config.pool_start, config.pool_end),
            "DHCP server started"
        );
        Ok(Self {
            config,
            engine,
            events,
            stop: Some(stop),
            task: Some(task),
        })
    }

    /// The configuration the server runs with.
    pub fn config(&self) -> &DhcpConfig {
        &self.config
    }

    /// Active leases, ordered by address.
    pub fn leases(&self) -> Vec<Lease> {
        self.engine
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .leases(Instant::now())
    }

    /// Subscribes to lease events from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<LeaseEvent> {
        self.events.subscribe()
    }

    /// Stops the server and waits for its task to end.
    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for DhcpServer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn bind_socket(interface: &str) -> Result<UdpSocket> {
    let context = |what: &str| format!("DHCP socket on `{interface}`: {what}");
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .with_context(|| context("socket()"))?;
    socket
        .set_reuse_address(true)
        .with_context(|| context("SO_REUSEADDR"))?;
    socket
        .bind_device(Some(interface.as_bytes()))
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                Error::PermissionDenied(format!(
                    "binding the DHCP socket to `{interface}` (SO_BINDTODEVICE) needs \
                 CAP_NET_RAW, which `carplay setup` grants (root also works)"
                ))
            } else {
                Error::io(context("SO_BINDTODEVICE"), e)
            }
        })?;
    socket
        .set_broadcast(true)
        .with_context(|| context("SO_BROADCAST"))?;
    socket
        .set_nonblocking(true)
        .with_context(|| context("O_NONBLOCK"))?;
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, SERVER_PORT);
    socket.bind(&addr.into()).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => Error::PermissionDenied(
            "binding UDP port 67 needs CAP_NET_BIND_SERVICE, which `carplay setup` grants \
             (root also works)"
                .into(),
        ),
        std::io::ErrorKind::AddrInUse => Error::InterfaceBusy(format!(
            "UDP port 67 on `{interface}` is in use by another DHCP server (dnsmasq?); stop it first"
        )),
        _ => Error::io(context("bind 0.0.0.0:67"), e),
    })?;
    UdpSocket::from_std(socket.into()).with_context(|| context("registering with tokio"))
}

async fn serve(
    socket: UdpSocket,
    engine: Arc<Mutex<DhcpEngine>>,
    events: broadcast::Sender<LeaseEvent>,
    mut stop: oneshot::Receiver<()>,
    ifindex: u32,
    interface: String,
) {
    let mut buf = vec![0u8; RECV_BUFFER];
    let mut tick = tokio::time::interval(EXPIRY_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = tick.tick() => {
                let expired = engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .expire(Instant::now());
                for event in expired {
                    tracing::info!(mac = %crate::mac::format(&event.mac), ip = %event.ip, "DHCP lease expired");
                    let _ = events.send(event);
                }
            }
            received = socket.recv_from(&mut buf) => {
                let (len, from) = match received {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(%interface, error = %e, "DHCP receive failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let packet = match DhcpPacket::parse(&buf[..len]) {
                    Ok(p) if p.op == BOOTREQUEST => p,
                    Ok(_) => continue,
                    Err(e) => {
                        tracing::debug!(%from, error = %e, "ignoring malformed DHCP datagram");
                        continue;
                    }
                };
                tracing::debug!(
                    %from,
                    mac = %packet.client_mac().map_or_else(String::new, |m| crate::mac::format(&m)),
                    kind = ?packet.options.message_type(),
                    "DHCP request"
                );
                let outcome = engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handle(&packet, Instant::now());
                if let Some(reply) = outcome.reply {
                    let bytes = reply.packet.to_bytes();
                    let target = resolve_destination(reply.destination, ifindex);
                    tracing::debug!(
                        %target,
                        kind = ?reply.packet.options.message_type(),
                        yiaddr = %reply.packet.yiaddr,
                        "DHCP reply"
                    );
                    if let Err(e) = socket.send_to(&bytes, target).await {
                        tracing::warn!(%interface, %target, error = %e, "sending DHCP reply failed");
                    }
                }
                for event in outcome.events {
                    tracing::info!(
                        kind = ?event.kind,
                        mac = %crate::mac::format(&event.mac),
                        ip = %event.ip,
                        hostname = event.hostname.as_deref().unwrap_or(""),
                        "DHCP lease event"
                    );
                    let _ = events.send(event);
                }
            }
        }
    }
    tracing::info!(%interface, "DHCP server stopped");
}

/// Maps a reply destination to a socket address. For [`Destination::UnicastToHardware`],
/// installs a neighbor entry so the kernel can deliver to an address the client cannot
/// answer ARP for yet; if that fails, falls back to broadcast.
fn resolve_destination(destination: Destination, ifindex: u32) -> SocketAddr {
    let to = |ip: Ipv4Addr, port: u16| SocketAddr::V4(SocketAddrV4::new(ip, port));
    match destination {
        Destination::Broadcast => to(Ipv4Addr::BROADCAST, CLIENT_PORT),
        Destination::Unicast(ip) => to(ip, CLIENT_PORT),
        Destination::Relay(ip) => to(ip, SERVER_PORT),
        Destination::UnicastToHardware { ip, mac } => match add_neighbor(ifindex, ip, mac) {
            Ok(()) => to(ip, CLIENT_PORT),
            Err(e) => {
                tracing::debug!(%ip, error = %e, "no neighbor entry for unicast reply; broadcasting");
                to(Ipv4Addr::BROADCAST, CLIENT_PORT)
            }
        },
    }
}

fn add_neighbor(ifindex: u32, ip: Ipv4Addr, mac: MacAddr) -> std::io::Result<()> {
    Netlink::open()?.replace_neighbor(ifindex, ip, mac)
}
