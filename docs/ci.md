# CI and releases

Two GitHub Actions workflows in `.github/workflows/`.

> **Warning.** A release's APK and Linux binaries contain the MFi identity's private key
> (in the APK's `lib/*/libcarplay_android.so`), and anyone who has one of those files can
> extract it. A release asset can be downloaded by anyone who can read this repository.
> **If the repository is ever made public, or shared with someone the identity's licence
> does not cover, delete the releases first** (`gh release list`, then
> `gh release delete <tag> --yes` for each). The release workflow's artifacts expire after
> a day.

## `ci.yml`: every push and pull request

Runs on a push to any branch and on pull requests. It reads no secrets; every build in it
embeds the public development identity (`CARPLAY_EMBED_IDENTITY_DIR` is unset and
`identities/offline-mfi/` is git-ignored, so `crates/carplay-mfi/build.rs` takes
`identities/dev-identity/`).

| Job | What it runs |
|---|---|
| `lint` | In `rust:1.100.0-trixie` with the Linux system libraries: `cargo fmt --all --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings`. Clippy is the workspace's compile check, including the Linux-only crates. |
| `android` | JDK 21, the SDK platform and NDK from `android/app/build.gradle.kts`, Rust 1.100.0 with the three Android targets and cargo-ndk 4.1.2, then `./gradlew assembleDebug lintDebug -Pcarplay.rustProfile=debug`. The library is built with Rust's dev profile (`CARGO_PROFILE_DEV_DEBUG=0`, no debug info): the same code as a release build, in less time. On failure the lint report is attached to the run. |
| `translations` | In `rust:1.100.0-trixie`: `cargo test --locked -p carplay-ui` (keys, placeholders, plural forms, glyphs of the CJK subsets), `cargo test -p carplay-ui --lib -- --ignored every_message_is_translated`, then `crates/carplay-ui/assets/subset-fonts.sh --install` and `sync_catalogs`, each followed by `git diff --exit-code` on the files it writes. Each check runs even when an earlier one failed. |

The font check works because the subsets are byte-for-byte reproducible from Debian trixie's
`fonts-noto-cjk` and `python3-fonttools` (the same bytes on arm64 and x86_64). If trixie
ever updates either package, the check fails until the fonts are made again with the script.

Caches (Cargo per job, Gradle) are saved only by runs on `master` and restored by every run.
A newer push to a branch cancels that branch's run in progress; on `master` every run
finishes.

## `release.yml`: a `v*` tag, or a dry run

Two build jobs run side by side; neither uses a cache, so nothing built with the key is
stored in the Actions cache. On a pushed tag `v*`:

**`android`**:

1. stops unless all six secrets below are set;
2. decodes the identity with `.github/scripts/decode-identity.sh` into
   `$RUNNER_TEMP/identity/` (mode 700, files 600), which checks that the certificate and key
   parse, that the key belongs to the certificate and that it is not the development
   identity, and sets `CARPLAY_EMBED_IDENTITY_DIR` to it;
3. decodes the keystore into `$RUNNER_TEMP/signing/` and checks the password and alias with
   `keytool`;
4. runs `./gradlew assembleRelease`: R8-shrunk, the three ABIs, Rust's release profile,
   signed with that key;
5. checks with `.github/scripts/check-identity.py` that every `libcarplay_android.so`
   embeds the supplied certificate and no part of the development identity, and with
   `apksigner` that the APK is signed by the keystore's certificate;
6. deletes both directories (also when a step failed), and uploads `carplay-<tag>.apk` and
   its `.sha256` as an artifact kept for one day.

**`linux`** (its time limit is four hours, for the image and two fat-LTO builds on two cores):

1. stops unless the two `MFI_*` secrets are set, and decodes and checks the identity as the
   `android` job does;
2. runs `packaging/build-release.sh x86_64 aarch64`, which builds the Debian 11 image
   (static FFmpeg, libopus and SDL for both architectures) and then both binaries, with
   fat LTO, the aarch64 one cross-compiled. It uses rootless podman when the runner has it
   with a range of subordinate user IDs, otherwise Docker (and then takes ownership of the
   root-owned output);
3. checks the binaries against their `.sha256`, their architectures with `file`, and with
   `check-identity.py` that each embeds the supplied certificate and no part of the
   development identity;
4. deletes the identity (also when a step failed), and uploads, as an artifact kept for one
   day (`.github/scripts/collect-linux.sh`):
   - `carplay-<tag>-linux-x86_64` and `carplay-<tag>-linux-aarch64`, each with a `.sha256`;
   - `NOTICES-x86_64.txt` and `NOTICES-aarch64.txt`, the licences of what each binary has
     built in, starting with the LGPL notice for FFmpeg;
   - `ffmpeg-<version>.tar.xz`, `opus-<version>.tar.gz` and `ffmpeg-configure-<arch>.log`,
     the source the notices point to. FFmpeg is linked statically under LGPL-2.1, which
     asks for its source next to the binary.

   The `.debug` files are not kept.

**`publish`**, the only job allowed to write to the repository, runs when both have passed.
It checks every `.sha256` and creates the GitHub release for the tag with all the files,
and notes that say which file is which. Run again, it replaces the files of the existing
release and leaves its notes alone.

**A dry run** (`gh workflow run release.yml --ref master`, or Run workflow on the Actions
page) builds the same files with the development identity, and the APK with a debug key
the runner makes, checks that every program embeds the development identity, and uploads
two artifacts kept for three days, `carplay-dryrun-<commit>-android` and
`carplay-dryrun-<commit>-linux` (`gh run download`). It reads no secrets and creates no
release. GitHub offers the button only once the workflow is on `master`.

The `android` job warns when the tag is not `v` followed by `versionName` in
`android/app/build.gradle.kts`; it does not change the version. Raise `versionName` and
`versionCode` there before tagging: Android installs an update only over a lower `versionCode`.

## Secrets

Set them from the repository's checkout on the Mac. Piping the value keeps it out of the
command line:

```sh
base64 -i identities/offline-mfi/certificate.p7b | gh secret set MFI_CERTIFICATE_P7B
base64 -i identities/offline-mfi/identity.pk8 | gh secret set MFI_IDENTITY_PK8
base64 -i /path/to/release.keystore | gh secret set ANDROID_KEYSTORE
gh secret set ANDROID_KEYSTORE_PASSWORD   # prompts for the value
gh secret set ANDROID_KEY_ALIAS           # prompts
gh secret set ANDROID_KEY_PASSWORD        # prompts
gh secret list                            # names and dates only
```

The `MFI_*` secrets go into the APK and the Linux binaries; the `ANDROID_*` ones only sign
the APK. The signing key decides which installs a release APK can update: Android installs
an update only when it is signed with the same key as the installed app. Choose one:

- **A new release key.** Its APKs cannot update the debug builds installed now; uninstall
  those once. Keep a backup of the file and its password: without them no later APK can
  update the installed app.

  ```sh
  keytool -genkeypair -keystore ~/carplay-release.keystore -alias carplay \
    -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=CarPlay receiver"
  ```

  The keystore is PKCS12, which has one password for the store and the key, so
  `ANDROID_KEY_PASSWORD` is the same as `ANDROID_KEYSTORE_PASSWORD`; `ANDROID_KEY_ALIAS` is
  `carplay`.
- **The Mac's debug key**, `~/.android/debug.keystore` (password `android`, alias
  `androiddebugkey`, key password `android`). Release APKs then update the debug builds
  already installed on the tablet, and debug builds from the Mac update a release install.
  The passwords of a debug key are public, so the file itself is the only thing that
  protects it.

