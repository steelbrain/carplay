# carplay

A wireless CarPlay receiver for Linux, Android and Android TV, written in Rust. An iPhone
pairs with it over Bluetooth, joins a Wi-Fi network, and shows CarPlay on the receiver's
screen. The MFi authentication that iPhones require is done in software, so no MFi
coprocessor chip or USB dongle is used at run time. The Linux receiver and the Android app on
a tablet have run CarPlay with a real iPhone; no Android head unit or TV has run it yet
([docs/android.md](docs/android.md#what-has-not-been-tested)).

<img src="docs/images/home-first-run.png" width="49%" alt="The home screen on first start: five numbered steps to pair an iPhone, and a card saying it is ready to pair"> <img src="docs/images/home-carplay-running.png" width="49%" alt="The home screen while CarPlay runs: Back to CarPlay, Disconnect, and the paired iPhones">
<img src="docs/images/home-settings.png" width="49%" alt="Settings in the light theme: Name, Screen size, Language, Restart and Quit"> <img src="docs/images/home-pairing-es.png" width="49%" alt="Pairing a new iPhone in Spanish, with the pairing countdown at 2:41">

The receiver's own screens at 1280 x 720, rendered by
`crates/carplay-media/examples/home_shots.rs` with the painter the Linux window uses. The
receiver name, the iPhone names and the countdown are sample data. CarPlay itself is drawn by
the iPhone and is not shown.

## What you need

- An iPhone with CarPlay, not restricted under Screen Time.
- A build that carries an MFi identity. The identity is supplied at build time
  ([docs/building.md](docs/building.md#the-mfi-identity)); without one, the build carries a
  development identity that iPhones refuse.
- Linux (x86_64 or aarch64): a Wi-Fi card that can run an access point, 5 GHz preferred, or
  a WPA2 network the computer is on; a BlueZ Bluetooth adapter; `wpa_supplicant` 2.10 or
  newer or `hostapd`, `bluez` and `iw`.
- Android head units, phones and tablets: Android 10 or later with Bluetooth and Wi-Fi
  Direct. The app runs in landscape.
- Android TV and Google TV: Android 10 or later with Bluetooth, on a WPA2 home network
  (Wi-Fi or Ethernet) that the iPhone is on too.

## Build and run

### Linux

```sh
cargo build --release                 # target/release/carplay; packages in docs/building.md
target/release/carplay check          # lists what is missing and what fixes it; changes nothing
sudo target/release/carplay setup     # once per build: the network permissions
target/release/carplay                # run, as yourself
```

`packaging/build-release.sh` builds a single file per architecture to copy to other
machines. On the iPhone, open Settings > General > CarPlay, tap the receiver's name
(`CarPlay-` and five letters and digits), check that the code matches and tap Pair. When
*Connect to CarPlay* appears, tap *Connect*. [docs/linux.md](docs/linux.md) has the rest.

### Android head units, phones and tablets

```sh
cd android
./gradlew assembleRelease
adb install app/build/outputs/apk/release/app-release.apk
```

Open the app once: it asks for its permissions and starts the receiver, and on head units it
starts again at power-on. Press Pair a new iPhone and follow the steps on the screen.
[docs/android.md](docs/android.md) has the rest.

### Android TV

Install the same APK. On a TV the receiver sends the iPhone to the home network the TV is
on, and the remote's D-pad works as CarPlay's rotary knob.
[docs/android.md](docs/android.md#tvs) has the rest.

## Languages

The receiver's screens are in English, 简体中文, Français, Italiano, 日本語, Português
(Brasil), Русский and Español; CarPlay itself uses the iPhone's language.

## Documentation

- [Linux](docs/linux.md), [Android and Android TV](docs/android.md),
  [Network](docs/network.md), [Configuration](docs/configuration.md),
  [Troubleshooting](docs/troubleshooting.md)
- [Building](docs/building.md), [Development](docs/development.md),
  [CI and releases](docs/ci.md), [Home screen design](docs/design/ui.md)
- [Changelog](CHANGELOG.md)

## Licence

MIT ([LICENSE](LICENSE)), for the whole repository, the Android app included. Third-party
code and fonts built into the binaries keep their own licences (FFmpeg under the LGPL 2.1 or
later, SDL under zlib, IBM Plex Sans and Noto Sans CJK under the SIL Open Font License, the
Rust crates under theirs); the Linux release build lists them in `dist/NOTICES-<arch>.txt`
([docs/building.md](docs/building.md#single-file-release)).
