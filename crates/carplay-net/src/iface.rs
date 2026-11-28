//! Network interface lookups: index, MAC address, link state, and IPv4 / IPv6 addresses.
//!
//! Names are validated before they are used in `/sys` paths, so a name like `../x` is
//! rejected rather than resolved.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::{Error, MacAddr, Result};

#[cfg(target_os = "linux")]
pub use self::linux::*;

/// Linux `IFNAMSIZ` minus the terminating NUL.
const MAX_NAME_LEN: usize = 15;

/// An IPv4 address with its prefix length, as assigned to an interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ipv4Cidr {
    /// The address.
    pub address: Ipv4Addr,
    /// Prefix length (0 to 32).
    pub prefix_len: u8,
}

impl Ipv4Cidr {
    /// The netmask as a `u32`.
    pub fn mask(self) -> u32 {
        match self.prefix_len {
            0 => 0,
            p if p >= 32 => u32::MAX,
            p => u32::MAX << (32 - u32::from(p)),
        }
    }

    /// The network address.
    pub fn network(self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.address) & self.mask())
    }

    /// Whether `ip` is inside this subnet.
    pub fn contains(self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & self.mask() == u32::from(self.network())
    }

    /// Whether the two subnets share any address.
    pub fn overlaps(self, other: Ipv4Cidr) -> bool {
        let mask = self.mask() & other.mask();
        u32::from(self.address) & mask == u32::from(other.address) & mask
    }
}

impl std::fmt::Display for Ipv4Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.address, self.prefix_len)
    }
}

