# Troubleshooting

Start with what the receiver says about itself. On Linux, `carplay check` lists every
problem with its fix and changes nothing; the home screen shows the same problems, each with
Details and, where one exists, Fix. On Android, the home screen's problems work the same way
([android.md](android.md#home-screen)). For a connection that fails part way,
[Where a connection stops](#where-a-connection-stops) names the log lines that show each
stage has passed.

- [Logs](#logs)
- [Where a connection stops](#where-a-connection-stops)
- [The receiver does not start](#the-receiver-does-not-start)
- [The iPhone does not find the receiver](#the-iphone-does-not-find-the-receiver)
- [The iPhone pairs but CarPlay does not start](#the-iphone-pairs-but-carplay-does-not-start)
- [On the computer's network](#on-the-computers-network)
- [Picture and sound](#picture-and-sound)

## Logs

- Linux: run with `-v` (debug) or `-vv` (trace) and keep the output, for example
  `carplay -v 2>&1 | tee carplay.log`. The log holds no key material; it does hold the Wi-Fi
  network's name and device addresses.
- Android: Settings > Device report, with the Log. The report can be saved to a text file.

The log and the technical text under Details stay in English in every language.

## Where a connection stops

A first connection on Linux runs through these stages in order, and with `-v` the log has
lines for each. The last stage whose lines appear is where it stopped.

| Stage | Log lines once it has passed |
| --- | --- |
| Bluetooth pairing | `pairing code`, `paired over Bluetooth`, `iAP2 connection over Bluetooth` |
| iAP2 over Bluetooth, where iOS first checks the MFi identity | `iAP2 link connected`, `iAP2 identification accepted`, `iAP2 authentication succeeded (the phone accepted the MFi identity)` |
| Wi-Fi handoff | `sent the Wi-Fi network to the phone`, `asked the phone to start CarPlay`; on the receiver's own network also `joined the access point` and `DHCP lease event` |
| CarPlay session | `iPhone connected`, `pair-setup complete` (first time only), `pair-verify complete`, `MFi-SAP proof sent`, `screen stream connected`, `first video frame received` |
| iAP2 inside the session | `iAP2 tunnel connected`, `starting iAP2 over the CarPlay session`, the iAP2 lines again, then `phone asked to drop Bluetooth` |

- `the phone rejected MFi authentication` means iOS refused the identity over iAP2.
  `iAP2 identification rejected` lists the parameter IDs iOS refused; the receiver retries
  once with less, and a second rejection ends the Bluetooth session.
- `MFi-SAP proof sent` is the phone's second check of the identity: if the connection
  closes right after it, iOS refused the proof.
- A paired iPhone skips pairing: the log shows `reached iPhone over Bluetooth` or the
  phone joining the access point directly, then `pair-verify complete` without a new
  pair-setup.

## The receiver does not start

- "This is a test build": the program carries the development identity, which iPhones
  refuse. Use a build with an MFi identity ([building.md](building.md#the-mfi-identity)).
- "CarPlay needs a one-time setup", or `carplay check` says the permissions are missing:
  run `sudo carplay setup` once per build, or press Fix
  ([linux.md](linux.md#what-carplay-setup-changes)). Replacing the program file removes the
  permissions, so every new build needs setup again.
- "CarPlay can’t get its permissions in this folder": the program is on a file system
  mounted `nosuid` (such as `/tmp` or most removable media), where the kernel ignores file
  capabilities. Move it to your home directory or `~/.local/bin`.
- "Setup needs to finish": this user is not in the `carplay` group yet. Press Fix, or run
  `sudo carplay setup`. When setup has just added you, log out and back in first: a
  program has the groups of the login it was started from.
- "CarPlay is already running": another receiver uses the same state directory. Stop it
  first; `carplay forget` is refused while one runs for the same reason.
- No Wi-Fi adapter, no access point program, or Wi-Fi switched off: the receiver uses the
  computer's network when it can, else it shows what is missing
  ([network.md](network.md#which-network-the-iphone-uses)).

## The iPhone does not find the receiver

- New iPhones can find the receiver only while pairing is open: from the first start until
  the first iPhone pairs, then for three minutes after "Pair a new iPhone" on its screen or
  `carplay pair`. Look under Settings > General > CarPlay on the iPhone, or Settings >
  Bluetooth.
- CarPlay must not be restricted under Screen Time on the iPhone.
- "Bluetooth isn’t working" or "No Bluetooth adapter found": iPhones that connected before
  can still join over Wi-Fi, but a new iPhone cannot pair.
- On Android, the receiver asks Android to make the device visible, which shows Android's
  own dialog; allow it ([android.md](android.md#pairing-a-new-iphone)).

## The iPhone pairs but CarPlay does not start

- If iOS refuses the MFi identity, the log says `the phone rejected MFi authentication`.
- On the receiver's own network the iPhone joins by itself; Settings > Wi-Fi on the iPhone
  shows that network as connected, with no internet, which is expected.
- A paired iPhone reconnects within about half a minute of the receiver starting, with
  Bluetooth and Wi-Fi on.
- To start over: Forget on the receiver's screen (or `carplay forget` with it stopped), and
  on the iPhone remove the car under Settings > General > CarPlay and forget the Bluetooth
  device and the Wi-Fi network.
- On Android head units, if the iPhone has not joined the head unit's network 30 s after it
  was sent there, the home screen shows the network's name and password to pick by hand.

## On the computer's network

- The iPhone must already be on that network, the network must use WPA2 with a password,
  and it must let its devices reach each other: no client or guest isolation. Open,
  Enhanced Open, WEP, WPA3-only and Enterprise networks are refused.
- If the iPhone has not connected 10 s after being asked, the log and the screen say which
  of these it is: the computer left its network, its address changed, or the iPhone is not
  on the network or the network keeps devices apart.
- Firewalls: the receiver opens firewalld and iptables for the iPhone. Rules written in
  nftables itself it cannot open; `carplay check` and the home screen warn about them, and
  you accept the iPhone's traffic in them yourself
  ([network.md](network.md#the-computers-network-and-its-firewall)).
- Radar (DFS) channels and 6 GHz cannot be shared with an access point beside the host's
  connection; the receiver then uses the computer's network
  ([network.md](network.md#beside-the-computers-own-wi-fi)).

## Picture and sound

- `CARPLAY_VIDEO_DUMP=FILE` writes the phone's video as it arrived, decrypted, so `ffprobe`
  or `ffmpeg` can show whether the stream itself is sound
  ([development.md](development.md#debugging-aids)).
- When a stream closes, the log has its underruns, late, dropped and concealed packets, and
  decode failures.
- A video on the phone's own screen runs about 1 s ahead of its sound in CarPlay:
  music plays at the 1 s latency the phone asks for in SETUP, and iPhones send no RTCP sync
  packets that would line the picture up with it.
