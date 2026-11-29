# carplay

A wireless CarPlay receiver for Linux, Android and Android TV, written in Rust. An iPhone
pairs with it over Bluetooth, joins a Wi-Fi network, and shows CarPlay on the receiver's
screen. MFi authentication is done in software, with no MFi chip or USB dongle.

<img src="docs/images/home-first-run.png" width="49%" alt="The home screen on first start: five numbered steps to pair an iPhone, and a card saying it is ready to pair"> <img src="docs/images/home-carplay-running.png" width="49%" alt="The home screen while CarPlay runs: Back to CarPlay, Disconnect, and the paired iPhones">
<img src="docs/images/home-settings.png" width="49%" alt="Settings in the light theme: Name, Screen size, Language, Restart and Quit"> <img src="docs/images/home-pairing-es.png" width="49%" alt="Pairing a new iPhone in Spanish, with the pairing countdown at 2:41">

The receiver's own screens, rendered by `crates/carplay-media/examples/home_shots.rs` with
sample names; CarPlay itself is drawn by the iPhone. The screens are in English, 简体中文,
Français, Italiano, 日本語, Português (Brasil), Русский and Español.

## What you need

- An iPhone with CarPlay.
- A build with an MFi identity, supplied at build time
  ([docs/building.md](docs/building.md#the-mfi-identity)). Without one, the build carries a
  development identity that iPhones refuse.
- Linux (x86_64 or aarch64): BlueZ, `iw`, and `wpa_supplicant` 2.10 or newer or `hostapd`,
  with a Wi-Fi card that can run an access point or a WPA2 network the computer is on.
- Android 10 or later with Bluetooth: Wi-Fi Direct on head units, phones and tablets; on
  Android TV, a WPA2 home network the iPhone is on too.

## Build and run

```sh
cargo build --release                 # Linux: target/release/carplay
target/release/carplay check          # lists what is missing and what fixes it
sudo target/release/carplay setup     # once per build: the network permissions
target/release/carplay                # run, as yourself

cd android && ./gradlew assembleRelease   # Android and Android TV: one APK
```

Setup, pairing and the rest: [docs/linux.md](docs/linux.md) and
[docs/android.md](docs/android.md).

## Documentation

- [Linux](docs/linux.md), [Android and Android TV](docs/android.md),
  [Network](docs/network.md), [Configuration](docs/configuration.md),
  [Troubleshooting](docs/troubleshooting.md)
- [Building](docs/building.md), [Development](docs/development.md),
  [CI and releases](docs/ci.md), [Home screen design](docs/design/ui.md)
- [Changelog](CHANGELOG.md)

## Licence

MIT ([LICENSE](LICENSE)). Third-party code and fonts built into the binaries keep their own
licences; the Linux release build lists them in `dist/NOTICES-<arch>.txt`
([docs/building.md](docs/building.md#single-file-release)).
