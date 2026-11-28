//! A minimal rtnetlink client for the few changes this crate makes (link up/down, address
//! add/delete, and neighbor entries) and the one lookup: the main table's IPv6 default
//! routes.
//!
//! Requests are synchronous; the kernel answers them immediately, and a 2-second receive
//! timeout guards against a missing reply. Every change asks for an ACK, so errors such as
//! `EEXIST` or `EPERM` come back as [`io::Error`]s with the kernel's errno.

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::{AsRawFd, OwnedFd};

use nix::sys::socket::{
    self, AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, sockopt,
};
use nix::sys::time::{TimeVal, TimeValLike};

use crate::MacAddr;

const NLMSG_HDRLEN: usize = 16;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_DUMP_INTR: u16 = 0x10;
const NLM_F_DUMP: u16 = 0x300;
/// How many times a dump marked interrupted is asked for.
const DUMP_ATTEMPTS: u32 = 3;
/// The type bits of an attribute's type field, without its flags.
const NLA_TYPE_MASK: u16 = 0x3fff;
const NLM_F_REPLACE: u16 = 0x100;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;

const RTM_NEWLINK: u16 = 16;
const RTM_NEWADDR: u16 = 20;
const RTM_DELADDR: u16 = 21;
const RTM_NEWROUTE: u16 = 24;
const RTM_GETROUTE: u16 = 26;
const RTM_NEWNEIGH: u16 = 28;

/// `struct rtmsg`: family, destination and source prefix lengths, TOS, table, protocol,
/// scope, type, flags.
const RTMSG_LEN: usize = 12;
const RTA_OIF: u16 = 4;
const RTA_PRIORITY: u16 = 6;
const RTA_MULTIPATH: u16 = 9;
const RTA_TABLE: u16 = 15;
const RT_TABLE_MAIN: u8 = 254;
const RTN_UNICAST: u8 = 1;
/// A next hop the kernel does not use (its device is down, or its link is down and the
/// interface ignores routes with a link down).
const RTNH_F_DEAD: u8 = 0x1;
/// `struct rtnexthop`: length, flags, hops, interface index.
const RTNEXTHOP_LEN: usize = 8;

const AF_UNSPEC: u8 = 0;
const AF_INET: u8 = 2;
const AF_INET6: u8 = 10;

const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_BROADCAST: u16 = 4;
const IFA_F_NODAD: u8 = 0x02;
const RT_SCOPE_UNIVERSE: u8 = 0;
const RT_SCOPE_LINK: u8 = 253;

const IFF_UP: u32 = 0x1;

const NDA_DST: u16 = 1;
const NDA_LLADDR: u16 = 2;
/// Same state the kernel gives entries made with `SIOCSARP` (as dnsmasq does): usable
/// immediately, re-verified by the kernel later.
const NUD_STALE: u16 = 0x04;

/// An open `NETLINK_ROUTE` socket.
#[derive(Debug)]
pub(crate) struct Netlink {
    fd: OwnedFd,
    seq: u32,
}

impl Netlink {
    pub(crate) fn open() -> io::Result<Self> {
        let fd = socket::socket(
            AddressFamily::Netlink,
            SockType::Raw,
            SockFlag::SOCK_CLOEXEC,
            SockProtocol::NetlinkRoute,
        )?;
        socket::bind(fd.as_raw_fd(), &NetlinkAddr::new(0, 0))?;
        socket::setsockopt(&fd, sockopt::ReceiveTimeout, &TimeVal::seconds(2))?;
        Ok(Self { fd, seq: 0 })
    }

    /// Sets or clears `IFF_UP` on interface `index`.
    pub(crate) fn set_link_up(&mut self, index: u32, up: bool) -> io::Result<()> {
        let mut body = Vec::with_capacity(16);
        body.push(AF_UNSPEC);
        body.push(0);
        body.extend_from_slice(&0u16.to_ne_bytes());
        body.extend_from_slice(&index_bytes(index)?);
        body.extend_from_slice(&(if up { IFF_UP } else { 0 }).to_ne_bytes());
        body.extend_from_slice(&IFF_UP.to_ne_bytes());
        self.transact(RTM_NEWLINK, 0, &body)
    }

