//! What each copy on the app's media path costs on this machine, at the sizes the path
//! carries: H.264 access units of 20 to 200 KB, AAC packets of about 400 bytes, and 4 KB of
//! decoded PCM. The JNI copies are modelled without a JVM: a new Java array is a zeroed
//! allocation and then the copy (`NewByteArray` and `SetByteArrayRegion`, or
//! `convert_byte_array`); a copy into a buffer the app reuses (`ByteBuffer.put` into a
//! `MediaCodec` input) is a plain copy.
//!
//! ```sh
//! cargo run --release -p carplay-android --example copy_costs
//! ```
//!
//! Prints the median and the spread of nine trials, in nanoseconds per operation.

use std::hint::black_box;
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use carplay_android::{audio, playout, video};

/// A new Java array holding `data`.
fn java_array(data: &[u8]) -> Vec<u8> {
    let mut array = vec![0u8; data.len()];
    array.copy_from_slice(data);
    array
}

/// Nanoseconds per call of `f`: median, lowest and highest of nine trials.
fn measure(iterations: u32, mut f: impl FnMut()) -> (f64, f64, f64) {
    let mut trials: Vec<f64> = (0..9)
        .map(|_| {
            let start = Instant::now();
            for _ in 0..iterations {
                f();
            }
            start.elapsed().as_secs_f64() * 1e9 / f64::from(iterations)
        })
        .collect();
    trials.sort_by(f64::total_cmp);
    (trials[4], trials[0], trials[8])
}

fn report(what: &str, size: usize, (median, low, high): (f64, f64, f64)) {
    println!("{what:<44} {size:>7} B  {median:>9.0} ns  ({low:.0}..{high:.0})");
}

/// An access unit of one NAL unit behind a 4-byte length.
fn access_unit(size: usize) -> Vec<u8> {
    let mut out = u32::try_from(size - 4).unwrap_or(0).to_be_bytes().to_vec();
    out.extend((0..size - 4).map(|i| u8::try_from(i % 251).unwrap_or(0)));
    out
}

fn main() {
    for kb in [20usize, 50, 100, 200] {
        let size = kb * 1024;
        let iterations = u32::try_from(20_000_000 / size).unwrap_or(1).max(50);
        let frame = access_unit(size);
        let mut input = vec![0u8; 1 << 20];
        report(
            "video: Annex-B by copy (to_vec, rewrite)",
            size,
            measure(iterations, || {
                let mut out = black_box(&frame[..]).to_vec();
                out[..4].copy_from_slice(&video::START_CODE);
                black_box(out);
            }),
        );
        // The same buffer every time, as a frame the decryptor hands over (its length prefix
        // put back after each call): the validation and the prefix rewrite.
        let prefix: [u8; 4] = frame[..4].try_into().unwrap_or_default();
        let mut owned = Some(Bytes::from(frame.clone()));
        report(
            "video: Annex-B in place (validate, rewrite)",
            size,
            measure(iterations, || {
                let data = owned.take().unwrap_or_default();
                let out = video::access_unit_to_annexb(black_box(data), 4).unwrap_or_default();
                let mut again = BytesMut::from(black_box(out));
                again[..4].copy_from_slice(&prefix);
                owned = Some(again.freeze());
            }),
        );
        report(
            "video: JNI byte[] (zeroed alloc, copy)",
            size,
            measure(iterations, || {
                black_box(java_array(black_box(&frame)));
            }),
        );
        report(
            "video: into a reused buffer (ByteBuffer.put)",
            size,
            measure(iterations, || {
                input[..size].copy_from_slice(black_box(&frame));
                black_box(&input);
            }),
        );
    }
    let aac = vec![0x21u8; 400];
    report(
        "audio: JNI byte[] of an AAC packet",
        aac.len(),
        measure(200_000, || {
            black_box(java_array(black_box(&aac)));
        }),
    );
    let pcm: Vec<u8> = (0..2048)
        .flat_map(|i: i32| i16::try_from(i % 64 * 200).unwrap_or(0).to_le_bytes())
        .collect();
    report(
        "audio: playoutPacket's copy of the PCM",
        pcm.len(),
        measure(200_000, || {
            black_box(java_array(black_box(&pcm)));
        }),
    );
    report(
        "audio: playoutPacket's silence check, music",
        pcm.len(),
        measure(200_000, || {
            black_box(playout::is_silent_pcm16(black_box(&pcm)));
        }),
    );
    let quiet = vec![0u8; pcm.len()];
    report(
        "audio: playoutPacket's silence check, silence",
        quiet.len(),
        measure(200_000, || {
            black_box(playout::is_silent_pcm16(black_box(&quiet)));
        }),
    );
    report(
        "audio: PCM stream byte swap (swap16)",
        pcm.len(),
        measure(200_000, || {
            black_box(audio::swap16(black_box(&pcm)));
        }),
    );
}
