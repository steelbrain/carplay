//! mDNS / DNS-SD on one interface: advertise services and browse for others.
//!
//! Built on the `mdns-sd` crate (see the crate docs for why). An [`Mdns`] owns one
//! responder restricted to a single interface: it answers and announces only there, over
//! IPv4 and IPv6, and published services carry that interface's IPv4 address (A) and its
//! IPv6 addresses including the link-local one (AAAA). Addresses are read when a service is
//! registered or re-announced, and the daemon looks at the interface again every 5 s: an
//! address that appeared is announced then, and one that went is left out of later answers
//! (no goodbye is sent for it, so peers keep it until its 120 s TTL runs out). Register
//! after the interface is configured (for example after
//! [`AccessPoint::start`](crate::ap::AccessPoint::start) returns), so the first
//! announcement already carries its addresses.
//!
//! ```no_run
//! # async fn demo() -> carplay_net::Result<()> {
//! use carplay_net::mdns::{Mdns, ServiceSpec};
//! use futures::StreamExt;
//!
//! let mdns = Mdns::new("wlan0")?;
//! let handle = mdns.register(&ServiceSpec {
//!     instance_name: "Head Unit".into(),
//!     service_type: "_example._tcp".into(),
//!     port: 7000,
//!     txt: vec![("id".into(), b"abc".to_vec())],
//!     host_name: "head-unit".into(),
//! })?;
//! mdns.announce(&handle)?; // re-announce on demand
//!
//! let mut browser = mdns.browse("_example._tcp")?;
//! while let Some(event) = browser.next().await {
//!     println!("{event:?}");
//! }
//! # Ok(()) }
//! ```

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr, SocketAddrV6};
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::Stream;
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo, TxtProperty, UnregisterStatus};

use crate::{Error, Result, iface};

/// How long to wait for the daemon thread to confirm unregister / shutdown.
const DAEMON_REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// A service to advertise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSpec {
    /// Instance name, shown to users (UTF-8, up to 63 bytes). Dots are allowed.
    pub instance_name: String,
    /// Service type such as `_example._tcp` (a trailing `.local.` is optional).
    pub service_type: String,
    /// Port the service listens on.
    pub port: u16,
    /// TXT record entries as key / value pairs. Keys are printable ASCII without `=`; an
    /// empty value is published as `key=`.
    pub txt: Vec<(String, Vec<u8>)>,
    /// Host name for the SRV target and address records, such as `head-unit` (a trailing
    /// `.local.` is optional).
    pub host_name: String,
}

/// Identifies a registered service.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServiceHandle {
    fullname: String,
}

impl ServiceHandle {
    /// The service's full DNS-SD name, for example `Head Unit._example._tcp.local.`.
    pub fn fullname(&self) -> &str {
        &self.fullname
    }
}

/// A resolved service instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedService {
    /// Instance name, unescaped.
    pub instance_name: String,
    /// Full DNS-SD name (escaped).
    pub fullname: String,
    /// Service type with domain, for example `_example._tcp.local.`.
    pub service_type: String,
    /// SRV target host, for example `phone.local.`.
    pub host_name: String,
    /// SRV port.
    pub port: u16,
    /// IPv4 and IPv6 addresses, IPv4 first. IPv6 link-local addresses are scoped to
    /// [`ResolvedService::interface_index`].
    pub addrs: Vec<IpAddr>,
    /// TXT record entries; a key without `=` has an empty value.
    pub txt: Vec<(String, Vec<u8>)>,
    /// Index of the interface the service was found on.
    pub interface_index: u32,
}

impl ResolvedService {
    /// Socket addresses for [`ResolvedService::addrs`] and the port, with the scope set on
    /// IPv6 link-local addresses so they can be connected to directly.
    pub fn socket_addrs(&self) -> Vec<SocketAddr> {
        self.addrs
            .iter()
            .map(|ip| match ip {
                IpAddr::V6(v6) if v6.is_unicast_link_local() => {
                    SocketAddr::V6(SocketAddrV6::new(*v6, self.port, 0, self.interface_index))
                }
                ip => SocketAddr::new(*ip, self.port),
            })
            .collect()
    }

    /// The value of TXT key `key` (case-insensitive, as RFC 6763 §6.4 specifies).
    pub fn txt_value(&self, key: &str) -> Option<&[u8]> {
        self.txt
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_slice())
    }
}

