# Android and Android TV

An Android app that turns an aftermarket Android car head unit (or a phone or tablet) into a
wireless CarPlay screen. It runs in landscape only and is laid out for dashboard screens; see
[Head units](#head-units). The same APK runs on Android TV and Google TV, where the iPhone
joins the home network the TV is on; see [TVs](#tvs). The app's source is in `android/`. The
protocol (iAP2 accessory, pairing, the CarPlay session, video and audio framing) is the Rust
code of this workspace, built as `libcarplay_android.so` from `crates/carplay-android`. The
app does what only Android can: Bluetooth sockets, the Wi-Fi network, Bonjour, `MediaCodec`,
`AudioTrack`/`AudioRecord`, touch, the foreground service and Android's own dialogs. The home
screen is the Linux receiver's (`crates/carplay-ui`), painted by Rust with OpenGL ES; see
[Home screen](#home-screen).

The app has run CarPlay with an iPhone on one Android tablet; no head unit or TV has run it
yet. Everything else was checked on the Android emulator; see
[What has been tested](#what-has-been-tested) and
[What has not been tested](#what-has-not-been-tested).

## Layout

| Path | What |
|---|---|
| `crates/carplay-android/src/runtime.rs` | The receiver: CarPlay server, session events, iAP2 over Bluetooth and over the session tunnel, host-screen handling. Mirrors `crates/carplay/src/app.rs` |
| `crates/carplay-android/src/bridge.rs` | JNI exports (`rs.carplay.receiver.Native`) and the callback threads |
| `crates/carplay-android/src/home.rs` | The home screen's host: `carplay-ui`'s `HomeUi` fed with the app's model (JSON), touches and keys, drawn on the GL thread; actions go back as JSON |
| `crates/carplay-media/src/android_gl.rs` | The OpenGL ES side of the home screen: loads `libGLESv2.so` and paints egui's meshes with `egui_glow` |
| `crates/carplay-android/src/{config,video,audio,playout,input,state,shared,iap2,logging,output}.rs` | Host-testable pieces: JSON configuration and the display mode, Annex-B conversion, audio formats for `MediaFormat`, the adaptive audio playout per stream, touch mapping to HID, pairing state, the home network on TVs, the iAP2 byte pump |
| `crates/carplay-android/examples/screen_phone.rs`, `mic_phone.rs`, `audio_phone.rs` | Simulated iPhones for testing the video path (an H.264 clip; with `--key-frames-on-request`, key frames only when the receiver asks, as from an iPhone), the microphone (call, Siri and PCM streams) and audio playout on a jittery link (an AAC or Opus clip) |
| `android/app/src/main/java/rs/carplay/receiver/` | Kotlin: `ReceiverService` (foreground service), `BootReceiver` (start at power-on), `WifiDirect`, `LocalHotspot`, `BluetoothLink` with `DialGuard` (which paired phones it calls), `PhonePairing`, `PairingWindow` and `Bonding` (pairing a new iPhone), `Closing` (closing the app), `Bonjour`, `Video`, `Audio` (with `Microphone`), `OpusEncoder`, `CarPlayActivity`, `MainActivity` with `HomeView` and `HomeModel` (the home screen), the Compose Device report and Log in `ui/` |
| `android/app/src/test/` | JVM tests (`./gradlew testDebugUnitTest`): the pairing window, address checks, the home screen's model, a pairing whose code waits or fails (`BondingTest`), and closing the app, CarPlay coming back, the calls to paired phones and the key-frame requests (`LifecycleTest`) |

## Building

What the build needs (JDK 21, the Android SDK and NDK, Rust's Android targets and
`cargo-ndk`) is in [building.md](building.md#android-app). Then:

```sh
cd android
./gradlew assembleDebug        # app/build/outputs/apk/debug/app-debug.apk
```

The `cargoNdk` Gradle task runs
`cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -P 29 -o app/build/rustJniLibs build -p carplay-android --release`
in the workspace root on every build (cargo decides what is out of date) and packages the
result. `carplay.rustProfile=debug` in `gradle.properties` builds the library without
optimisation; pairing is then noticeably slower. `-Pcarplay.abis=arm64-v8a,armeabi-v7a`
(or `carplay.abis=` in `gradle.properties`) builds and packages only the ABIs named; x86_64
is only for the emulator. The app targets SDK 36, compiles against 37 (the current AndroidX
libraries require it) and runs on Android 10 (API 29) and later.

`./gradlew assembleRelease` (`app/build/outputs/apk/release/app-release.apk`) shrinks the
Kotlin code with R8 and drops unused library resources, and is signed with the debug key
unless a release key is given (`CARPLAY_SIGNING_*`, see [ci.md](ci.md), which also covers
the release workflow that builds it for a `v*` tag). It is not debuggable, so the Device
report has no developer overrides.

With the three ABIs a release APK is about 21 MB, or about 14 MB with
`-Pcarplay.abis=arm64-v8a,armeabi-v7a`; a debug APK is about 49 MB, 29 MB of it the debug
build's unshrunk Kotlin code. `libcarplay_android.so` is 6.3 MB for arm64-v8a, 4.8 MB for
armeabi-v7a and 7.7 MB for x86_64. Both kinds of APK keep the libraries uncompressed
(`useLegacyPackaging = false`), so Android maps them from the APK instead of unpacking a copy
when it installs; compressed, the release APK would be about 12 MB.

`./gradlew testDebugUnitTest` runs the JVM tests. It first builds the library for the computer
it runs on (the `cargoHost` task, `cargo build -p carplay-android --lib`), which the language
tests load (`LanguageTest.kt`).

The Rust side builds and tests on the host too:

```sh
cargo test -p carplay-android
cargo ndk -t arm64-v8a -t x86_64 build -p carplay-android
```

## MFi identity

The library embeds an MFi identity at build time (`carplay-mfi`'s `embedded-identity`
feature), chosen as in every build ([building.md](building.md#the-mfi-identity)). iPhones
reject the development identity during iAP2 authentication; a build that carries it says so
on the home screen ("This is a test build"), and the Device report names the identity.

An APK built with a real identity contains its private key inside
`lib/*/libcarplay_android.so`. Anyone who has the APK can extract it. Do not publish or hand
out such a build, and do not commit it.

## Home screen

The home screen is `crates/carplay-ui`, the Linux receiver's pages: the status with the steps
for the iPhone, problems, Settings, a paired iPhone's page, the screen size and the name
editor. `HomeView` is a `GLSurfaceView` (OpenGL ES 2) drawn only on input, on a new model, or
when egui asks for a frame. On its GL thread `home.rs` runs a frame of `HomeUi` and
`android_gl.rs` paints it. `HomeModel.kt` builds the model from the service's status, the
pairing window, the known iPhones and what the device allows, and sends it as JSON. The first
finger and the keys (a remote's D-pad and OK, a keyboard) go to Rust; Back goes there while a
page other than the main one is open, and to Android otherwise. The scale follows the
view's size in pixels as on Linux (`carplay_ui::pixels_per_point`: one pixel per point at
800 x 480, 1.25 at 1024 x 600), not Android's density.

| On the home screen | What Android does |
|---|---|
| Pair a new iPhone | Asks for Nearby devices if it is missing, then Android's dialog makes the device discoverable for 180 s, the pairing window's length; the window opens when the user allows it. See [Pairing a new iPhone](#pairing-a-new-iphone) |
| Back to CarPlay | Brings `CarPlayActivity` back, and gives the screen back to the phone when the user had given it to Android (the dock's Android icon, or a held Back). Offered with Disconnect under "CarPlay is running" while the screen is Android's or the picture runs behind the home screen |
| Disconnect | Ends the session; for 120 s the receiver neither dials known iPhones over Bluetooth nor invites those it finds over Bonjour (as on Linux) |
| Forget (a paired iPhone's page) | The receiver forgets the iPhone and its CarPlay pairing key (`state.toml`), and the app removes Android's bond with `BluetoothDevice.removeBond`. That is hidden API, called by reflection; where Android refuses it, the bond stays and the log says so |
| Settings > Language | Saved; the home screen, the app's pages and the notification change at once, and the receiver keeps running. See **Language** below |
| Settings > Name, Screen size | Saved; a running receiver starts again with them. Automatic is the size worked out from the display, a chosen size is a fixed picture size |
| Fix (problems) | Walks through every problem that has a fix: Android's permission dialog (or the app's page in Android's settings for a permission refused for good), Bluetooth on, Android's location setting, location all the time, display over other apps, start again |
| Settings > Restart | Stops the receiver and starts it again (`ReceiverService.stopAndStart`); the app stays open and is not marked closed. The notification and the home screen say Stopping, then Starting |
| Settings > Quit | Stops the receiver and closes the app; it stays stopped, also at the next power-on, until the app is opened again. See [Closing the app](#closing-the-app) |
| Settings > Device report | The app's own page: what the device offers, the Log, and in debuggable builds a Developer section |

Settings > Name holds the receiver name: the name iPhones show in CarPlay, the device's
Bluetooth name while a new iPhone pairs, and the Wi-Fi Direct network's name after Android's
prefix. Until the user picks one it is `CarPlay-` and a 5-character code (A to Z and 0 to 9,
each drawn uniformly by `SecureRandom`) drawn at the first run and kept with the settings, so
each install has its own. An install that still has the earlier default, "Android", takes
a new code at its next start.

What the Linux receiver lets the user set and Android does not is set for them:

- Microphone: used when the permission is granted (not asked for on Fire TV or on a TV
  without one).
- Start at power-on: on for head units, off for TVs.
- Dark or light: Android's dark theme (`Configuration.uiMode`), for the home screen and for
  CarPlay's night mode, which follows a change while CarPlay runs. A unit without a dark theme
  setting is light.
- Frame rate: 60 when the display has a mode of 59 Hz or more, else 30.
- Physical size: from the display's `xdpi` and `ydpi` (see [Head units](#head-units)).
- Right-hand drive: when the country of the device's locale drives on the left.
- The Android icon in CarPlay's dock: labelled "Android", with the app's icon.
- The Wi-Fi network: Wi-Fi Direct on head units, the home network on TVs. The Wi-Fi Direct
  name is `DIRECT-xy-` and the receiver name (`DIRECT-Fe-CarPlay-3Y934`), and follows a
  rename; the password is generated once. Neither is shown as a setting; when an iPhone has
  not joined 30 s after it was sent there, the home screen gives the name and password to
  pick by hand.
- What the screens call the device: "car", or "TV" on a TV ("What iPhones call this TV.").

**First start.** The first time the app opens it asks for every permission it uses at once
(Nearby devices, location where Android needs it, notifications, microphone) and then starts
the receiver. There is no welcome screen. Whatever is still missing shows as a problem, and
Fix asks again. Whenever a screen of the app opens with the receiver stopped, it starts.

**Problems**, most important first: CarPlay isn't running; a development identity; no
Bluetooth, Nearby devices off, or Bluetooth off; location off (the permission, or on Android
10 to 12 Android's location setting, without which Wi-Fi Direct fails even with the
permission), or on Android 10 to 12 location all the time for the network at power-on; while running, CarPlay's Wi-Fi or Bonjour
failed, the iPhone did not join the home network or asks to share it (TVs), or the iPhone
has not joined the head unit's network; notifications off; the microphone off; display over
other apps not allowed.

What stays native Android: Android's own dialogs, the TV's home-network dialog, the Device
report and the Log. The last two are Compose, in the home screen's colours and font
([design/ui.md](design/ui.md); IBM Plex Sans, under the SIL Open Font License in
`android/app/src/main/assets/IBMPlexSans-OFL.txt`), with Android's own fonts for Chinese and
Japanese, chosen by the language (`ui/Theme.kt`). The home screen draws Chinese and Japanese
with the cut-down Noto Sans CJK SC and JP built into `crates/carplay-ui` (SIL Open Font
License, `android/app/src/main/assets/NotoSansCJK-OFL.txt`).

**Language.** The home screen, the app's own pages, its toasts and its notifications use the
language of Settings > Language, from the same catalog (`crates/carplay-ui/locales`): the
Kotlin side asks Rust for each message (`Native.text`), and Rust holds the language it
resolved (`Native.setLanguage`). Automatic is the app's own language where Android has one
for it (Android 13 and later), else the system's first, read again on every configuration
change (`AppLanguage.kt`; [design/ui.md](design/ui.md#31-how-the-language-is-chosen)). A new
language shows at once and does not restart the receiver; the notification and its channels'
names change with it. The technical details stay in English, as on Linux: a problem's
details, the Device report's contents, the log and the phones' reports. The app's name stays
"CarPlay Receiver" (`strings.xml`), and CarPlay's card in Recents "CarPlay".

### Closing the app

Home and Back leave the app without closing it: the receiver keeps running, so a head unit
brings CarPlay up by itself when the iPhone comes back (Android 12 and later also move an
app's root screen to the background on Back instead of closing it). The user closes the app in
any of three ways, on every kind of device:

- Settings > Quit.
- Removing the app's last card from Recents (`ReceiverService.onTaskRemoved`). The home screen
  and CarPlay have a card each while CarPlay runs; removing one while the other is left keeps
  the receiver running. CarPlay's card leaves Recents by itself when CarPlay closes
  (`autoRemoveFromRecents`), and a card whose screens have all closed does not count.
- Stop in the receiver's notification.

Each stops the receiver and everything it runs: the Wi-Fi network, the Bluetooth service and
its calls to paired iPhones, Bonjour. The app remembers it (`Closing`): start at power-on,
after an update and after Android ended the app's process is skipped until a screen of the app
is opened again, which starts the receiver.

## How a connection runs

1. **Pairing.** "Pair a new iPhone" has Android make the device discoverable (Android's
   dialog, 180 s). The user picks the device on the iPhone (Settings > General > CarPlay, or
   Settings > Bluetooth), and both sides confirm the code. See
   [Pairing a new iPhone](#pairing-a-new-iphone).
2. **iAP2 over Bluetooth.** The app listens on an RFCOMM service record named "Wireless iAP"
   with the accessory UUID `00000000-deca-fade-deca-deafdecacaff`, and dials the iPhone's own
   iAP2 service (`...-deafdecacafe`): right after a new bond, and every 15 seconds while no
   iPhone is connected, trying iPhones that connected before first, then other bonded phones.
   The call is an authenticated RFCOMM connection; if the phone no longer accepts the pairing
   Android holds for it, Android starts pairing anew and shows its pairing request (a dialog
   while the app is in front, a notification otherwise; AOSP Settings'
   `BluetoothPairingRequest`). A phone whose call led to such a request is not called again
   (`DialGuard`, kept across restarts) until it bonds again, connects to the receiver by
   itself, loses its bond or is forgotten, and the home screen says it needs to pair again.
   Bytes go to Rust, which runs the accessory (identification, MFi authentication, Wi-Fi
   credentials, start CarPlay). Turning Bluetooth off closes the server socket and every link;
   the service hears `BluetoothAdapter.ACTION_STATE_CHANGED` and listens again when Bluetooth
   is back on (trying again after 2 s, up to three times, if the stack refuses at first).
3. **Wi-Fi.** At start the app creates the network the iPhone joins:
   - Default: a Wi-Fi Direct group (`WifiP2pManager.createGroup`, Android 10+) named
     `DIRECT-xy-<receiver name>` (the `DIRECT-xy` prefix is required; the two letters are
     drawn once) with a passphrase drawn once. `WifiP2pConfig.Builder.setNetworkName` takes
     the name at each start, so a renamed receiver's next start uses the new one; a name
     typed in the Developer section stays as typed. The network's name therefore differs
     from the Bluetooth name iPhones see while pairing (the receiver name itself) only by
     Android's `DIRECT-xy-` prefix, except that a receiver name longer than 22 bytes is cut
     to fit 32, and characters other than letters, digits, spaces and hyphens are left out.
     It asks for the frequency of the device's own Wi-Fi connection when that is on 5 GHz,
     so the radio does not have to switch channels, then for the 5 GHz band, then for any
     band. The channel and interface are read back from `requestGroupInfo`. Android runs
     DHCP.
   - API 36.1 and later, opt-in in the Developer section: a local-only hotspot named after the
     receiver, without a prefix, and a WPA2 passphrase
     (`startLocalOnlyHotspotWithConfiguration`). Android does not
     tell apps the channel it ends up on, so the app asks for one 5 GHz channel and reports
     that one.
   - Neither can carry the Apple Device information element that car access points use, so
     the first time the iPhone may need the network picked by hand in its Wi-Fi settings.

   The channel (0x5703, WPA2) and the interface's IPv4 and IPv6 link-local addresses (0x4301)
   go to the iPhone over iAP2.
4. **CarPlay session.** The control server listens on port 7000 on all addresses; Android has
   no `SO_BINDTODEVICE` for apps, so connections to any address other than loopback and the
   network's own are closed on accept. `NsdManager` advertises `_airplay._tcp` and browses
   `_carplay-ctrl._tcp` for iPhones to invite.
5. **Screen.** H.264 or HEVC from the phone is converted to Annex-B in Rust and decoded by
   `MediaCodec` onto a full-screen `SurfaceView` in `CarPlayActivity`, letterboxed to the
   CarPlay screen's aspect ratio. The phone sends a key frame only when asked
   (`forceKeyFrame`), so a decoder that starts (a new surface or configuration) asks at once
   and again every 0.5 s, up to six times, until one arrives, and gets no other frame until
   then (for at most those 3 s); frames dropped because the decoder is behind ask at most
   twice a second. While a frame waits for a decoder input buffer, the decoder's output is
   still taken, as some decoders give an input buffer back only once the picture made from it
   has been taken. A key frame that still finds none free starts the decoder over with it
   rather than being dropped (it needs no earlier frame), once the decoder has taken a frame:
   one that has taken none would do no better started over, and each key frame would start it
   over again. When the surface goes, the decoder lets go of
   it before `surfaceDestroyed` returns, as `SurfaceHolder.Callback` requires. Up to two
   fingers go back as HID touch reports; Back is CarPlay's back.
6. **Audio.** The receiver offers the Wi-Fi audio table from
   `carplay_airplay::info::default_audio_formats()`: AAC-LC 48 kHz stereo for music, Opus
   (16, 24, 48 kHz mono) and 16-bit PCM for calls, Siri, alerts and the rest. PCM goes to
   `AudioTrack` (byte-swapped to little-endian in Rust); AAC-LC and Opus go through
   `MediaCodec` with codec-specific data built in Rust.

   Each stream plays a little behind the network, by a cushion that adapts to the link, with
   the Linux receiver's logic (`carplay_media::playout`): music 120 to 750 ms, calls and Siri
   40 to 80 ms, other audio 60 to 250 ms, never more than the latency the phone set in SETUP.
   Rust keeps one `Playout` per stream (`playout.rs`); the app's audio thread asks it twice per
   packet over JNI. Before decoding, `playoutAdmit` with the RTP timestamp, which Rust passes
   with every packet, skips old and duplicate packets. After decoding (the timestamp rides
   through `MediaCodec` as the presentation time), `playoutPacket` with the 16-bit PCM and the
   audio still in the `AudioTrack` (frames written less the playback head) answers write it,
   write this much silence first, or drop it. Rust judges silence from the PCM. The track
   buffer holds the largest cushion plus the playout's margin; since a streaming track starts
   only when its start threshold is reached (the whole buffer by default), the threshold is
   lowered to the smallest cushion on Android 12 and later, and on 10 and 11 the buffer is held
   at that size until playback starts. When a stream closes, Rust logs its cushion, jitter,
   underruns, drops and concealed time, as on Linux.

   Rust does the deciding so the app reuses the tested Linux logic unchanged instead of a
   Kotlin copy, and the per-packet cost is two JNI calls of a few microseconds about 50 times a
   second per stream. Decoding stays with `MediaCodec`, which is where the PCM is, so the
   decision cannot happen before it.
7. **Microphone.** The iPhone uses one format for both directions of a stream, and over Wi-Fi
   it picks Opus: 48 kHz for calls, 24 kHz for Siri. The app captures mono with `AudioRecord`
   at the stream's rate in 20 ms pieces, encodes each with `MediaCodec`'s Opus encoder
   (32 kbit/s at 16 kHz, 48 kbit/s at 24 kHz, 64 kbit/s at 48 kHz, as on Linux; codec-config buffers are dropped), and
   Rust sends one Opus packet per RTP packet with the timestamp stepping 320, 480 or 960, the
   stream's own rate divided by 50. If the device has no Opus encoder, the app logs that the
   iPhone will not hear the microphone. PCM streams get big-endian PCM in packets of at most
   1200 bytes (20 ms, or 10 ms for 48 kHz mono), as on Linux.
8. **Android in CarPlay.** The CarPlay dock shows a host-app icon labelled "Android".
   Tapping it takes the screen back for Android and shows the launcher. Opening the app then
   shows its home screen with "CarPlay is running", Back to CarPlay and Disconnect, as the
   Linux receiver does after its dock icon (`Media::publish`: `in_front` is false while the
   host screen is open). The phone may tear its picture down while it does not have the
   screen (a screen `TEARDOWN`); the home screen follows Android having the screen, not the
   picture, so it does not fall back to "Starting CarPlay". Back to CarPlay, the
   notification's Back to CarPlay, or CarPlay's card in Recents return the screen to the phone
   (`changeModes`, `requestUI`, `forceKeyFrame`); a phone that tore its picture down sets it
   up again, and the new decoder asks for a key frame.
9. **Phone reports.** Now Playing, route guidance, calls and the rest of what the phone
   reports over iAP2 are merged in Rust (`crates/carplay-metadata`, shared with the Linux
   receiver) into one JSON document. The Log screen's "Phone reports" lists it; the notification shows the
   track and the album artwork.

The screen size comes from the device's largest window in landscape, at most 1920 x 1080,
and the physical size from its `xdpi`/`ydpi`. Settings > Screen size can replace the pixel
size with a fixed one.

## Head units

Aftermarket head units run Android 10 to 13 on landscape screens that are wide and short,
often without Google services, on slow chips, and boot straight into their own launcher.

**Layout.** Both activities are landscape only. The home screen is laid out for 800 x 480
points and scaled to the view, so a 1024 x 600 screen gets 1.25 pixels per point and a
1280 x 720 or 1920 x 720 screen 1.5. `carplay-ui`'s tests check that every page fits inside
the screen less 5 % on each side, with every control at least 56 points tall, at 800 x 480,
819.2 x 480 (1024 x 600), 853.3 x 480 (1280 x 720), 1280 x 480 and 480 x 800 points, and that
the arrow keys reach every control.

**Appearance.** The home screen, the Device report and CarPlay's night mode follow Android's
dark theme setting. Units without one report it as off, so they are light.

**CarPlay screen size.** Measured as above. Head units often report a density that does not
match the panel, which makes CarPlay's icons and text too big or too small; the app sends what
Android reports. Settings > Screen size offers the measured size (Automatic) or a fixed
picture size.

| Screen (density) | CarPlay picture | Physical size sent |
|---|---|---|
| 1024 x 600 (160 dpi) | 1024 x 600 | 163 x 95 mm, 7.4 in |
| 1280 x 720 (160 dpi) | 1280 x 720 | 203 x 114 mm, 9.2 in |
| 1280 x 720 (240 dpi) | 1280 x 720 | 135 x 76 mm, 6.1 in |
| 1280 x 480 (160 dpi) | 1280 x 480 | 203 x 76 mm, 8.5 in |
| 1920 x 720 (240 dpi) | 1920 x 720 | 203 x 76 mm, 8.5 in |
| 2000 x 1200 (240 dpi) | 1800 x 1080 (scaled to fit 1080 high, same shape) | 212 x 127 mm, 9.7 in |

`config.rs` tests every row but 1280 x 720 at 240 dpi, which the API 30 emulator showed. Its
configuration also takes a diagonal or millimetres in place of the measured physical size
(tested with a 1024 x 600 unit that claims 240 dpi); the app sets neither. The
CarPlay view letterboxes the picture to its own aspect ratio when a fixed pixel size is set.

**Start at power-on.** On head units (not TVs) the receiver starts from `BOOT_COMPLETED` once
the app has been opened, unless the user closed the app since (see
[Closing the app](#closing-the-app)). An update (`MY_PACKAGE_REPLACED`) ends the old app's
process, the receiver with it; on head units and TVs alike the new one starts the receiver again
from the background if it was running then and the user had not closed the app (`Revival`
records that it runs, from its start until it stops; a boot clears that, so a TV that was turned
off and on does not start it at the next update). Android never sends `BOOT_COMPLETED` to an app that has not been
opened since it was installed or force-stopped, and units that sleep with the ignition instead
of shutting down do not boot again (a receiver that was running keeps running unless Android
stopped it). What Android allows a service started at boot, as seen on the emulator:

| Android | Foreground service from `BOOT_COMPLETED` | Microphone | Wi-Fi Direct group |
|---|---|---|---|
| 10 (API 29, image without Google services) | Allowed (connected device, media playback) | No such service type before 11 | Refused: `WifiPermissionsUtil: UID ... has no location permission`. With "location all the time" granted it was created from the background |
| 11 (API 30) | Allowed with all three types, but Android logs "Foreground service started from background can not have location/camera/microphone access" | Not usable until a screen of the app comes up | As on 10 |
| 16 (API 36) | Allowed; the microphone type throws `SecurityException`, so it runs as connected device and media playback | Added (types `0x92`) when a screen of the app comes up | Created at boot (`NEARBY_WIFI_DEVICES` needs no location) |

Android 12 and 13 images were not run. Android 10 to 12 check location access for Wi-Fi
Direct and 13 and later check `NEARBY_WIFI_DEVICES`, so 12 should behave like 10 and 11 and 13
like 16 there. What the app does about it:

- It asks for its foreground service types in turn (all, then connected device and media
  playback, then connected device) and logs which it got. When one of its screens comes to the
  foreground it asks again, so the microphone type follows once CarPlay or the app is shown.
- If the Wi-Fi network fails after a start at boot, it starts again after 15, 30 and 60 s
  (Wi-Fi may still be turning on), and again when a screen of the app comes up, each time only
  while no phone is connecting.
- On Android 10 to 12 without "Location access all the time" (`ACCESS_BACKGROUND_LOCATION`,
  requested only up to API 32), the home screen shows "CarPlay can’t start its Wi-Fi at
  power-on", and Fix asks for it.

**After the process ends.** Android may end the app's process while the receiver runs, to
free memory or after a crash. The service is sticky (`START_STICKY`), so Android starts it again
by itself, with no intent, and the receiver starts again from the background as after an update
(`ReceiverService.revive`, `Revival`). It stays stopped when the user had closed the app, when a
runtime permission it had at its start (or was granted while it ran) is no longer granted
(Android ends the app's process when one is revoked), and once it has been started this way 3
times within 10 minutes, so a receiver that crashes at each start is not started over and over;
opening a screen of the app starts it as usual and forgets those starts. Android waits before
starting a sticky service again: 1 s, and 4 s, then 16 s when it ended again within a minute
or so of the last start (API 36 emulator).

**Opening by itself.** When the phone's picture starts, the CarPlay view comes up full screen:
from the app's own screens always, and over other apps (the launcher, navigation) only with
"Display over other apps" (`SYSTEM_ALERT_WINDOW`). Android 10 and later drop activity starts
from the background otherwise. While it is missing the home screen shows "CarPlay can’t open
by itself", and Fix opens Android's page for it. Without it a high-priority notification with
a full-screen intent offers CarPlay; the full-screen intent opens CarPlay only while the screen
is off, otherwise Android shows the notification on top. CarPlay runs in its
own task, so opening the app from the launcher or Recents while the phone's picture runs
brings the CarPlay view forward from the app's home screen. Not when the user gave the screen to
Android with the dock's icon or a held Back: then the home screen stays, with Back to CarPlay
(the user chose Android, and the Linux receiver does the same), and neither the phone setting
its picture up again nor the notification's body takes the screen back. When the phone
disconnects, the CarPlay view closes
and Android shows what was there before: the launcher when CarPlay came up by itself, the
app's home screen when it was opened from there.

## TVs

The same APK installs on Android TV and Google TV.
It declares leanback and touch as not required, appears in the TV launcher with a 320 x 180
banner, and carries the native library for arm64-v8a, armeabi-v7a (many TV sets run 32-bit
userspace) and x86_64. On a device with `FEATURE_LEANBACK` the defaults change: the home network instead of
Wi-Fi Direct, the remote as the CarPlay knob, and no microphone on Fire TV.

**Network, with nothing to set up.** There is no network-type choice. Head units
create their own network (Wi-Fi Direct, or the local-only hotspot); a TV sends the iPhone to
the home network it is on, over Wi-Fi or Ethernet (`SharedNetwork.kt`, `shared.rs`, with the
Linux receiver's rules from `carplay_iap2::shared_network`). What Android shows of that
network, and how the rest is found:

- The name. Android 12 and later hide it from apps without location access. On Android TV over
  Wi-Fi the app asks for location once, and only then; it reads the name through the
  deprecated `WifiManager.getConnectionInfo()`, because the `WifiInfo` in
  `getNetworkCapabilities()` stays redacted. Fire TV is not asked for location, and Ethernet
  has no name to read.
- The password. Android never gives it to apps.
- What is missing, the receiver asks the iPhone for over Bluetooth (iAP2 0x5700); iOS asks its
  user first. When the iPhone declines, does not answer within 5 s, has nothing to share, or
  names a network that cannot be used, the TV asks the user once: the name where it is unknown,
  and the password with Skip. Skip sends the name with an empty password. Whatever is typed
  reaches the iPhone that is waiting at once, through `Native.sharedSettings`.
- The answer is kept: what the iPhone shared or the user typed is stored with the network it
  belongs to, so later starts ask neither. On another network it does not apply, and the
  iPhone is asked again. An answer from the iPhone is forgotten if the iPhone then does not
  connect over that network within 10 s, as on Linux; what the user typed is kept.
- Networks that cannot work whatever the iPhone says (open, WEP, WPA3 only, Enterprise) are
  refused when the receiver starts, with the reason; the password is not asked for them.
- Nothing is advertised over Bonjour on the home network. If the iPhone does not connect
  within 10 s of being sent there, the home screen says so (routers that keep devices apart,
  guest networks).

The Device report shows the network. In debuggable builds only, a Developer section at its
end sets the network mode, the Wi-Fi Direct name and password, the input mode, what Left and
Right do, and the detailed log.

**The remote.** The D-pad and OK play the CarPlay knob through `carplay_airplay::knob::KnobMapper`:
Up and Down tilt, Left and Right turn it (or tilt, with Developer > Left and right), OK
selects, Back goes back, Menu goes home, channel and page keys turn. Holding Back for 0.8 s
shows the receiver's own screen; on Android 16 Back arrives through the predictive-back
callback, not `onKeyDown`. Play/pause, next, previous, fast-forward and rewind are media keys,
and Search is Siri. Home and the assistant key never reach apps. On the home screen the D-pad
moves `carplay-ui`'s focus ring and OK presses; each page puts the focus on its main control
first. The Device report, the Log and the home-network dialog move a 3 dp focus ring, and their
text fields let Up and Down leave them (Compose keeps them otherwise, even from a remote).
Compose scrolls a page only to an element that takes the focus, so each line of the Device
report takes it, and Up and Down scroll the Log and Phone reports (Up at the top goes back to
the top bar).

**No microphone.** When the device has none or Android refuses access,
the uplink still runs and sends silence at the stream's rate, so calls and Siri open.

**Decoders.** `DecoderQuirks.kt` does not set `KEY_LOW_LATENCY` on Amlogic HEVC decoders,
which then show about a frame a second, and sets their `vendor.low-latency.enable`;
MediaTek decoders get `vdec-lowlatency`.

**Device report.** Settings > Device report lists what the device offers the receiver:
ABIs, network and how the last start found the name and password (the iPhone, Android's
WifiInfo, typed, or skipped), what came of asking the iPhone, decoders with their
low-latency support, audio, Bluetooth and the display. It can test Wi-Fi Direct and save
everything to a text file.

## Pairing a new iPhone

**The device's Bluetooth name.** The device keeps its own name. While a new iPhone pairs, the
app renames it to the receiver name (`BluetoothAdapter.setName`), so the iPhone's Bluetooth list
and pairing prompt show that name; CarPlay shows the receiver name in any case, because it goes
to the iPhone inside iAP2 identification and `/info`. The window closes, and the old name comes
back, when a phone that bonded inside it completes iAP2 identification, after 3 minutes, or
when the receiver stops. The old name is saved before renaming; if the app dies with the window
open, the next start of the app or the receiver puts it back. If the user renamed the device
meanwhile, that name stays. If Android refuses the new name, nothing is renamed, the log says
which name the iPhone will list, and the home screen's pairing steps ("Tap “…” under Available
Cars") give the device's own Bluetooth name instead of the receiver name (`HomeModel`
`pairing_name`); the title keeps the receiver name, which CarPlay shows once paired.

**Making the device visible.** Android lets an app make the device discoverable only through
its own dialog (`ACTION_REQUEST_DISCOVERABLE`), so "Pair a new iPhone" asks for 180 s, the
pairing window's length, and opens the window when the user allows it. The iPhone lists the
device under Settings > General > CarPlay or Settings > Bluetooth and starts the bond; once
bonded, the app dials the iPhone's iAP2 service. On Android 12 and later "Pair a new iPhone"
first asks for Nearby devices (`BLUETOOTH_CONNECT`, `BLUETOOTH_SCAN`, `BLUETOOTH_ADVERTISE`)
if it is missing. Where Android has no such dialog, a message says so and Android's Bluetooth
settings open, to pair from there.

**Pairing over Wi-Fi.** CarPlay's own pairing, over Wi-Fi after the bond, follows the window
(`Native.pairingWindow`): an iPhone the receiver has no CarPlay pairing for is stored only
while the window is open and for 60 s after it closes, and for 60 s after such a phone
completes iAP2 identification, which covers a phone paired in Android's Bluetooth settings
with no window open. At most 16 are stored. Only a stored iPhone gets a CarPlay session, so
on a TV's home network, where everyone can reach port 7000 and the pairing code is the fixed
`3939`, the others get no screen, sound, microphone or touch input.

**Confirming the code.** An iPhone pairs by numeric comparison, and both devices ask their
user to confirm the code: the iPhone, and Android's own dialog (or a notification, when AOSP
Settings' `LocalBluetoothPreferences.shouldShowDialogInForeground` finds no reason for a
dialog). The app cannot confirm for the user: `BluetoothDevice.setPairingConfirmation` needs
`BLUETOOTH_PRIVILEGED`. The Linux receiver's agent confirms at once (`carplay-bluetooth`
`agent.rs`), so there the iPhone always confirms last. Here the user may confirm on the iPhone
first; Android's dialog then waits (it closes only on a bond state of bonded or none, or a
pairing cancel: AOSP Settings `BluetoothPairingDialog`), the app hears nothing of the iPhone's
answer, and Android's Bluetooth stack answers no by itself 35 s after the dialog appeared
(`BTM_SEC_TIMEOUT_VALUE` in `bt_target.h`, `btm_sec_pairing_timeout`). A tablet showed the
pairing left unfinished when the iPhone confirmed first. What the app does
(`Bonding`, from `ACTION_PAIRING_REQUEST` and `ACTION_BOND_STATE_CHANGED`):

- The code card says to tap *Pair* on this device first, then on the iPhone (`carplay-ui`
  `HomeModel::confirm_code_here`).
- While a pairing is under way (bonding, or a code waiting; at most 60 s without news from
  Android) the receiver calls no phone: neither Rust's calls every 15 s nor the call after
  another phone's bond page the radio during it. The pairing window does not close and the
  device keeps the name the iPhone is pairing with; a bond that comes after the deadline keeps
  the window open 30 s more for the iPhone to talk iAP2. A start again for the Wi-Fi network
  waits for it.
- Once bonded, the receiver calls the iPhone's iAP2 service 3, 10 and 20 s after the bond
  broadcast while no phone is connected (AOSP's `BondStateMachine` already holds that
  broadcast up to 3 s for SDP), in case the iPhone gave up its own connection while the code
  waited here.
- A pairing request while the pairing window is open never stops the receiver calling that
  phone (`DialGuard`): it is the pairing the user is doing, or a call right after the bond that
  found the iPhone without it, which confirming the new code mends.
- A pairing that ends without a bond (none after bonding, with Android's hidden
  `EXTRA_UNBOND_REASON`, logged) puts "Pairing with “…” didn’t finish" on the home screen: on
  the iPhone, Settings > Bluetooth, the info button next to the device, *Forget This Device*
  (Apple's steps for unpairing an accessory), then pair again, tapping *Pair* here first. The
  iPhone may hold a pairing Android dropped. It goes when another pairing starts or succeeds,
  an iPhone completes identification, or "Pair a new iPhone" is pressed.

**The Bluetooth address phones are given.** iAP2 identification (Bluetooth transport
component) and `/info` (`bluetoothIDs`) carry this device's Bluetooth address, which Android
hides from apps (`getAddress()` returns `02:00:00:00:00:00`). The receiver sends the real
address when Android reveals it: `getAddress()` on privileged or platform-signed images, or the
hidden `BLUETOOTH_ADDRESS_CHANGED` broadcast that Android 12 to 15 send when Bluetooth turns on
(the service listens for it while it runs, with `BLUETOOTH_CONNECT`). Otherwise it sends a
pseudo-address: the first 6 bytes of a SHA-256 of the receiver's long-term public key, made
locally administered and unicast. The address is stored in `state.toml` the first time and
logged as `bluetooth address: real` or `pseudo`. A real address replaces the stored one only
while no iPhone has paired or connected over Bluetooth (forgetting every iPhone, so that no
CarPlay pairing key is left, resets that), so an iPhone never sees two addresses for one
receiver.

## What has been tested

The app has run CarPlay with an iPhone on one Android tablet. Everything below ran on the
Android emulator: API 29, 30, 31, 35 and 36, in phone, tablet, head-unit and TV profiles, light
and dark, with the simulated iPhones in `crates/carplay-sim` and `crates/carplay-android/examples`.

- The build: the APK with the library for arm64-v8a and x86_64, and `./gradlew lintDebug` with
  no errors.
- A whole session with the simulated iPhone: pair-setup, pair-verify, MFi auth-setup, session
  and screen SETUP, the iAP2 bootstrap over the session tunnel (with the Wi-Fi Direct network's
  name and channel), RECORD and TEARDOWN.
- Video and touch: H.264 full screen, with touches mapped to the phone's coordinates. A decoder
  that starts mid-stream waits for a key frame; one that falls behind recovers with the key
  frame it asks for, or starts over with the next one.
- The microphone: Opus at 48 and 24 kHz and PCM at 16 kHz in 20 ms packets, silence on those
  streams with the microphone denied, and Android's Opus encoder at 16, 24 and 48 kHz
  (`MicrophoneTest`, `./gradlew connectedDebugAndroidTest`).
- Audio playout on a simulated bad link, AAC-LC for music and Opus for a call: the cushion grows
  at a stall and shrinks again, and lost packets are filled with silence. A call's 80 ms limit
  does not ride out stalls of 250 ms. The emulators ran without audio, so nothing was heard.
- Starting the receiver and taking it down (the Wi-Fi Direct group, Bluetooth and Bonjour), and
  settings kept across a force-stop.
- Start at power-on (API 29, 30 and 36), after an update, and after Android ended the app's
  process (API 29, 30, 31, 35 and 36), with the limit of 3 starts in 10 minutes and a revoked
  permission.
- CarPlay opening by itself over the launcher with "Display over other apps" (API 29 and 36),
  and the notification without it.
- Closing the app with Quit or by removing its last card from Recents; Home and the launcher
  icon bringing CarPlay back; the dock's Android icon and Back to CarPlay, on a tablet and a
  TV.
- The home screen on a 1024 x 600 head unit (touch and a keyboard) and a 1920 x 1080 TV (D-pad
  only): the first start and its permissions, Fix, Pair a new iPhone with Android's dialog and
  the renamed device, Settings > Name with the Wi-Fi Direct group following it, the Device
  report and Log, Bluetooth turned off and on, and the TV's wording.
- Pairing with a second emulator as the phone (it is not an iPhone and talks no iAP2): the
  pairing window, the device's name coming back after a timeout or a force-stop, a code
  confirmed on the phone first, and the calls to the new bond.
- The Bluetooth address: the pseudo-address kept across restarts, and the real one from
  `BLUETOOTH_ADDRESS_CHANGED` (API 35).
- TVs over Ethernet (API 36) and Wi-Fi (API 31): the launcher banner, location asked once, an
  open network refused, the home-network dialog, Nearby devices allowed while the receiver
  runs, Android's location setting off in Wi-Fi Direct mode, and the D-pad as CarPlay's knob.

On the host, `cargo test -p carplay-android` covers the pieces that do not need Android
(configuration, the display mode, Annex-B, audio and microphone formats, the playout glue, touch
mapping, pairing state and the pseudo-address, metadata, the iAP2 byte pump, and the accessory
against the simulated iPhone for the home network), and its `home.rs` tests drive `carplay-ui`
through the host. The JVM tests (`./gradlew testDebugUnitTest`) are listed under
[Layout](#layout); `PlayoutFramesTest` also covers the app's frame arithmetic.

## What has not been tested

- A real head unit: units that sleep with the ignition, vendor launchers, firmware that hides
  Android's Bluetooth or overlay settings, and Bluetooth modules that Android's Bluetooth API
  does not see.
- A real TV: Fire TV, a remote's own key codes, Amlogic and MediaTek decoders, overscan, a real
  home router, and the armeabi-v7a library (built, never run; the TV emulator images are arm64
  only).
- Android 12, 13 and 14; Android 15 ran only the pairing and address checks.
- The home screen on Android 10 to 13, on head-unit screens of 1280 x 720 and wider, and on a
  device without Bluetooth or without Android's discoverable dialog (`carplay-ui`'s tests check
  the layout at those sizes).
- With an iPhone, beyond the one tablet session, which was not measured: the microphone with
  real streams, HEVC, and Android's Opus encoder (apps cannot choose its application mode or
  complexity, only the bit rate); a pseudo Bluetooth address in identification; joining a Wi-Fi
  Direct group or local-only hotspot without Apple's information element, or a group renamed
  since it last joined; reconnecting after Bluetooth is turned off and on; and on TVs, its
  answer to 0x5700, which 0x5701 layout it sends, and joining with an empty password.
- On a tablet with an iPhone: whether the pairing request a call to a paired iPhone can cause is
  the prompt the tablet showed, and whether `DialGuard` catches it; whether the iPhone tears its
  picture down after the dock's Android icon and sets it up again on Back to CarPlay; and what
  leaves a pairing unfinished when the code is confirmed on the iPhone first, and whether the
  home screen's steps mend it.
- Real Wi-Fi hardware: 5 GHz placement, the station-frequency choice and throughput. The
  local-only hotspot has not run at all.
- Playout on real audio hardware and a real bad link: how coarsely a unit's `AudioTrack`
  playback head moves, and whether its decoder adds jitter of its own.
- Forget and Disconnect with a real bond (`removeBond` is hidden API), and a refused Bluetooth
  rename.

## Known limits

- Android does not give apps the device's Bluetooth address; without it phones get a
  pseudo-address (see [Pairing a new iPhone](#pairing-a-new-iphone)). Whether iPhones mind is
  not known.
- An address that arrives by `BLUETOOTH_ADDRESS_CHANGED` is used from the receiver's next
  start, not the running one.
- The CarPlay device ID is the Wi-Fi Direct interface's MAC when Android reveals it, else a
  random locally administered address kept in the app's files.
- Home and Recents cannot be intercepted; they leave CarPlay running in the background, and
  opening the app again shows it. Removing the app's last card from Recents stops it.
- Display cutouts and rounded corners are not reported to the phone as safe areas.
- Audio focus is not requested.
- With a 2.4 GHz network Apple recommends Bluetooth be off during the session; the app keeps it
  on.

## JNI surface

`Native.kt` lists every call into Rust (`start`, `stop`, `bluetoothOpened/Data/Closed`,
`phoneFound`, `touch`, `key`, `knob`, `knobRelease`, `microphone`, `returnToCarPlay`,
`requestKeyFrame`, `setNightMode`, `forgetPhone`, `disconnect`, `knownPhones`,
`displayMode`, `sharedNetwork`, `sharedSettings`, `version`, `setLanguage`, `text`,
`playoutOpen/Device/Admit/Packet/Close`, and for the home screen `homeModel`,
`homeSurfaceCreated`, `homeSurfaceChanged`, `homeDraw`, `homeTouch`, `homeKey`, `homeReset`,
`homePhysicalKeyboard`) and the
`NativeCallbacks` interface Rust calls back (`onEvent` with JSON control events,
`onLog`, `onVideoConfig`, `onVideoFrame`, `onAudioOpen`, `onAudio`, `onBluetoothWrite`,
`onArtwork`). Callbacks arrive on four Rust-owned threads: control events, video, audio and
logs. `homeSurfaceCreated`, `homeSurfaceChanged` and `homeDraw` run on `HomeView`'s GL
thread, which owns the GL context; the other `home*` calls come from the main thread and take
effect at the next frame.

## Testing with a simulated iPhone

```sh
export ANDROID_NDK_HOME=$ANDROID_HOME/ndk/29.0.14206865
cargo ndk -t arm64-v8a -P 29 build -p carplay-sim --example phone --release
adb push target/aarch64-linux-android/release/examples/phone /data/local/tmp/
# Start the receiver in the app, then:
adb shell /data/local/tmp/phone 127.0.0.1:7000
```

`crates/carplay-android/examples/screen_phone.rs` and `mic_phone.rs` have the commands for the
video and microphone tests. The encoder tests run on a connected device or emulator with
`./gradlew connectedDebugAndroidTest`.
