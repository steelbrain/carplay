//! Socket helpers: dual-stack listeners and per-session sockets bound next to the control
//! connection's local address.

use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpListener, UdpSocket};

/// Normalizes IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) to plain IPv4.
pub fn canonical(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => addr,
        },
        SocketAddr::V4(_) => addr,
    }
}

/// Binds a TCP listener on `[::]:port` accepting IPv4 too, falling back to `0.0.0.0:port`
/// where IPv6 is unavailable. With `interface`, only connections arriving on that interface
/// are accepted (`SO_BINDTODEVICE`, Linux only, needs `CAP_NET_RAW`).
pub fn listen_dual_stack(port: u16, interface: Option<&str>) -> io::Result<TcpListener> {
    let socket = bind_dual_stack(port, interface)?;
    socket.listen(16)?;
    socket.set_nonblocking(true)?;
    TcpListener::from_std(socket.into())
}

/// Whether [`listen_dual_stack`] with the same arguments could bind `port` now: binds a
/// socket the same way, without listening, and closes it. A listener on the port bound to
/// another interface does not count; one on every interface does.
pub fn check_port(port: u16, interface: Option<&str>) -> io::Result<()> {
    bind_dual_stack(port, interface).map(drop)
}

fn bind_dual_stack(port: u16, interface: Option<&str>) -> io::Result<Socket> {
    let v6 = (|| -> io::Result<Socket> {
        let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_only_v6(false)?;
        socket.set_reuse_address(true)?;
        bind_device(&socket, interface)?;
        socket.bind(&SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port).into())?;
        Ok(socket)
    })();
    if let Ok(socket) = v6 {
        return Ok(socket);
    }
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_reuse_address(true)?;
    bind_device(&socket, interface)?;
    socket.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())?;
    Ok(socket)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn bind_device(socket: &Socket, interface: Option<&str>) -> io::Result<()> {
    match interface {
        Some(name) => socket.bind_device(Some(name.as_bytes())),
        None => Ok(()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn bind_device(_socket: &Socket, interface: Option<&str>) -> io::Result<()> {
    match interface {
        Some(_) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "binding to an interface needs Linux",
        )),
        None => Ok(()),
    }
}

/// The address to bind per-session sockets to: the control connection's local IP with an
/// ephemeral port, so media stays on the interface the phone used.
fn ephemeral_next_to(local: SocketAddr) -> SocketAddr {
    match canonical(local) {
        SocketAddr::V4(v4) => SocketAddr::new(IpAddr::V4(*v4.ip()), 0),
        SocketAddr::V6(v6) => {
            SocketAddr::V6(SocketAddrV6::new(*v6.ip(), 0, v6.flowinfo(), v6.scope_id()))
        }
    }
}

/// Binds a TCP listener on an ephemeral port next to `local`.
pub async fn tcp_listener_next_to(local: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(ephemeral_next_to(local)).await
}

/// Binds a UDP socket on an ephemeral port next to `local`.
pub async fn udp_socket_next_to(local: SocketAddr) -> io::Result<UdpSocket> {
    UdpSocket::bind(ephemeral_next_to(local)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_mapped_addresses() {
        let mapped: SocketAddr = "[::ffff:192.168.43.10]:7000".parse().unwrap();
        assert_eq!(canonical(mapped), "192.168.43.10:7000".parse().unwrap());
        let v6: SocketAddr = "[fe80::1]:7000".parse().unwrap();
        assert_eq!(canonical(v6), v6);
    }

    #[test]
    fn ephemeral_keeps_ip_and_scope() {
        let local = SocketAddr::V6(SocketAddrV6::new("fe80::2".parse().unwrap(), 7000, 0, 3));
        let SocketAddr::V6(bound) = ephemeral_next_to(local) else {
            panic!("v6 expected")
        };
        assert_eq!(bound.port(), 0);
        assert_eq!(bound.scope_id(), 3);
    }

    /// A listener bound to one interface leaves the port to the others, not to a socket on
    /// every interface. Needs Linux 5.7 or later (SO_BINDTODEVICE without privileges) and
    /// an interface besides loopback.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_port_held_on_another_interface_is_free_here() {
        let Some(other) = std::fs::read_dir("/sys/class/net")
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .find(|name| name != "lo")
        else {
            return;
        };
        let held = listen_dual_stack(0, Some("lo")).unwrap();
        let port = held.local_addr().unwrap().port();
        assert_eq!(
            check_port(port, Some("lo")).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        assert_eq!(
            check_port(port, None).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        check_port(port, Some(&other)).unwrap();
        drop(held);
        check_port(port, None).unwrap();
    }

    #[tokio::test]
    async fn dual_stack_listener_accepts_ipv4() {
        let listener = listen_dual_stack(0, None).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let (server, peer) = listener.accept().await.unwrap();
        assert_eq!(canonical(peer).ip(), client.local_addr().unwrap().ip());
        drop(server);
    }
}
