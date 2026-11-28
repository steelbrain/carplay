//! DHCPv4 message format: the BOOTP header (RFC 2131 §2) and options (RFC 2132), including
//! option overload (option 52) and long-option concatenation (RFC 3396).

use std::net::Ipv4Addr;

use crate::MacAddr;

/// UDP port DHCP servers listen on.
pub const SERVER_PORT: u16 = 67;
/// UDP port DHCP clients listen on.
pub const CLIENT_PORT: u16 = 68;

/// BOOTP `op` value for client-to-server messages.
pub const BOOTREQUEST: u8 = 1;
/// BOOTP `op` value for server-to-client messages.
pub const BOOTREPLY: u8 = 2;
/// `htype` for Ethernet (also used by 802.11).
pub const HTYPE_ETHERNET: u8 = 1;
/// The broadcast bit in the `flags` field.
pub const FLAG_BROADCAST: u16 = 0x8000;

const MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];
/// Length of the fixed BOOTP header, up to and excluding the magic cookie.
const HEADER_LEN: usize = 236;
/// Replies are padded to the 300-byte BOOTP minimum that some clients still expect.
const MIN_REPLY_LEN: usize = 300;

/// Option codes used by this server (RFC 2132 numbering).
pub mod code {
    /// Padding.
    pub const PAD: u8 = 0;
    /// Subnet mask.
    pub const SUBNET_MASK: u8 = 1;
    /// Router list.
    pub const ROUTER: u8 = 3;
    /// DNS server list.
    pub const DNS_SERVERS: u8 = 6;
    /// Client host name.
    pub const HOST_NAME: u8 = 12;
    /// Domain name.
    pub const DOMAIN_NAME: u8 = 15;
    /// Broadcast address.
    pub const BROADCAST_ADDRESS: u8 = 28;
    /// Requested IP address.
    pub const REQUESTED_IP: u8 = 50;
    /// IP address lease time.
    pub const LEASE_TIME: u8 = 51;
    /// Option overload.
    pub const OVERLOAD: u8 = 52;
    /// DHCP message type.
    pub const MESSAGE_TYPE: u8 = 53;
    /// Server identifier.
    pub const SERVER_ID: u8 = 54;
    /// Parameter request list.
    pub const PARAMETER_REQUEST_LIST: u8 = 55;
    /// Error message text.
    pub const MESSAGE: u8 = 56;
    /// Maximum DHCP message size.
    pub const MAX_MESSAGE_SIZE: u8 = 57;
    /// Renewal (T1) time.
    pub const RENEWAL_TIME: u8 = 58;
    /// Rebinding (T2) time.
    pub const REBINDING_TIME: u8 = 59;
    /// Client identifier.
    pub const CLIENT_ID: u8 = 61;
    /// End of options.
    pub const END: u8 = 255;
}

/// DHCP message type (option 53).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageType {
    /// Client broadcast to locate servers.
    Discover,
    /// Server offer of an address.
    Offer,
    /// Client request for an offered address, or to confirm / extend a lease.
    Request,
    /// Client reports the address is already in use.
    Decline,
    /// Server acknowledgement with configuration.
    Ack,
    /// Server refusal.
    Nak,
    /// Client gives up its lease.
    Release,
    /// Client asks for configuration only; it already has an address.
    Inform,
}

impl MessageType {
    /// Decodes the option 53 value.
    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Discover,
            2 => Self::Offer,
            3 => Self::Request,
            4 => Self::Decline,
            5 => Self::Ack,
            6 => Self::Nak,
            7 => Self::Release,
            8 => Self::Inform,
            _ => return None,
        })
    }

    /// The option 53 value.
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Discover => 1,
            Self::Offer => 2,
            Self::Request => 3,
            Self::Decline => 4,
            Self::Ack => 5,
            Self::Nak => 6,
            Self::Release => 7,
            Self::Inform => 8,
        }
    }
}

