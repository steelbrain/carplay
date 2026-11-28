//! The "CarPlay Control" invite: the head unit asks a phone that advertises
//! `_carplay-ctrl._tcp` to open a session.
//!
//! ```text
//! GET /ctrl-int/1/connect HTTP/1.1
//! Host: <phone>:<port>
//! AirPlay-Receiver-Device-ID: <our deviceid MAC as a decimal integer>
//! User-Agent: AirPlay/<srcvers>
//! Connection: close
//! ```
//! The phone answers 200 whether or not it accepts; acceptance shows up as an inbound control
//! connection.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::BytesMut;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::info::MacAddress;
use crate::rtsp::{self, Request};

/// Bonjour service type phones advertise for invites.
pub const CONTROL_SERVICE_TYPE: &str = "_carplay-ctrl._tcp";
/// Per-attempt timeout.
const TIMEOUT: Duration = Duration::from_secs(3);

/// Errors sending an invite.
#[derive(Debug, thiserror::Error)]
pub enum InviteError {
    /// Connecting or exchanging the request failed.
    #[error("invite I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The phone did not answer in time.
    #[error("invite timed out")]
    Timeout,
    /// The reply was not an HTTP response.
    #[error("invalid invite response")]
    BadResponse,
}

/// Builds the invite request.
pub fn invite_request(target: SocketAddr, device_id: MacAddress, source_version: &str) -> Request {
    let mut request = Request::new("GET", "/ctrl-int/1/connect", "HTTP/1.1");
    request.headers.set("Host", target.to_string());
    request
        .headers
        .set("AirPlay-Receiver-Device-ID", device_id.as_u64().to_string());
    request
        .headers
        .set("User-Agent", format!("AirPlay/{source_version}"));
    request.headers.set("Connection", "close");
    request
}

/// Sends one invite and returns the HTTP status.
pub async fn send_invite(
    target: SocketAddr,
    device_id: MacAddress,
    source_version: &str,
) -> Result<u16, InviteError> {
    tokio::time::timeout(TIMEOUT, async {
        let mut stream = TcpStream::connect(target).await?;
        stream
            .write_all(&invite_request(target, device_id, source_version).encode())
            .await?;
        let mut decoder = rtsp::Decoder::new();
        let mut buffer = BytesMut::with_capacity(1024);
        loop {
            if stream.read_buf(&mut buffer).await? == 0 {
                return Err(InviteError::BadResponse);
            }
            decoder.extend(&buffer.split());
            match decoder.next_message() {
                Ok(Some(rtsp::Message::Response(response))) => return Ok(response.status),
                Ok(Some(rtsp::Message::Request(_))) | Err(_) => {
                    return Err(InviteError::BadResponse);
                }
                Ok(None) => {}
            }
        }
    })
    .await
    .map_err(|_| InviteError::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_decimal_device_id() {
        let request = invite_request(
            "192.168.43.10:49372".parse().unwrap(),
            "00:E0:4C:02:8A:67".parse().unwrap(),
            "320.20",
        );
        let wire = String::from_utf8(request.encode()).unwrap();
        assert!(wire.starts_with("GET /ctrl-int/1/connect HTTP/1.1\r\n"));
        assert!(wire.contains("AirPlay-Receiver-Device-ID: 963347909223\r\n"));
        assert!(wire.contains("User-Agent: AirPlay/320.20\r\n"));
    }

    #[tokio::test]
    async fn reads_status_from_phone() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let phone = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 1024];
            let n = stream.read(&mut buffer).await.unwrap();
            assert!(String::from_utf8_lossy(&buffer[..n]).contains("/ctrl-int/1/connect"));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let status = send_invite(addr, MacAddress([1, 2, 3, 4, 5, 6]), "320.20")
            .await
            .unwrap();
        assert_eq!(status, 200);
        phone.await.unwrap();
    }
}
