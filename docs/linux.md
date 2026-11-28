# Linux

The `carplay` program turns a Linux machine with Wi-Fi and Bluetooth into a CarPlay head
unit. The iPhone pairs over Bluetooth, joins the receiver's Wi-Fi network, and CarPlay shows
in a window on a desktop or fills the screen on a console without one.

- [Requirements](#requirements)
- [Install and run](#install-and-run)
- [What `carplay setup` changes](#what-carplay-setup-changes)
- [Pair an iPhone](#pair-an-iphone)
- [The window, the keyboard and the console](#the-window-the-keyboard-and-the-console)
- [Browser preview](#browser-preview)
- [Paired iPhones and the state file](#paired-iphones-and-the-state-file)
- [Running as root and starting at boot](#running-as-root-and-starting-at-boot)

The network the iPhone joins is in [network.md](network.md), the settings and the developer
configuration file in [configuration.md](configuration.md), and building the program in
[building.md](building.md).

## Requirements

- A Wi-Fi card that can run an access point (5 GHz preferred) and a BlueZ Bluetooth adapter.
  Without such a card, the receiver can use the WPA2 Wi-Fi network the computer is on
  instead ([network.md](network.md#which-network-the-iphone-uses)).
- Runtime packages: `wpa_supplicant` 2.10 or newer, which nearly every Linux system with
  Wi-Fi already has, or `hostapd` (used instead when installed); `bluez` (bluetoothd, and
  `btmgmt` to set the car class of device; `bluez-utils` on Arch); `iw` (hardware checks).
  The release file has SDL2, FFmpeg's decoders, libopus and libdbus built in; a build from
  source links the system's ([building.md](building.md#build-from-source)).
- Run as your own user after `carplay setup` once as root (below), or as root.

The release file is one ELF per architecture, `carplay-x86_64` or `carplay-aarch64`, that
needs glibc 2.31 or newer.
`packaging/build-release.sh` makes it ([building.md](building.md#single-file-release)).

## Install and run

```sh
chmod 700 carplay-x86_64              # the release file for this machine (or carplay-aarch64)
./carplay-x86_64 check                # lists what is missing and what fixes it; changes nothing
sudo ./carplay-x86_64 setup           # once per build: the network permissions (below)
./carplay-x86_64                      # run, as yourself
```

The program stays where you put it, and you start it by its path; `carplay` in the rest of
these docs means that path. Mode 700 keeps other accounts from reading it: the MFi
identity's private key is built into it. Keep it in your home directory (or
`~/.local/bin`), not on a file system mounted `nosuid` such as `/tmp` or most removable
media, where the kernel ignores the permissions setup gives it.

`carplay check` prints each problem with its fix: `carplay setup`, or a command such as the
package to install for this distribution. Started without the permissions and without a
window, the receiver prints the same list and stops before it changes anything. With a
window, it shows the list on its home screen and waits: Fix runs `carplay setup` through
`pkexec` (the desktop asks for the administrator password), and the receiver then restarts
with the permissions. Without a desktop password prompt (over SSH, or no polkit agent),
the screen shows the `sudo ... setup` command; once it has run in a terminal, the receiver
notices within 5 s and restarts by itself.

Stop the receiver with Ctrl-C; it takes the access point down and restores the Bluetooth
adapter.

## What `carplay setup` changes

It runs as root, changes only what is missing (running it again is harmless), and prints
what it did:

- gives the program file it was started from the file capabilities `cap_net_admin`,
  `cap_net_raw` and `cap_net_bind_service`, in place; the file keeps its owner and mode.
  At startup the receiver passes them on to the programs it runs (hostapd or
  wpa_supplicant, iw, btmgmt, iptables). Replacing the file or writing to it removes them,
  so a new build needs setup again (`carplay check` says so); a write through a shared
  memory mapping keeps them. Setup
  refuses a file that belongs to anyone but root or you, one other users may write to, and a
  file system that would not keep or apply the capabilities (mounted `nosuid`, or without
  extended attributes), and says what to do instead;
- removes `/usr/local/bin/carplay` if an earlier version of setup installed it there (a
  root-owned copy that every account could read); anything else at that path is left,
  with the reason;
- creates the group `carplay` and adds you (the user who ran sudo, or `--user NAME`). The
  capabilities are kept only for members; anyone else runs without them;
- unblocks Wi-Fi and Bluetooth that are switched off in software (rfkill), and starts
  bluetoothd if it is installed but stopped;
- with NetworkManager, `/etc/udev/rules.d/90-carplay-net.rules`, which keeps it off the
  receiver's `carplay*` interfaces;
- with NetworkManager or firewalld, `/etc/polkit-1/rules.d/50-carplay.rules`, which lets
  the `carplay` group hand the Wi-Fi interface over from NetworkManager and open firewalld
  on it;
- with legacy iptables only, `/etc/tmpfiles.d/carplay.conf`, which keeps
  `/run/xtables.lock` readable;
- with `--console`, adds you to `video`, `render` and `input`, for drawing on a console
  without a desktop session (log in again afterwards);
- if iPhones paired while CarPlay ran as root, lets the `carplay` group read
  `/var/lib/carplay`, so your first start takes over those iPhones instead of pairing them
  again (the state there holds the receiver's pairing keys). When setup has just added you
  to the group, log out and back in first: a program reads files with the groups of the
  login it was started from.

It installs no packages; it prints the command for missing ones. To undo it, delete those
files, remove the capabilities from the program (`sudo setcap -r ./carplay-x86_64`, or
delete it), and remove the group (`sudo groupdel carplay`).

## Pair an iPhone

On the iPhone, open Settings > General > CarPlay (or Settings > Bluetooth) and select the
receiver's name, and confirm the code shown on the receiver's screen. When *Connect to
CarPlay* appears, tap *Connect*. The name is `CarPlay-` and five letters and digits made at the first start (for example
`CarPlay-7K2QX`), so each receiver has its own; the screen shows it, and its Wi-Fi network
carries the same name. Settings on the receiver's screen can change it
([configuration.md](configuration.md#settings-on-the-screen)). Later connections happen on
their own when the receiver starts.

The host's Bluetooth adapter goes by the receiver's name only while an iPhone can pair: from
the start until the first iPhone has paired, then for three minutes after "Pair a new
iPhone" on the receiver's screen or `carplay pair` (run as the same user as the receiver; on
a receiver without a screen, over SSH). The rest of the time it keeps the host's own name,
class and discoverability, and paired iPhones still reconnect. If the receiver dies while
pairing is open, BlueZ ends discoverability after the three minutes and the next start puts
the name and class back. There is no setting for this.

The same window decides who can pair over Wi-Fi. An iPhone that has not paired before is
stored only while pairing is open and for one minute after it closes, and the receiver
stores at most 16. Only a stored iPhone gets a CarPlay session; any other device that
reaches the receiver's AirPlay port gets no screen, sound, microphone or touch input.

[troubleshooting.md](troubleshooting.md#where-a-connection-stops) lists the stages of a
first connection, with the log lines that show each has passed.

## The window, the keyboard and the console

On a desktop, the window starts at 1024 x 600, and larger on a large screen: on a
3840 x 2400 laptop panel it starts at 1.75 times the CarPlay size. The home screen scales
with the window, and the video is scaled to fit it. `carplay run --borderless` opens the
window without a frame, and `carplay run --fullscreen` fills the screen with it (the two can
be given together).

Without a desktop session the window draws on the console (KMS/DRM) and fills the screen;
`carplay setup --console` gives your user the groups that needs. `carplay run --headless`
runs without a window.

The keyboard drives CarPlay the way a car's rotary knob does, for machines without a
touchscreen: the arrow keys move the focus (Up and Down nudge, Left and Right turn the
knob; held, they repeat), `Enter` selects, and `Esc` or `Backspace` goes back. Holding
`Esc` for 0.8 s opens the receiver's own screen. `Page Up` and `Page Down` also turn the
knob. Other keys: `H` CarPlay home, `S` Siri, `Space` play/pause, `N` and `P` next and
previous track. The mouse acts as one finger. Without a touchscreen the receiver tells the
iPhone a knob is the main input, so CarPlay shows its focus highlight from the start.

Tapping the host app icon in the CarPlay dock shows the receiver's own screen (the phone
gives up the display). "Back to CarPlay" there, or `Esc`, returns to CarPlay. The icon on
the phone's CarPlay home screen shows the receiver's name without its code ("CarPlay", or
the name chosen in Settings).

## Browser preview

`carplay run --preview 127.0.0.1:8090` serves a page with the CarPlay screen, for a
receiver with no screen nearby. Reach it through an SSH tunnel
(`ssh -L 8090:127.0.0.1:8090 receiver-host`); it has no login, so keep it on localhost.

- The picture updates up to 30 times a second and can be resized in the page.
- Clicks and drags reach the phone as touches (two fingers on a touchscreen), and the
  buttons and keys work as in the window.
- A side panel shows what the phone reports besides video: phone details, who owns the
  screen and audio, call, navigation and Siri states, audio streams, and a log of raw
  events. The same document is at `/metadata.json` and streams at `/events`
  (server-sent events).

## Paired iPhones and the state file

Pairing keys, paired phones, the generated Wi-Fi passphrase and the networks iPhones
named when asked are kept in `~/.local/state/carplay/state.toml`, or
`/var/lib/carplay/state.toml` when running as root (mode 600). Forget on the receiver's
screen removes one iPhone; with the receiver stopped, `carplay forget` removes them all.
`carplay pair` lets another iPhone pair with the running receiver.

## Running as root and starting at boot

Running as root still works (`sudo carplay`, state in `/var/lib/carplay`), but then the
window and the sound cannot use your desktop session.

To start it at boot, install the program for root only
(`sudo install -o root -g root -m 700 carplay-x86_64 /usr/local/sbin/carplay`) and the unit
in `packaging/carplay.service` (`sudo cp packaging/carplay.service /etc/systemd/system/`,
then `sudo systemctl enable --now carplay`). The unit runs it as root, so it needs no
`carplay setup`.
