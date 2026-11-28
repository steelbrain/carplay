//! Sans-IO DHCPv4 server core: lease allocation and the message handling of RFC 2131 §4.3.
//!
//! [`DhcpEngine::handle`] takes a parsed request and the current time and returns the reply
//! (with where to send it) plus lease events. Nothing here touches sockets or clocks, so the
//! behavior is unit-tested with byte-exact packets.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use super::packet::{
    BOOTREPLY, BOOTREQUEST, DhcpOptions, DhcpPacket, FLAG_BROADCAST, MessageType, code,
};
use crate::{Error, MacAddr};

/// How long an offered address stays reserved for the client it was offered to.
const OFFER_HOLD: Duration = Duration::from_secs(60);
/// How long an address reported in a DHCPDECLINE stays out of the pool.
const DECLINE_HOLD: Duration = Duration::from_secs(600);
/// Upper bound on pool size, which keeps allocation scans cheap.
const MAX_POOL_SIZE: u32 = 65_536;

/// DHCP server configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpConfig {
    /// Interface to serve on (used by [`DhcpServer`](super::DhcpServer); ignored by the
    /// engine).
    pub interface: String,
    /// The server's own address on that interface. Sent as the server identifier.
    pub server_ip: Ipv4Addr,
    /// Prefix length of the served subnet.
    pub prefix_len: u8,
    /// First address handed out.
    pub pool_start: Ipv4Addr,
    /// Last address handed out (inclusive).
    pub pool_end: Ipv4Addr,
    /// Lease duration. T1 and T2 are sent as 1/2 and 7/8 of it.
    pub lease_time: Duration,
    /// Default gateway (option 3). `None` by default: the head unit does not route to the
    /// internet, so clients keep using their other uplinks for it.
    pub router: Option<Ipv4Addr>,
    /// DNS servers (option 6). Empty by default.
    pub dns_servers: Vec<Ipv4Addr>,
    /// Domain name (option 15).
    pub domain_name: Option<String>,
    /// Answer requests for addresses this server has no record of (INIT-REBOOT after a
    /// server restart, or RENEWING with an unknown address) with ACK or NAK instead of
    /// staying silent. Right when this server is the only one on the link, as on the AP.
    pub authoritative: bool,
}

impl DhcpConfig {
    /// A configuration for `server_ip/prefix_len` on `interface`: pool from the 10th host
    /// address (or the first, in subnets of fewer than 20 hosts) to the last, one hour leases,
    /// no router or DNS, authoritative.
    pub fn new(interface: impl Into<String>, server_ip: Ipv4Addr, prefix_len: u8) -> Self {
        let subnet = Subnet::new(server_ip, prefix_len);
        let first = subnet.network.saturating_add(1);
        let last = subnet.broadcast().saturating_sub(1);
        let start = if last.saturating_sub(first) >= 20 {
            subnet.network.saturating_add(10)
        } else {
            first
        };
        Self {
            interface: interface.into(),
            server_ip,
            prefix_len,
            pool_start: Ipv4Addr::from(start),
            pool_end: Ipv4Addr::from(last),
            lease_time: Duration::from_secs(3600),
            router: None,
            dns_servers: Vec::new(),
            domain_name: None,
            authoritative: true,
        }
    }

    /// Checks that the addresses are consistent and the values encodable.
    pub fn validate(&self) -> Result<(), Error> {
        let bad = |msg: String| Err(Error::InvalidConfig(msg));
        if !(1..=30).contains(&self.prefix_len) {
            return bad(format!(
                "DHCP prefix length {} must be between 1 and 30",
                self.prefix_len
            ));
        }
        let subnet = Subnet::new(self.server_ip, self.prefix_len);
        let host = |ip: Ipv4Addr| {
            let v = u32::from(ip);
            subnet.contains(ip) && v != subnet.network && v != subnet.broadcast()
        };
        if !host(self.server_ip) {
            return bad(format!(
                "server address {} is the network or broadcast address of /{}",
                self.server_ip, self.prefix_len
            ));
        }
        for (name, ip) in [("pool start", self.pool_start), ("pool end", self.pool_end)] {
            if !host(ip) {
                return bad(format!(
                    "DHCP {name} {ip} is not a host address in {}/{}",
                    Ipv4Addr::from(subnet.network),
                    self.prefix_len
                ));
            }
        }
        let (start, end) = (u32::from(self.pool_start), u32::from(self.pool_end));
        if start > end {
            return bad(format!(
                "DHCP pool start {} is after pool end {}",
                self.pool_start, self.pool_end
            ));
        }
        if end - start >= MAX_POOL_SIZE {
            return bad(format!(
                "DHCP pool has {} addresses; the maximum is {MAX_POOL_SIZE}",
                u64::from(end - start) + 1
            ));
        }
        if start == end && start == u32::from(self.server_ip) {
            return bad("the DHCP pool contains only the server's own address".into());
        }
        if self.lease_time < Duration::from_secs(60)
            || self.lease_time.as_secs() >= u64::from(u32::MAX)
        {
            return bad(format!(
                "DHCP lease time {:?} must be at least 60 s and less than 2^32 s",
                self.lease_time
            ));
        }
        if self
            .domain_name
            .as_ref()
            .is_some_and(|d| d.is_empty() || d.len() > 253)
        {
            return bad("DHCP domain name must be 1 to 253 bytes".into());
        }
        Ok(())
    }
}

/// An active lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    /// Client hardware address.
    pub mac: MacAddr,
    /// Leased address.
    pub ip: Ipv4Addr,
    /// Client identifier (option 61), if the client sent one.
    pub client_id: Option<Vec<u8>>,
    /// Host name (option 12), if the client sent one.
    pub hostname: Option<String>,
    /// When the lease runs out unless renewed.
    pub expires_at: Instant,
}

/// What happened to a lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LeaseEventKind {
    /// The client received an address it did not hold before (DHCPACK).
    Bound,
    /// The client extended a lease it already held (DHCPACK).
    Renewed,
    /// The client gave the address back (DHCPRELEASE).
    Released,
    /// The lease ran out.
    Expired,
    /// The client reported the address in use by someone else (DHCPDECLINE); it is withheld
    /// from the pool for 10 minutes.
    Declined,
}

