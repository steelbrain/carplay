//! Encrypted RTP audio, sans-IO.
//!
//! ```text
//! RTP header (12) | ChaCha20-Poly1305 ciphertext | tag (16) | nonce (8, little-endian counter)
//! AAD   = header bytes 4..12 (timestamp | SSRC)
//! nonce = 00 00 00 00 | the trailing 8 bytes
//! ```
//! Downlink audio uses the DataStream output key; the microphone uplink uses the input key.

use zeroize::Zeroizing;

use carplay_hap::crypto::{self, TAG_LEN};

/// RTP fixed header length.
pub const HEADER_LEN: usize = 12;
/// Length of the trailing nonce.
pub const NONCE_LEN: usize = 8;

/// A decrypted RTP packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpPacket {
    /// Payload type (CarPlay uses the stream type, e.g. 100).
    pub payload_type: u8,
    /// Marker bit.
    pub marker: bool,
    /// Sequence number.
    pub sequence: u16,
    /// Timestamp in samples.
    pub timestamp: u32,
    /// Synchronization source.
    pub ssrc: u32,
    /// Decrypted payload.
    pub payload: Vec<u8>,
}

/// Errors parsing or decrypting a packet. Callers drop the packet and carry on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RtpError {
    /// The datagram is too short or not RTP version 2.
    #[error("malformed RTP packet")]
    Malformed,
    /// Authentication failed.
    #[error("RTP packet failed authentication")]
    Decrypt,
}

/// Decrypts downlink packets.
pub struct RtpDecryptor {
    key: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for RtpDecryptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtpDecryptor").finish_non_exhaustive()
    }
}

impl RtpDecryptor {
    /// A decryptor with the stream key.
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            key: Zeroizing::new(key),
        }
    }

    /// Parses and decrypts one datagram.
    pub fn decrypt(&self, datagram: &[u8]) -> Result<RtpPacket, RtpError> {
        if datagram.len() < HEADER_LEN + TAG_LEN + NONCE_LEN || datagram[0] >> 6 != 2 {
            return Err(RtpError::Malformed);
        }
        let (header, rest) = datagram.split_at(HEADER_LEN);
        let (sealed, nonce8) = rest.split_at(rest.len() - NONCE_LEN);
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(nonce8);
        let payload = crypto::open(&self.key, &nonce, &header[4..12], sealed)
            .map_err(|_| RtpError::Decrypt)?;
        Ok(RtpPacket {
            payload_type: header[1] & 0x7F,
            marker: header[1] & 0x80 != 0,
            sequence: u16::from_be_bytes([header[2], header[3]]),
            timestamp: u32::from_be_bytes([header[4], header[5], header[6], header[7]]),
            ssrc: u32::from_be_bytes([header[8], header[9], header[10], header[11]]),
            payload,
        })
    }
}

/// Seals uplink (microphone) packets.
pub struct RtpEncryptor {
    key: Zeroizing<[u8; 32]>,
    payload_type: u8,
    ssrc: u32,
    sequence: u16,
    counter: u64,
}

impl std::fmt::Debug for RtpEncryptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtpEncryptor")
            .field("payload_type", &self.payload_type)
            .field("sequence", &self.sequence)
            .finish_non_exhaustive()
    }
}

impl RtpEncryptor {
    /// An encryptor with the stream key, payload type, SSRC and first sequence number.
    pub fn new(key: [u8; 32], payload_type: u8, ssrc: u32, first_sequence: u16) -> Self {
        Self {
            key: Zeroizing::new(key),
            payload_type: payload_type & 0x7F,
            ssrc,
            sequence: first_sequence,
            counter: 0,
        }
    }

    /// Starts the nonce counter at `counter` instead of zero. The nonce travels in each
    /// packet, and the other end reads it from there.
    #[must_use]
    pub fn with_counter(mut self, counter: u64) -> Self {
        self.counter = counter;
        self
    }

    /// The nonce counter the next packet takes.
    pub fn counter(&self) -> u64 {
        self.counter
    }

