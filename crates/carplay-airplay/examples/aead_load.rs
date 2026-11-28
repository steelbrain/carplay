//! A load test of ChaCha20-Poly1305 on the receiver's hot paths, at the sizes a phone sends:
//! `carplay_hap::crypto`'s `open` and `seal` on their own, then the code around them.
//!
//! - `screen`: a 200 KB key frame then P frames of 20 to 100 KB, sealed by `ScreenEncoder`
//!   and read back as `run_screen` reads them (64 KB socket reads straight into
//!   `ScreenDecoder`'s buffer), each frame kept until the next one comes, as the video
//!   decoder does;
//! - `audio`: 1408-byte AAC packets through `RtpDecryptor`, into `Bytes` as `run_audio` does;
//! - `mic`: 640-byte microphone packets sealed by `RtpEncryptor`;
//! - `control`: a 700-byte RTSP message each way through the HAP channel framing.
//!
//! ```sh
//! cargo run --release -p carplay-airplay --example aead_load          # best of 9, wall clock
//! cargo run --release -p carplay-airplay --example aead_load -- 25    # best of 25
//! # one path, for valgrind --tool=callgrind or dhat (the difference of two counts is the
//! # cost of that many messages):
//! cargo run --release -p carplay-airplay --example aead_load -- once screen 100
//! ```
//! `once` takes `open-<bytes>`, `seal-<bytes>`, `screen`, `audio`, `mic` or `control`.

// Sizes and counts here are far below 2^52.
#![allow(clippy::cast_precision_loss)]

use std::collections::VecDeque;
use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;
use carplay_airplay::rtp::{RtpDecryptor, RtpEncryptor};
use carplay_airplay::screen::{ScreenDecoder, ScreenEncoder, ScreenMessage};
use carplay_hap::channel::{Decryptor, Encryptor};
use carplay_hap::crypto::{self, counter_nonce};

const KEY: [u8; 32] = [0x42; 32];
const SIZES: &[usize] = &[
    64, 256, 1024, // control and events
    300, 700, 1408, // audio
    20_000, 50_000, 100_000, 200_000, // screen frames
];
/// How much one socket read of the screen stream returns.
const READ_LEN: usize = 64 * 1024;
const FRAMES: usize = 60;

fn data(len: usize) -> Vec<u8> {
    (0..len).map(|i| i.to_le_bytes()[0] ^ 0x5a).collect()
}

/// The AAD each path seals with: the screen header, RTP's timestamp and SSRC, the channel's
/// block length.
fn aad_len(len: usize) -> usize {
    match len {
        20_000.. => 128,
        300 | 700 | 1408 => 8,
        _ => 2,
    }
}

/// A key frame then P frames, sealed as a phone sends them.
fn screen_wire() -> Vec<u8> {
    let mut encoder = ScreenEncoder::new(Some(KEY));
    let mut wire = Vec::new();
    for n in 0..FRAMES {
        let len = if n == 0 {
            200_000
        } else {
            20_000 + (n * 37_000) % 80_000
        };
        wire.extend(encoder.frame(&data(len), n as u64));
    }
    wire
}

/// `run_screen`'s loop over a recorded stream; returns the frame bytes received.
fn screen(wire: &[u8]) -> usize {
    let mut decoder = ScreenDecoder::new(Some(KEY));
    let mut held = VecDeque::new();
    let mut received = 0;
    for read in wire.chunks(READ_LEN) {
        let buffer = decoder.receive_buffer();
        buffer.reserve(READ_LEN);
        buffer.extend_from_slice(read);
        while let Some(message) = decoder.next_message().expect("frames open") {
            if let ScreenMessage::Frame { data, .. } = message {
                received += data.len();
                held.push_back(data);
                if held.len() > 1 {
                    held.pop_front();
                }
            }
        }
    }
    received
}

fn audio_wire(len: usize, count: usize) -> Vec<Vec<u8>> {
    let mut phone = RtpEncryptor::new(KEY, 100, 0x1234_5678, 1);
    let payload = data(len);
    (0..count)
        .map(|n| phone.seal(u32::try_from(n * 1024).unwrap_or(0), &payload))
        .collect()
}

fn audio(datagrams: &[Vec<u8>]) -> usize {
    let decryptor = RtpDecryptor::new(KEY);
    let mut received = 0;
    for datagram in datagrams {
        let rtp = decryptor.decrypt(datagram).expect("packets open");
        let payload = Bytes::from(rtp.payload);
        received += payload.len();
        black_box(payload);
    }
    received
}

