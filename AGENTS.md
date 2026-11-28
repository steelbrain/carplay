# AGENTS.md: guidance for AI agents working in this repository

If AGENTS.local.md exists, read it first: it holds this machine's operating rules and the
identity authorization.

This repository is `carplay`, a wireless CarPlay receiver for three platforms from one Rust
workspace: Linux (desktop or kiosk, the `carplay` binary), Android (head units, phones and
tablets) and Android TV (the same APK). The MFi authentication iPhones require is done in
software, with an identity embedded at build time; no MFi chip or dongle is used at run time.
Users start at `README.md`; the documentation index is `docs/README.md`.

## Layout

- `crates/carplay-mfi`: software MFi coprocessor (the identity embedded at build time,
  challenge signing)
- `crates/carplay-iap2`: sans-IO iAP2 link layer, control session, accessory state machine,
  the computer's-network rules; a simulated device for tests
- `crates/carplay-hap`: TLV8, SRP-6a, pair-setup and pair-verify, encrypted framing
- `crates/carplay-airplay`: CarPlay control server, session, streams, HID, knob mapper
- `crates/carplay-net`: Linux access point (hostapd or wpa_supplicant), DHCP, interface
  setup, firewall, mDNS, radio country and channel
- `crates/carplay-bluetooth`: BlueZ adapter, pairing agent, iAP2 RFCOMM profile
- `crates/carplay-media`: decoding, the SDL window, audio, playout, input; the OpenGL ES
  painter for Android
- `crates/carplay-ui`: the home screen on egui for every platform; catalogs in `locales/`,
  fonts in `assets/`
- `crates/carplay-metadata`: what the phone reports besides video and audio, for Linux and
  Android
- `crates/carplay`: the Linux binary (configuration, CLI, `check`, `setup`, orchestration,
  the browser preview)
- `crates/carplay-android`: the Android app's native library behind JNI
- `crates/carplay-sim`: simulated iPhone for the integration tests
- `crates/carplay-notices`: the third-party notices file for a release binary
- `android/`: the Kotlin app (`app/src/main/java/rs/carplay/receiver/`, JVM tests in
  `app/src/test/`, device tests in `app/src/androidTest/`); `docs/android.md` describes it
- `packaging/`: the single-file Linux release (`build-release.sh`, its container, the boot
  unit)
- `identities/dev-identity/`: the public, self-signed development identity; everything else
  under `identities/` is git-ignored
- `docs/`: user and developer documentation, and `docs/design/ui.md` (look, copy,
  languages)

## Quality bar

Before every commit that touches code:

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`

All three must pass on Linux. The portable crates also build and test on macOS; on macOS run
the Linux checks in a Linux container or on a Linux host (AGENTS.local.md names this
machine's). When `android/` or `crates/carplay-android` changes, also
`cargo test -p carplay-android` and, in `android/`, `./gradlew testDebugUnitTest lintDebug`
(`assembleDebug` builds the native library for every ABI). CI is described in
`docs/ci.md`.

Code rules:

- Protocol code is sans-IO where practical and unit-tested with byte-exact vectors.
- Libraries use `thiserror`; `anyhow` only in the binaries (`carplay`, `carplay-notices`)
  and the Android native library (`carplay-android`). No `unwrap()` on data from the network.
- `unsafe` blocks only in `carplay-media`'s FFI (SDL, FFmpeg, Opus, OpenGL ES), each with a
  `// SAFETY:` comment. `carplay-android`'s JNI bridge allows `unsafe_code` only for
  `#[unsafe(no_mangle)]` exports and has no `unsafe` blocks.
- A claim in a doc or a code comment matches what the code does, and a doc path named in
  a code comment names a file that exists.

## Localization

The receiver's screens speak English, 简体中文, Français, Italiano, 日本語, Português
(Brasil), Русский and Español. `docs/design/ui.md` section 3 is the reference.

- Every word on the home screen is a message in `crates/carplay-ui/locales/en.toml`, and code
  names it by key, never by English text. The tests fail when the code names a key en.toml
  lacks, or en.toml has a key no code names. The Android app uses the same catalogs: it
  sends catalog keys for what it puts on the home screen, and asks Rust for the words of its
  own pages, toasts and notifications (`Native.text`).
