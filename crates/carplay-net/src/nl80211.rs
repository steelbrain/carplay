//! A minimal nl80211 client over generic netlink: interface details (type, radio, current
//! channel), the access point a station is associated with, a radio's channels with their
//! regulatory flags, the kernel's regulatory domains, and creating and deleting virtual
//! interfaces.
//!
//! Like [`crate::netlink`], requests are synchronous with a 2-second receive timeout, and
//! errors carry the kernel's errno.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use nix::sys::socket::{
    self, AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, sockopt,
};
use nix::sys::time::{TimeVal, TimeValLike};

use crate::MacAddr;
use crate::radio::{RadioChannel, RegDomain};
use crate::wifi::{Bss, ChannelWidth, InterfaceKind, OperatingChannel, WifiInterface};

const NLMSG_HDRLEN: usize = 16;
const GENL_HDRLEN: usize = 4;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_DUMP: u16 = 0x300;
const NLM_F_DUMP_INTR: u16 = 0x10;
/// How many times a dump marked interrupted is asked for.
const DUMP_ATTEMPTS: u32 = 3;
/// The type bits of an attribute's type field, without its flags (`NLA_F_NESTED`,
/// `NLA_F_NET_BYTEORDER`).
const NLA_TYPE_MASK: u16 = 0x3fff;

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const CMD_GET_WIPHY: u8 = 1;
const CMD_GET_INTERFACE: u8 = 5;
const CMD_NEW_INTERFACE: u8 = 7;
const CMD_DEL_INTERFACE: u8 = 8;
const CMD_GET_REG: u8 = 31;
const CMD_GET_SCAN: u8 = 32;

const ATTR_WIPHY: u16 = 1;
const ATTR_IFINDEX: u16 = 3;
const ATTR_IFNAME: u16 = 4;
const ATTR_IFTYPE: u16 = 5;
const ATTR_MAC: u16 = 6;
const ATTR_WIPHY_BANDS: u16 = 22;
const ATTR_REG_ALPHA2: u16 = 33;
const ATTR_WIPHY_FREQ: u16 = 38;
const ATTR_BSS: u16 = 47;
const ATTR_SSID: u16 = 52;
const ATTR_CHANNEL_WIDTH: u16 = 159;
const ATTR_CENTER_FREQ1: u16 = 160;
const ATTR_SPLIT_WIPHY_DUMP: u16 = 174;
const ATTR_WIPHY_SELF_MANAGED_REG: u16 = 216;
const ATTR_MLO_LINKS: u16 = 312;

const BAND_ATTR_FREQS: u16 = 1;
const FREQUENCY_ATTR_FREQ: u16 = 1;
const FREQUENCY_ATTR_DISABLED: u16 = 2;
const FREQUENCY_ATTR_NO_IR: u16 = 3;
const FREQUENCY_ATTR_RADAR: u16 = 5;

const BSS_BSSID: u16 = 1;
const BSS_FREQUENCY: u16 = 2;
const BSS_CAPABILITY: u16 = 5;
const BSS_INFORMATION_ELEMENTS: u16 = 6;
const BSS_STATUS: u16 = 9;
const BSS_BEACON_IES: u16 = 11;
/// `NL80211_BSS_STATUS_ASSOCIATED`.
const BSS_STATUS_ASSOCIATED: u32 = 1;

const IFTYPE_STATION: u32 = 2;
const IFTYPE_AP: u32 = 3;

/// An open generic netlink socket with the nl80211 family resolved.
#[derive(Debug)]
pub(crate) struct Nl80211 {
    fd: OwnedFd,
    family: u16,
    seq: u32,
}

