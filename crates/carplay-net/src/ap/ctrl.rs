//! hostapd control interface client: commands and unsolicited events over a UNIX datagram
//! socket (`ctrl_interface`).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::net::UnixDatagram;

use super::ApEvent;

/// A client socket connected to hostapd's control socket.
#[derive(Debug)]
pub(crate) struct CtrlSocket {
    socket: UnixDatagram,
    local: PathBuf,
}

impl CtrlSocket {
    /// Binds a client socket at `local` and connects it to `server`.
    pub(crate) fn connect(server: &Path, local: PathBuf) -> io::Result<Self> {
        let _ = std::fs::remove_file(&local);
        let socket = UnixDatagram::bind(&local)?;
        let this = Self { socket, local };
        this.socket.connect(server)?;
        Ok(this)
    }

    /// Sends a command and returns the reply, skipping any unsolicited event messages. The
    /// timeout covers the send too: when the program stops reading its socket, requests that
    /// got no answer fill its receive queue, and a send then waits until it reads again.
    pub(crate) async fn request(&self, command: &str, timeout: Duration) -> io::Result<String> {
        let mut buf = vec![0u8; 4096];
        tokio::time::timeout(timeout, async {
            self.socket.send(command.as_bytes()).await?;
            loop {
                let n = self.socket.recv(&mut buf).await?;
                let text = String::from_utf8_lossy(&buf[..n]);
                if !text.starts_with('<') {
                    return Ok(text.into_owned());
                }
            }
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("no reply to {command}")))?
    }

    /// Registers this socket for event messages.
    pub(crate) async fn attach(&self) -> io::Result<()> {
        let reply = self.request("ATTACH", Duration::from_secs(2)).await?;
        if reply.trim() == "OK" {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "ATTACH answered `{}`",
                reply.trim()
            )))
        }
    }

    /// Receives the next message (an event, once attached).
    pub(crate) async fn recv(&self) -> io::Result<String> {
        let mut buf = vec![0u8; 4096];
        let n = self.socket.recv(&mut buf).await?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }
}

impl Drop for CtrlSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.local);
    }
}

/// Parses an event message such as `<3>AP-STA-CONNECTED 02:11:22:33:44:55`.
pub(crate) fn parse_event(message: &str) -> Option<ApEvent> {
    let body = message
        .strip_prefix('<')
        .and_then(|m| m.split_once('>'))
        .map_or(message, |(_, body)| body);
    let mut words = body.split_whitespace();
    match words.next()? {
        "AP-STA-CONNECTED" => crate::mac::parse(words.next()?).map(ApEvent::StationConnected),
        "AP-STA-DISCONNECTED" => crate::mac::parse(words.next()?).map(ApEvent::StationDisconnected),
        "AP-DISABLED" => Some(ApEvent::Disabled),
        _ => None,
    }
}

/// Whether hostapd announced it is exiting.
pub(crate) fn is_terminating(message: &str) -> bool {
    message.contains("CTRL-EVENT-TERMINATING")
}

/// Parses `key=value` lines from a STATUS reply.
pub(crate) fn parse_status(reply: &str) -> HashMap<String, String> {
    reply
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

    #[test]
    fn parses_station_events() {
        assert_eq!(
            parse_event("<3>AP-STA-CONNECTED 02:11:22:33:44:55"),
            Some(ApEvent::StationConnected(MAC))
        );
        assert_eq!(
            parse_event("<3>AP-STA-DISCONNECTED 02:11:22:33:44:55 reason=3"),
            Some(ApEvent::StationDisconnected(MAC))
        );
        assert_eq!(
            parse_event("AP-STA-CONNECTED 02:11:22:33:44:55 keyid=x"),
            Some(ApEvent::StationConnected(MAC))
        );
        assert_eq!(parse_event("<3>AP-DISABLED "), Some(ApEvent::Disabled));
        assert_eq!(parse_event("<3>AP-STA-CONNECTED nonsense"), None);
        assert_eq!(
            parse_event("<3>CTRL-EVENT-EAP-STARTED 02:11:22:33:44:55"),
            None
        );
        assert!(is_terminating("<3>CTRL-EVENT-TERMINATING "));
    }

    #[test]
    fn parses_status() {
        let s = parse_status("state=ENABLED\nphy=phy0\nbssid[0]=9c:12:21:d7:25:80\nssid[0]=x=y\n");
        assert_eq!(s["state"], "ENABLED");
        assert_eq!(s["bssid[0]"], "9c:12:21:d7:25:80");
        assert_eq!(s["ssid[0]"], "x=y");
    }

    #[tokio::test]
    async fn talks_to_a_fake_hostapd() {
        let dir = std::env::temp_dir().join(format!("carplay-net-ctrl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let server_path = dir.join("wlan9");
        let server = UnixDatagram::bind(&server_path).unwrap();
        let client = CtrlSocket::connect(&server_path, dir.join("client.sock")).unwrap();

        let fake = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let (n, from) = server.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"ATTACH");
            let from = from.as_pathname().unwrap().to_owned();
            server.send_to(b"OK\n", &from).await.unwrap();
            server
                .send_to(b"<3>AP-STA-CONNECTED 02:11:22:33:44:55", &from)
                .await
                .unwrap();
        });
        client.attach().await.unwrap();
        let event = client.recv().await.unwrap();
        assert_eq!(parse_event(&event), Some(ApEvent::StationConnected(MAC)));
        fake.await.unwrap();
        drop(client);
        assert!(!dir.join("client.sock").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_program_that_stops_reading_its_socket_times_out() {
        let dir =
            std::env::temp_dir().join(format!("carplay-net-ctrl-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let server_path = dir.join("wlan8");
        // Bound but never read, like a program stuck in a driver call.
        let _server = UnixDatagram::bind(&server_path).unwrap();
        let client = CtrlSocket::connect(&server_path, dir.join("client.sock")).unwrap();
        // Earlier requests that got no answer fill its receive queue.
        let filler = std::os::unix::net::UnixDatagram::unbound().unwrap();
        filler.set_nonblocking(true).unwrap();
        let mut queued = 0;
        while filler.send_to(b"STATUS", &server_path).is_ok() {
            queued += 1;
            assert!(queued < 100_000, "the receive queue never filled");
        }
        assert!(queued > 0);
        let reply = tokio::time::timeout(
            Duration::from_secs(5),
            client.request("STATUS", Duration::from_millis(200)),
        )
        .await
        .expect("the request ends by its own timeout");
        assert_eq!(reply.unwrap_err().kind(), io::ErrorKind::TimedOut);
        drop(client);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