    /// Builds one packet carrying `payload` at sample time `timestamp`.
    pub fn seal(&mut self, timestamp: u32, payload: &[u8]) -> Vec<u8> {
        let mut header = [0u8; HEADER_LEN];
        header[0] = 0x80;
        header[1] = self.payload_type;
        header[2..4].copy_from_slice(&self.sequence.to_be_bytes());
        header[4..8].copy_from_slice(&timestamp.to_be_bytes());
        header[8..12].copy_from_slice(&self.ssrc.to_be_bytes());
        let nonce8 = self.counter.to_le_bytes();
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&nonce8);
        self.sequence = self.sequence.wrapping_add(1);
        self.counter += 1;
        let mut packet = Vec::with_capacity(HEADER_LEN + payload.len() + TAG_LEN + NONCE_LEN);
        packet.extend_from_slice(&header);
        crypto::seal_append(&self.key, &nonce, &header[4..12], payload, &mut packet);
        packet.extend_from_slice(&nonce8);
        packet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_parses_header() {
        let key = [3u8; 32];
        let mut tx = RtpEncryptor::new(key, 100, 0xDEAD_BEEF, 0xFFFF);
        let first = tx.seal(480, b"pcm samples");
        let second = tx.seal(960, b"more");
        assert_eq!(first.len(), HEADER_LEN + 11 + TAG_LEN + NONCE_LEN);
        let rx = RtpDecryptor::new(key);
        let packet = rx.decrypt(&first).unwrap();
        assert_eq!(packet.payload_type, 100);
        assert_eq!(packet.sequence, 0xFFFF);
        assert_eq!(packet.timestamp, 480);
        assert_eq!(packet.ssrc, 0xDEAD_BEEF);
        assert_eq!(packet.payload, b"pcm samples");
        let packet = rx.decrypt(&second).unwrap();
        assert_eq!(packet.sequence, 0, "sequence wraps");
        assert_eq!(&second[second.len() - NONCE_LEN..], 1u64.to_le_bytes());
    }

    /// Known answers, sealed outside this crate (an RFC 8439 ChaCha20-Poly1305 checked
    /// against RFC 8439 2.8.2 and OpenSSL) from the layout
    /// of audio RTP: 12-byte clear header, ciphertext, tag, the
    /// 8-byte little-endian nonce counter (nonce `00000000 ‖ counter`), AAD header bytes 4..12.
    #[test]
    fn known_answer_packets() {
        // The microphone's first two packets: PT 100, SSRC DEADBEEF, sequence FFFF then 0,
        // nonce counter 0 then 1.
        const MIC_0: &[u8] = &[
            0x80, 0x64, 0xff, 0xff, 0x00, 0x00, 0x01, 0xe0, 0xde, 0xad, 0xbe, 0xef, 0xc9, 0xdb,
            0xc9, 0xf6, 0xf2, 0xf1, 0xae, 0x10, 0xaf, 0x8c, 0x8b, 0x1e, 0xf2, 0xe9, 0x91, 0x92,
            0x78, 0x45, 0x43, 0x19, 0x9a, 0xf1, 0xb4, 0x4c, 0x2d, 0xcd, 0xe0, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        const MIC_1: &[u8] = &[
            0x80, 0x64, 0x00, 0x00, 0x00, 0x00, 0x03, 0xc0, 0xde, 0xad, 0xbe, 0xef, 0x4a, 0x91,
            0x55, 0x26, 0x7a, 0x42, 0x7d, 0xca, 0xe5, 0xe0, 0x9e, 0xb8, 0xcf, 0xf4, 0x6e, 0xee,
            0xc9, 0x47, 0xbe, 0xd5, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        // A phone's packet: marker set, PT 102, its own nonce counter 0807060504030201.
        const DOWNLINK: &[u8] = &[
            0x80, 0xe6, 0x12, 0x34, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x02, 0x03, 0x04, 0x76, 0xc4,
            0xe8, 0xbb, 0xad, 0x61, 0x11, 0x9d, 0xdc, 0x1c, 0x1b, 0xdc, 0x65, 0x62, 0x68, 0x5c,
            0xea, 0xd6, 0x30, 0xfd, 0x34, 0x80, 0x6c, 0x07, 0x86, 0x01, 0x02, 0x03, 0x04, 0x05,
            0x06, 0x07, 0x08,
        ];
        // 30 31 32 ... 4f
        let key: [u8; 32] = std::array::from_fn(|i| 0x30 + u8::try_from(i).unwrap());
        let mut tx = RtpEncryptor::new(key, 100, 0xDEAD_BEEF, 0xFFFF);
        assert_eq!(tx.seal(480, b"pcm samples"), MIC_0);
        assert_eq!(tx.seal(960, b"more"), MIC_1);
        assert_eq!(
            RtpDecryptor::new(key).decrypt(DOWNLINK),
            Ok(RtpPacket {
                payload_type: 102,
                marker: true,
                sequence: 0x1234,
                timestamp: 0x89AB_CDEF,
                ssrc: 0x0102_0304,
                payload: b"AAC frame".to_vec(),
            })
        );
    }

    #[test]
    fn aad_covers_timestamp_and_ssrc() {
        let key = [3u8; 32];
        let mut packet = RtpEncryptor::new(key, 100, 1, 0).seal(0, b"x");
        packet[7] ^= 1;
        assert_eq!(
            RtpDecryptor::new(key).decrypt(&packet),
            Err(RtpError::Decrypt)
        );
    }

    #[test]
    fn rejects_short_and_non_rtp_datagrams() {
        let rx = RtpDecryptor::new([0; 32]);
        assert_eq!(rx.decrypt(&[0x80; 20]), Err(RtpError::Malformed));
        assert_eq!(rx.decrypt(&[0x40; 64]), Err(RtpError::Malformed));
    }
}