/// Checks that `name` is a plausible Linux interface name (1 to 15 bytes, no `/`,
/// whitespace, or control characters, not `.` or `..`).
pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c == '/' || c == ':' || c.is_whitespace() || c.is_control());
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidConfig(format!(
            "`{name}` is not a valid network interface name"
        )))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::net::Ipv6Addr;
    use std::path::{Path, PathBuf};

    use nix::ifaddrs::getifaddrs;

    use super::{Ipv4Cidr, validate_name};
    use crate::error::IoContext;
    use crate::netlink::Netlink;
    use crate::{Error, MacAddr, Result};

    const IFF_UP: u32 = 0x1;
    /// `/sys/class/net/<name>/type` of an Ethernet-framed interface.
    const ARPHRD_ETHER: &str = "1";
    /// `IFA_F_TENTATIVE` and `IFA_F_DADFAILED`: the address cannot be used yet (or ever).
    const IFA_F_NOT_READY: u32 = 0x40 | 0x08;
    /// Link scope in `/proc/net/if_inet6`.
    const SCOPE_LINK: u32 = 0x20;

    fn sys_path(name: &str) -> Result<PathBuf> {
        validate_name(name)?;
        Ok(Path::new("/sys/class/net").join(name))
    }

    pub(crate) fn not_found(name: &str) -> Error {
        let wireless = wireless_interfaces();
        let hint = if wireless.is_empty() {
            "; no Wi-Fi interfaces are present".to_owned()
        } else {
            format!("; Wi-Fi interfaces present: {}", wireless.join(", "))
        };
        Error::InterfaceNotFound {
            name: name.to_owned(),
            hint,
        }
    }

    /// Whether the interface exists.
    pub fn exists(name: &str) -> bool {
        sys_path(name).is_ok_and(|p| p.exists())
    }

    /// The interface index.
    pub fn index(name: &str) -> Result<u32> {
        validate_name(name)?;
        match nix::net::if_::if_nametoindex(name) {
            Ok(index) => Ok(index),
            Err(nix::errno::Errno::ENODEV) => Err(not_found(name)),
            Err(e) => Err(Error::io(format!("looking up index of `{name}`"), e.into())),
        }
    }

    /// The interface's hardware (MAC) address.
    pub fn mac_address(name: &str) -> Result<MacAddr> {
        let path = sys_path(name)?.join("address");
        if !exists(name) {
            return Err(not_found(name));
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        crate::mac::parse(&text).ok_or_else(|| {
            Error::InvalidConfig(format!(
                "`{name}` has no 48-bit MAC address (got `{}`)",
                text.trim()
            ))
        })
    }

    /// Whether the interface is administratively up (`IFF_UP`).
    pub fn is_up(name: &str) -> Result<bool> {
        let path = sys_path(name)?.join("flags");
        if !exists(name) {
            return Err(not_found(name));
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let flags =
            u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).map_err(|_| {
                Error::io(
                    format!("parsing {}", path.display()),
                    std::io::Error::new(std::io::ErrorKind::InvalidData, text.trim().to_owned()),
                )
            })?;
        Ok(flags & IFF_UP != 0)
    }

    /// Whether the interface is an nl80211 Wi-Fi interface.
    pub fn is_wireless(name: &str) -> bool {
        sys_path(name).is_ok_and(|p| p.join("phy80211").exists())
    }

    /// Whether the interface carries Ethernet frames (`ARPHRD_ETHER`): wired Ethernet,
    /// Wi-Fi and bridges do; loopback, VPN tunnels and point-to-point links do not.
    pub fn is_ethernet(name: &str) -> bool {
        sys_path(name)
            .ok()
            .and_then(|p| fs::read_to_string(p.join("type")).ok())
            .is_some_and(|t| t.trim() == ARPHRD_ETHER)
    }

    /// The interface that carries the host's default route: the IPv4 default with the
    /// lowest metric (see [`super::parse_default_route`]), else the IPv6 one, both of the
    /// main routing table. `None` when the host has no default route.
    pub fn default_route_interface() -> Result<Option<String>> {
        let ipv4 =
            fs::read_to_string("/proc/net/route").with_context(|| "reading /proc/net/route")?;
        match super::parse_default_route(&ipv4) {
            Some(name) => Ok(Some(name)),
            None => ipv6_default_route_interface(),
        }
    }

    /// The interface of the main routing table's IPv6 default (`::/0`, unicast, a next hop
    /// in use, not on `lo`) with the lowest metric; among equal metrics the first the kernel
    /// lists. From rtnetlink, since `/proc/net/ipv6_route` lists every table, where another
    /// table's default (a full-tunnel VPN's, used through a policy rule) would count. None
    /// with IPv6 disabled.
    pub(super) fn ipv6_default_route_interface() -> Result<Option<String>> {
        let routes = Netlink::open()
            .and_then(|mut netlink| netlink.ipv6_default_routes())
            .map_err(|e| Error::io("listing the IPv6 routes", e))?;
        Ok(routes
            .iter()
            .filter_map(|route| {
                // An interface gone since the dump has no name.
                let name = nix::net::if_::if_indextoname(route.interface).ok()?;
                let name = name.into_string().ok()?;
                (name != "lo").then_some((route.metric, name))
            })
            .min_by_key(|(metric, _)| *metric)
            .map(|(_, name)| name))
    }

    /// Names of all Wi-Fi interfaces, sorted.
    pub fn wireless_interfaces() -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir("/sys/class/net")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().join("phy80211").exists())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    /// The wiphy name (for example `phy0`) behind a Wi-Fi interface.
    pub(crate) fn phy_name(name: &str) -> Result<String> {
        let path = sys_path(name)?.join("phy80211/name");
        fs::read_to_string(&path)
            .map(|s| s.trim().to_owned())
            .with_context(|| format!("reading {}", path.display()))
    }

    /// IPv4 addresses assigned to the interface.
    pub fn ipv4_addresses(name: &str) -> Result<Vec<Ipv4Cidr>> {
        validate_name(name)?;
        Ok(all_ipv4_addresses()?
            .into_iter()
            .filter(|(iface, _)| iface == name)
            .map(|(_, cidr)| cidr)
            .collect())
    }

    /// Every IPv4 address on the host, with its interface name.
    pub fn all_ipv4_addresses() -> Result<Vec<(String, Ipv4Cidr)>> {
        let addrs = getifaddrs().map_err(|e| Error::io("listing interface addresses", e.into()))?;
        Ok(addrs
            .filter_map(|ifa| {
                let address = ifa.address.as_ref()?.as_sockaddr_in()?.ip();
                let prefix_len = ifa
                    .netmask
                    .as_ref()
                    .and_then(|m| m.as_sockaddr_in())
                    .map_or(32, |m| u32::from(m.ip()).count_ones());
                Some((
                    ifa.interface_name,
                    Ipv4Cidr {
                        address,
                        prefix_len: u8::try_from(prefix_len).unwrap_or(32),
                    },
                ))
            })
            .collect())
    }

    /// IPv6 addresses assigned to the interface (any scope, including tentative ones).
    pub fn ipv6_addresses(name: &str) -> Result<Vec<Ipv6Addr>> {
        validate_name(name)?;
        let addrs = getifaddrs().map_err(|e| Error::io("listing interface addresses", e.into()))?;
        Ok(addrs
            .filter(|ifa| ifa.interface_name == name)
            .filter_map(|ifa| Some(ifa.address.as_ref()?.as_sockaddr_in6()?.ip()))
            .collect())
    }

    /// IPv6 link-local (`fe80::/10`) addresses assigned to the interface.
    pub fn ipv6_link_local_addresses(name: &str) -> Result<Vec<Ipv6Addr>> {
        Ok(ipv6_addresses(name)?
            .into_iter()
            .filter(Ipv6Addr::is_unicast_link_local)
            .collect())
    }

    /// Whether the interface has a link-local IPv6 address that finished duplicate address
    /// detection (so sockets can bind to it).
    pub(crate) fn has_usable_link_local(name: &str) -> bool {
        let Ok(table) = fs::read_to_string("/proc/net/if_inet6") else {
            return false;
        };
        table.lines().any(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let hex = |i: usize| fields.get(i).and_then(|f| u32::from_str_radix(f, 16).ok());
            fields.get(5) == Some(&name)
                && hex(3) == Some(SCOPE_LINK)
                && hex(4).is_some_and(|flags| flags & IFA_F_NOT_READY == 0)
        })
    }
}