fn mic(count: usize) -> usize {
    let mut encryptor = RtpEncryptor::new(KEY, 100, 0x1234_5678, 1);
    let payload = data(640);
    let mut sent = 0;
    for n in 0..count {
        sent += black_box(encryptor.seal(u32::try_from(n * 320).unwrap_or(0), &payload)).len();
    }
    sent
}

fn control(count: usize) -> usize {
    let message = data(700);
    let mut tx = Encryptor::new(KEY);
    let mut rx = Decryptor::new(KEY);
    let mut received = 0;
    for _ in 0..count {
        rx.extend(&tx.encrypt(&message));
        received += rx.decrypt_available().expect("blocks open").len();
    }
    received
}

/// Best of `reps` runs of `f`, in nanoseconds per call.
fn best_ns(reps: usize, iterations: usize, mut f: impl FnMut()) -> f64 {
    for _ in 0..iterations.div_ceil(4) {
        f();
    }
    (0..reps)
        .map(|_| {
            let start = Instant::now();
            for _ in 0..iterations {
                f();
            }
            start.elapsed().as_secs_f64() * 1e9 / iterations as f64
        })
        .fold(f64::MAX, f64::min)
}

fn report(name: &str, bytes: usize, ns: f64) {
    let mbps = bytes as f64 / ns * 1e3;
    println!("{name:<16} {bytes:>9} B {ns:>13.1} ns {mbps:>9.1} MB/s");
}

fn once(path: &str, count: usize) {
    let sized = |prefix: &str| {
        path.strip_prefix(prefix)
            .and_then(|n| n.parse::<usize>().ok())
    };
    if let Some(len) = sized("open-") {
        let aad = vec![0x5a; aad_len(len)];
        let sealed = crypto::seal(&KEY, &counter_nonce(7), &aad, &data(len));
        for _ in 0..count {
            black_box(crypto::open(&KEY, &counter_nonce(7), &aad, black_box(&sealed)).ok());
        }
    } else if let Some(len) = sized("seal-") {
        let aad = vec![0x5a; aad_len(len)];
        let plain = data(len);
        for _ in 0..count {
            black_box(crypto::seal(
                &KEY,
                &counter_nonce(7),
                &aad,
                black_box(&plain),
            ));
        }
    } else {
        match path {
            "screen" => {
                let wire = screen_wire();
                for _ in 0..count {
                    black_box(screen(&wire));
                }
            }
            "audio" => {
                // A second of music, `count` times.
                let wire = audio_wire(1408, 47);
                for _ in 0..count {
                    black_box(audio(&wire));
                }
            }
            "mic" => {
                black_box(mic(count));
            }
            "control" => {
                black_box(control(count));
            }
            other => panic!("unknown path {other}"),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("once") {
        let count = args.get(2).and_then(|n| n.parse().ok()).unwrap_or(1);
        once(args.get(1).map_or("screen", String::as_str), count);
        return;
    }
    let reps = args.first().and_then(|n| n.parse().ok()).unwrap_or(9);
    println!("{} {}", std::env::consts::ARCH, std::env::consts::OS);
    for &len in SIZES {
        let aad = vec![0x5a; aad_len(len)];
        let plain = data(len);
        let sealed = crypto::seal(&KEY, &counter_nonce(7), &aad, &plain);
        let iterations = (4_000_000 / len).clamp(20, 100_000);
        let ns = best_ns(reps, iterations, || {
            black_box(crypto::seal(
                &KEY,
                &counter_nonce(7),
                &aad,
                black_box(&plain),
            ));
        });
        report(&format!("seal {len}"), len, ns);
        let ns = best_ns(reps, iterations, || {
            black_box(crypto::open(&KEY, &counter_nonce(7), &aad, black_box(&sealed)).ok());
        });
        report(&format!("open {len}"), len, ns);
    }
    let wire = screen_wire();
    let frames_len = screen(&wire);
    let ns = best_ns(reps, 3, || {
        black_box(screen(&wire));
    });
    report("screen/frame", frames_len / FRAMES, ns / FRAMES as f64);
    let datagrams = audio_wire(1408, 1000);
    let ns = best_ns(reps, 3, || {
        black_box(audio(&datagrams));
    });
    report("audio/packet", 1408, ns / 1000.0);
    let ns = best_ns(reps, 3, || {
        black_box(mic(1000));
    });
    report("mic/packet", 640, ns / 1000.0);
    let ns = best_ns(reps, 3, || {
        black_box(control(1000));
    });
    report("control/message", 700, ns / 1000.0);
}