/// A lease change, as reported by [`DhcpEngine`] and [`DhcpServer`](super::DhcpServer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseEvent {
    /// What happened.
    pub kind: LeaseEventKind,
    /// Client hardware address.
    pub mac: MacAddr,
    /// The address concerned.
    pub ip: Ipv4Addr,
    /// The client's host name, if known.
    pub hostname: Option<String>,
}

/// Where a reply must be sent (RFC 2131 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// To 255.255.255.255, client port.
    Broadcast,
    /// To this address, client port; the client already has it configured.
    Unicast(Ipv4Addr),
    /// To `ip`, client port, but the client cannot answer ARP for `ip` yet: the sender must
    /// resolve `ip` to `mac` itself (a static neighbor entry), or broadcast instead.
    UnicastToHardware {
        /// The address being assigned.
        ip: Ipv4Addr,
        /// The client's hardware address.
        mac: MacAddr,
    },
    /// To this relay agent, server port.
    Relay(Ipv4Addr),
}

/// A reply to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The message.
    pub packet: DhcpPacket,
    /// Where to send it.
    pub destination: Destination,
}

/// The result of handling one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The reply, if the request calls for one.
    pub reply: Option<Reply>,
    /// Lease changes caused by the request.
    pub events: Vec<LeaseEvent>,
}

#[derive(Debug, Clone, Copy)]
struct Subnet {
    network: u32,
    mask: u32,
}

impl Subnet {
    fn new(ip: Ipv4Addr, prefix_len: u8) -> Self {
        let mask = match prefix_len {
            0 => 0,
            p if p >= 32 => u32::MAX,
            p => u32::MAX << (32 - u32::from(p)),
        };
        Self {
            network: u32::from(ip) & mask,
            mask,
        }
    }

    fn broadcast(self) -> u32 {
        self.network | !self.mask
    }

    fn contains(self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask == self.network
    }
}

/// Identifies a client: its client identifier if it sent one, else its hardware address.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientKey(Vec<u8>);