impl Nl80211 {
    /// Opens a socket and looks up the nl80211 family. Fails with `NotFound` if the kernel
    /// has no cfg80211.
    pub(crate) fn open() -> io::Result<Self> {
        let fd = socket::socket(
            AddressFamily::Netlink,
            SockType::Raw,
            SockFlag::SOCK_CLOEXEC,
            SockProtocol::NetlinkGeneric,
        )?;
        socket::bind(fd.as_raw_fd(), &NetlinkAddr::new(0, 0))?;
        socket::setsockopt(&fd, sockopt::ReceiveTimeout, &TimeVal::seconds(2))?;
        let mut this = Self {
            fd,
            family: GENL_ID_CTRL,
            seq: 0,
        };
        let mut attrs = Vec::new();
        push_attr(&mut attrs, CTRL_ATTR_FAMILY_NAME, b"nl80211\0")?;
        let replies = this
            .request(GENL_ID_CTRL, CTRL_CMD_GETFAMILY, 0, &attrs)
            .map_err(|e| {
                if e.raw_os_error() == Some(nix::libc::ENOENT) {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "the kernel has no nl80211 (cfg80211 not loaded)",
                    )
                } else {
                    e
                }
            })?;
        this.family = replies
            .iter()
            .find_map(|r| attr(r, CTRL_ATTR_FAMILY_ID).and_then(read_u16))
            .ok_or_else(|| invalid("no nl80211 family id in the reply"))?;
        Ok(this)
    }

    /// Details of one interface.
    pub(crate) fn interface(&mut self, index: u32) -> io::Result<WifiInterface> {
        let mut attrs = Vec::new();
        push_attr(&mut attrs, ATTR_IFINDEX, &index.to_ne_bytes())?;
        let replies = self.request(self.family, CMD_GET_INTERFACE, 0, &attrs)?;
        replies
            .iter()
            .find_map(|r| parse_interface(r))
            .ok_or_else(|| invalid("no interface in the nl80211 reply"))
    }

    /// Every nl80211 interface with a network device.
    pub(crate) fn interfaces(&mut self) -> io::Result<Vec<WifiInterface>> {
        let replies = self.request(self.family, CMD_GET_INTERFACE, NLM_F_DUMP, &[])?;
        Ok(replies.iter().filter_map(|r| parse_interface(r)).collect())
    }

    /// The access point interface `index` is associated with, from the kernel's scan
    /// results; `None` when it is not associated (or not a station).
    pub(crate) fn associated_bss(&mut self, index: u32) -> io::Result<Option<Bss>> {
        let mut attrs = Vec::new();
        push_attr(&mut attrs, ATTR_IFINDEX, &index.to_ne_bytes())?;
        let replies = self.request(self.family, CMD_GET_SCAN, NLM_F_DUMP, &attrs)?;
        Ok(replies.iter().find_map(|r| parse_associated_bss(r)))
    }

    /// The channels radio `wiphy` lists, every band, with the regulatory flags the kernel
    /// applies now. Uses the split dump (as `iw` does), where each message carries part of
    /// the radio's description, so that radios with many channels fit.
    pub(crate) fn wiphy_channels(&mut self, wiphy: u32) -> io::Result<Vec<RadioChannel>> {
        let mut attrs = Vec::new();
        push_attr(&mut attrs, ATTR_WIPHY, &wiphy.to_ne_bytes())?;
        push_attr(&mut attrs, ATTR_SPLIT_WIPHY_DUMP, &[])?;
        let replies = self.request(self.family, CMD_GET_WIPHY, NLM_F_DUMP, &attrs)?;
        let channels = parse_wiphy_channels(&replies, wiphy);
        if channels.is_empty() {
            return Err(invalid("the radio listed no channels"));
        }
        Ok(channels)
    }

    /// The kernel's regulatory domains: the global one, then the own domain of each radio
    /// that has one (as `iw reg get` lists them).
    pub(crate) fn regulatory_domains(&mut self) -> io::Result<Vec<RegDomain>> {
        let replies = self.request(self.family, CMD_GET_REG, NLM_F_DUMP, &[])?;
        Ok(replies.iter().filter_map(|r| parse_regdomain(r)).collect())
    }

    /// The addresses of every interface on radio `wiphy`, including ones without a network
    /// device (such as the P2P device wpa_supplicant creates).
    pub(crate) fn addresses_in_use(&mut self, wiphy: u32) -> io::Result<Vec<MacAddr>> {
        let replies = self.request(self.family, CMD_GET_INTERFACE, NLM_F_DUMP, &[])?;
        Ok(replies
            .iter()
            .filter(|r| attr(r, ATTR_WIPHY).and_then(read_u32) == Some(wiphy))
            .filter_map(|r| attr(r, ATTR_MAC).and_then(|m| <[u8; 6]>::try_from(m.get(0..6)?).ok()))
            .collect())
    }

    /// Creates interface `name` on radio `wiphy`, with address `mac` if given (otherwise the
    /// driver picks one). Returns its index.
    pub(crate) fn new_interface(
        &mut self,
        wiphy: u32,
        name: &str,
        kind: InterfaceKind,
        mac: Option<MacAddr>,
    ) -> io::Result<u32> {
        let attrs = new_interface_attrs(wiphy, name, kind, mac)?;
        let replies = self.request(self.family, CMD_NEW_INTERFACE, 0, &attrs)?;
        replies
            .iter()
            .find_map(|r| attr(r, ATTR_IFINDEX).and_then(read_u32))
            .ok_or_else(|| invalid("no interface index in the nl80211 reply"))
    }

    /// Deletes interface `index`.
    pub(crate) fn del_interface(&mut self, index: u32) -> io::Result<()> {
        let mut attrs = Vec::new();
        push_attr(&mut attrs, ATTR_IFINDEX, &index.to_ne_bytes())?;
        self.request(self.family, CMD_DEL_INTERFACE, 0, &attrs)
            .map(drop)
    }

    /// Sends one request and collects the attribute payloads of every reply message, until
    /// the ACK (or, for a dump, `NLMSG_DONE`). A dump the kernel marks interrupted (what it
    /// lists changed while it was read, so entries may be missing) is asked for again, up
    /// to [`DUMP_ATTEMPTS`] times; the last answer is taken as it is.
    fn request(
        &mut self,
        family: u16,
        cmd: u8,
        flags: u16,
        attrs: &[u8],
    ) -> io::Result<Vec<Vec<u8>>> {
        let mut attempt = 1;
        loop {
            let (replies, interrupted) = self.request_once(family, cmd, flags, attrs)?;
            if !interrupted || attempt == DUMP_ATTEMPTS {
                return Ok(replies);
            }
            tracing::debug!(cmd, attempt, "nl80211 dump interrupted; asking again");
            attempt += 1;
        }
    }

    /// One [`Nl80211::request`]: the replies, and whether the kernel marked the dump
    /// interrupted.
    fn request_once(
        &mut self,
        family: u16,
        cmd: u8,
        flags: u16,
        attrs: &[u8],
    ) -> io::Result<(Vec<Vec<u8>>, bool)> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let msg = message(family, flags | NLM_F_REQUEST | NLM_F_ACK, seq, cmd, attrs)?;
        socket::sendto(
            self.fd.as_raw_fd(),
            &msg,
            &NetlinkAddr::new(0, 0),
            MsgFlags::empty(),
        )?;
        let mut replies = Vec::new();
        let mut interrupted = false;
        let mut buf = vec![0u8; 32 * 1024];
        let timed_out = |e: nix::errno::Errno| {
            if e == nix::errno::Errno::EAGAIN {
                io::Error::new(io::ErrorKind::TimedOut, "no nl80211 reply within 2 s")
            } else {
                io::Error::from(e)
            }
        };
        loop {
            // Peek with MSG_TRUNC for the datagram's full size, so a large one (a scan
            // dump with many elements) is read whole rather than cut off.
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
            if parse_datagram(&buf[..n], seq, family, &mut replies, &mut interrupted)? {
                return Ok((replies, interrupted));
            }
        }
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