- `en.toml` is the source. Its header is the translators' guide; a comment above a message
  says where it shows and anything a translator needs. Add one with every new message.
- One sentence per message. Placeholders (`{name}`, `{count}`) are only for values that
  stay as they are in every language; never put a word into a sentence.
- A sentence that names the device has a message per device, `.car` and `.tv`, always as a
  pair (`every_message_for_a_car_has_one_for_a_tv`).
- A counted number is a plural message, `{ one = "…", other = "…" }`, with the CLDR
  categories each language uses.
- `*text*` is semibold, for the iPhone's own labels, which each catalog writes as iOS shows
  them in that language.
- After changing `en.toml`, run `cargo test -p carplay-ui --lib -- --ignored sync_catalogs`:
  it carries new and removed keys into every other catalog and keeps translations. A new
  message then shows in English there until translated; `cargo test -p carplay-ui` lists
  the untranslated ones.
- After `zh-Hans.toml` or `ja.toml` changes, run `crates/carplay-ui/assets/subset-fonts.sh`;
  `the_embedded_fonts_draw_every_character_of_every_catalog` fails until the cut-down Noto
  fonts have every character.
- The log, terminal output and the technical text under Details stay in English.

## Copy and design

`docs/design/ui.md` holds the look and the copy rules for the screens (section 2) and every
language (section 3.3). In docs and on screen: plain, specific sentences that can be
checked against the code; say what happened, then what to do; no slogans, no "seamless",
"effortless" or "just works", no exclamation marks. iPhone screens and buttons are named
exactly as iOS labels them. Screenshots come from
`crates/carplay-media/examples/home_shots.rs`, never from Apple's CarPlay UI.

## Changelog

`CHANGELOG.md` says what changes for users in each release. Keep it current:

- In the same commit as any change a user would notice (a feature, a fix, a changed
  behaviour, requirement or default, a new language), add an entry under "Unreleased".
  Refactors, tests, CI and changes to the docs alone stay out.
- One plain sentence per entry: what changed for the user, on which platform, following the
  copy rules below. No commit hashes or internal names.
- Cutting a release: rename "Unreleased" to the version and date (`## 0.2.0 (YYYY-MM-DD)`)
  and put a new empty "Unreleased" above it; raise `version` under `[workspace.package]` in
  `Cargo.toml`, and `versionName` and `versionCode` in `android/app/build.gradle.kts` (an
  APK updates an installed app only with a higher `versionCode`); commit, then tag
  `v<version>` (`docs/ci.md`).

## Git

- Work on branch `development` or a branch off it. Never commit to, merge into or push
  `master` directly; the owner's order to push goes through the lead agent.
- No merge commits: rebase a branch onto its target, then fast-forward the target
  (`git merge --ff-only`).
- Never commit key material, captures (`*.pcap`) or builds that carry a real identity.

## The MFi identity

The identity is a certificate (`certificate.p7b`) and its private key (`identity.pk8`);
`docs/building.md` describes how a build embeds it.

- Never commit it. `.gitignore` covers `identities/` (except the development identity) and
  the key file extensions.
- Never transmit it off the device or to any third party: no web requests, pastebins,
  external APIs or uploads. Signing happens locally, in process. Copying it to the owner's
  own build machines over SSH for a build or a test is fine; keep it mode 0600 there and
  delete it afterwards where AGENTS.local.md says so.
- The one exception is CI, as `docs/ci.md` describes: the identity is stored in the
  repository's GitHub Actions secrets (`MFI_CERTIFICATE_P7B`, `MFI_IDENTITY_PK8`), which
  only the release workflow reads, on a `v*` tag. The owner sets those secrets; agents never
  upload them, and never print or copy them out of a workflow.
- A binary or APK built with a real identity contains the private key: keep it mode 700,
  and never publish or commit it. The release workflow attaches such an APK to a GitHub
  release; `docs/ci.md` says to delete those releases before the repository is made public
  or shared beyond what the identity's licence covers.

## Third parties

Keep web searches and other outside requests generic: never include hostnames, paths,
usernames, the owner's identity or what this project is for. Key material never leaves the
machine.