/// A change seen while browsing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BrowseEvent {
    /// An instance was resolved (or its records changed).
    Resolved(ResolvedService),
    /// An instance went away (goodbye packet or records expired).
    Removed {
        /// Instance name, unescaped.
        instance_name: String,
        /// Full DNS-SD name (escaped).
        fullname: String,
    },
}

/// An mDNS responder and browser bound to one interface.
///
/// Dropping it sends goodbye packets for the registered services and stops the daemon
/// thread; any [`Browser`] from it ends.
pub struct Mdns {
    daemon: ServiceDaemon,
    interface: String,
    ifindex: u32,
    services: Mutex<HashMap<String, ServiceInfo>>,
}

impl fmt::Debug for Mdns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mdns")
            .field("interface", &self.interface)
            .field("ifindex", &self.ifindex)
            .finish_non_exhaustive()
    }
}

fn mdns_error(context: &str) -> impl FnOnce(mdns_sd::Error) -> Error + '_ {
    move |e| Error::Mdns(format!("{context}: {e}"))
}

impl Mdns {
    /// Starts a responder that uses only `interface` (loopback and every other interface
    /// are disabled).
    pub fn new(interface: &str) -> Result<Self> {
        let ifindex = iface::index(interface)?;
        let daemon = ServiceDaemon::new().map_err(mdns_error("starting the mDNS daemon"))?;
        let select = || -> mdns_sd::Result<()> {
            daemon.disable_interface(IfKind::All)?;
            daemon.disable_interface(IfKind::LoopbackV4)?;
            daemon.disable_interface(IfKind::LoopbackV6)?;
            daemon.enable_interface(IfKind::Name(interface.to_owned()))
        };
        if let Err(e) = select() {
            let _ = daemon.shutdown();
            return Err(Error::Mdns(format!(
                "selecting interface `{interface}`: {e}"
            )));
        }
        Ok(Self {
            daemon,
            interface: interface.to_owned(),
            ifindex,
            services: Mutex::new(HashMap::new()),
        })
    }

    /// The interface this responder uses.
    pub fn interface(&self) -> &str {
        &self.interface
    }

    /// Publishes a service: probes for name conflicts, then announces PTR, SRV, TXT, and
    /// the host's A and AAAA records on the interface.
    pub fn register(&self, spec: &ServiceSpec) -> Result<ServiceHandle> {
        let info = service_info(spec)?;
        let fullname = info.get_fullname().to_owned();
        self.daemon
            .register(info.clone())
            .map_err(mdns_error("registering service"))?;
        tracing::info!(
            interface = %self.interface,
            service = %fullname,
            port = spec.port,
            "mDNS service registered"
        );
        self.lock().insert(fullname.clone(), info);
        Ok(ServiceHandle { fullname })
    }

    /// Announces a registered service again right away (no probing), re-reading the
    /// interface's addresses. Useful just before asking a peer to look for it.
    pub fn announce(&self, handle: &ServiceHandle) -> Result<()> {
        let mut info =
            self.lock().get(&handle.fullname).cloned().ok_or_else(|| {
                Error::Mdns(format!("`{}` is not registered here", handle.fullname))
            })?;
        info.set_requires_probe(false);
        self.daemon
            .register(info)
            .map_err(mdns_error("re-announcing service"))
    }

    /// Withdraws a service, sending goodbye packets.
    pub async fn unregister(&self, handle: &ServiceHandle) -> Result<()> {
        self.lock().remove(&handle.fullname);
        let reply = self
            .daemon
            .unregister(&handle.fullname)
            .map_err(mdns_error("unregistering service"))?;
        match tokio::time::timeout(DAEMON_REPLY_TIMEOUT, reply.recv_async()).await {
            Ok(Ok(UnregisterStatus::OK)) => Ok(()),
            Ok(Ok(UnregisterStatus::NotFound)) => Err(Error::Mdns(format!(
                "`{}` was not registered",
                handle.fullname
            ))),
            Ok(Err(_)) => Err(Error::Mdns("mDNS daemon stopped".into())),
            Err(_) => Err(Error::Timeout("waiting for mDNS unregister".into())),
        }
    }