    /// Adds `addr/prefix_len` to interface `index`. Fails with `EEXIST` if already present.
    /// `nodad` skips IPv6 duplicate address detection, making the address usable at once.
    pub(crate) fn add_address(
        &mut self,
        index: u32,
        addr: IpAddr,
        prefix_len: u8,
        nodad: bool,
    ) -> io::Result<()> {
        let body = address_body(index, addr, prefix_len, if nodad { IFA_F_NODAD } else { 0 })?;
        self.transact(RTM_NEWADDR, NLM_F_CREATE | NLM_F_EXCL, &body)
    }

    /// Removes `addr/prefix_len` from interface `index`.
    pub(crate) fn del_address(
        &mut self,
        index: u32,
        addr: IpAddr,
        prefix_len: u8,
    ) -> io::Result<()> {
        let body = address_body(index, addr, prefix_len, 0)?;
        self.transact(RTM_DELADDR, 0, &body)
    }

    /// Creates or replaces the neighbor (ARP) entry `ip -> mac` on interface `index`.
    pub(crate) fn replace_neighbor(
        &mut self,
        index: u32,
        ip: Ipv4Addr,
        mac: MacAddr,
    ) -> io::Result<()> {
        let mut body = Vec::with_capacity(32);
        body.push(AF_INET);
        body.push(0);
        body.extend_from_slice(&0u16.to_ne_bytes());
        body.extend_from_slice(&index_bytes(index)?);
        body.extend_from_slice(&NUD_STALE.to_ne_bytes());
        body.push(0); // ndm_flags
        body.push(0); // ndm_type
        push_attr(&mut body, NDA_DST, &ip.octets())?;
        push_attr(&mut body, NDA_LLADDR, &mac)?;
        self.transact(RTM_NEWNEIGH, NLM_F_CREATE | NLM_F_REPLACE, &body)
    }

    /// The IPv6 default routes (`::/0`, unicast, a next hop in use) of the main routing
    /// table, in the kernel's order. A dump lists every table whatever the request names, so
    /// the others (a full-tunnel VPN's, used through a policy rule) are left out here.
    pub(crate) fn ipv6_default_routes(&mut self) -> io::Result<Vec<DefaultRoute>> {
        let mut body = [0u8; RTMSG_LEN];
        body[0] = AF_INET6;
        body[4] = RT_TABLE_MAIN;
        let routes = self.dump(RTM_GETROUTE, RTM_NEWROUTE, &body)?;
        Ok(routes
            .iter()
            .filter_map(|route| default_route(route, AF_INET6))
            .collect())
    }

    /// Sends a dump request and collects the payload of each `reply` message it is answered
    /// with, until `NLMSG_DONE`. A dump the kernel marks interrupted (what it lists changed
    /// while it was read) is asked for again, up to [`DUMP_ATTEMPTS`] times; the last answer
    /// is taken as it is.
    fn dump(&mut self, msg_type: u16, reply: u16, body: &[u8]) -> io::Result<Vec<Vec<u8>>> {
        let mut attempt = 1;
        loop {
            self.seq = self.seq.wrapping_add(1);
            let seq = self.seq;
            let msg = message(msg_type, NLM_F_REQUEST | NLM_F_DUMP, seq, body)?;
            socket::sendto(
                self.fd.as_raw_fd(),
                &msg,
                &NetlinkAddr::new(0, 0),
                MsgFlags::empty(),
            )?;
            let mut replies = Vec::new();
            let mut interrupted = false;
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                // Peek with MSG_TRUNC for the datagram's full size, so a large one is read
                // whole rather than cut off.
                let size = socket::recv(
                    self.fd.as_raw_fd(),
                    &mut buf,
                    MsgFlags::MSG_PEEK | MsgFlags::MSG_TRUNC,
                )
                .map_err(timed_out)?;
                if size > buf.len() {
                    buf.resize(size, 0);
                }
                let n = socket::recv(self.fd.as_raw_fd(), &mut buf, MsgFlags::empty())
                    .map_err(timed_out)?;
                if dump_part(&buf[..n], seq, reply, &mut replies, &mut interrupted)? {
                    break;
                }
            }
            if !interrupted || attempt == DUMP_ATTEMPTS {
                return Ok(replies);
            }
            tracing::debug!(
                msg_type,
                attempt,
                "rtnetlink dump interrupted; asking again"
            );
            attempt += 1;
        }
    }

    fn transact(&mut self, msg_type: u16, flags: u16, body: &[u8]) -> io::Result<()> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let msg = message(msg_type, flags | NLM_F_REQUEST | NLM_F_ACK, seq, body)?;
        socket::sendto(
            self.fd.as_raw_fd(),
            &msg,
            &NetlinkAddr::new(0, 0),
            MsgFlags::empty(),
        )?;
        let mut buf = vec![0u8; 8192];
        loop {
            let n = socket::recv(self.fd.as_raw_fd(), &mut buf, MsgFlags::empty())
                .map_err(timed_out)?;
            if let Some(result) = find_ack(&buf[..n], seq)? {
                return result;
            }
        }
    }
}