/// Why a datagram could not be parsed as DHCP.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseError {
    /// Shorter than the fixed header plus magic cookie.
    #[error("packet too short: {0} bytes")]
    TooShort(usize),
    /// The magic cookie is not 99.130.83.99 (plain BOOTP or garbage).
    #[error("missing DHCP magic cookie")]
    BadMagicCookie,
    /// An option's length runs past the end of its field.
    #[error("option {0} is truncated")]
    TruncatedOption(u8),
    /// `hlen` is larger than the 16-byte `chaddr` field.
    #[error("hardware address length {0} exceeds 16")]
    BadHardwareLength(u8),
}

/// One DHCP option. Repeated instances of a code are concatenated when parsing (RFC 3396).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpOption {
    /// Option code.
    pub code: u8,
    /// Option payload, without code and length bytes.
    pub data: Vec<u8>,
}

/// An ordered list of DHCP options with typed accessors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DhcpOptions(Vec<DhcpOption>);

impl DhcpOptions {
    /// An empty option list.
    pub fn new() -> Self {
        Self::default()
    }

    /// The payload of option `code`, if present.
    pub fn get(&self, code: u8) -> Option<&[u8]> {
        self.0
            .iter()
            .find(|o| o.code == code)
            .map(|o| o.data.as_slice())
    }

    /// Appends option `code`, or appends to its payload if it is already present.
    pub fn push(&mut self, code: u8, data: impl Into<Vec<u8>>) {
        let data = data.into();
        if let Some(existing) = self.0.iter_mut().find(|o| o.code == code) {
            existing.data.extend_from_slice(&data);
        } else {
            self.0.push(DhcpOption { code, data });
        }
    }

    /// Iterates over the options in order.
    pub fn iter(&self) -> impl Iterator<Item = &DhcpOption> {
        self.0.iter()
    }

    /// Option 53.
    pub fn message_type(&self) -> Option<MessageType> {
        match self.get(code::MESSAGE_TYPE)? {
            [value] => MessageType::from_u8(*value),
            _ => None,
        }
    }

    /// Option 50.
    pub fn requested_ip(&self) -> Option<Ipv4Addr> {
        self.get(code::REQUESTED_IP).and_then(ipv4_from)
    }

    /// Option 54.
    pub fn server_id(&self) -> Option<Ipv4Addr> {
        self.get(code::SERVER_ID).and_then(ipv4_from)
    }

    /// Option 51, in seconds.
    pub fn lease_time(&self) -> Option<u32> {
        self.get(code::LEASE_TIME)
            .and_then(|d| <[u8; 4]>::try_from(d).ok())
            .map(u32::from_be_bytes)
    }

    /// Option 61 (empty payloads are treated as absent).
    pub fn client_id(&self) -> Option<&[u8]> {
        self.get(code::CLIENT_ID).filter(|d| !d.is_empty())
    }

    /// Option 12, decoded lossily as UTF-8 with trailing NULs removed.
    pub fn host_name(&self) -> Option<String> {
        let raw = self.get(code::HOST_NAME)?;
        let trimmed = raw.split(|b| *b == 0).next().unwrap_or_default();
        if trimmed.is_empty() {
            None
        } else {
            Some(String::from_utf8_lossy(trimmed).into_owned())
        }
    }

    /// Option 55.
    pub fn parameter_request_list(&self) -> &[u8] {
        self.get(code::PARAMETER_REQUEST_LIST).unwrap_or_default()
    }

    /// Option 57.
    pub fn max_message_size(&self) -> Option<u16> {
        self.get(code::MAX_MESSAGE_SIZE)
            .and_then(|d| <[u8; 2]>::try_from(d).ok())
            .map(u16::from_be_bytes)
    }
}

fn ipv4_from(data: &[u8]) -> Option<Ipv4Addr> {
    <[u8; 4]>::try_from(data).ok().map(Ipv4Addr::from)
}