fn new_interface_attrs(
    wiphy: u32,
    name: &str,
    kind: InterfaceKind,
    mac: Option<MacAddr>,
) -> io::Result<Vec<u8>> {
    let iftype = match kind {
        InterfaceKind::Station => IFTYPE_STATION,
        InterfaceKind::AccessPoint => IFTYPE_AP,
        InterfaceKind::Other(other) => other,
    };
    let mut attrs = Vec::new();
    push_attr(&mut attrs, ATTR_WIPHY, &wiphy.to_ne_bytes())?;
    let mut ifname = name.as_bytes().to_vec();
    ifname.push(0);
    push_attr(&mut attrs, ATTR_IFNAME, &ifname)?;
    push_attr(&mut attrs, ATTR_IFTYPE, &iftype.to_ne_bytes())?;
    if let Some(mac) = mac {
        push_attr(&mut attrs, ATTR_MAC, &mac)?;
    }
    Ok(attrs)
}

fn message(family: u16, flags: u16, seq: u32, cmd: u8, attrs: &[u8]) -> io::Result<Vec<u8>> {
    let total = NLMSG_HDRLEN + GENL_HDRLEN + attrs.len();
    let len = u32::try_from(total)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "netlink message too long"))?;
    let mut msg = Vec::with_capacity(total);
    msg.extend_from_slice(&len.to_ne_bytes());
    msg.extend_from_slice(&family.to_ne_bytes());
    msg.extend_from_slice(&flags.to_ne_bytes());
    msg.extend_from_slice(&seq.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    // genlmsghdr: command, version, reserved.
    msg.extend_from_slice(&[cmd, 1, 0, 0]);
    msg.extend_from_slice(attrs);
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

/// Reads the messages in one datagram that answer `seq`: data messages of `family` are
/// appended (their attributes) to `replies`, and `interrupted` is set when one carries
/// `NLM_F_DUMP_INTR`. Returns `true` once the request is complete (ACK or `NLMSG_DONE`); an
/// error message, or a dump that ends with an error, becomes `Err` with the kernel's errno.
fn parse_datagram(
    mut data: &[u8],
    seq: u32,
    family: u16,
    replies: &mut Vec<Vec<u8>>,
    interrupted: &mut bool,
) -> io::Result<bool> {
    let errno_field = |payload: &[u8]| {
        payload
            .get(0..4)
            .and_then(read_u32)
            .map(|c| i32::from_ne_bytes(c.to_ne_bytes()))
    };
    while data.len() >= NLMSG_HDRLEN {
        let len = usize::try_from(read_u32(&data[0..4]).ok_or_else(|| invalid("short header"))?)
            .map_err(|_| invalid("bad length"))?;
        if len < NLMSG_HDRLEN || len > data.len() {
            return Err(invalid("malformed netlink reply"));
        }
        let msg_type = read_u16(&data[4..6]).ok_or_else(|| invalid("short header"))?;
        let msg_flags = read_u16(&data[6..8]).ok_or_else(|| invalid("short header"))?;
        let msg_seq = read_u32(&data[8..12]).ok_or_else(|| invalid("short header"))?;
        let payload = &data[NLMSG_HDRLEN..len];
        if msg_seq == seq {
            // Set by the kernel on dumps whose list changed between parts (scan results
            // as a background scan updates them), and on their NLMSG_DONE.
            *interrupted |= msg_flags & NLM_F_DUMP_INTR != 0;
            match msg_type {
                NLMSG_ERROR => {
                    let code =
                        errno_field(payload).ok_or_else(|| invalid("short error message"))?;
                    return if code == 0 {
                        Ok(true)
                    } else {
                        Err(io::Error::from_raw_os_error(code.saturating_neg()))
                    };
                }
                // A dump whose callback failed (for example `ENODEV` for an interface that
                // is gone) ends with NLMSG_DONE carrying the negative errno.
                NLMSG_DONE => {
                    return match errno_field(payload) {
                        Some(code) if code < 0 => {
                            Err(io::Error::from_raw_os_error(code.saturating_neg()))
                        }
                        _ => Ok(true),
                    };
                }
                // A dump ends with NLMSG_DONE; a plain reply is followed by the ACK.
                t if t == family => {
                    if let Some(attrs) = payload.get(GENL_HDRLEN..) {
                        replies.push(attrs.to_vec());
                    }
                }
                _ => {}
            }
        }
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(false)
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

fn attr(data: &[u8], kind: u16) -> Option<&[u8]> {
    attrs(data).find(|(k, _)| *k == kind).map(|(_, v)| v)
}

fn read_u16(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_ne_bytes(bytes.get(0..2)?.try_into().ok()?))
}

fn read_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(0..4)?.try_into().ok()?))
}