/// A receive error, with the receive timeout as `TimedOut`.
fn timed_out(err: nix::errno::Errno) -> io::Error {
    if err == nix::errno::Errno::EAGAIN {
        io::Error::new(io::ErrorKind::TimedOut, "no netlink reply within 2 s")
    } else {
        io::Error::from(err)
    }
}

/// A default route: its metric, and the interface it goes out of (for a route with several
/// next hops, the first in use).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DefaultRoute {
    pub(crate) metric: u32,
    pub(crate) interface: u32,
}

/// The default route in `route` (the payload of an `RTM_NEWROUTE` message: `struct rtmsg`
/// and its attributes), if it is one of `family` in the main table, unicast (not an
/// unreachable, prohibit or blackhole route), with a next hop in use. `None` for any other
/// route, and for one that cannot be read.
fn default_route(route: &[u8], family: u8) -> Option<DefaultRoute> {
    let header = route.get(..RTMSG_LEN)?;
    let flags = read_u32(&header[8..])?;
    let default = header[0] == family && header[1] == 0;
    if !default || header[7] != RTN_UNICAST || flags & u32::from(RTNH_F_DEAD) != 0 {
        return None;
    }
    // Tables past 255 are only in RTA_TABLE, which the kernel always adds.
    let mut table = u32::from(header[4]);
    let mut metric = 0;
    let mut interface = None;
    for (kind, value) in attrs(&route[RTMSG_LEN..]) {
        match kind {
            RTA_TABLE => table = read_u32(value)?,
            RTA_PRIORITY => metric = read_u32(value)?,
            RTA_OIF => interface = Some(read_u32(value)?),
            RTA_MULTIPATH => interface = interface.or_else(|| first_next_hop(value)),
            _ => {}
        }
    }
    (table == u32::from(RT_TABLE_MAIN)).then_some(DefaultRoute {
        metric,
        interface: interface?,
    })
}

/// The interface of the first next hop in use in `hops`, the value of `RTA_MULTIPATH`.
fn first_next_hop(mut hops: &[u8]) -> Option<u32> {
    while hops.len() >= RTNEXTHOP_LEN {
        let len = usize::from(read_u16(hops)?);
        if len < RTNEXTHOP_LEN {
            return None;
        }
        if hops[2] & RTNH_F_DEAD == 0 {
            return read_u32(&hops[4..]);
        }
        hops = hops.get(len.next_multiple_of(4)..)?;
    }
    None
}

/// Iterates `(type, payload)` over a buffer of netlink attributes, stopping at the first
/// malformed one.
fn attrs(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = usize::from(read_u16(data.get(0..2)?)?);
        let kind = read_u16(data.get(2..4)?)? & NLA_TYPE_MASK;
        let payload = data.get(4..len)?;
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, payload))
    })
}