/// A DHCP message (BOOTP header plus options).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpPacket {
    /// [`BOOTREQUEST`] or [`BOOTREPLY`].
    pub op: u8,
    /// Hardware address type ([`HTYPE_ETHERNET`] on Wi-Fi).
    pub htype: u8,
    /// Hardware address length (6 on Wi-Fi).
    pub hlen: u8,
    /// Relay hop count.
    pub hops: u8,
    /// Transaction ID chosen by the client.
    pub xid: u32,
    /// Seconds since the client began acquisition.
    pub secs: u16,
    /// Flags; see [`FLAG_BROADCAST`].
    pub flags: u16,
    /// Client's current address (RENEWING, REBINDING, BOUND, INFORM).
    pub ciaddr: Ipv4Addr,
    /// "Your" address, assigned by the server.
    pub yiaddr: Ipv4Addr,
    /// Next server address.
    pub siaddr: Ipv4Addr,
    /// Relay agent address.
    pub giaddr: Ipv4Addr,
    /// Client hardware address field (first `hlen` bytes are meaningful).
    pub chaddr: [u8; 16],
    /// Server host name field.
    pub sname: [u8; 64],
    /// Boot file name field.
    pub file: [u8; 128],
    /// Options, with overloaded `sname` / `file` contents merged in.
    pub options: DhcpOptions,
}

impl DhcpPacket {
    /// Parses a datagram.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        if bytes.len() < HEADER_LEN + MAGIC_COOKIE.len() {
            return Err(ParseError::TooShort(bytes.len()));
        }
        if bytes[HEADER_LEN..HEADER_LEN + 4] != MAGIC_COOKIE {
            return Err(ParseError::BadMagicCookie);
        }
        let hlen = bytes[2];
        if usize::from(hlen) > 16 {
            return Err(ParseError::BadHardwareLength(hlen));
        }
        let u32_at = |at: usize| {
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let ip_at = |at: usize| Ipv4Addr::from(u32_at(at));
        let mut chaddr = [0u8; 16];
        chaddr.copy_from_slice(&bytes[28..44]);
        let mut sname = [0u8; 64];
        sname.copy_from_slice(&bytes[44..108]);
        let mut file = [0u8; 128];
        file.copy_from_slice(&bytes[108..236]);

        let mut options = DhcpOptions::new();
        parse_options(&bytes[HEADER_LEN + 4..], &mut options)?;
        // Option overload (RFC 2131 §4.1): 'file' is read before 'sname'.
        if let Some(&[overload]) = options.get(code::OVERLOAD) {
            if overload & 1 != 0 {
                parse_options(&file, &mut options)?;
            }
            if overload & 2 != 0 {
                parse_options(&sname, &mut options)?;
            }
        }

        Ok(Self {
            op: bytes[0],
            htype: bytes[1],
            hlen,
            hops: bytes[3],
            xid: u32_at(4),
            secs: u16::from_be_bytes([bytes[8], bytes[9]]),
            flags: u16::from_be_bytes([bytes[10], bytes[11]]),
            ciaddr: ip_at(12),
            yiaddr: ip_at(16),
            siaddr: ip_at(20),
            giaddr: ip_at(24),
            chaddr,
            sname,
            file,
            options,
        })
    }

    /// Serializes the message. Options longer than 255 bytes are split into consecutive
    /// instances (RFC 3396); the result is padded to 300 bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MIN_REPLY_LEN);
        out.extend_from_slice(&[self.op, self.htype, self.hlen, self.hops]);
        out.extend_from_slice(&self.xid.to_be_bytes());
        out.extend_from_slice(&self.secs.to_be_bytes());
        out.extend_from_slice(&self.flags.to_be_bytes());
        for ip in [self.ciaddr, self.yiaddr, self.siaddr, self.giaddr] {
            out.extend_from_slice(&ip.octets());
        }
        out.extend_from_slice(&self.chaddr);
        out.extend_from_slice(&self.sname);
        out.extend_from_slice(&self.file);
        out.extend_from_slice(&MAGIC_COOKIE);
        for option in self.options.iter() {
            if option.code == code::PAD || option.code == code::END {
                continue;
            }
            if option.data.is_empty() {
                out.extend_from_slice(&[option.code, 0]);
            }
            for chunk in option.data.chunks(255) {
                out.push(option.code);
                // chunks(255) guarantees the length fits in a byte.
                out.push(u8::try_from(chunk.len()).unwrap_or(u8::MAX));
                out.extend_from_slice(chunk);
            }
        }
        out.push(code::END);
        if out.len() < MIN_REPLY_LEN {
            out.resize(MIN_REPLY_LEN, 0);
        }
        out
    }

    /// The client's MAC address, if this is an Ethernet-type (`htype` 1, `hlen` 6) message.
    pub fn client_mac(&self) -> Option<MacAddr> {
        if self.htype != HTYPE_ETHERNET || self.hlen != 6 {
            return None;
        }
        let mut mac = [0u8; 6];
        mac.copy_from_slice(&self.chaddr[..6]);
        Some(mac)
    }

    /// Whether the client asked for broadcast replies.
    pub fn broadcast_flag(&self) -> bool {
        self.flags & FLAG_BROADCAST != 0
    }
}