fn parse_interface(data: &[u8]) -> Option<WifiInterface> {
    let mut index = None;
    let mut name = None;
    let mut kind = None;
    let mut wiphy = None;
    let mut mac = None;
    let mut ssid = None;
    for (k, v) in attrs(data) {
        match k {
            ATTR_IFINDEX => index = read_u32(v),
            ATTR_IFNAME => {
                let text = v.split(|b| *b == 0).next().unwrap_or_default();
                name = Some(String::from_utf8_lossy(text).into_owned());
            }
            ATTR_IFTYPE => {
                kind = read_u32(v).map(|t| match t {
                    IFTYPE_STATION => InterfaceKind::Station,
                    IFTYPE_AP => InterfaceKind::AccessPoint,
                    other => InterfaceKind::Other(other),
                });
            }
            ATTR_WIPHY => wiphy = read_u32(v),
            ATTR_MAC => mac = v.get(0..6).and_then(|m| <[u8; 6]>::try_from(m).ok()),
            ATTR_SSID => ssid = Some(v.to_vec()),
            _ => {}
        }
    }
    // A multi-link (Wi-Fi 7 MLO) interface has no channel at the top level: the kernel puts
    // each link's channel in that link's nest of NL80211_ATTR_MLO_LINKS, lowest link first
    // (`nl80211_send_iface`). The first link's is taken.
    let channel = parse_channel(data)
        .or_else(|| attrs(attr(data, ATTR_MLO_LINKS)?).find_map(|(_, link)| parse_channel(link)));
    Some(WifiInterface {
        index: index?,
        name: name?,
        kind: kind?,
        wiphy: wiphy?,
        mac,
        channel,
        ssid,
    })
}

/// The channel in `data` (`nl80211_send_chandef`: frequency, width, center), if it has a
/// frequency.
fn parse_channel(data: &[u8]) -> Option<OperatingChannel> {
    Some(OperatingChannel {
        freq_mhz: attr(data, ATTR_WIPHY_FREQ).and_then(read_u32)?,
        width: attr(data, ATTR_CHANNEL_WIDTH)
            .and_then(read_u32)
            .map_or(ChannelWidth::Mhz20, ChannelWidth::from_nl80211),
        center_freq1_mhz: attr(data, ATTR_CENTER_FREQ1).and_then(read_u32),
    })
}

/// The channels in the replies to a split `NL80211_CMD_GET_WIPHY` dump for radio `wiphy`:
/// bands nest frequencies, each a nest of attributes; a channel seen twice is kept once.
fn parse_wiphy_channels(replies: &[Vec<u8>], wiphy: u32) -> Vec<RadioChannel> {
    let mut channels: Vec<RadioChannel> = Vec::new();
    for reply in replies {
        if attr(reply, ATTR_WIPHY).and_then(read_u32) != Some(wiphy) {
            continue;
        }
        let Some(bands) = attr(reply, ATTR_WIPHY_BANDS) else {
            continue;
        };
        for (_, band) in attrs(bands) {
            for (_, freqs) in attrs(band).filter(|(k, _)| *k == BAND_ATTR_FREQS) {
                for (_, freq) in attrs(freqs) {
                    let Some(channel) = parse_frequency(freq) else {
                        continue;
                    };
                    if !channels.iter().any(|c| c.freq_mhz == channel.freq_mhz) {
                        channels.push(channel);
                    }
                }
            }
        }
    }
    channels
}

/// One nested frequency of a band: its frequency and regulatory flags.
fn parse_frequency(data: &[u8]) -> Option<RadioChannel> {
    let has = |kind: u16| attr(data, kind).is_some();
    Some(RadioChannel {
        freq_mhz: attr(data, FREQUENCY_ATTR_FREQ).and_then(read_u32)?,
        disabled: has(FREQUENCY_ATTR_DISABLED),
        no_ir: has(FREQUENCY_ATTR_NO_IR),
        radar: has(FREQUENCY_ATTR_RADAR),
    })
}

/// One `NL80211_CMD_GET_REG` reply: the code, and the radio for a radio's own domain.
fn parse_regdomain(data: &[u8]) -> Option<RegDomain> {
    let alpha2 = attr(data, ATTR_REG_ALPHA2)?;
    let alpha2 = alpha2.split(|b| *b == 0).next().unwrap_or_default();
    Some(RegDomain {
        alpha2: String::from_utf8_lossy(alpha2).into_owned(),
        wiphy: attr(data, ATTR_WIPHY).and_then(read_u32),
        self_managed: attr(data, ATTR_WIPHY_SELF_MANAGED_REG).is_some(),
    })
}