fn read_u16(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_ne_bytes(bytes.get(0..2)?.try_into().ok()?))
}

fn read_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(0..4)?.try_into().ok()?))
}

/// Reads the messages in one datagram of a dump that answer `seq`: the payload of each
/// `reply` message is appended to `replies`, and `interrupted` is set when one carries
/// `NLM_F_DUMP_INTR`. Returns `true` at `NLMSG_DONE`; an error message, or a dump that ends
/// with an error, becomes `Err` with the kernel's errno.
fn dump_part(
    mut data: &[u8],
    seq: u32,
    reply: u16,
    replies: &mut Vec<Vec<u8>>,
    interrupted: &mut bool,
) -> io::Result<bool> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "malformed netlink reply");
    let errno = |payload: &[u8]| read_u32(payload).map(|c| i32::from_ne_bytes(c.to_ne_bytes()));
    while data.len() >= NLMSG_HDRLEN {
        let len = usize::try_from(read_u32(data).ok_or_else(invalid)?).map_err(|_| invalid())?;
        if len < NLMSG_HDRLEN || len > data.len() {
            return Err(invalid());
        }
        let msg_type = read_u16(&data[4..]).ok_or_else(invalid)?;
        let msg_flags = read_u16(&data[6..]).ok_or_else(invalid)?;
        let msg_seq = read_u32(&data[8..]).ok_or_else(invalid)?;
        let payload = &data[NLMSG_HDRLEN..len];
        if msg_seq == seq {
            *interrupted |= msg_flags & NLM_F_DUMP_INTR != 0;
            match msg_type {
                // A dump is not acknowledged: an error message is its failure.
                NLMSG_ERROR => {
                    let code = errno(payload).ok_or_else(invalid)?;
                    return Err(io::Error::from_raw_os_error(code.saturating_neg()));
                }
                NLMSG_DONE => {
                    return match errno(payload) {
                        Some(code) if code < 0 => {
                            Err(io::Error::from_raw_os_error(code.saturating_neg()))
                        }
                        _ => Ok(true),
                    };
                }
                t if t == reply => replies.push(payload.to_vec()),
                _ => {}
            }
        }
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(false)
}

fn index_bytes(index: u32) -> io::Result<[u8; 4]> {
    i32::try_from(index)
        .map(i32::to_ne_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interface index out of range"))
}

fn address_body(index: u32, addr: IpAddr, prefix_len: u8, flags: u8) -> io::Result<Vec<u8>> {
    let (family, scope, octets): (u8, u8, Vec<u8>) = match addr {
        IpAddr::V4(v4) => (AF_INET, RT_SCOPE_UNIVERSE, v4.octets().to_vec()),
        IpAddr::V6(v6) => {
            let scope = if v6.is_unicast_link_local() {
                RT_SCOPE_LINK
            } else {
                RT_SCOPE_UNIVERSE
            };
            (AF_INET6, scope, v6.octets().to_vec())
        }
    };
    let mut body = Vec::with_capacity(40);
    body.extend_from_slice(&[family, prefix_len, flags, scope]);
    body.extend_from_slice(&index.to_ne_bytes());
    push_attr(&mut body, IFA_LOCAL, &octets)?;
    push_attr(&mut body, IFA_ADDRESS, &octets)?;
    if let IpAddr::V4(v4) = addr
        && prefix_len < 31
    {
        let mask = u32::MAX
            .checked_shl(32 - u32::from(prefix_len))
            .unwrap_or(0);
        let broadcast = u32::from(v4) | !mask;
        push_attr(&mut body, IFA_BROADCAST, &broadcast.to_be_bytes())?;
    }
    Ok(body)
}

fn message(msg_type: u16, flags: u16, seq: u32, body: &[u8]) -> io::Result<Vec<u8>> {
    let len = u32::try_from(NLMSG_HDRLEN + body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "netlink message too long"))?;
    let mut msg = Vec::with_capacity(NLMSG_HDRLEN + body.len());
    msg.extend_from_slice(&len.to_ne_bytes());
    msg.extend_from_slice(&msg_type.to_ne_bytes());
    msg.extend_from_slice(&flags.to_ne_bytes());
    msg.extend_from_slice(&seq.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    msg.extend_from_slice(body);
    Ok(msg)
}

fn push_attr(buf: &mut Vec<u8>, kind: u16, data: &[u8]) -> io::Result<()> {
    let len = u16::try_from(4 + data.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "netlink attribute too long"))?;
    buf.extend_from_slice(&len.to_ne_bytes());
    buf.extend_from_slice(&kind.to_ne_bytes());
    buf.extend_from_slice(data);
    buf.resize(buf.len().next_multiple_of(4), 0);
    Ok(())
}