/// The modified EUI-64 link-local address (RFC 4291 appendix A) for a MAC address, the
/// same one the kernel generates with `addr_gen_mode` 0.
pub fn eui64_link_local(mac: &MacAddr) -> Ipv6Addr {
    Ipv6Addr::from([
        0xfe,
        0x80,
        0,
        0,
        0,
        0,
        0,
        0,
        mac[0] ^ 0x02,
        mac[1],
        mac[2],
        0xff,
        0xfe,
        mac[3],
        mac[4],
        mac[5],
    ])
}

/// `RTF_UP`: the route is usable.
const RTF_UP: u32 = 0x0001;
/// `RTF_REJECT`: an unreachable or prohibit route.
const RTF_REJECT: u32 = 0x0200;

/// The interface of the IPv4 default route, from the text of `/proc/net/route`, which lists
/// the main routing table: the default (destination and mask 0.0.0.0, up, not a reject
/// route) with the lowest metric. Among equal metrics the first line wins. Split routes such
/// as a VPN's `0.0.0.0/1` are not defaults.
pub fn parse_default_route(ipv4_routes: &str) -> Option<String> {
    let hex = |field: &str| u32::from_str_radix(field, 16).ok();
    let usable = |flags: u32| flags & RTF_UP != 0 && flags & RTF_REJECT == 0;
    // Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT (hex except
    // Metric, which is decimal); the first line is the header.
    ipv4_routes
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let default = f.get(1)? == &"00000000" && f.get(7)? == &"00000000";
            let flags = hex(f.get(3)?)?;
            let metric: u32 = f.get(6)?.parse().ok()?;
            let name = *f.first()?;
            (default && usable(flags)).then(|| (metric, name.to_owned()))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names() {
        assert!(validate_name("wlan0").is_ok());
        assert!(validate_name("wlp1s0f0u1").is_ok());
        for bad in ["", ".", "..", "a/b", "a b", "abcdefghijklmnop", "wlan0:1"] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cidr_math() {
        let a = Ipv4Cidr {
            address: Ipv4Addr::new(192, 168, 43, 1),
            prefix_len: 24,
        };
        assert_eq!(a.network(), Ipv4Addr::new(192, 168, 43, 0));
        assert!(a.contains(Ipv4Addr::new(192, 168, 43, 200)));
        assert!(!a.contains(Ipv4Addr::new(192, 168, 44, 1)));
        let b = Ipv4Cidr {
            address: Ipv4Addr::new(192, 168, 0, 10),
            prefix_len: 16,
        };
        assert!(a.overlaps(b) && b.overlaps(a));
        let c = Ipv4Cidr {
            address: Ipv4Addr::new(192, 168, 1, 219),
            prefix_len: 24,
        };
        assert!(!a.overlaps(c));
        assert_eq!(a.to_string(), "192.168.43.1/24");
    }

    /// `/proc/net/route` with a VPN that splits the default into two /1 routes, a second
    /// default with a worse metric, and the LAN routes.
    const IPV4_ROUTES: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT       \n\
tun0\t00000000\t0100080A\t0003\t0\t0\t0\t00000080\t0\t0\t0                    \n\
tun0\t00000080\t0100080A\t0003\t0\t0\t0\t00000080\t0\t0\t0                    \n\
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0                 \n\
enp2s0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0                \n\
enp2s0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0                \n\
wlan0\t00517A0A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0                   \n";

    #[test]
    fn default_route_has_the_lowest_metric() {
        assert_eq!(parse_default_route(IPV4_ROUTES).as_deref(), Some("enp2s0"));
        // Equal metrics: the first line wins.
        let tied = IPV4_ROUTES.replace("\t600\t", "\t100\t");
        assert_eq!(parse_default_route(&tied).as_deref(), Some("wlan0"));
        // A default that is down or a reject route does not count.
        let down = IPV4_ROUTES
            .replace(
                "enp2s0\t00000000\t0101A8C0\t0003",
                "enp2s0\t00000000\t0101A8C0\t0002",
            )
            .replace(
                "wlan0\t00000000\t0101A8C0\t0003",
                "wlan0\t00000000\t0101A8C0\t0203",
            );
        assert_eq!(parse_default_route(&down), None);
        // Only the VPN's split routes and LAN routes: no IPv4 default.
        let no_default = IPV4_ROUTES
            .lines()
            .filter(|line| !line.contains("\t00000000\t0101A8C0"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(parse_default_route(&no_default), None);
        assert_eq!(parse_default_route(""), None);
        assert_eq!(parse_default_route("garbage\nmore garbage"), None);
    }

    #[test]
    fn eui64() {
        let mac = [0x9c, 0x12, 0x21, 0xd7, 0x25, 0x80];
        assert_eq!(
            eui64_link_local(&mac),
            "fe80::9e12:21ff:fed7:2580".parse::<Ipv6Addr>().unwrap()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn loopback_lookups() {
        assert!(exists("lo"));
        assert!(index("lo").unwrap() > 0);
        assert!(is_up("lo").unwrap());
        assert!(!is_wireless("lo"));
        assert!(!is_ethernet("lo"));
        assert!(!is_ethernet("nonexistent0"));
        assert!(!is_ethernet("../x"));
        // Whatever the host has; reading it must not fail.
        default_route_interface().unwrap();
        ipv6_default_route_interface().unwrap();
        assert!(
            ipv4_addresses("lo")
                .unwrap()
                .iter()
                .any(|c| c.address == Ipv4Addr::LOCALHOST && c.prefix_len == 8)
        );
        assert!(matches!(
            index("nonexistent0"),
            Err(Error::InterfaceNotFound { .. })
        ));
    }

    /// The main table's IPv6 default, beside another table's with a lower metric (as a
    /// full-tunnel VPN adds, used through a policy rule), an unreachable default and one with
    /// two next hops. Changes interfaces and routes: as root in a throwaway container with
    /// iproute2, `cargo test -p carplay-net -- --ignored real_ipv6_default`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "changes interfaces and routes; needs root"]
    fn real_ipv6_default_route_is_the_main_tables() {
        let sh = |script: &str| {
            let status = std::process::Command::new("sh")
                .args(["-c", script])
                .status()
                .unwrap();
            assert!(status.success(), "{script}");
        };
        sh(
            "sysctl -qw net.ipv6.conf.all.disable_ipv6=0 net.ipv6.conf.default.disable_ipv6=0
            for i in a b c d; do
              ip link del cpv6$i 2>/dev/null
              ip link add cpv6$i type dummy && ip link set cpv6$i up &&
              ip -6 addr add 2001:db8:$i::2/64 dev cpv6$i nodad || exit 1
            done",
        );
        sh("ip -6 route add default via 2001:db8:a::1 dev cpv6a table 100 metric 1");
        sh("ip -6 route add unreachable default metric 5");
        sh("ip -6 route add default metric 700 \
            nexthop via 2001:db8:c::1 dev cpv6c nexthop via 2001:db8:d::1 dev cpv6d");
        // The other table's and the unreachable one have lower metrics; the main table's
        // with two next hops counts, by its first.
        assert_eq!(
            ipv6_default_route_interface().unwrap().as_deref(),
            Some("cpv6c")
        );
        sh("ip -6 route add default via 2001:db8:b::1 dev cpv6b metric 600");
        assert_eq!(
            ipv6_default_route_interface().unwrap().as_deref(),
            Some("cpv6b")
        );
        sh("ip -6 route del unreachable default metric 5
            for i in a b c d; do ip link del cpv6$i; done");
    }
}
