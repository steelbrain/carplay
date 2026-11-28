//! The RFCOMM byte stream handed to the iAP2 layer.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// One iAP2 RFCOMM connection opened by a phone.
#[derive(Debug)]
pub struct Iap2Connection {
    /// Phone's Bluetooth address, most significant byte first (as printed:
    /// `AA:BB:CC:DD:EE:FF` is `[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]`).
    pub peer: [u8; 6],
    /// The RFCOMM byte stream. iAP2 link packets flow over it unframed by RFCOMM.
    pub stream: Iap2Stream,
}

/// Async RFCOMM byte stream (`tokio::io::AsyncRead` + `AsyncWrite`).
///
/// Dropping it closes the RFCOMM channel. Use `tokio::io::split` to read and write from
/// different tasks.
///
/// RFCOMM has no half-close: `AsyncWriteExt::shutdown` closes the channel in both
/// directions, as dropping does.
#[derive(Debug)]
pub struct Iap2Stream {
    inner: bluer::rfcomm::Stream,
}

impl Iap2Stream {
    pub(crate) fn new(inner: bluer::rfcomm::Stream) -> Self {
        Self { inner }
    }
}

impl Drop for Iap2Stream {
    fn drop(&mut self) {
        // bluetoothd keeps its own reference to the socket it handed over (to notice the
        // hang-up), so closing our descriptor alone would leave the channel open. A socket
        // shutdown closes the RFCOMM DLC for every holder. bluer's `poll_shutdown` is a
        // plain `shutdown(2)` call that never returns `Pending`, so a no-op waker is fine.
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let _ = Pin::new(&mut self.inner).poll_shutdown(&mut cx);
    }
}

impl AsyncRead for Iap2Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Iap2Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