/// Scans a datagram for the `NLMSG_ERROR` answering `seq`. `Some(Ok(()))` is an ACK.
fn find_ack(mut data: &[u8], seq: u32) -> io::Result<Option<io::Result<()>>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "malformed netlink reply");
    while data.len() >= NLMSG_HDRLEN {
        let field = |range: std::ops::Range<usize>| data.get(range).ok_or_else(invalid);
        let len = usize::try_from(u32::from_ne_bytes(
            field(0..4)?.try_into().map_err(|_| invalid())?,
        ))
        .map_err(|_| invalid())?;
        let msg_type = u16::from_ne_bytes(field(4..6)?.try_into().map_err(|_| invalid())?);
        let msg_seq = u32::from_ne_bytes(field(8..12)?.try_into().map_err(|_| invalid())?);
        if len < NLMSG_HDRLEN || len > data.len() {
            return Err(invalid());
        }
        if msg_type == NLMSG_ERROR && msg_seq == seq {
            // The error code is the message's own, not the next one's.
            if len < NLMSG_HDRLEN + 4 {
                return Err(invalid());
            }
            let code = i32::from_ne_bytes(field(16..20)?.try_into().map_err(|_| invalid())?);
            return Ok(Some(if code == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(code.saturating_neg()))
            }));
        }
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_ipv4_address_request() {
        let body = address_body(3, IpAddr::V4(Ipv4Addr::new(192, 168, 43, 1)), 24, 0).unwrap();
        let mut expected = vec![AF_INET, 24, 0, 0];
        expected.extend_from_slice(&3u32.to_ne_bytes());
        for (kind, data) in [
            (IFA_LOCAL, [192, 168, 43, 1]),
            (IFA_ADDRESS, [192, 168, 43, 1]),
            (IFA_BROADCAST, [192, 168, 43, 255]),
        ] {
            expected.extend_from_slice(&8u16.to_ne_bytes());
            expected.extend_from_slice(&kind.to_ne_bytes());
            expected.extend_from_slice(&data);
        }
        assert_eq!(body, expected);
    }

    #[test]
    fn link_local_ipv6_uses_link_scope() {
        let addr: IpAddr = "fe80::1".parse().unwrap();
        let body = address_body(3, addr, 64, IFA_F_NODAD).unwrap();
        assert_eq!(&body[..4], &[AF_INET6, 64, IFA_F_NODAD, RT_SCOPE_LINK]);
        assert_eq!(body.len(), 8 + 20 + 20);
    }

    #[test]
    fn attributes_are_padded() {
        let mut buf = Vec::new();
        push_attr(&mut buf, NDA_LLADDR, &[1, 2, 3, 4, 5, 6]).unwrap();
        assert_eq!(buf.len(), 12);
        assert_eq!(&buf[..2], &10u16.to_ne_bytes());
    }

    #[test]
    fn parses_ack_and_error() {
        let mut ack = message(NLMSG_ERROR, 0, 7, &[0; 20]).unwrap();
        assert!(matches!(find_ack(&ack, 7).unwrap(), Some(Ok(()))));
        assert!(find_ack(&ack, 8).unwrap().is_none());
        ack[16..20].copy_from_slice(&(-17i32).to_ne_bytes());
        let err = find_ack(&ack, 7).unwrap().unwrap().unwrap_err();
        assert_eq!(err.raw_os_error(), Some(17));
        assert!(find_ack(&ack[..10], 7).unwrap().is_none());
        let mut bad = ack.clone();
        bad[0..4].copy_from_slice(&100u32.to_ne_bytes());
        assert!(find_ack(&bad, 7).is_err());
        // An error message too short for its code, followed by another message: the next
        // message's length is not taken for the code.
        let mut short = message(NLMSG_ERROR, 0, 7, &[]).unwrap();
        short.extend(message(RTM_NEWLINK, 0, 7, &[0; 20]).unwrap());
        assert!(find_ack(&short, 7).is_err());
    }

    /// An IPv6 route dump (Linux 6.x, in a container; as hex, one datagram per line):
    /// `default via 2001:db8:a::1 dev cpv6a table 100 metric 1` (index 3), `unreachable
    /// default metric 5`, `default via 2001:db8:b::1 dev cpv6b metric 600` (index 4), `default
    /// metric 700` with next hops on cpv6c and cpv6d (indexes 5 and 6), each interface's
    /// local, link-local and multicast routes, then `NLMSG_DONE`. `/proc/net/ipv6_route`
    /// listed table 100's default, with the lowest metric, beside the main table's.
    const IPV6_ROUTE_DUMP: &str = include_str!("../testdata/rtnetlink-ipv6-routes.hex");

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[cfg(target_endian = "little")]
    #[test]
    fn main_table_ipv6_defaults_from_a_dump() {
        let mut replies = Vec::new();
        let mut interrupted = false;
        let datagrams: Vec<Vec<u8>> = IPV6_ROUTE_DUMP.lines().map(unhex).collect();
        assert_eq!(datagrams.len(), 2);
        let parse = |datagram: &[u8], replies: &mut Vec<Vec<u8>>, interrupted: &mut bool| {
            dump_part(datagram, 1, RTM_NEWROUTE, replies, interrupted).unwrap()
        };
        assert!(!parse(&datagrams[0], &mut replies, &mut interrupted));
        assert!(parse(&datagrams[1], &mut replies, &mut interrupted));
        assert!(!interrupted);
        assert_eq!(replies.len(), 28);
        let defaults: Vec<DefaultRoute> = replies
            .iter()
            .filter_map(|route| default_route(route, AF_INET6))
            .collect();
        assert_eq!(
            defaults,
            [
                DefaultRoute {
                    metric: 600,
                    interface: 4
                },
                DefaultRoute {
                    metric: 700,
                    interface: 5
                },
            ]
        );
        // Another sequence number's messages are not this dump's.
        let mut other = Vec::new();
        assert!(!dump_part(&datagrams[1], 2, RTM_NEWROUTE, &mut other, &mut interrupted).unwrap());
        assert_eq!(other.len(), 0);
    }

    /// An `RTM_NEWROUTE` payload: `rtmsg` with `family`, `dst_len`, `table`, `kind` and
    /// `flags`, then `attrs` (type and value).
    fn route(
        family: u8,
        dst_len: u8,
        table: u8,
        kind: u8,
        flags: u32,
        attrs: &[(u16, Vec<u8>)],
    ) -> Vec<u8> {
        let mut route = vec![family, dst_len, 0, 0, table, 3, 0, kind];
        route.extend_from_slice(&flags.to_ne_bytes());
        for (kind, value) in attrs {
            push_attr(&mut route, *kind, value).unwrap();
        }
        route
    }

    #[test]
    fn reads_only_usable_main_table_defaults() {
        let u32_attr = |kind: u16, value: u32| (kind, value.to_ne_bytes().to_vec());
        let main = |flags: u32, attrs: &[(u16, Vec<u8>)]| {
            route(AF_INET6, 0, RT_TABLE_MAIN, RTN_UNICAST, flags, attrs)
        };
        let plain = [u32_attr(RTA_PRIORITY, 1024), u32_attr(RTA_OIF, 2)];
        assert_eq!(
            default_route(&main(0, &plain), AF_INET6),
            Some(DefaultRoute {
                metric: 1024,
                interface: 2
            })
        );
        // Another family, prefix, table (by rtm_table, or by RTA_TABLE past 255), type, or a
        // dead next hop.
        let other = |route: Vec<u8>| default_route(&route, AF_INET6);
        assert_eq!(other(route(AF_INET, 0, RT_TABLE_MAIN, 1, 0, &plain)), None);
        assert_eq!(
            other(route(AF_INET6, 64, RT_TABLE_MAIN, 1, 0, &plain)),
            None
        );
        assert_eq!(other(route(AF_INET6, 0, 100, 1, 0, &plain)), None);
        let mut big_table = plain.to_vec();
        big_table.push(u32_attr(RTA_TABLE, 1000));
        assert_eq!(other(route(AF_INET6, 0, 252, 1, 0, &big_table)), None);
        assert_eq!(other(route(AF_INET6, 0, RT_TABLE_MAIN, 7, 0, &plain)), None);
        assert_eq!(other(main(u32::from(RTNH_F_DEAD), &plain)), None);
        // No interface, or an attribute cut short.
        assert_eq!(other(main(0, &[u32_attr(RTA_PRIORITY, 1)])), None);
        assert_eq!(other(main(0, &[(RTA_OIF, vec![2, 0])])), None);
        assert_eq!(other(main(0, &[])[..10].to_vec()), None);
        // Several next hops: the first in use; none in use is no route.
        let hop = |flags: u8, index: u32| {
            let mut hop = 8u16.to_ne_bytes().to_vec();
            hop.extend([flags, 0]);
            hop.extend(index.to_ne_bytes());
            hop
        };
        let hops = [hop(RTNH_F_DEAD, 5), hop(0, 6), hop(0, 7)].concat();
        assert_eq!(
            other(main(0, &[(RTA_MULTIPATH, hops)])),
            Some(DefaultRoute {
                metric: 0,
                interface: 6
            })
        );
        let dead = hop(RTNH_F_DEAD, 5);
        assert_eq!(other(main(0, &[(RTA_MULTIPATH, dead)])), None);
        assert_eq!(other(main(0, &[(RTA_MULTIPATH, vec![4, 0, 0, 0])])), None);
    }

    #[test]
    fn dumps_end_at_done_or_an_error() {
        let route = message(RTM_NEWROUTE, NLM_F_DUMP_INTR, 9, &[1, 2, 3, 4]).unwrap();
        let mut datagram = route.clone();
        datagram.extend(message(RTM_NEWLINK, 0, 9, &[0; 4]).unwrap());
        datagram.extend(message(NLMSG_DONE, 0, 9, &0i32.to_ne_bytes()).unwrap());
        let mut replies = Vec::new();
        let mut interrupted = false;
        assert!(dump_part(&datagram, 9, RTM_NEWROUTE, &mut replies, &mut interrupted).unwrap());
        assert_eq!(replies, [vec![1, 2, 3, 4]]);
        assert!(interrupted);
        // A dump that fails ends with NLMSG_DONE carrying the errno, or with an error.
        for kind in [NLMSG_DONE, NLMSG_ERROR] {
            let failed = message(kind, 0, 9, &(-22i32).to_ne_bytes()).unwrap();
            let err = dump_part(&failed, 9, RTM_NEWROUTE, &mut replies, &mut interrupted);
            assert_eq!(err.unwrap_err().raw_os_error(), Some(22));
        }
        // A length past the datagram, or too short for a header.
        let mut bad = route.clone();
        bad[0..4].copy_from_slice(&100u32.to_ne_bytes());
        assert!(dump_part(&bad, 9, RTM_NEWROUTE, &mut replies, &mut interrupted).is_err());
        bad[0..4].copy_from_slice(&4u32.to_ne_bytes());
        assert!(dump_part(&bad, 9, RTM_NEWROUTE, &mut replies, &mut interrupted).is_err());
        let short = message(NLMSG_ERROR, 0, 9, &[]).unwrap();
        assert!(dump_part(&short, 9, RTM_NEWROUTE, &mut replies, &mut interrupted).is_err());
    }
}