impl ClientKey {
    fn of(request: &DhcpPacket, mac: MacAddr) -> Self {
        let mut key = Vec::with_capacity(8);
        if let Some(id) = request.options.client_id() {
            key.push(0);
            key.extend_from_slice(id);
        } else {
            key.push(1);
            key.extend_from_slice(&mac);
        }
        Self(key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Offered, reserved until the instant.
    Offered(Instant),
    /// Leased until the instant.
    Bound(Instant),
    /// Released or expired. The address is remembered so the client gets it back, but other
    /// clients may take it once no never-used address is left.
    Free,
}

#[derive(Debug, Clone)]
struct Binding {
    ip: Ipv4Addr,
    mac: MacAddr,
    client_id: Option<Vec<u8>>,
    hostname: Option<String>,
    state: State,
}

impl Binding {
    fn holds(&self, now: Instant) -> bool {
        match self.state {
            State::Offered(until) | State::Bound(until) => until > now,
            State::Free => false,
        }
    }

    fn bound_at(&self, now: Instant) -> bool {
        matches!(self.state, State::Bound(until) if until > now)
    }

    fn update_identity(&mut self, request: &DhcpPacket, mac: MacAddr) {
        self.mac = mac;
        self.client_id = request.options.client_id().map(<[u8]>::to_vec);
        if let Some(name) = request.options.host_name() {
            self.hostname = Some(name);
        }
    }
}

/// The DHCP server state machine.
#[derive(Debug)]
pub struct DhcpEngine {
    server_ip: Ipv4Addr,
    subnet: Subnet,
    pool_start: u32,
    pool_end: u32,
    lease_secs: u32,
    router: Option<Ipv4Addr>,
    dns_servers: Vec<Ipv4Addr>,
    domain_name: Option<String>,
    authoritative: bool,
    bindings: HashMap<ClientKey, Binding>,
    declined: HashMap<Ipv4Addr, Instant>,
}

impl DhcpEngine {
    /// Creates an engine with no leases.
    pub fn new(config: &DhcpConfig) -> Result<Self, Error> {
        config.validate()?;
        Ok(Self {
            server_ip: config.server_ip,
            subnet: Subnet::new(config.server_ip, config.prefix_len),
            pool_start: u32::from(config.pool_start),
            pool_end: u32::from(config.pool_end),
            lease_secs: u32::try_from(config.lease_time.as_secs()).unwrap_or(u32::MAX - 1),
            router: config.router,
            dns_servers: config.dns_servers.clone(),
            domain_name: config.domain_name.clone(),
            authoritative: config.authoritative,
            bindings: HashMap::new(),
            declined: HashMap::new(),
        })
    }

    /// Handles one client message received at `now`.
    pub fn handle(&mut self, request: &DhcpPacket, now: Instant) -> Outcome {
        let mut outcome = Outcome::default();
        if request.op != BOOTREQUEST {
            return outcome;
        }
        let (Some(message_type), Some(mac)) =
            (request.options.message_type(), request.client_mac())
        else {
            return outcome;
        };
        // A relay agent puts its own address on the client's network in `giaddr`, and the
        // client's address must come from that network (RFC 2131 §4.3.1). This server has
        // only its own subnet, so a client relayed from another network is not its to serve.
        if !request.giaddr.is_unspecified() && !self.subnet.contains(request.giaddr) {
            tracing::debug!(giaddr = %request.giaddr, "ignoring DHCP request relayed from another network");
            return outcome;
        }
        let key = ClientKey::of(request, mac);
        match message_type {
            MessageType::Discover => self.on_discover(request, key, mac, now, &mut outcome),
            MessageType::Request => self.on_request(request, key, mac, now, &mut outcome),
            MessageType::Decline => self.on_decline(request, &key, mac, now, &mut outcome),
            MessageType::Release => self.on_release(request, &key, mac, &mut outcome),
            MessageType::Inform => self.on_inform(request, &mut outcome),
            MessageType::Offer | MessageType::Ack | MessageType::Nak => {}
        }
        outcome
    }

    /// Ends leases and offers whose time has passed, returning the expired leases.
    pub fn expire(&mut self, now: Instant) -> Vec<LeaseEvent> {
        let mut events = Vec::new();
        for binding in self.bindings.values_mut() {
            match binding.state {
                State::Bound(until) if until <= now => {
                    binding.state = State::Free;
                    events.push(LeaseEvent {
                        kind: LeaseEventKind::Expired,
                        mac: binding.mac,
                        ip: binding.ip,
                        hostname: binding.hostname.clone(),
                    });
                }
                State::Offered(until) if until <= now => binding.state = State::Free,
                _ => {}
            }
        }
        self.declined.retain(|_, until| *until > now);
        events.sort_by_key(|e| e.ip);
        events
    }

    /// Active leases at `now`, ordered by address.
    pub fn leases(&self, now: Instant) -> Vec<Lease> {
        let mut leases: Vec<Lease> = self
            .bindings
            .values()
            .filter_map(|b| match b.state {
                State::Bound(until) if until > now => Some(Lease {
                    mac: b.mac,
                    ip: b.ip,
                    client_id: b.client_id.clone(),
                    hostname: b.hostname.clone(),
                    expires_at: until,
                }),
                _ => None,
            })
            .collect();
        leases.sort_by_key(|l| l.ip);
        leases
    }

    fn on_discover(
        &mut self,
        request: &DhcpPacket,
        key: ClientKey,
        mac: MacAddr,
        now: Instant,
        outcome: &mut Outcome,
    ) {
        let Some(ip) = self.allocate(&key, mac, request.options.requested_ip(), now) else {
            tracing::warn!(
                mac = %crate::mac::format(&mac),
                "DHCP pool exhausted; not answering DISCOVER"
            );
            return;
        };
        self.evict_free_holders(ip, &key);
        let binding = self.bindings.entry(key).or_insert_with(|| Binding {
            ip,
            mac,
            client_id: None,
            hostname: None,
            state: State::Free,
        });
        // A client that rediscovers while bound keeps its lease; otherwise reserve the offer.
        let keep_lease = binding.bound_at(now) && binding.ip == ip;
        binding.ip = ip;
        binding.update_identity(request, mac);
        if !keep_lease {
            binding.state = State::Offered(now + OFFER_HOLD);
        }
        let packet = self.reply(request, MessageType::Offer, ip, Ipv4Addr::UNSPECIFIED, None);
        outcome.reply = Some(Reply {
            destination: destination(request, MessageType::Offer, ip, mac),
            packet,
        });
    }

    fn on_request(
        &mut self,
        request: &DhcpPacket,
        key: ClientKey,
        mac: MacAddr,
        now: Instant,
        outcome: &mut Outcome,
    ) {
        let options = &request.options;
        let ciaddr = Some(request.ciaddr).filter(|ip| !ip.is_unspecified());
        let (target, selecting) = match (options.server_id(), options.requested_ip(), ciaddr) {
            (Some(server_id), _, _) if server_id != self.server_ip => {
                // SELECTING another server's offer: withdraw ours.
                if let Some(binding) = self.bindings.get_mut(&key)
                    && matches!(binding.state, State::Offered(_))
                {
                    binding.state = State::Free;
                }
                return;
            }
            (Some(_), Some(ip), _) | (Some(_), None, Some(ip)) => (ip, true),
            (None, Some(ip), _) | (None, None, Some(ip)) => (ip, false),
            (Some(_) | None, None, None) => return,
        };
        // A client selecting our offer always gets an answer; otherwise only an authoritative
        // server speaks about addresses it has no record of (RFC 2131 §4.3.2).
        let must_answer = self.authoritative || selecting;

        if !self.subnet.contains(target) {
            if must_answer {
                self.nak(
                    request,
                    mac,
                    "requested address is not on this network",
                    outcome,
                );
            }
            return;
        }
        let existing = self.bindings.get(&key);
        if selecting
            && existing.is_some_and(|b| matches!(b.state, State::Offered(_)) && b.ip != target)
        {
            self.nak(
                request,
                mac,
                "requested address does not match the offer",
                outcome,
            );
            return;
        }
        let known = existing.is_some_and(|b| b.ip == target);
        if self.in_pool(target) && self.available_for(&key, target, now) && (known || must_answer) {
            self.ack(request, key, mac, target, now, outcome);
        } else if must_answer {
            self.nak(request, mac, "requested address is not available", outcome);
        }
    }

    fn ack(
        &mut self,
        request: &DhcpPacket,
        key: ClientKey,
        mac: MacAddr,
        ip: Ipv4Addr,
        now: Instant,
        outcome: &mut Outcome,
    ) {
        self.evict_free_holders(ip, &key);
        let lease_end = now + Duration::from_secs(u64::from(self.lease_secs));
        let binding = self.bindings.entry(key).or_insert_with(|| Binding {
            ip,
            mac,
            client_id: None,
            hostname: None,
            state: State::Free,
        });
        let renewed = binding.bound_at(now) && binding.ip == ip;
        binding.ip = ip;
        binding.update_identity(request, mac);
        binding.state = State::Bound(lease_end);
        outcome.events.push(LeaseEvent {
            kind: if renewed {
                LeaseEventKind::Renewed
            } else {
                LeaseEventKind::Bound
            },
            mac,
            ip,
            hostname: binding.hostname.clone(),
        });
        let packet = self.reply(request, MessageType::Ack, ip, request.ciaddr, None);
        outcome.reply = Some(Reply {
            destination: destination(request, MessageType::Ack, ip, mac),
            packet,
        });
    }

    fn nak(&self, request: &DhcpPacket, mac: MacAddr, why: &str, outcome: &mut Outcome) {
        tracing::debug!(mac = %crate::mac::format(&mac), why, "DHCPNAK");
        let packet = self.reply(
            request,
            MessageType::Nak,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED,
            Some(why),
        );
        outcome.reply = Some(Reply {
            destination: destination(request, MessageType::Nak, Ipv4Addr::UNSPECIFIED, mac),
            packet,
        });
    }

    fn on_decline(
        &mut self,
        request: &DhcpPacket,
        key: &ClientKey,
        mac: MacAddr,
        now: Instant,
        outcome: &mut Outcome,
    ) {
        if request
            .options
            .server_id()
            .is_some_and(|id| id != self.server_ip)
        {
            return;
        }
        let Some(ip) = request.options.requested_ip() else {
            return;
        };
        // Only the client the address was offered or leased to may decline it (RFC 2131
        // §4.3.3); from any other client, a DECLINE would take the address from its holder.
        if !self
            .bindings
            .get(key)
            .is_some_and(|b| b.ip == ip && b.holds(now))
        {
            tracing::debug!(%ip, mac = %crate::mac::format(&mac), "ignoring DECLINE of an address this client does not hold");
            return;
        }
        self.declined.insert(ip, now + DECLINE_HOLD);
        let hostname = self.bindings.remove(key).and_then(|b| b.hostname);
        tracing::warn!(%ip, mac = %crate::mac::format(&mac), "client declined address (in use?)");
        outcome.events.push(LeaseEvent {
            kind: LeaseEventKind::Declined,
            mac,
            ip,
            hostname,
        });
    }

    fn on_release(
        &mut self,
        request: &DhcpPacket,
        key: &ClientKey,
        mac: MacAddr,
        outcome: &mut Outcome,
    ) {
        if request
            .options
            .server_id()
            .is_some_and(|id| id != self.server_ip)
        {
            return;
        }
        if let Some(binding) = self.bindings.get_mut(key)
            && binding.ip == request.ciaddr
            && matches!(binding.state, State::Bound(_))
        {
            binding.state = State::Free;
            outcome.events.push(LeaseEvent {
                kind: LeaseEventKind::Released,
                mac,
                ip: binding.ip,
                hostname: binding.hostname.clone(),
            });
        }
    }

    fn on_inform(&self, request: &DhcpPacket, outcome: &mut Outcome) {
        let ip = request.ciaddr;
        let Some(mac) = request.client_mac() else {
            return;
        };
        if ip.is_unspecified() || !self.subnet.contains(ip) {
            return;
        }
        let packet = self.reply(request, MessageType::Ack, Ipv4Addr::UNSPECIFIED, ip, None);
        outcome.reply = Some(Reply {
            destination: destination(request, MessageType::Ack, Ipv4Addr::UNSPECIFIED, mac),
            packet,
        });
    }

    /// Picks an address for a client: its current or previous one, then the one it asked
    /// for, then a scan of the pool starting at a hash of its MAC (so a client gets the same
    /// address across server restarts). The scan prefers never-used addresses and only then
    /// reclaims addresses other clients released or let expire.
    fn allocate(
        &self,
        key: &ClientKey,
        mac: MacAddr,
        requested: Option<Ipv4Addr>,
        now: Instant,
    ) -> Option<Ipv4Addr> {
        if let Some(binding) = self.bindings.get(key)
            && self.in_pool(binding.ip)
            && self.available_for(key, binding.ip, now)
        {
            return Some(binding.ip);
        }
        if let Some(ip) = requested
            && self.in_pool(ip)
            && self.available_for(key, ip, now)
        {
            return Some(ip);
        }
        let size = self.pool_end - self.pool_start + 1;
        let first = fnv1a(&mac) % size;
        for reclaim in [false, true] {
            for i in 0..size {
                let ip = Ipv4Addr::from(self.pool_start + (first + i) % size);
                let usable = if reclaim {
                    self.available_for(key, ip, now)
                } else {
                    self.unused(ip, now)
                };
                if usable {
                    return Some(ip);
                }
            }
        }
        None
    }

    fn in_pool(&self, ip: Ipv4Addr) -> bool {
        (self.pool_start..=self.pool_end).contains(&u32::from(ip))
    }

    fn declined_at(&self, ip: Ipv4Addr, now: Instant) -> bool {
        self.declined.get(&ip).is_some_and(|until| *until > now)
    }

    /// No client holds or remembers `ip`, and it is not withheld.
    fn unused(&self, ip: Ipv4Addr, now: Instant) -> bool {
        ip != self.server_ip
            && !self.declined_at(ip, now)
            && !self.bindings.values().any(|b| b.ip == ip)
    }

    /// `ip` may be given to `key`: no other client currently holds it and it is not withheld.
    fn available_for(&self, key: &ClientKey, ip: Ipv4Addr, now: Instant) -> bool {
        ip != self.server_ip
            && !self.declined_at(ip, now)
            && !self
                .bindings
                .iter()
                .any(|(k, b)| k != key && b.ip == ip && b.holds(now))
    }

    /// Forgets other clients' released or expired claims on `ip` once `key` takes it.
    fn evict_free_holders(&mut self, ip: Ipv4Addr, key: &ClientKey) {
        self.bindings
            .retain(|k, b| k == key || b.ip != ip || !matches!(b.state, State::Free));
    }

    fn reply(
        &self,
        request: &DhcpPacket,
        message_type: MessageType,
        yiaddr: Ipv4Addr,
        ciaddr: Ipv4Addr,
        nak_message: Option<&str>,
    ) -> DhcpPacket {
        let mut options = DhcpOptions::new();
        options.push(code::MESSAGE_TYPE, [message_type.as_u8()]);
        options.push(code::SERVER_ID, self.server_ip.octets());
        let mut flags = request.flags;
        if message_type == MessageType::Nak {
            if let Some(text) = nak_message {
                options.push(code::MESSAGE, text.as_bytes());
            }
            // RFC 2131 §4.3.2: a NAK through a relay must be broadcast by the relay.
            if !request.giaddr.is_unspecified() {
                flags |= FLAG_BROADCAST;
            }
        } else {
            // DHCPINFORM replies carry configuration only, no lease (RFC 2131 §4.3.5).
            if !yiaddr.is_unspecified() {
                let lease = u64::from(self.lease_secs);
                let t1 = u32::try_from(lease / 2).unwrap_or(u32::MAX);
                let t2 = u32::try_from(lease * 7 / 8).unwrap_or(u32::MAX);
                options.push(code::LEASE_TIME, self.lease_secs.to_be_bytes());
                options.push(code::RENEWAL_TIME, t1.to_be_bytes());
                options.push(code::REBINDING_TIME, t2.to_be_bytes());
            }
            options.push(code::SUBNET_MASK, self.subnet.mask.to_be_bytes());
            options.push(
                code::BROADCAST_ADDRESS,
                self.subnet.broadcast().to_be_bytes(),
            );
            if let Some(router) = self.router {
                options.push(code::ROUTER, router.octets());
            }
            if !self.dns_servers.is_empty() {
                let list: Vec<u8> = self.dns_servers.iter().flat_map(Ipv4Addr::octets).collect();
                options.push(code::DNS_SERVERS, list);
            }
            if let Some(domain) = &self.domain_name {
                options.push(code::DOMAIN_NAME, domain.as_bytes());
            }
        }
        // RFC 6842: echo the client identifier.
        if let Some(id) = request.options.client_id() {
            options.push(code::CLIENT_ID, id);
        }
        DhcpPacket {
            op: BOOTREPLY,
            htype: request.htype,
            hlen: request.hlen,
            hops: 0,
            xid: request.xid,
            secs: 0,
            flags,
            ciaddr,
            yiaddr,
            siaddr: Ipv4Addr::UNSPECIFIED,
            giaddr: request.giaddr,
            chaddr: request.chaddr,
            sname: [0; 64],
            file: [0; 128],
            options,
        }
    }
}

/// RFC 2131 §4.1, "the server ... sends ... to":
/// relay if `giaddr` is set; NAKs are broadcast; `ciaddr` if set; broadcast if the client
/// asked; otherwise unicast to the client's hardware address and `yiaddr`.
fn destination(
    request: &DhcpPacket,
    message_type: MessageType,
    yiaddr: Ipv4Addr,
    mac: MacAddr,
) -> Destination {
    if !request.giaddr.is_unspecified() {
        Destination::Relay(request.giaddr)
    } else if message_type == MessageType::Nak {
        Destination::Broadcast
    } else if !request.ciaddr.is_unspecified() {
        Destination::Unicast(request.ciaddr)
    } else if request.broadcast_flag() || yiaddr.is_unspecified() {
        Destination::Broadcast
    } else {
        Destination::UnicastToHardware { ip: yiaddr, mac }
    }
}

/// 32-bit FNV-1a, used to spread clients over the pool deterministically.
fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::super::packet::tests::header;
    use super::*;

    const MAC: MacAddr = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    const MAC2: MacAddr = [0x02, 0x11, 0x22, 0x33, 0x44, 0x56];
    const SERVER: Ipv4Addr = Ipv4Addr::new(192, 168, 43, 1);
    const XID: u32 = 0x1122_3344;

    fn config() -> DhcpConfig {
        DhcpConfig::new("wlan0", SERVER, 24)
    }

    fn engine() -> DhcpEngine {
        DhcpEngine::new(&config()).unwrap()
    }

    fn client_id(mac: MacAddr) -> Vec<u8> {
        let mut v = vec![61, 7, 1];
        v.extend_from_slice(&mac);
        v
    }

    /// A request from `mac`: message type, then `extra` option bytes, then END.
    fn request(mac: MacAddr, flags: u16, ciaddr: [u8; 4], msg: u8, extra: &[u8]) -> DhcpPacket {
        let mut bytes = header(1, XID, flags, ciaddr, mac);
        bytes.extend_from_slice(&[53, 1, msg]);
        bytes.extend_from_slice(&client_id(mac));
        bytes.extend_from_slice(extra);
        bytes.push(255);
        DhcpPacket::parse(&bytes).unwrap()
    }

    fn discover(mac: MacAddr, extra: &[u8]) -> DhcpPacket {
        request(mac, 0x8000, [0; 4], 1, extra)
    }

    fn select(mac: MacAddr, ip: Ipv4Addr) -> DhcpPacket {
        let o = ip.octets();
        request(
            mac,
            0x8000,
            [0; 4],
            3,
            &[54, 4, 192, 168, 43, 1, 50, 4, o[0], o[1], o[2], o[3]],
        )
    }

    fn lease_and_config_options(mac: MacAddr) -> Vec<u8> {
        let mut v = vec![
            51, 4, 0, 0, 0x0e, 0x10, // lease 3600 s
            58, 4, 0, 0, 0x07, 0x08, // T1 1800 s
            59, 4, 0, 0, 0x0c, 0x4e, // T2 3150 s
            1, 4, 255, 255, 255, 0, // subnet mask
            28, 4, 192, 168, 43, 255, // broadcast address
        ];
        v.extend_from_slice(&client_id(mac));
        v.push(255);
        v
    }

    /// Hand-assembled expected reply bytes.
    fn expected_reply(flags: u16, ciaddr: [u8; 4], yiaddr: [u8; 4], options: &[u8]) -> Vec<u8> {
        let mut bytes = header(2, XID, flags, ciaddr, MAC);
        bytes[16..20].copy_from_slice(&yiaddr);
        bytes.extend_from_slice(options);
        if bytes.len() < 300 {
            bytes.resize(300, 0);
        }
        bytes
    }

    fn dora(e: &mut DhcpEngine, mac: MacAddr, now: Instant) -> Ipv4Addr {
        let offer = e.handle(&discover(mac, &[]), now).reply.unwrap();
        let ip = offer.packet.yiaddr;
        let ack = e.handle(&select(mac, ip), now).reply.unwrap();
        assert_eq!(ack.packet.options.message_type(), Some(MessageType::Ack));
        ip
    }

    #[test]
    fn default_config_matches_the_ap_defaults() {
        let c = config();
        assert_eq!(c.pool_start, Ipv4Addr::new(192, 168, 43, 10));
        assert_eq!(c.pool_end, Ipv4Addr::new(192, 168, 43, 254));
        c.validate().unwrap();
        let small = DhcpConfig::new("x", Ipv4Addr::new(10, 0, 0, 1), 29);
        assert_eq!(small.pool_start, Ipv4Addr::new(10, 0, 0, 1));
        assert_eq!(small.pool_end, Ipv4Addr::new(10, 0, 0, 6));
        small.validate().unwrap();
    }

    #[test]
    fn rejects_bad_configs() {
        let mut c = config();
        c.prefix_len = 31;
        assert!(c.validate().is_err());
        let mut c = config();
        c.pool_end = Ipv4Addr::new(192, 168, 44, 5);
        assert!(c.validate().is_err());
        let mut c = config();
        c.pool_start = Ipv4Addr::new(192, 168, 43, 200);
        c.pool_end = Ipv4Addr::new(192, 168, 43, 100);
        assert!(c.validate().is_err());
        let mut c = config();
        c.lease_time = Duration::from_secs(5);
        assert!(c.validate().is_err());
        let mut c = config();
        c.server_ip = Ipv4Addr::new(192, 168, 43, 255);
        assert!(c.validate().is_err());
        let c = DhcpConfig::new("x", Ipv4Addr::new(10, 0, 0, 1), 8);
        assert!(c.validate().is_err(), "pool larger than 65536 addresses");
    }

    #[test]
    fn offer_is_byte_exact_and_broadcast_when_flag_set() {
        let mut e = engine();
        let now = Instant::now();
        let req = discover(MAC, &[50, 4, 192, 168, 43, 50]);
        let out = e.handle(&req, now);
        let reply = out.reply.unwrap();
        assert_eq!(reply.destination, Destination::Broadcast);
        let mut options = vec![53, 1, 2, 54, 4, 192, 168, 43, 1];
        options.extend(lease_and_config_options(MAC));
        assert_eq!(
            reply.packet.to_bytes(),
            expected_reply(0x8000, [0; 4], [192, 168, 43, 50], &options)
        );
        assert_eq!(out.events, Vec::new());
        assert_eq!(e.leases(now), Vec::new(), "an offer is not a lease");
    }

    #[test]
    fn ack_is_byte_exact_and_binds() {
        let mut e = engine();
        let now = Instant::now();
        let ip = Ipv4Addr::new(192, 168, 43, 50);
        e.handle(&discover(MAC, &[50, 4, 192, 168, 43, 50]), now);
        let out = e.handle(&select(MAC, ip), now);
        let reply = out.reply.unwrap();
        assert_eq!(reply.destination, Destination::Broadcast);
        let mut options = vec![53, 1, 5, 54, 4, 192, 168, 43, 1];
        options.extend(lease_and_config_options(MAC));
        assert_eq!(
            reply.packet.to_bytes(),
            expected_reply(0x8000, [0; 4], [192, 168, 43, 50], &options)
        );
        assert_eq!(
            out.events,
            vec![LeaseEvent {
                kind: LeaseEventKind::Bound,
                mac: MAC,
                ip,
                hostname: None
            }]
        );
        let leases = e.leases(now);
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].ip, ip);
        assert_eq!(leases[0].mac, MAC);
        assert_eq!(leases[0].expires_at, now + Duration::from_secs(3600));
    }

    #[test]
    fn router_dns_and_domain_are_sent_when_configured() {
        let mut c = config();
        c.router = Some(SERVER);
        c.dns_servers = vec![SERVER, Ipv4Addr::new(9, 9, 9, 9)];
        c.domain_name = Some("lan".into());
        let mut e = DhcpEngine::new(&c).unwrap();
        let reply = e
            .handle(&discover(MAC, &[50, 4, 192, 168, 43, 50]), Instant::now())
            .reply
            .unwrap();
        let o = &reply.packet.options;
        assert_eq!(o.get(code::ROUTER), Some(&[192, 168, 43, 1][..]));
        assert_eq!(
            o.get(code::DNS_SERVERS),
            Some(&[192, 168, 43, 1, 9, 9, 9, 9][..])
        );
        assert_eq!(o.get(code::DOMAIN_NAME), Some(&b"lan"[..]));
    }

    #[test]
    fn unicasts_to_hardware_address_without_broadcast_flag() {
        let mut e = engine();
        let req = request(MAC, 0, [0; 4], 1, &[]);
        let reply = e.handle(&req, Instant::now()).reply.unwrap();
        assert_eq!(
            reply.destination,
            Destination::UnicastToHardware {
                ip: reply.packet.yiaddr,
                mac: MAC
            }
        );
    }

    #[test]
    fn allocation_is_stable_per_mac_and_across_restarts() {
        let now = Instant::now();
        let mut e = engine();
        let ip1 = dora(&mut e, MAC, now);
        let ip2 = dora(&mut e, MAC2, now);
        assert_ne!(ip1, ip2);
        // FNV-1a of the MAC picks the start of the scan; pinned so it cannot drift.
        assert_eq!(ip1, Ipv4Addr::new(192, 168, 43, 88));
        assert_eq!(ip2, Ipv4Addr::new(192, 168, 43, 145));
        // Same client again: same address.
        assert_eq!(dora(&mut e, MAC, now), ip1);
        // Fresh engine (server restart): same address.
        assert_eq!(dora(&mut engine(), MAC, now), ip1);
    }

    #[test]
    fn released_address_is_returned_to_the_same_client() {
        let now = Instant::now();
        let mut e = engine();
        let ip = dora(&mut e, MAC, now);
        let o = ip.octets();
        let out = e.handle(&request(MAC, 0, o, 7, &[54, 4, 192, 168, 43, 1]), now);
        assert!(out.reply.is_none());
        assert_eq!(out.events[0].kind, LeaseEventKind::Released);
        assert_eq!(e.leases(now), Vec::new());
        assert_eq!(dora(&mut e, MAC, now), ip);
    }

    #[test]
    fn selecting_another_server_withdraws_the_offer() {
        let now = Instant::now();
        let mut e = engine();
        let offer = e.handle(&discover(MAC, &[]), now).reply.unwrap();
        let o = offer.packet.yiaddr.octets();
        let req = request(
            MAC,
            0x8000,
            [0; 4],
            3,
            &[54, 4, 192, 168, 43, 2, 50, 4, o[0], o[1], o[2], o[3]],
        );
        let out = e.handle(&req, now);
        assert_eq!(out, Outcome::default());
        // The address is free for someone else now.
        let other = e
            .handle(&discover(MAC2, &[50, 4, o[0], o[1], o[2], o[3]]), now)
            .reply
            .unwrap();
        assert_eq!(other.packet.yiaddr, offer.packet.yiaddr);
    }

    #[test]
    fn init_reboot_on_wrong_subnet_is_naked_exactly() {
        let mut e = engine();
        let req = request(MAC, 0, [0; 4], 3, &[50, 4, 10, 0, 0, 5]);
        let reply = e.handle(&req, Instant::now()).reply.unwrap();
        assert_eq!(reply.destination, Destination::Broadcast);
        let text = b"requested address is not on this network";
        let mut options = vec![
            53,
            1,
            6,
            54,
            4,
            192,
            168,
            43,
            1,
            56,
            u8::try_from(text.len()).unwrap(),
        ];
        options.extend_from_slice(text);
        options.extend(client_id(MAC));
        options.push(255);
        assert_eq!(
            reply.packet.to_bytes(),
            expected_reply(0, [0; 4], [0; 4], &options)
        );
    }

    #[test]
    fn init_reboot_for_unknown_client_depends_on_authority() {
        let now = Instant::now();
        let req = request(MAC, 0, [0; 4], 3, &[50, 4, 192, 168, 43, 77]);
        let out = engine().handle(&req, now);
        let reply = out.reply.unwrap();
        assert_eq!(reply.packet.options.message_type(), Some(MessageType::Ack));
        assert_eq!(reply.packet.yiaddr, Ipv4Addr::new(192, 168, 43, 77));
        assert_eq!(out.events[0].kind, LeaseEventKind::Bound);

        let mut c = config();
        c.authoritative = false;
        let out = DhcpEngine::new(&c).unwrap().handle(&req, now);
        assert_eq!(
            out,
            Outcome::default(),
            "non-authoritative server stays silent"
        );
    }

    #[test]
    fn request_for_another_clients_address_is_naked() {
        let now = Instant::now();
        let mut e = engine();
        let ip = dora(&mut e, MAC, now);
        let o = ip.octets();
        let reply = e
            .handle(
                &request(MAC2, 0, [0; 4], 3, &[50, 4, o[0], o[1], o[2], o[3]]),
                now,
            )
            .reply
            .unwrap();
        assert_eq!(reply.packet.options.message_type(), Some(MessageType::Nak));
    }

    #[test]
    fn selecting_a_different_address_than_offered_is_naked() {
        let now = Instant::now();
        let mut e = engine();
        e.handle(&discover(MAC, &[50, 4, 192, 168, 43, 50]), now);
        let reply = e
            .handle(&select(MAC, Ipv4Addr::new(192, 168, 43, 51)), now)
            .reply
            .unwrap();
        assert_eq!(reply.packet.options.message_type(), Some(MessageType::Nak));
    }

    #[test]
    fn renewal_is_unicast_to_ciaddr_and_reported_as_renewed() {
        let now = Instant::now();
        let mut e = engine();
        let ip = dora(&mut e, MAC, now);
        let later = now + Duration::from_mins(30);
        let out = e.handle(&request(MAC, 0, ip.octets(), 3, &[]), later);
        let reply = out.reply.unwrap();
        assert_eq!(reply.destination, Destination::Unicast(ip));
        assert_eq!(reply.packet.ciaddr, ip);
        assert_eq!(reply.packet.yiaddr, ip);
        assert_eq!(out.events[0].kind, LeaseEventKind::Renewed);
        assert_eq!(
            e.leases(later)[0].expires_at,
            later + Duration::from_secs(3600)
        );
    }

    #[test]
    fn renewal_with_unknown_foreign_address_is_naked() {
        let mut e = engine();
        let reply = e
            .handle(&request(MAC, 0, [10, 1, 1, 1], 3, &[]), Instant::now())
            .reply
            .unwrap();
        assert_eq!(reply.packet.options.message_type(), Some(MessageType::Nak));
        assert_eq!(reply.destination, Destination::Broadcast);
    }

    #[test]
    fn decline_withholds_the_address() {
        let now = Instant::now();
        let mut e = engine();
        let ip = dora(&mut e, MAC, now);
        let o = ip.octets();
        let out = e.handle(
            &request(
                MAC,
                0,
                [0; 4],
                4,
                &[54, 4, 192, 168, 43, 1, 50, 4, o[0], o[1], o[2], o[3]],
            ),
            now,
        );
        assert!(out.reply.is_none());
        assert_eq!(out.events[0].kind, LeaseEventKind::Declined);
        assert_eq!(out.events[0].ip, ip);
        let next = dora(&mut e, MAC, now);
        assert_ne!(next, ip);
        // After the hold time the address is usable again.
        let later = now + DECLINE_HOLD + Duration::from_secs(1);
        e.expire(later);
        assert!(!e.declined_at(ip, later));
    }

    #[test]
    fn only_the_holder_of_an_address_can_decline_it() {
        let now = Instant::now();
        let mut e = engine();
        let ip = dora(&mut e, MAC, now);
        let decline = |mac: MacAddr, o: [u8; 4]| {
            request(
                mac,
                0,
                [0; 4],
                4,
                &[54, 4, 192, 168, 43, 1, 50, 4, o[0], o[1], o[2], o[3]],
            )
        };
        // Another client's DECLINE neither ends the lease nor withholds the address, so the
        // holder still renews it.
        assert_eq!(
            e.handle(&decline(MAC2, ip.octets()), now),
            Outcome::default()
        );
        let later = now + Duration::from_mins(30);
        let reply = e
            .handle(&request(MAC, 0, ip.octets(), 3, &[]), later)
            .reply
            .unwrap();
        assert_eq!(reply.packet.options.message_type(), Some(MessageType::Ack));
        assert_eq!(e.leases(later)[0].ip, ip);
        // An address no client holds is not withheld either: a client asking for it gets it.
        let free = Ipv4Addr::new(192, 168, 43, 200);
        assert_eq!(
            e.handle(&decline(MAC2, free.octets()), later),
            Outcome::default()
        );
        let o = free.octets();
        let offer = e
            .handle(&discover(MAC2, &[50, 4, o[0], o[1], o[2], o[3]]), later)
            .reply
            .unwrap();
        assert_eq!(offer.packet.yiaddr, free);
    }

    #[test]
    fn inform_gets_configuration_without_a_lease() {
        let mut e = engine();
        let out = e.handle(&request(MAC, 0, [192, 168, 43, 9], 8, &[]), Instant::now());
        let reply = out.reply.unwrap();
        assert_eq!(
            reply.destination,
            Destination::Unicast(Ipv4Addr::new(192, 168, 43, 9))
        );
        let mut options = vec![53, 1, 5, 54, 4, 192, 168, 43, 1];
        options.extend_from_slice(&[1, 4, 255, 255, 255, 0, 28, 4, 192, 168, 43, 255]);
        options.extend(client_id(MAC));
        options.push(255);
        assert_eq!(
            reply.packet.to_bytes(),
            expected_reply(0, [192, 168, 43, 9], [0; 4], &options)
        );
        assert_eq!(out.events, Vec::new());
    }

    #[test]
    fn leases_expire() {
        let now = Instant::now();
        let mut e = engine();
        let ip = dora(&mut e, MAC, now);
        assert_eq!(e.expire(now + Duration::from_secs(3599)), Vec::new());
        let events = e.expire(now + Duration::from_secs(3600));
        assert_eq!(events.len(), 1);
        assert_eq!(
            (events[0].kind, events[0].ip),
            (LeaseEventKind::Expired, ip)
        );
        assert_eq!(e.leases(now + Duration::from_secs(3600)), Vec::new());
    }

    #[test]
    fn pool_exhaustion_and_reclaim() {
        let mut c = config();
        c.pool_start = Ipv4Addr::new(192, 168, 43, 10);
        c.pool_end = Ipv4Addr::new(192, 168, 43, 11);
        let mut e = DhcpEngine::new(&c).unwrap();
        let now = Instant::now();
        let a = dora(&mut e, [2, 0, 0, 0, 0, 1], now);
        let b = dora(&mut e, [2, 0, 0, 0, 0, 2], now);
        assert_ne!(a, b);
        assert!(
            e.handle(&discover([2, 0, 0, 0, 0, 3], &[]), now)
                .reply
                .is_none()
        );
        // Once a lease expires, its address can go to the new client.
        let later = now + Duration::from_secs(3600);
        e.expire(later);
        let reply = e
            .handle(&discover([2, 0, 0, 0, 0, 3], &[]), later)
            .reply
            .unwrap();
        assert!([a, b].contains(&reply.packet.yiaddr));
    }

    #[test]
    fn offers_are_reserved_then_time_out() {
        let mut c = config();
        c.pool_end = c.pool_start;
        let mut e = DhcpEngine::new(&c).unwrap();
        let now = Instant::now();
        assert!(e.handle(&discover(MAC, &[]), now).reply.is_some());
        assert!(e.handle(&discover(MAC2, &[]), now).reply.is_none());
        let later = now + OFFER_HOLD;
        assert!(e.handle(&discover(MAC2, &[]), later).reply.is_some());
    }

    #[test]
    fn relayed_requests_go_back_to_the_relay() {
        let mut e = engine();
        let mut req = discover(MAC, &[]);
        req.giaddr = Ipv4Addr::new(192, 168, 43, 2);
        let reply = e.handle(&req, Instant::now()).reply.unwrap();
        assert_eq!(
            reply.destination,
            Destination::Relay(Ipv4Addr::new(192, 168, 43, 2))
        );
        assert_eq!(reply.packet.giaddr, req.giaddr);
    }

    /// A request as a relay agent forwards it: `hops` 1 and the relay's address in
    /// `giaddr` (offset 24).
    fn relayed(giaddr: [u8; 4], msg: u8, extra: &[u8]) -> Vec<u8> {
        let mut bytes = header(1, XID, 0, [0; 4], MAC);
        bytes[3] = 1;
        bytes[24..28].copy_from_slice(&giaddr);
        bytes.extend_from_slice(&[53, 1, msg]);
        bytes.extend_from_slice(&client_id(MAC));
        bytes.extend_from_slice(extra);
        bytes.push(255);
        bytes
    }

    #[test]
    fn requests_relayed_from_another_network_are_ignored() {
        let now = Instant::now();
        let mut e = engine();
        // From a relay on 10.1.2.0/24: an address of this subnet is no use there.
        let discover = DhcpPacket::parse(&relayed([10, 1, 2, 1], 1, &[])).unwrap();
        assert_eq!(e.handle(&discover, now), Outcome::default());
        let init_reboot =
            DhcpPacket::parse(&relayed([10, 1, 2, 1], 3, &[50, 4, 192, 168, 43, 77])).unwrap();
        assert_eq!(e.handle(&init_reboot, now), Outcome::default());
        assert_eq!(e.leases(now), Vec::new());

        // A relay on this subnet is answered through the relay, a NAK with the broadcast
        // bit set so the relay broadcasts it (RFC 2131 §4.3.2).
        let wrong_net =
            DhcpPacket::parse(&relayed([192, 168, 43, 2], 3, &[50, 4, 10, 0, 0, 5])).unwrap();
        let reply = e.handle(&wrong_net, now).reply.unwrap();
        assert_eq!(
            reply.destination,
            Destination::Relay(Ipv4Addr::new(192, 168, 43, 2))
        );
        let text = b"requested address is not on this network";
        let mut options = vec![53, 1, 6, 54, 4, 192, 168, 43, 1, 56];
        options.push(u8::try_from(text.len()).unwrap());
        options.extend_from_slice(text);
        options.extend(client_id(MAC));
        options.push(255);
        let mut expected = expected_reply(0x8000, [0; 4], [0; 4], &options);
        expected[24..28].copy_from_slice(&[192, 168, 43, 2]);
        assert_eq!(reply.packet.to_bytes(), expected);
    }

    #[test]
    fn ignores_replies_bootp_and_non_ethernet() {
        let mut e = engine();
        let now = Instant::now();
        let mut reply = discover(MAC, &[]);
        reply.op = BOOTREPLY;
        assert_eq!(e.handle(&reply, now), Outcome::default());
        let mut bootp = header(1, XID, 0, [0; 4], MAC);
        bootp.push(255);
        assert_eq!(
            e.handle(&DhcpPacket::parse(&bootp).unwrap(), now),
            Outcome::default()
        );
        let mut token_ring = discover(MAC, &[]);
        token_ring.htype = 6;
        assert_eq!(e.handle(&token_ring, now), Outcome::default());
    }

    #[test]
    fn host_name_is_recorded() {
        let mut e = engine();
        let now = Instant::now();
        let out = e.handle(
            &request(
                MAC,
                0x8000,
                [0; 4],
                3,
                &[
                    50, 4, 192, 168, 43, 60, 12, 6, b'i', b'P', b'h', b'o', b'n', b'e',
                ],
            ),
            now,
        );
        assert_eq!(out.events[0].hostname.as_deref(), Some("iPhone"));
        assert_eq!(e.leases(now)[0].hostname.as_deref(), Some("iPhone"));
    }
}