    /// Browses for `service_type` (for example `_example._tcp`) on the interface. The
    /// returned stream yields instances as they are resolved; dropping it stops browsing.
    pub fn browse(&self, service_type: &str) -> Result<Browser> {
        let service_type = normalize_service_type(service_type)?;
        let receiver = self
            .daemon
            .browse(&service_type)
            .map_err(mdns_error("starting browse"))?;
        Ok(Browser {
            events: Box::pin(receiver.into_stream()),
            daemon: self.daemon.clone(),
            service_type,
            ifindex: self.ifindex,
        })
    }

    /// Sends goodbye packets for every registered service and stops the daemon thread.
    pub async fn shutdown(self) -> Result<()> {
        let reply = self
            .daemon
            .shutdown()
            .map_err(mdns_error("shutting down"))?;
        match tokio::time::timeout(DAEMON_REPLY_TIMEOUT, reply.recv_async()).await {
            Ok(_) => Ok(()),
            Err(_) => Err(Error::Timeout("waiting for the mDNS daemon to stop".into())),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, ServiceInfo>> {
        self.services.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Mdns {
    fn drop(&mut self) {
        // Already shut down if `shutdown` ran; the error is expected then.
        let _ = self.daemon.shutdown();
    }
}

/// A stream of [`BrowseEvent`]s for one service type. Dropping it stops the browse.
pub struct Browser {
    events: Pin<Box<dyn Stream<Item = ServiceEvent> + Send>>,
    daemon: ServiceDaemon,
    service_type: String,
    ifindex: u32,
}

impl fmt::Debug for Browser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Browser")
            .field("service_type", &self.service_type)
            .field("ifindex", &self.ifindex)
            .finish_non_exhaustive()
    }
}

impl Browser {
    /// The service type being browsed, with domain.
    pub fn service_type(&self) -> &str {
        &self.service_type
    }

    fn convert(&self, event: ServiceEvent) -> Option<BrowseEvent> {
        match event {
            ServiceEvent::ServiceResolved(service) => {
                let mut addrs: Vec<IpAddr> = service
                    .addresses
                    .iter()
                    .map(mdns_sd::ScopedIp::to_ip_addr)
                    .collect();
                addrs.sort_by_key(|a| (a.is_ipv6(), *a));
                addrs.dedup();
                let txt = service
                    .txt_properties
                    .iter()
                    .map(|p| {
                        (
                            p.key().to_owned(),
                            p.val().map(<[u8]>::to_vec).unwrap_or_default(),
                        )
                    })
                    .collect();
                Some(BrowseEvent::Resolved(ResolvedService {
                    instance_name: mdns_sd::instance_name_unescaped(&service.fullname),
                    fullname: service.fullname.clone(),
                    service_type: service.ty_domain.clone(),
                    host_name: service.host.clone(),
                    port: service.port,
                    addrs,
                    txt,
                    interface_index: self.ifindex,
                }))
            }
            ServiceEvent::ServiceRemoved(_, fullname) => Some(BrowseEvent::Removed {
                instance_name: mdns_sd::instance_name_unescaped(&fullname),
                fullname,
            }),
            _ => None,
        }
    }
}

impl Stream for Browser {
    type Item = BrowseEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<BrowseEvent>> {
        loop {
            match self.events.as_mut().poll_next(cx) {
                Poll::Ready(Some(event)) => {
                    if let Some(event) = self.convert(event) {
                        return Poll::Ready(Some(event));
                    }
                }
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.daemon.stop_browse(&self.service_type);
    }
}

/// `_x._tcp`, `_x._tcp.local` or `_x._tcp.local.` -> `_x._tcp.local.`.
fn normalize_service_type(service_type: &str) -> Result<String> {
    let bare = service_type.trim_end_matches('.');
    let bare = bare.strip_suffix(".local").unwrap_or(bare);
    let valid = bare.split_once('.').is_some_and(|(name, proto)| {
        name.len() > 1
            && name.len() <= 16
            && name.starts_with('_')
            && name[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && (proto == "_tcp" || proto == "_udp")
    });
    if valid {
        Ok(format!("{bare}.local."))
    } else {
        Err(Error::InvalidConfig(format!(
            "`{service_type}` is not a DNS-SD service type like `_example._tcp` \
             (name of 1 to 15 letters, digits, or hyphens, then `_tcp` or `_udp`)"
        )))
    }
}

/// `host`, `host.local` or `host.local.` -> `host.local.`.
fn normalize_host_name(host_name: &str) -> Result<String> {
    let bare = host_name.trim_end_matches('.');
    let bare = bare.strip_suffix(".local").unwrap_or(bare);
    let valid = !bare.is_empty()
        && bare.len() <= 63
        && !bare.starts_with('-')
        && !bare.ends_with('-')
        && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if valid {
        Ok(format!("{bare}.local."))
    } else {
        Err(Error::InvalidConfig(format!(
            "`{host_name}` is not a valid mDNS host name (letters, digits, and inner hyphens)"
        )))
    }
}

fn service_info(spec: &ServiceSpec) -> Result<ServiceInfo> {
    let service_type = normalize_service_type(&spec.service_type)?;
    let host_name = normalize_host_name(&spec.host_name)?;
    if spec.instance_name.is_empty() || spec.instance_name.len() > 63 {
        return Err(Error::InvalidConfig(format!(
            "mDNS instance name must be 1 to 63 bytes, got {}",
            spec.instance_name.len()
        )));
    }
    let mut properties = Vec::with_capacity(spec.txt.len());
    for (key, value) in &spec.txt {
        if key.is_empty() || key.contains('=') || !key.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err(Error::InvalidConfig(format!(
                "TXT key `{key}` must be non-empty printable ASCII without `=`"
            )));
        }
        properties.push(TxtProperty::from((key.as_str(), value.as_slice())));
    }
    let info = ServiceInfo::new(
        &service_type,
        &spec.instance_name,
        &host_name,
        "",
        spec.port,
        properties,
    )
    .map_err(|e| Error::InvalidConfig(format!("mDNS service: {e}")))?;
    Ok(info.enable_addr_auto())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_names() {
        for t in [
            "_carplay._tcp",
            "_carplay._tcp.local",
            "_carplay._tcp.local.",
        ] {
            assert_eq!(normalize_service_type(t).unwrap(), "_carplay._tcp.local.");
        }
        assert_eq!(
            normalize_service_type("_x-y._udp").unwrap(),
            "_x-y._udp.local."
        );
        for bad in [
            "carplay._tcp",
            "_carplay",
            "_carplay._sctp",
            "_._tcp",
            "_a b._tcp",
            "_sixteen-chars-xx._tcp",
        ] {
            assert!(normalize_service_type(bad).is_err(), "{bad}");
        }
        assert_eq!(
            normalize_host_name("head-unit").unwrap(),
            "head-unit.local."
        );
        assert_eq!(
            normalize_host_name("head-unit.local.").unwrap(),
            "head-unit.local."
        );
        for bad in ["", "-x", "x-", "a.b", "has space"] {
            assert!(normalize_host_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn builds_service_info() {
        let spec = ServiceSpec {
            instance_name: "My Unit".into(),
            service_type: "_example._tcp".into(),
            port: 7000,
            txt: vec![
                ("id".into(), b"ab:cd".to_vec()),
                ("flag".into(), Vec::new()),
            ],
            host_name: "unit".into(),
        };
        let info = service_info(&spec).unwrap();
        assert_eq!(info.get_fullname(), "My Unit._example._tcp.local.");
        assert_eq!(info.get_hostname(), "unit.local.");
        assert_eq!(info.get_property_val("id"), Some(Some(&b"ab:cd"[..])));
        assert!(info.is_addr_auto());

        let mut bad = spec.clone();
        bad.txt = vec![("a=b".into(), Vec::new())];
        assert!(service_info(&bad).is_err());
        let mut bad = spec;
        bad.instance_name = "x".repeat(64);
        assert!(service_info(&bad).is_err());
    }

    #[test]
    fn socket_addrs_scope_link_local() {
        let service = ResolvedService {
            instance_name: "x".into(),
            fullname: "x._a._tcp.local.".into(),
            service_type: "_a._tcp.local.".into(),
            host_name: "h.local.".into(),
            port: 7000,
            addrs: vec!["192.168.43.10".parse().unwrap(), "fe80::1".parse().unwrap()],
            txt: vec![("ID".into(), b"42".to_vec())],
            interface_index: 3,
        };
        let addrs = service.socket_addrs();
        assert_eq!(addrs[0], "192.168.43.10:7000".parse().unwrap());
        assert_eq!(addrs[1], "[fe80::1%3]:7000".parse().unwrap());
        assert_eq!(service.txt_value("id"), Some(&b"42"[..]));
    }
}