fn parse_options(mut field: &[u8], options: &mut DhcpOptions) -> Result<(), ParseError> {
    while let Some((&code, rest)) = field.split_first() {
        match code {
            code::PAD => field = rest,
            code::END => break,
            _ => {
                let (&len, rest) = rest
                    .split_first()
                    .ok_or(ParseError::TruncatedOption(code))?;
                let len = usize::from(len);
                if rest.len() < len {
                    return Err(ParseError::TruncatedOption(code));
                }
                options.push(code, &rest[..len]);
                field = &rest[len..];
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Hand-assembled BOOTP header, independent of the encoder under test.
    pub(crate) fn header(op: u8, xid: u32, flags: u16, ciaddr: [u8; 4], mac: [u8; 6]) -> Vec<u8> {
        let mut b = vec![op, 1, 6, 0];
        b.extend_from_slice(&xid.to_be_bytes());
        b.extend_from_slice(&[0, 0]);
        b.extend_from_slice(&flags.to_be_bytes());
        b.extend_from_slice(&ciaddr);
        b.extend_from_slice(&[0; 12]);
        b.extend_from_slice(&mac);
        b.extend_from_slice(&[0; 10 + 64 + 128]);
        b.extend_from_slice(&[99, 130, 83, 99]);
        b
    }

    const MAC: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

    #[test]
    fn parses_discover() {
        let mut bytes = header(1, 0xdead_beef, 0x8000, [0; 4], MAC);
        bytes.extend_from_slice(&[
            53, 1, 1, // DISCOVER
            61, 7, 1, 0x02, 0x11, 0x22, 0x33, 0x44, 0x55, // client id
            55, 4, 1, 3, 6, 15, // parameter request list
            57, 2, 0x05, 0xdc, // max size 1500
            12, 6, b'i', b'P', b'h', b'o', b'n', b'e', // host name
            0, 0, // padding
            255,
        ]);
        let p = DhcpPacket::parse(&bytes).unwrap();
        assert_eq!(p.op, BOOTREQUEST);
        assert_eq!(p.xid, 0xdead_beef);
        assert!(p.broadcast_flag());
        assert_eq!(p.client_mac(), Some(MAC));
        assert_eq!(p.options.message_type(), Some(MessageType::Discover));
        assert_eq!(
            p.options.client_id(),
            Some(&[1, 0x02, 0x11, 0x22, 0x33, 0x44, 0x55][..])
        );
        assert_eq!(p.options.parameter_request_list(), &[1, 3, 6, 15]);
        assert_eq!(p.options.max_message_size(), Some(1500));
        assert_eq!(p.options.host_name().as_deref(), Some("iPhone"));
        assert_eq!(p.options.requested_ip(), None);
    }

    #[test]
    fn rejects_malformed() {
        assert_eq!(DhcpPacket::parse(&[0; 10]), Err(ParseError::TooShort(10)));
        let mut bytes = header(1, 1, 0, [0; 4], MAC);
        bytes[236] = 0;
        assert_eq!(DhcpPacket::parse(&bytes), Err(ParseError::BadMagicCookie));
        let mut bytes = header(1, 1, 0, [0; 4], MAC);
        bytes.extend_from_slice(&[53, 4, 1]);
        assert_eq!(
            DhcpPacket::parse(&bytes),
            Err(ParseError::TruncatedOption(53))
        );
        let mut bytes = header(1, 1, 0, [0; 4], MAC);
        bytes.push(53);
        assert_eq!(
            DhcpPacket::parse(&bytes),
            Err(ParseError::TruncatedOption(53))
        );
        let mut bytes = header(1, 1, 0, [0; 4], MAC);
        bytes[2] = 17;
        assert_eq!(
            DhcpPacket::parse(&bytes),
            Err(ParseError::BadHardwareLength(17))
        );
    }

    #[test]
    fn missing_end_option_is_tolerated() {
        let mut bytes = header(1, 1, 0, [0; 4], MAC);
        bytes.extend_from_slice(&[53, 1, 3, 50, 4, 192, 168, 43, 10]);
        let p = DhcpPacket::parse(&bytes).unwrap();
        assert_eq!(p.options.message_type(), Some(MessageType::Request));
        assert_eq!(
            p.options.requested_ip(),
            Some(Ipv4Addr::new(192, 168, 43, 10))
        );
    }

    #[test]
    fn concatenates_split_options() {
        let mut bytes = header(1, 1, 0, [0; 4], MAC);
        bytes.extend_from_slice(&[53, 1, 1, 12, 2, b'a', b'b', 12, 1, b'c', 255]);
        let p = DhcpPacket::parse(&bytes).unwrap();
        assert_eq!(p.options.host_name().as_deref(), Some("abc"));
    }

    #[test]
    fn reads_overloaded_file_and_sname() {
        let mut bytes = header(1, 1, 0, [0; 4], MAC);
        // file field: offset 108; sname field: offset 44.
        bytes[108..115].copy_from_slice(&[50, 4, 10, 0, 0, 9, 255]);
        bytes[44..48].copy_from_slice(&[12, 1, b'x', 255]);
        bytes.extend_from_slice(&[53, 1, 3, 52, 1, 3, 255]);
        let p = DhcpPacket::parse(&bytes).unwrap();
        assert_eq!(p.options.requested_ip(), Some(Ipv4Addr::new(10, 0, 0, 9)));
        assert_eq!(p.options.host_name().as_deref(), Some("x"));
    }

    #[test]
    fn encodes_exact_bytes_and_pads() {
        let mut options = DhcpOptions::new();
        options.push(code::MESSAGE_TYPE, [2]);
        options.push(code::SERVER_ID, [192, 168, 43, 1]);
        let mut chaddr = [0u8; 16];
        chaddr[..6].copy_from_slice(&MAC);
        let p = DhcpPacket {
            op: BOOTREPLY,
            htype: 1,
            hlen: 6,
            hops: 0,
            xid: 0x0102_0304,
            secs: 0,
            flags: 0,
            ciaddr: Ipv4Addr::UNSPECIFIED,
            yiaddr: Ipv4Addr::new(192, 168, 43, 10),
            siaddr: Ipv4Addr::UNSPECIFIED,
            giaddr: Ipv4Addr::UNSPECIFIED,
            chaddr,
            sname: [0; 64],
            file: [0; 128],
            options,
        };
        let mut expected = header(2, 0x0102_0304, 0, [0; 4], MAC);
        expected[16..20].copy_from_slice(&[192, 168, 43, 10]);
        expected.extend_from_slice(&[53, 1, 2, 54, 4, 192, 168, 43, 1, 255]);
        expected.resize(300, 0);
        assert_eq!(p.to_bytes(), expected);
        assert_eq!(DhcpPacket::parse(&expected).unwrap(), p);
    }

    #[test]
    fn splits_long_options() {
        let mut options = DhcpOptions::new();
        options.push(code::DOMAIN_NAME, vec![b'a'; 300]);
        let p = DhcpPacket {
            op: BOOTREPLY,
            htype: 1,
            hlen: 6,
            hops: 0,
            xid: 0,
            secs: 0,
            flags: 0,
            ciaddr: Ipv4Addr::UNSPECIFIED,
            yiaddr: Ipv4Addr::UNSPECIFIED,
            siaddr: Ipv4Addr::UNSPECIFIED,
            giaddr: Ipv4Addr::UNSPECIFIED,
            chaddr: [0; 16],
            sname: [0; 64],
            file: [0; 128],
            options,
        };
        let bytes = p.to_bytes();
        assert_eq!(&bytes[240..242], &[15, 255]);
        assert_eq!(&bytes[497..499], &[15, 45]);
        assert_eq!(bytes[544], 255);
        assert_eq!(
            DhcpPacket::parse(&bytes)
                .unwrap()
                .options
                .get(15)
                .unwrap()
                .len(),
            300
        );
    }
}
