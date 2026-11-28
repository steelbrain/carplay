# Building

- [The MFi identity](#the-mfi-identity)
- [Build from source (Linux)](#build-from-source)
- [Single-file release](#single-file-release)
- [Android app](#android-app)
- [CI](#ci)

## The MFi identity

iPhones accept only accessories that prove an Apple-issued MFi identity: a certificate
(`certificate.p7b`) and its private key (`identity.pk8`). This project signs with that
identity in software, so no MFi coprocessor chip or USB dongle is used. The repository
includes no Apple-issued identity; the build embeds one, so the program needs no key files
at run time. It takes, in order (`crates/carplay-mfi/build.rs`):

1. `$CARPLAY_EMBED_IDENTITY_DIR`, if set (it must hold both files);
2. `identities/offline-mfi/` at the top of the repository, if both files are there
   (git-ignored);
3. otherwise the checked-in development identity in
   [`identities/dev-identity/`](../identities/dev-identity/README.md). It is self-signed,
   so iPhones reject it, but the receiver, the simulator and the tests run with it. A build
   that carries it says so on its home screen ("This is a test build") and in
   `carplay check`.

A binary or APK built with a real identity contains its private key, and anyone who has
the file can extract it. Share such a build only as the identity's licence allows, keep the
Linux binary mode 700, and never commit a real identity or a build that carries one
(`.gitignore` covers `identities/` except the development identity, and the usual key file
extensions). For development, `identity_dir` in the configuration file loads an identity
directory at run time instead ([configuration.md](configuration.md#configuration-file-for-developers)).

## Build from source

Needed: Rust 1.95 or newer, a C compiler, `pkg-config`, and the development packages for
SDL2, libavcodec, libavutil, libopus and dbus. On Debian or Ubuntu:

```sh
sudo apt install build-essential pkg-config libsdl2-dev libavcodec-dev libavutil-dev libopus-dev libdbus-1-dev bluez
```

```sh
mkdir -p identities/offline-mfi       # git-ignored
cp certificate.p7b identity.pk8 identities/offline-mfi/
cargo build --release                 # embeds that identity in the binary
target/release/carplay check          # reports anything missing, changes nothing
sudo target/release/carplay setup     # after each build: a new binary has no capabilities
target/release/carplay                # run
```

The program then links the system's SDL2, FFmpeg, libopus and libdbus. Running it is
described in [linux.md](linux.md). The protocol crates also build and test on macOS; the
receiver itself runs only on Linux.

## Single-file release

`packaging/build-release.sh` builds `dist/carplay-x86_64` and `dist/carplay-aarch64`: one
ELF per architecture with SDL2, FFmpeg's decoders, libopus and libdbus linked statically,
needing glibc 2.31 or newer and nothing else from the system at start-up. It needs podman
(or `CONTAINER_ENGINE`) on an x86_64 Linux host; the build runs in a Debian 11 container
from `packaging/Containerfile`.

```sh
packaging/build-release.sh                  # dist/carplay-x86_64 and dist/carplay-aarch64
packaging/build-release.sh x86_64           # one architecture
packaging/build-release.sh --test x86_64    # carplay-media's tests on the static libraries first
CARPLAY_EMBED_IDENTITY_DIR=/path/to/identity packaging/build-release.sh
```

Next to each binary it writes `dist/NOTICES-<arch>.txt` with the licences of the
third-party code and fonts built in (`crates/carplay-notices`), and `dist/third-party/`
with the FFmpeg and libopus source. Publish both with the binaries: FFmpeg is linked
statically under the LGPL 2.1, which asks for its source to go with the binary.

## Android app

Needs, on macOS or Linux:

- JDK 21 (`JAVA_HOME`), and the Android SDK (`ANDROID_HOME`) with `platforms;android-37.0`
  and `ndk;29.0.14206865` (`sdkmanager --install ...`; the Android Gradle plugin fetches the
  build tools it wants).
- Rust with `rustup target add aarch64-linux-android armv7-linux-androideabi
  x86_64-linux-android`, and `cargo install cargo-ndk`.

```sh
cd android
./gradlew assembleDebug        # app/build/outputs/apk/debug/app-debug.apk
./gradlew assembleRelease      # app/build/outputs/apk/release/app-release.apk
```

The native library embeds the MFi identity the same way as the Linux build
([above](#the-mfi-identity)). [android.md](android.md#building) has the Gradle options, the
ABIs, the APK sizes and the release build's signing.

## CI

GitHub Actions (`.github/workflows/`) runs rustfmt, clippy, the Android build with Android
lint, and the message catalog checks on every push and pull request. A pushed `v*` tag builds
the release files for all three platforms with the MFi identity from the repository's
secrets and attaches them to a GitHub release: the APK for Android and Android TV, signed
with the release key from the secrets, and the [single-file Linux
binaries](#single-file-release) for x86_64 and aarch64 with their notices and the FFmpeg and
libopus source. [ci.md](ci.md) has the secrets to set and how to cut a release; the APK and
the binaries contain the identity's private key.
