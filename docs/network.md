# Network (Linux)

How the Linux receiver chooses the Wi-Fi network the iPhone joins, and what it changes on
the computer to run it. The Android app's network is in
[android.md](android.md#how-a-connection-runs) (head units) and
[android.md](android.md#tvs) (TVs).

- [Which network the iPhone uses](#which-network-the-iphone-uses)
- [Beside the computer's own Wi-Fi](#beside-the-computers-own-wi-fi)
- [Channel and country](#channel-and-country)
- [The computer's network and its firewall](#the-computers-network-and-its-firewall)
- [Forcing one way (configuration file)](#forcing-one-way-configuration-file)

## Which network the iPhone uses

The receiver decides by itself (`wifi.mode = "auto"`, the default):

1. Its own Wi-Fi network, when this computer can run one: a Wi-Fi interface, hostapd or
   wpa_supplicant, and Wi-Fi not switched off. This is the normal case.
2. Otherwise, the network the computer is on, if the receiver can hand it to the iPhone
   without any setting. That is a WPA2 network with a password. The receiver reads the
   name and password from NetworkManager (which gives a stored password to root, not one
   kept in a desktop keyring). When it cannot (the computer is on Ethernet, or
   NetworkManager keeps the password to itself), it asks the iPhone over Bluetooth which
   network it is on; iOS asks its user to allow that, and the answer is kept in the state
   file so later connections do not ask again. The iPhone must already be on that
   network, and the network must let its devices reach each other (no client or guest
   isolation). The receiver also switches to it when its own network fails to start.
3. Otherwise the receiver shows one problem, starting with what the computer is missing
   for its own network.

`carplay check` and the log say which network is used and why.

## Beside the computer's own Wi-Fi

When the receiver runs its own network and the chosen interface is connected to a network
(a laptop on its home Wi-Fi), it leaves that connection alone and runs its network on a
second, virtual interface (`carplay0`) on the same radio, on the host network's channel
(the radio is on one channel at a time):

- Radar (DFS) channels 52 to 144 and 6 GHz cannot be shared; the receiver then uses the
  computer's network as in 2, or stops with a message listing the options.
- If the host's connection drops for 20 s while no phone is connected, the receiver pauses
  its network for up to 30 s so the host can reconnect on any channel, then follows it.
- On 2.4 GHz, CarPlay works but Apple recommends 5 GHz.

NetworkManager is kept off the virtual interface by the udev rule `carplay setup` installs
(as root without it, by a runtime rule under `/run`, removed on exit with the interface).

## Channel and country

The receiver's own network sets a regulatory country (hostapd's `country_code`,
wpa_supplicant's `country`), which the kernel then applies, and runs on one channel. Both
are chosen at start:

- Country: the kernel's regulatory domain when it names a country (the radio's own domain
  first, as `iw reg get` lists them). Otherwise the country of the system time zone (the
  `/etc/localtime` link, else `/etc/timezone`), looked up in the tz database's
  `zone1970.tab`, then `zone.tab`, when the zone lies in one country. Otherwise `US`, and
  the log and `carplay check` say that this is a guess.
- Channel: the first of 36, 149, 40, 44, 48, 153, 157, 161, 165, then 2.4 GHz 6, 1, 11,
  that the radio lists and that is not disabled, marked for radar detection, or marked
  no-IR (the flags `iw phy` shows). A card that cannot start a 5 GHz access point, such
  as an Intel card whose firmware marks 5 GHz no-IR, so runs on 2.4 GHz channel 6.
  No-IR marks count only when the kernel already applies the chosen country: before the
  access point sets it, the kernel usually applies the world domain (`00`), which marks
  all of 5 GHz no-IR. The kernel refuses to start an access point where the country's
  rules do not allow one.
- Beside a connected interface the channel is that network's, as above.

`carplay check` and the log show both and why. For development, `wifi.country`,
`wifi.channel` and `wifi.band_2ghz` (2.4 GHz, channel 6 unless `wifi.channel` is set) in
the configuration file override them.

## The computer's network and its firewall

On the computer's network, the firewall is opened only for the AirPlay port (7000) on that
interface, then for each iPhone that connects, and put back on exit. Bonjour
(`_airplay._tcp`) is not advertised there unless `wifi.shared.bonjour = true`, because
every Apple device on the network would see it. The receiver reads the computer's network
every 5 s while it runs there. From then on the iPhone is sent to the computer's new address
or Wi-Fi channel; a Bluetooth link whose iPhone was sent to the old address and has not
connected ends, so the next link sends it to the new one. When the computer is on another
network (another Wi-Fi name, or off its network for 20 s with the default route on another
interface), the receiver starts again on that network once no iPhone is connected. If the
iPhone has not connected 10 s after being asked over Bluetooth, the log and the receiver's
screen say why: the computer is off its network, or its address changed meanwhile, or else
the iPhone is not on the network or the network keeps devices apart. Only in that last case
is a network kept from an earlier answer forgotten, so the next iPhone is asked again.

Without the network permissions from `carplay setup`, the receiver still starts on the
computer's network. It then cannot set the Bluetooth car icon, and with a host firewall
switched on (firewalld, ufw, or the iptables service) it cannot let the iPhone through it.
Only that case is shown as a problem.

Everyone on the computer's network can reach the AirPlay port, and the pairing code is the
fixed `3939`. What keeps them out of a session is the pairing rule in
[linux.md](linux.md#pair-an-iphone): only an iPhone the receiver has stored gets one, and a
new one is stored only while pairing is open. One gap remains: a device that knows the
identifier of an iPhone that paired could pair in that iPhone's name at any time, because the
receiver does not yet check that the iPhone presents the key it stored.
On the receiver's own network only devices with its password connect, and the receiver hands
the password over Bluetooth only to devices paired with the computer.

The receiver opens firewalld and iptables only. Rules written in nftables itself (the
nftables service, as Arch's `/etc/nftables.conf` with its input policy `drop`) it cannot
open on either network, with or without setup: `carplay check` and the home screen warn
that they will drop the iPhone, by the same test the receiver logs when it opens the
firewall (with firewalld running, firewalld's own table is left out), and you accept its
traffic in them yourself.

## Forcing one way (configuration file)

These are developer settings in the configuration file
([configuration.md](configuration.md#configuration-file-for-developers)).

`wifi.mode = "dedicated"` runs the receiver's own network on the interface itself (a
connection the host has on it is dropped while the receiver runs); `"virtual"` always runs
it on the virtual interface. Neither falls back to the computer's network.

`wifi.mode = "shared"` always uses the network the computer is on, over Wi-Fi or Ethernet,
with no access point or DHCP server of the receiver's own. Over Bluetooth the receiver
tells the iPhone that network's name and password, and the host's address and AirPlay
port. The host's network settings are only read. The network must use WPA2 with a password
(WPA2/WPA3 mixed mode is accepted but untested); open, Enhanced Open, WEP, WPA3-only and
Enterprise (802.1X) networks are refused before Bluetooth starts. Open networks are known
to fail: the iPhone joins but never connects to the receiver.

```toml
[wifi]
mode = "shared"
# interface = "enp2s0"       # default: the interface carrying the default route

[wifi.shared]
# ssid = "Home"              # default: the Wi-Fi network the host is on, else the iPhone is asked
# passphrase = "..."         # default: read from NetworkManager, else the iPhone is asked
# bonjour = false
```

These `[wifi.shared]` keys also apply to the automatic fallback in 2, for example a
computer on Ethernet.