/// The BSS in one `NL80211_CMD_GET_SCAN` reply, if the interface is associated with it.
fn parse_associated_bss(data: &[u8]) -> Option<Bss> {
    let bss = attr(data, ATTR_BSS)?;
    if attr(bss, BSS_STATUS).and_then(read_u32) != Some(BSS_STATUS_ASSOCIATED) {
        return None;
    }
    let ies = attr(bss, BSS_INFORMATION_ELEMENTS).or_else(|| attr(bss, BSS_BEACON_IES));
    Some(Bss {
        bssid: attr(bss, BSS_BSSID)?.get(0..6)?.try_into().ok()?,
        freq_mhz: attr(bss, BSS_FREQUENCY).and_then(read_u32)?,
        capability: attr(bss, BSS_CAPABILITY).and_then(read_u16).unwrap_or(0),
        ies: ies.unwrap_or_default().to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NLM_F_MULTI: u16 = 0x2;

    fn msg(family: u16, flags: u16, seq: u32, cmd: u8, attrs: &[u8]) -> Vec<u8> {
        message(family, flags, seq, cmd, attrs).unwrap()
    }

    /// A bare netlink message (no generic netlink header).
    fn nlmsg(msg_type: u16, flags: u16, seq: u32, body: &[u8]) -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(
            &u32::try_from(NLMSG_HDRLEN + body.len())
                .unwrap()
                .to_ne_bytes(),
        );
        m.extend_from_slice(&msg_type.to_ne_bytes());
        m.extend_from_slice(&flags.to_ne_bytes());
        m.extend_from_slice(&seq.to_ne_bytes());
        m.extend_from_slice(&0u32.to_ne_bytes());
        m.extend_from_slice(body);
        m
    }

    fn error(seq: u32, code: i32) -> Vec<u8> {
        let mut body = code.to_ne_bytes().to_vec();
        body.extend_from_slice(&[0; 16]);
        nlmsg(NLMSG_ERROR, 0, seq, &body)
    }

    fn station_attrs() -> Vec<u8> {
        let mut a = Vec::new();
        push_attr(&mut a, ATTR_IFINDEX, &3u32.to_ne_bytes()).unwrap();
        push_attr(&mut a, ATTR_IFNAME, b"wlan0\0").unwrap();
        push_attr(&mut a, ATTR_WIPHY, &0u32.to_ne_bytes()).unwrap();
        push_attr(&mut a, ATTR_IFTYPE, &IFTYPE_STATION.to_ne_bytes()).unwrap();
        push_attr(&mut a, ATTR_MAC, &[0x9c, 0x12, 0x21, 0xd7, 0x25, 0x80]).unwrap();
        push_attr(&mut a, ATTR_SSID, b"home").unwrap();
        push_attr(&mut a, ATTR_WIPHY_FREQ, &5180u32.to_ne_bytes()).unwrap();
        push_attr(&mut a, ATTR_CHANNEL_WIDTH, &3u32.to_ne_bytes()).unwrap();
        push_attr(&mut a, ATTR_CENTER_FREQ1, &5210u32.to_ne_bytes()).unwrap();
        a
    }

    #[test]
    fn encodes_new_interface_request() {
        let attrs = new_interface_attrs(
            2,
            "carplay0",
            InterfaceKind::AccessPoint,
            Some([2, 0, 0, 0, 0, 1]),
        )
        .unwrap();
        let m = msg(28, NLM_F_REQUEST | NLM_F_ACK, 9, CMD_NEW_INTERFACE, &attrs);
        let mut expected = Vec::new();
        expected.extend_from_slice(&64u32.to_ne_bytes());
        expected.extend_from_slice(&28u16.to_ne_bytes());
        expected.extend_from_slice(&5u16.to_ne_bytes());
        expected.extend_from_slice(&9u32.to_ne_bytes());
        expected.extend_from_slice(&0u32.to_ne_bytes());
        expected.extend_from_slice(&[7, 1, 0, 0]);
        // WIPHY u32
        expected.extend_from_slice(&8u16.to_ne_bytes());
        expected.extend_from_slice(&1u16.to_ne_bytes());
        expected.extend_from_slice(&2u32.to_ne_bytes());
        // IFNAME "carplay0\0", padded to 12
        expected.extend_from_slice(&13u16.to_ne_bytes());
        expected.extend_from_slice(&4u16.to_ne_bytes());
        expected.extend_from_slice(b"carplay0\0\0\0\0");
        // IFTYPE AP
        expected.extend_from_slice(&8u16.to_ne_bytes());
        expected.extend_from_slice(&5u16.to_ne_bytes());
        expected.extend_from_slice(&3u32.to_ne_bytes());
        // MAC, padded to 8
        expected.extend_from_slice(&10u16.to_ne_bytes());
        expected.extend_from_slice(&6u16.to_ne_bytes());
        expected.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0, 0]);
        assert_eq!(m, expected);
    }

    #[test]
    fn parses_interface_replies() {
        let wifi = parse_interface(&station_attrs()).unwrap();
        assert_eq!(wifi.index, 3);
        assert_eq!(wifi.name, "wlan0");
        assert_eq!(wifi.kind, InterfaceKind::Station);
        assert_eq!(wifi.ssid.as_deref(), Some(&b"home"[..]));
        let channel = wifi.channel.unwrap();
        assert_eq!(channel.freq_mhz, 5180);
        assert_eq!(channel.width, ChannelWidth::Mhz80);
        assert_eq!(channel.center_freq1_mhz, Some(5210));
        // A station that is not connected has no frequency.
        let mut idle = Vec::new();
        push_attr(&mut idle, ATTR_IFINDEX, &4u32.to_ne_bytes()).unwrap();
        push_attr(&mut idle, ATTR_IFNAME, b"wlan1\0").unwrap();
        push_attr(&mut idle, ATTR_WIPHY, &1u32.to_ne_bytes()).unwrap();
        push_attr(&mut idle, ATTR_IFTYPE, &IFTYPE_STATION.to_ne_bytes()).unwrap();
        assert_eq!(parse_interface(&idle).unwrap().channel, None);
        // Missing required attributes.
        assert!(parse_interface(&idle[..8]).is_none());
    }

    /// One link of `NL80211_ATTR_MLO_LINKS` as the kernel nests it (`nl80211_send_iface`,
    /// 6.12): the nest type is the link ID + 1 with `NLA_F_NESTED`, then the link ID (u8),
    /// the link address and the link's channel (`nl80211_send_chandef`).
    fn mlo_link(id: u8, freq: u32, width: u32, center1: u32) -> Vec<u8> {
        let mut link = Vec::new();
        link.extend_from_slice(&56u16.to_ne_bytes());
        link.extend_from_slice(&(0x8000 | (u16::from(id) + 1)).to_ne_bytes());
        // NL80211_ATTR_MLO_LINK_ID (313), u8, padded to 8.
        link.extend_from_slice(&5u16.to_ne_bytes());
        link.extend_from_slice(&313u16.to_ne_bytes());
        link.extend_from_slice(&[id, 0, 0, 0]);
        // NL80211_ATTR_MAC (6), the link's address, padded to 12.
        link.extend_from_slice(&10u16.to_ne_bytes());
        link.extend_from_slice(&6u16.to_ne_bytes());
        link.extend_from_slice(&[0x9e, 0x12, 0x21, 0xd7, 0x25, 0x80 + id, 0, 0]);
        // WIPHY_FREQ (38), WIPHY_FREQ_OFFSET (290), CHANNEL_WIDTH (159), CENTER_FREQ1 (160).
        for (kind, value) in [(38u16, freq), (290, 0), (159, width), (160, center1)] {
            link.extend_from_slice(&8u16.to_ne_bytes());
            link.extend_from_slice(&kind.to_ne_bytes());
            link.extend_from_slice(&value.to_ne_bytes());
        }
        assert_eq!(link.len(), 56);
        link
    }

    #[test]
    fn a_multi_link_station_reports_its_first_links_channel() {
        // A Wi-Fi 7 station connected with two links: no channel at the top level (the
        // kernel sends one only without `valid_links`), each link's inside
        // NL80211_ATTR_MLO_LINKS (312 = 0x138; 0x8138 with NLA_F_NESTED).
        let mut reply = Vec::new();
        push_attr(&mut reply, ATTR_IFINDEX, &3u32.to_ne_bytes()).unwrap();
        push_attr(&mut reply, ATTR_IFNAME, b"wlan0\0").unwrap();
        push_attr(&mut reply, ATTR_WIPHY, &0u32.to_ne_bytes()).unwrap();
        push_attr(&mut reply, ATTR_IFTYPE, &IFTYPE_STATION.to_ne_bytes()).unwrap();
        push_attr(&mut reply, ATTR_MAC, &[0x9c, 0x12, 0x21, 0xd7, 0x25, 0x80]).unwrap();
        push_attr(&mut reply, ATTR_SSID, b"home7").unwrap();
        reply.extend_from_slice(&116u16.to_ne_bytes());
        reply.extend_from_slice(&0x8138u16.to_ne_bytes());
        // Link 0 on channel 36 at 160 MHz, link 1 on 6 GHz channel 37 at 320 MHz.
        reply.extend_from_slice(&mlo_link(0, 5180, 5, 5250));
        reply.extend_from_slice(&mlo_link(1, 6135, 13, 6105));
        assert_eq!(reply.len(), 8 + 12 + 8 + 8 + 12 + 12 + 116);

        let wifi = parse_interface(&reply).unwrap();
        assert_eq!(wifi.name, "wlan0");
        // The interface's own (MLD) address, not a link's.
        assert_eq!(wifi.mac, Some([0x9c, 0x12, 0x21, 0xd7, 0x25, 0x80]));
        assert_eq!(wifi.ssid.as_deref(), Some(&b"home7"[..]));
        assert_eq!(
            wifi.station_channel(),
            Some(OperatingChannel {
                freq_mhz: 5180,
                width: ChannelWidth::Mhz160,
                center_freq1_mhz: Some(5250),
            })
        );

        // Links without a channel give none.
        let mut bare = reply[..60].to_vec();
        bare.extend_from_slice(&16u16.to_ne_bytes());
        bare.extend_from_slice(&0x8138u16.to_ne_bytes());
        bare.extend_from_slice(&12u16.to_ne_bytes());
        bare.extend_from_slice(&0x8001u16.to_ne_bytes());
        bare.extend_from_slice(&5u16.to_ne_bytes());
        bare.extend_from_slice(&313u16.to_ne_bytes());
        bare.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(parse_interface(&bare).unwrap().channel, None);
    }

    #[test]
    fn collects_replies_until_ack_or_done() {
        let family = 28;
        let mut datagram = msg(family, 0, 5, CMD_GET_INTERFACE, &station_attrs());
        datagram.extend_from_slice(&error(5, 0));
        let mut replies = Vec::new();
        assert!(parse(&datagram, 5, family, &mut replies).unwrap());
        assert_eq!(replies.len(), 1);
        assert_eq!(parse_interface(&replies[0]).unwrap().name, "wlan0");

        // A dump spread over two datagrams; another sequence number is ignored.
        let mut replies = Vec::new();
        let mut both = msg(family, NLM_F_MULTI, 6, CMD_GET_INTERFACE, &station_attrs());
        both.extend_from_slice(&msg(
            family,
            NLM_F_MULTI,
            99,
            CMD_GET_INTERFACE,
            &station_attrs(),
        ));
        assert!(!parse(&both, 6, family, &mut replies).unwrap());
        let done = nlmsg(NLMSG_DONE, NLM_F_MULTI, 6, &0i32.to_ne_bytes());
        assert!(parse(&done, 6, family, &mut replies).unwrap());
        assert_eq!(replies.len(), 1);
        // A dump that failed ends with NLMSG_DONE carrying -errno (here -ENODEV).
        let failed = nlmsg(NLMSG_DONE, NLM_F_MULTI, 6, &(-19i32).to_ne_bytes());
        let err = parse(&failed, 6, family, &mut Vec::new()).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(19));
        // Without a payload, NLMSG_DONE still ends the dump.
        assert!(parse(&nlmsg(NLMSG_DONE, 0, 6, &[]), 6, family, &mut replies).unwrap());

        let err = parse(&error(7, -16), 7, family, &mut Vec::new()).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(16));
        let mut bad = error(7, 0);
        bad[0..4].copy_from_slice(&200u32.to_ne_bytes());
        assert!(parse(&bad, 7, family, &mut Vec::new()).is_err());
    }

    /// [`parse_datagram`] without the interrupted mark.
    fn parse(data: &[u8], seq: u32, family: u16, replies: &mut Vec<Vec<u8>>) -> io::Result<bool> {
        parse_datagram(data, seq, family, replies, &mut false)
    }

    #[test]
    fn notes_a_dump_the_kernel_marks_interrupted() {
        // A scan dump whose list changed between parts (`genl_dump_check_consistent`):
        // the kernel sets NLM_F_DUMP_INTR on the parts after the change and on NLMSG_DONE.
        let family = 28;
        let scan = scan_reply(Some(BSS_STATUS_ASSOCIATED), BSS_INFORMATION_ELEMENTS);
        let mut first = msg(family, NLM_F_MULTI, 4, CMD_GET_SCAN, &scan);
        first.extend_from_slice(&msg(family, NLM_F_MULTI, 4, CMD_GET_SCAN, &scan));
        let (mut replies, mut interrupted) = (Vec::new(), false);
        assert!(!parse_datagram(&first, 4, family, &mut replies, &mut interrupted).unwrap());
        assert!(!interrupted);
        let later = msg(
            family,
            NLM_F_MULTI | NLM_F_DUMP_INTR,
            4,
            CMD_GET_SCAN,
            &scan,
        );
        assert!(!parse_datagram(&later, 4, family, &mut replies, &mut interrupted).unwrap());
        assert!(interrupted);
        let done = nlmsg(
            NLMSG_DONE,
            NLM_F_MULTI | NLM_F_DUMP_INTR,
            4,
            &0i32.to_ne_bytes(),
        );
        assert!(parse_datagram(&done, 4, family, &mut replies, &mut interrupted).unwrap());
        assert_eq!(replies.len(), 3);
        // Another request's mark does not count.
        let mut interrupted = false;
        let other = msg(
            family,
            NLM_F_MULTI | NLM_F_DUMP_INTR,
            3,
            CMD_GET_SCAN,
            &scan,
        );
        assert!(!parse_datagram(&other, 4, family, &mut Vec::new(), &mut interrupted).unwrap());
        assert!(!interrupted);
    }

    /// One `NL80211_CMD_GET_SCAN` reply: generation, interface, and the nested BSS.
    fn scan_reply(status: Option<u32>, ies_attr: u16) -> Vec<u8> {
        let mut bss = Vec::new();
        push_attr(&mut bss, BSS_BSSID, &[0x02, 0x11, 0x22, 0x33, 0x44, 0x55]).unwrap();
        push_attr(&mut bss, BSS_FREQUENCY, &5745u32.to_ne_bytes()).unwrap();
        push_attr(&mut bss, BSS_CAPABILITY, &0x0411u16.to_ne_bytes()).unwrap();
        // SSID "home", then an RSN element (WPA2-PSK, CCMP).
        let ies: &[u8] = &[
            0, 4, b'h', b'o', b'm', b'e', 48, 20, 1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f,
            0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 2, 0, 0,
        ];
        push_attr(&mut bss, ies_attr, ies).unwrap();
        if let Some(status) = status {
            push_attr(&mut bss, BSS_STATUS, &status.to_ne_bytes()).unwrap();
        }
        let mut reply = Vec::new();
        push_attr(&mut reply, 46, &7u32.to_ne_bytes()).unwrap(); // NL80211_ATTR_GENERATION
        push_attr(&mut reply, ATTR_IFINDEX, &3u32.to_ne_bytes()).unwrap();
        push_attr(&mut reply, ATTR_BSS | 0x8000, &bss).unwrap(); // NLA_F_NESTED
        reply
    }

    #[test]
    fn parses_the_associated_bss() {
        let bss = parse_associated_bss(&scan_reply(Some(BSS_STATUS_ASSOCIATED), 6)).unwrap();
        assert_eq!(bss.bssid, [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
        assert_eq!(bss.freq_mhz, 5745);
        assert_eq!(bss.capability, 0x0411);
        assert_eq!(&bss.ies[..6], b"\x00\x04home");
        assert_eq!(bss.ies.len(), 28);
        // Beacon elements when there are no probe response elements.
        let beacon = parse_associated_bss(&scan_reply(Some(1), BSS_BEACON_IES)).unwrap();
        assert_eq!(beacon.ies, bss.ies);
        // Other scan results: seen, authenticated only, or a reply without a BSS.
        assert_eq!(parse_associated_bss(&scan_reply(None, 6)), None);
        assert_eq!(parse_associated_bss(&scan_reply(Some(0), 6)), None);
        assert_eq!(parse_associated_bss(&station_attrs()), None);
    }

    fn nested(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut a = Vec::new();
        push_attr(&mut a, kind, body).unwrap();
        a
    }

    /// One frequency nest: the frequency, flags (`d` disabled, `n` no-IR, `r` radar) and
    /// the attributes the kernel sends around them.
    fn frequency(index: u16, freq: u32, flags: &str) -> Vec<u8> {
        let mut f = Vec::new();
        push_attr(&mut f, FREQUENCY_ATTR_FREQ, &freq.to_ne_bytes()).unwrap();
        push_attr(&mut f, 20, &0u32.to_ne_bytes()).unwrap(); // NL80211_FREQUENCY_ATTR_OFFSET
        if flags.contains('d') {
            push_attr(&mut f, FREQUENCY_ATTR_DISABLED, &[]).unwrap();
        }
        if flags.contains('n') {
            push_attr(&mut f, FREQUENCY_ATTR_NO_IR, &[]).unwrap();
            push_attr(&mut f, 4, &[]).unwrap(); // __NL80211_FREQUENCY_ATTR_NO_IBSS
        }
        if flags.contains('r') {
            push_attr(&mut f, FREQUENCY_ATTR_RADAR, &[]).unwrap();
        }
        push_attr(&mut f, 6, &2300u32.to_ne_bytes()).unwrap(); // MAX_TX_POWER
        nested(index, &f)
    }

    /// One split-dump message: the radio, and one band holding `freqs` (or its rate
    /// information only, when empty).
    fn wiphy_message(wiphy: u32, band: u16, freqs: &[Vec<u8>]) -> Vec<u8> {
        let mut m = Vec::new();
        push_attr(&mut m, ATTR_WIPHY, &wiphy.to_ne_bytes()).unwrap();
        push_attr(&mut m, 2, b"phy0\0").unwrap(); // NL80211_ATTR_WIPHY_NAME
        push_attr(&mut m, 46, &9u32.to_ne_bytes()).unwrap(); // NL80211_ATTR_GENERATION
        let body = if freqs.is_empty() {
            nested(4, &0x097fu16.to_ne_bytes()) // NL80211_BAND_ATTR_HT_CAPA
        } else {
            nested(BAND_ATTR_FREQS, &freqs.concat())
        };
        push_attr(&mut m, ATTR_WIPHY_BANDS, &nested(band, &body)).unwrap();
        m
    }

    #[test]
    fn parses_split_wiphy_dumps() {
        let mut radio_wide = Vec::new();
        push_attr(&mut radio_wide, ATTR_WIPHY, &0u32.to_ne_bytes()).unwrap();
        let replies = vec![
            radio_wide,
            wiphy_message(0, 0, &[]),
            wiphy_message(0, 0, &[frequency(0, 2412, "")]),
            wiphy_message(0, 0, &[frequency(12, 2472, "d")]),
            wiphy_message(0, 1, &[]),
            wiphy_message(0, 1, &[frequency(0, 5180, "")]),
            wiphy_message(0, 1, &[frequency(4, 5260, "r")]),
            wiphy_message(0, 1, &[frequency(28, 5845, "n")]),
            // The same channel again, and another radio's.
            wiphy_message(0, 1, &[frequency(0, 5180, "")]),
            wiphy_message(1, 1, &[frequency(0, 5200, "")]),
            // 6 GHz is listed like the others.
            wiphy_message(0, 3, &[frequency(0, 5955, "n")]),
        ];
        let flags = |c: &RadioChannel| (c.freq_mhz, c.disabled, c.no_ir, c.radar);
        assert_eq!(
            parse_wiphy_channels(&replies, 0)
                .iter()
                .map(flags)
                .collect::<Vec<_>>(),
            [
                (2412, false, false, false),
                (2472, true, false, false),
                (5180, false, false, false),
                (5260, false, false, true),
                (5845, false, true, false),
                (5955, false, true, false),
            ]
        );
        // A message holding several channels at once (the unsplit form).
        let whole = wiphy_message(2, 1, &[frequency(0, 5180, "n"), frequency(1, 5200, "dr")]);
        assert_eq!(
            parse_wiphy_channels(&[whole], 2)
                .iter()
                .map(flags)
                .collect::<Vec<_>>(),
            [(5180, false, true, false), (5200, true, false, true)]
        );
        // A frequency without its frequency attribute is skipped.
        let broken = wiphy_message(3, 1, &[nested(0, &nested(FREQUENCY_ATTR_DISABLED, &[]))]);
        assert_eq!(parse_wiphy_channels(&[broken], 3), []);
    }

    #[test]
    fn parses_regulatory_domains() {
        let mut global = Vec::new();
        push_attr(&mut global, ATTR_REG_ALPHA2, b"US\0").unwrap();
        push_attr(&mut global, 146, &[1]).unwrap(); // NL80211_ATTR_DFS_REGION (FCC)
        push_attr(&mut global, 0x22 | 0x8000, &[]).unwrap(); // NL80211_ATTR_REG_RULES, nested
        assert_eq!(
            parse_regdomain(&global),
            Some(RegDomain {
                alpha2: "US".into(),
                wiphy: None,
                self_managed: false,
            })
        );
        let mut own = Vec::new();
        push_attr(&mut own, ATTR_WIPHY, &1u32.to_ne_bytes()).unwrap();
        push_attr(&mut own, ATTR_WIPHY_SELF_MANAGED_REG, &[]).unwrap();
        push_attr(&mut own, ATTR_REG_ALPHA2, b"00\0").unwrap();
        assert_eq!(
            parse_regdomain(&own),
            Some(RegDomain {
                alpha2: "00".into(),
                wiphy: Some(1),
                self_managed: true,
            })
        );
        assert_eq!(parse_regdomain(&station_attrs()), None);
    }

    #[test]
    fn attribute_flags_are_masked_and_bad_lengths_stop_iteration() {
        let mut a = Vec::new();
        push_attr(&mut a, ATTR_WIPHY | 0x8000, &1u32.to_ne_bytes()).unwrap();
        a.extend_from_slice(&[40, 0, 1, 0]);
        let found: Vec<u16> = attrs(&a).map(|(k, _)| k).collect();
        assert_eq!(found, vec![ATTR_WIPHY]);
    }
}