The same settings sign a local release build: set `CARPLAY_SIGNING_STORE_FILE` (an absolute
path), `CARPLAY_SIGNING_STORE_PASSWORD`, `CARPLAY_SIGNING_KEY_ALIAS` and
`CARPLAY_SIGNING_KEY_PASSWORD`, or the Gradle properties `carplay.signing.storeFile`,
`storePassword`, `keyAlias` and `keyPassword` (for example in `~/.gradle/gradle.properties`).
With none of them, `assembleRelease` signs with the debug key as before; with only some, the
build stops and names the missing ones.

## Cutting a release

First move the entries under Unreleased in `CHANGELOG.md` to the new version, and raise the
versions (AGENTS.md, Changelog). Then:

```sh
git tag v0.1.0 && git push origin v0.1.0   # v and the app's versionName
gh run watch          # pick the Release run
gh release view v0.1.0
```

## Keeping it current

- The Rust version is `RUST_VERSION` in both workflows and the `rust:<version>-trixie` image
  tags in `ci.yml`; change them together. The Linux release binaries use the Rust version
  in `packaging/Containerfile` instead.
- Third-party actions are pinned to commit SHAs, with the version in a comment beside each.
- The Cargo commands in `ci.yml` and in `packaging/build-in-container.sh` pass `--locked`,
  so a `Cargo.lock` that does not match the manifests fails CI before it fails a release.
