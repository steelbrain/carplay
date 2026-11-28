# Development

- [How it works](#how-it-works)
- [Crates](#crates)
- [Checks](#checks)
- [Simulated iPhone](#simulated-iphone)
- [Screenshots of the home screen](#screenshots-of-the-home-screen)
- [Debugging aids](#debugging-aids)
- [Protocol decisions](#protocol-decisions)

Building is in [building.md](building.md) and CI in [ci.md](ci.md).

## How it works

| Stage | Transport | Crate |
| --- | --- | --- |
| Discovery and pairing | Bluetooth, iAP2 over RFCOMM | `carplay-bluetooth`, `carplay-iap2` |
| MFi authentication, identification, Wi-Fi credentials | iAP2 | `carplay-iap2`, `carplay-mfi` |
| Network | access point (hostapd or wpa_supplicant, optionally on a virtual interface beside the host's Wi-Fi), built-in DHCP server, mDNS; or the network the computer is on | `carplay-net` |
| CarPlay session: pairing, encrypted control, video, audio, input | AirPlay over Wi-Fi | `carplay-airplay`, `carplay-hap` |
| Display, audio, touch | SDL2, libavcodec and libopus on Linux; `MediaCodec`, `AudioTrack` and `AudioRecord` on Android | `carplay-media`, the Android app |
| The receiver's own screens | egui, painted with SDL on Linux and OpenGL ES on Android | `carplay-ui` |

On Android, the Kotlin app in `android/` does what only Android can (Bluetooth sockets,
Wi-Fi Direct, Bonjour, decoding, audio, the foreground service) and the Rust crates do the
protocol through `crates/carplay-android` ([android.md](android.md#layout)).

## Crates

| Crate | What |
| --- | --- |
| `carplay-mfi` | Software MFi coprocessor: loads the identity embedded at build time and signs challenges |
| `carplay-iap2` | Sans-IO iAP2: link layer, control session, the accessory state machine, the computer's-network rules, and a simulated device for tests |
| `carplay-hap` | TLV8, SRP-6a, pair-setup and pair-verify, encrypted framing |
| `carplay-airplay` | CarPlay control server, session, streams, HID, the knob mapper |
| `carplay-net` | Linux access point (hostapd or wpa_supplicant), DHCP server, interface setup, firewall, mDNS, radio country and channel |
| `carplay-bluetooth` | BlueZ adapter, pairing agent, iAP2 RFCOMM profile |
| `carplay-media` | Video and audio decoding, the SDL window, audio playback and capture, adaptive playout, touch and keys; the OpenGL ES painter for Android |
| `carplay-ui` | The home screen on egui, with the language catalogs in `locales/` and the embedded fonts |
| `carplay-metadata` | What the phone reports besides video and audio (now playing, route guidance, calls), for Linux and Android |
| `carplay` | The Linux binary: configuration, CLI, `check` and `setup`, orchestration, the browser preview |
| `carplay-android` | The Android app's native library (`libcarplay_android.so`) behind JNI |
| `carplay-sim` | A simulated iPhone that drives the receiver end to end in the integration tests |
| `carplay-notices` | Writes the third-party notices file for a release binary |

## Checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

All three must pass on Linux. The portable crates build and test on macOS too, and the
`carplay` binary builds there; the receiver itself runs only on Linux. On macOS, run the
Linux checks in a Linux container or on a Linux host.

Android:

```sh
cargo test -p carplay-android
cd android && ./gradlew testDebugUnitTest lintDebug
```

`./gradlew connectedDebugAndroidTest` runs the encoder tests on a connected device or
emulator. [android.md](android.md#what-has-been-tested) lists what has run where.

The language catalogs have their own tests and a sync step
([design/ui.md](design/ui.md#32-catalogs)):

```sh
cargo test -p carplay-ui                                         # keys, placeholders, plurals, fonts
cargo test -p carplay-ui --lib -- --ignored sync_catalogs        # rewrites the other catalogs from en.toml
```

## Simulated iPhone

`crates/carplay-sim` plays the iPhone's side: the AirPlay sender, the tunnel and the iAP2
device. The integration tests in `crates/carplay-sim/tests/` and
`crates/carplay-iap2/tests/bootstrap.rs` use it. `crates/carplay-sim/examples/phone.rs`
runs it against a receiver over the network, on Linux or inside the Android emulator
([android.md](android.md#testing-with-a-simulated-iphone)). The simulator checks the MFi
signature against the certificate, so it runs with the development identity; it does not
show what iOS accepts.

## Screenshots of the home screen

`crates/carplay-media/examples/home_shots.rs` renders every state of the home screen to PNG
through the same SDL painter the window uses (Linux only):

```sh
SDL_VIDEODRIVER=dummy cargo run -p carplay-media --example home_shots -- /tmp/shots 1280x720 dark fr
```

The screenshots in the top-level README and in `docs/images/` come from it.

## Debugging aids

- `-v` turns on debug logging for the receiver's crates, `-vv` trace; `RUST_LOG`
  overrides both.
- `CARPLAY_VIDEO_DUMP=FILE carplay run ...` writes the phone's video, decrypted, to FILE as
  an Annex-B H.264 or HEVC elementary stream (parameter sets, then every frame), so
  `ffprobe FILE` or `ffmpeg -i FILE` shows exactly what arrived. Off unless set.
- `carplay run --preview 127.0.0.1:8090` shows the screen and what the phone reports in a
  browser ([linux.md](linux.md#browser-preview)).
- On Android, Settings > Device report has the log and, in debuggable builds, a Developer
  section ([android.md](android.md#tvs)).

## Protocol decisions

Choices the protocol leaves open, kept here so they are not revisited by accident:

- Device-ID header for the invite: decimal u64 of the receiver MAC.
- TXT and `/info` `deviceid`: the Wi-Fi interface MAC; `bluetoothIDs` holds the Bluetooth
  MAC. Which MAC iOS expects is not settled.
- Audio formats advertised: the Wi-Fi table real iPhones use, AAC-LC 48 kHz for music, Opus
  and PCM both ways for calls and Siri. ALAC and 24-bit PCM decode but are not offered.
- A dropped `SessionHandle` leaves the session running; only `close()` ends it.
- On the receiver's own network, the control port, DHCP and mDNS bind to the access point
  interface only (`SO_BINDTODEVICE`).
- Host firewalls drop DHCP on a new interface, so the receiver admits inbound traffic on
  its access point interface while it runs (firewalld's trusted zone, or a tagged iptables
  and ip6tables rule) and removes it on exit.
