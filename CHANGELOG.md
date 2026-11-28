# Changelog

What changes for users in each release, newest first. Each version has a tag `v<version>`
and a GitHub release with the APK and the Linux binaries.

## Unreleased

Nothing yet.

## 0.1.0 (2026-11-28)

The first release.

- A wireless CarPlay receiver for Linux (x86_64 and aarch64), Android head units, phones and
  tablets, and Android TV. An iPhone pairs with it over Bluetooth, joins a Wi-Fi network, and
  shows CarPlay on the receiver's screen.
- The MFi authentication iPhones require is done in software, with an identity embedded at
  build time. No MFi coprocessor chip or USB dongle is used at run time.
- Linux: the receiver runs its own access point (hostapd, or wpa_supplicant 2.10 or newer),
  beside the computer's own Wi-Fi where the card allows it, or sends the iPhone to the WPA2
  network the computer is on. `carplay check` lists what is missing and how to fix it;
  `carplay setup`, run as root once per build, lets the receiver run as your own user.
- Linux release files: one binary per architecture with SDL2, FFmpeg's decoders, libopus and
  libdbus built in, needing glibc 2.31 or newer, each with its third-party notices and the
  FFmpeg and libopus source.
- Android: one APK for Android 10 and later. Head units, phones and tablets give the iPhone
  a Wi-Fi Direct network; TVs send it to the home network the TV is on, and the remote's
  D-pad works as CarPlay's rotary knob.
- The receiver's own screens: the steps to pair an iPhone, Settings (name, screen size,
  language), and each problem with what to do about it. They are in English, 简体中文,
  Français, Italiano, 日本語, Português (Brasil), Русский and Español.
- On Linux, the keyboard plays CarPlay's rotary knob, and the browser preview (`--preview`)
  shows the screen and what the phone reports: now playing, turn-by-turn and calls.

Checked so far: the Linux receiver and the Android app on one tablet have run CarPlay with a
real iPhone. No Android head unit or TV has run it yet, and the microphone, Siri and phone
calls have not been checked with an iPhone
([docs/android.md](docs/android.md#what-has-not-been-tested) lists the rest for Android).
