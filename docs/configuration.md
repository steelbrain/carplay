# Configuration

There is no file to write. The receiver picks these by itself:
- the network the iPhone uses, and the Wi-Fi interface ([network.md](network.md));
- its network's name, password, channel and regulatory country;
- the screen size: 1024 x 600 in a window, or the whole screen when there is no desktop;
- touch or knob input (knob first when there is no touchscreen).

- [Settings on the screen](#settings-on-the-screen)
- [Languages](#languages)
- [Command line](#command-line)
- [Configuration file (for developers)](#configuration-file-for-developers)

## Settings on the screen

The few things a user may want to change are in Settings on the receiver's own screen:

- Name: what iPhones call the receiver, over Bluetooth, as its Wi-Fi network's name and in
  CarPlay. The default is `CarPlay-` and five letters and digits made at the first start.
- Screen size: Automatic, or a fixed size for CarPlay's picture.
- Language ([below](#languages)).
- Restart: stops CarPlay and starts it again; a connected iPhone reconnects by itself. On
  Linux the window closes and opens again; on Android the app stays open.
- Quit: stops CarPlay until it is started again.

On Linux they are kept in `settings.toml` in the state directory
(`~/.local/state/carplay/`, or `/var/lib/carplay/` as root). Saving a new name or screen
size restarts Wi-Fi and Bluetooth; a new language shows at once. The Android app keeps the
same settings with its own data ([android.md](android.md#home-screen)).

## Languages

The receiver's screens come in English, 简体中文, Français, Italiano, 日本語, Português
(Brasil), Русский and Español. Language starts at Automatic: on Linux the language of
`LC_ALL`, else `LC_MESSAGES`, else `LANG`; on Android the app's own language where Android
has one for it, else the system's; English when that is none of the eight. The log and the
terminal output stay in English, and CarPlay itself shows the iPhone's language.
[design/ui.md](design/ui.md#3-languages) has how locales map to languages, the catalogs and
the fonts.

## Command line

| Command | What it does |
| --- | --- |
| `carplay` or `carplay run` | Runs the receiver. `--borderless`: a window without a frame. `--fullscreen`: the window fills the screen. `--headless`: no window. `--preview ADDR`: the [browser preview](linux.md#browser-preview) |
| `carplay check` | Checks the identity, hardware and permissions without changing anything |
| `carplay setup` | As root: what a normal user needs to run the receiver ([linux.md](linux.md#what-carplay-setup-changes)). `--user NAME`, `--console` |
| `carplay pair` | Lets a new iPhone pair with the running receiver for three minutes |
| `carplay forget` | Forgets every paired iPhone; refused while the receiver runs |
| `carplay config` | Prints an example configuration file with every setting |

`-v` turns on debug logging for the receiver's crates, `-vv` trace; `RUST_LOG` overrides
both. `--config FILE` names the configuration file.

## Configuration file (for developers)

An optional file overrides the defaults for development and unusual hardware.
`carplay config` prints an example with every setting, its default and what it does; save
it as `./carplay.toml` or `/etc/carplay/carplay.toml`, or pass `--config FILE`. A file
found in those two places is used only if it belongs to you (the user who ran `sudo` when
run that way) or to root, and only its owner may write to it (its group too when that is
your own private group); otherwise it is skipped with a warning that says why. Settings
saved on the screen take precedence over it. Keys that older versions read and that are
gone now (`bluetooth.discoverable`, `wifi.virtual_interface`, `[vehicle]`) are ignored with
a warning.

What it can set, besides the name and the screen size:

- `identity_dir`: a directory with `certificate.p7b` and `identity.pk8`, loaded instead of
  the identity embedded at build time ([building.md](building.md#the-mfi-identity));
- `state_dir`: where the pairing state lives;
- `[wifi]`: the interface, the mode ([network.md](network.md#forcing-one-way-configuration-file)),
  the access point program (`backend`), name, passphrase, channel, 2.4 GHz, country and
  address; `[wifi.shared]` for the computer's network;
- `[bluetooth]`: off, or which adapter;
- `[display]`: off (`enabled = false`, which also makes `carplay check` skip the display
  checks), size in pixels and millimetres, frame rate, fullscreen, night mode, right-hand
  drive, and the input mode (`touch`, `knob`, `knob_only`);
- `[audio]`: playback and the microphone, for running without sound hardware;
- `[host_app]`: the receiver's icon in the CarPlay dock, its label and image.
