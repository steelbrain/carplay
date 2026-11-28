# Home screen design

The receiver's own screens (`crates/carplay-ui`): what iPhone owners see before CarPlay
takes the screen, when they open it from CarPlay's dock, and when something needs fixing.
Linux paints them with SDL (`crates/carplay-media/src/linux/home.rs`); the Android
head-unit and TV apps paint the same crate with OpenGL ES
(`crates/carplay-media/src/android_gl.rs`, `crates/carplay-android/src/home.rs`). Android's
own page, the Device report with the log, is Compose in this palette and type
(`android/app/src/main/java/rs/carplay/receiver/ui/Theme.kt`).

## 1. Look

### 1.1 Background

A calm dusk sky over a dark road, drawn as one static mesh of vertex-coloured triangles
(no image, no texture beyond egui's white texel, about 230 vertices at night and 60 by day):

- sky: four-stop vertical gradient from the top to a horizon at 74 % of the screen height;
- a one-point horizon line, slightly lighter than the sky above it;
- ground: two-stop gradient below the horizon;
- a road: a faint trapezoid from the bottom edge to a vanishing point on the horizon, with
  two edge lines and perspective-spaced centre dashes, all at 4 to 10 % contrast;
- dark mode only: about 40 faint stars at fixed pseudo-random positions in the upper sky.

Daylight uses the same geometry in pale blue-grey and warm grey, with no stars. It is drawn
once per frame (frames only happen on input or a model change) and costs about as much as
one full-screen rectangle. All of it is procedural and made for this project; no third-party
art.

Not used: blurred blobs, mesh-gradient swirls, translucent "glass" cards, gradient text.
Cards and rows are opaque.

### 1.2 Palette

One accent (blue). Amber is reserved for problems and red for Forget.

| Token | Dark | Light | Use |
| --- | --- | --- | --- |
| `sky[0..4]` | `#070C18` `#0C1426` `#15203A` `#253250` | `#BFD4EA` `#D3E1F0` `#E4ECF5` `#F2F5F9` | background, top to horizon |
| `horizon` | `#33416A` | `#FFFFFF` | horizon line |
| `ground` | `#0E1424` to `#070A12` | `#E3E7EC` to `#D5DBE2` | background below horizon |
| `road` | white at 4 % / lines 8 % | `#1C2A3E` at 5 % / lines 9 % | road surface and markings |
| `surface` | `#18213A` | `#FFFFFF` | rows, cards, secondary buttons |
| `surface_hover` | `#212C4A` | `#EEF2F7` | hover and keyboard focus fill |
| `surface_pressed` | `#2A3758` | `#E1E7EF` | pressed |
| `border` | `#2C3858` | `#D3DBE5` | 1 pt outline of rows and cards |
| `text` | `#EEF2F8` | `#101826` | primary text |
| `text_dim` | `#A9B4C8` | `#4A5567` | secondary text (contrast >= 7:1 on `surface`) |
| `accent` | `#6CB6FF` | `#0B5FCC` | primary buttons, current step, check marks, ring |
| `on_accent` | `#06111F` | `#FFFFFF` | text on accent |
| `warning` | `#F5B544` | `#A85F00` | problem icon and error help text |
| `danger` / `on_danger` | `#FF7A7A` / `#250707` | `#C62828` / `#FFFFFF` | Forget |
| `focus` | `#FFFFFF` | `#0B1A2E` | focus ring |

### 1.3 Type

IBM Plex Sans Regular and SemiBold (already embedded, SIL OFL). Sizes in points; one point
is one pixel at 800 x 480 and scales with the screen (`pixels_per_point`), so the layout
always has 480 points of height.

| Role | Size | Weight |
| --- | --- | --- |
| Display (main status) | 30 | SemiBold |
| Page title | 24 | SemiBold |
| Heading, row title, button | 20 | SemiBold |
| Body | 20 | Regular |
| Secondary (row explanations, notes under titles, hints, problem text, step numbers) | 18 | Regular |
| Fine print (technical details, addresses) | 17 | Regular |
| Pairing code | 56 | SemiBold |

Nothing a driver needs is smaller than 18 pt.

Chinese and Japanese text uses Noto Sans CJK SC and JP at the same sizes (section 3.4).

### 1.4 Spacing and layout

- 8-point grid: gaps of 8, 12, 16, 24, 32.
- Screen inset: 5 % of each side, at least 24 pt across and 24 pt down. At 1920 x 1080
  (853 x 480 pt) that keeps every control inside the inner 90 % (TV overscan).
- Pages are one centred column: up to 1000 pt wide for the home page (two columns, 32 pt
  gutter, left 7/12 when wide), 760 pt for every other page. Top bar, rows, banners,
  fields and the keyboard use that same column, so their edges line up.
- The home page fits 432 pt of height without scrolling in every state without problems;
  with problems and the pairing steps it may scroll. Settings and its pages fit without
  scrolling (tested).

### 1.5 Components

- **Targets**: every control is at least 56 pt tall (64 for buttons and rows; 56 for
  keyboard keys, Restart, Quit, Fix and Details), radius 12. A button is as wide as its
  label plus 28 pt each side, and at least as wide as its place asks: Fix 104 pt in the
  banner and 120 on the problems page, Forget and Cancel both as wide as the wider of the
  two and at least 180. A label wider than the space wraps inside its button, which grows,
  and buttons that do not fit side by side go one under the other. Keyboard keys keep their
  width (Done takes what its label needs from Space): a label too long is drawn at 18 pt,
  and wraps if it must. Shift and Delete show drawn symbols (an outlined up arrow, a key
  shape with a cross), as phone keyboards do: no language's word for Delete fits those keys
  in portrait.
- **Primary button**: accent fill, `on_accent` label. One per screen state, for what the
  state is about: Pair a new iPhone, Back to CarPlay, Quit (when CarPlay can't start), Save,
  Done. A problem's Fix is primary only where the status offers nothing else to press (the
  receiver waits for the fix, Bluetooth is off, an iPhone is pairing or connecting); beside
  Pair a new iPhone or Back to CarPlay it is secondary. On the problems page only the first
  Fix is primary: each one fixes every problem it can, so the others repeat it. On the edit
  page Done in the top bar is primary, with or without the on-screen keyboard, whose Done
  is a plain key.
- **Secondary button**: `surface` fill, 1 pt `border`.
- **Row**: `surface` fill, 1 pt `border`, title (20 SemiBold) with an optional
  explanation line (18) under it, value on the right, chevron if it opens a page, check
  mark if it is the chosen option. An explanation too long for the room beside the value
  (a narrow screen) runs under the value too, and the value moves up to the title's line;
  one too long for that wraps, and the row grows.
- **Card**: `surface` fill, 1 pt `border`, radius 16, 20 pt padding.
- **Steps**: a 30 pt numbered circle and one line of text per step; done steps show a check
  in a faint accent circle and dimmed text, the current one its number in an accent circle. The
  text stays in the regular weight with the iPhone's labels in SemiBold, so that what to
  tap stands out in every step.
- **Problem**: amber "!" mark, title (20 SemiBold), one plain explanation (18), then one
  action: Fix when the receiver can fix it, else the explanation says what to do. "Details"
  opens the technical text (17) in an inset box. On the home page the first problem is a
  banner across the column, its title and up to two lines of its explanation (the banner
  grows for the second), with Fix and a link to the list. A title too long for one line
  wraps and leaves its explanation one line; where Fix would leave the text less than
  240 pt, Fix goes under the text.
- **Countdown ring**: 76 pt ring, 6 pt stroke, accent arc for the time left over a
  `border` track, minutes:seconds in the middle.

### 1.6 Focus

Arrow keys, Tab, Enter/Space and Escape drive everything (rotary knob, TV remote). The
focused control gets the hover fill and a 3 pt ring in `focus` colour, 3 pt outside its
edge, following its corner radius. The ring is drawn by every control kind (buttons, rows,
keys, banner, Details). The first arrow press focuses the page's main control. A held Enter
or Space presses once, as a tap does, and a held Escape goes back one level.

A car may have only a rotary knob and a press, so nothing may need a pointer to be read. A
scroll area whose content does not fit and that holds no control (the pairing guide under a
problem banner at 480 points) is itself a focus stop with the same ring around it. Down or
Tab scrolls it half its height, Up or Shift+Tab back, and at the end the key moves the focus
on, as Android Automotive does for rotary controllers. A control inside a scroll area
scrolls into view when it takes focus, and a problem's details when they open or their
button takes focus. The wheel and dragging scroll as usual.

### 1.7 Motion

No animations. The only moving element is the pairing countdown, which steps once a
second as the app updates the model; the ring and digits change with it. Nothing is
animated between frames, so there is nothing to turn off for reduced motion, and the screen
redraws only on input or a model change.

## 2. Copy

- Say what happened, then what to do. One idea per sentence; most sentences under 15
  words.
- Plain words for a driver: "this car's Wi-Fi", "your iPhone", "the password". No
  capability names, interface names, program names, paths, protocol names or raw errors in
  titles or explanations; they go under Details, or in the log.
- The device is "this car", or "this TV" in the Android TV build (`HomeModel::device`). A
  sentence that names it has a whole message for each (section 3.2), never a noun put into
  one sentence. "Available Cars" stays: it is the iPhone's own label.
- Name iPhone screens and buttons exactly as iOS labels them (Settings, General, CarPlay,
  Available Cars, Pair, Connect to CarPlay, Connect), in bold, one tap per step.
- Use the receiver's name in quotes where the iPhone shows it: "Tap “CarPlay”".
- Numbers as people say them: "3 minutes", "2:41".
- Buttons are verbs: Pair a new iPhone, Back to CarPlay, Disconnect, Forget this iPhone,
  Fix, Save, Done.
- Every claim matches what the code does (see the table below). No "seamless", no
  exclamation marks, no blame.
- Curly quotes and apostrophes.

Facts the guidance relies on, and where they come from:

| Text on screen | Source |
| --- | --- |
| New iPhones can find the car only while pairing is open: 3 minutes after "Pair a new iPhone" (no setting for it) | `PAIRING_WINDOW` (180 s) in `crates/carplay/src/app.rs`, passed in as `HomeModel::pairing_window_secs` |
| On first run, open until an iPhone connects | `run_pairing`: window opened while no iPhone has paired and renewed until one reaches the receiver (`Pairing::on_phone`); `docs/linux.md` "Pair an iPhone" |
| Settings > General > CarPlay, then the car under Available Cars | Apple's support article on setting up CarPlay (support.apple.com/en-us/102521): Settings > General > CarPlay > Available Cars |
| Or Settings > Bluetooth | `docs/linux.md` "Pair an iPhone" |
| Check the code, tap Pair | the receiver auto-confirms numeric comparison and shows the passkey (`carplay-bluetooth` agent); the iPhone asks to confirm |
| On Connect to CarPlay, tap Connect | the owner's iPhone, iOS 26, 2026-11-28; iOS's strings `CONNECT_TO_CARPLAY_CARD_TITLE` and `CONNECT_TO_CARPLAY_CARD_CONNECT` in CarPlaySetup.framework, iOS 26.7.1 and 27.0.1, through the index at applelocalization.com |
| The iPhone joins this car's Wi-Fi by itself | the receiver sends its network's name and password over iAP2 (AccessoryWiFiConfigurationInformation, 0x5703, `crates/carplay-iap2/src/control/wifi.rs`) |
| A paired iPhone reconnects by itself, within about half a minute, with Bluetooth and Wi-Fi on | `RECONNECT_INTERVAL` (15 s) dials known phones while idle |
| Disconnect: the iPhone stays paired | `HomeAction::Disconnect` ends the session only |
| Restart stops CarPlay and starts it again; a connected iPhone reconnects by itself | `HomeAction::Restart`: on Linux the receiver stops as on Quit and `main` starts the program again (`app::restart_asked`, `privilege::restart_if_requested`); on Android `ReceiverService.stopAndStart`, the app staying open. Then the receiver dials paired iPhones every `RECONNECT_INTERVAL` (15 s, Linux and Android) |
| Saving restarts Wi-Fi and Bluetooth; a new language alone restarts nothing | `Exit::Reconfigure` and `save_settings` in `app.rs`; `Settings::restarts` in `crates/carplay-ui/src/model.rs` |
| Forget: pair again to use it; also remove the car on the iPhone | `forget_phone` |
| Shared network: iPhone already on it, needs a password, no client isolation | `docs/network.md` "The computer's network and its firewall" |
| Without Bluetooth, iPhones that connected before can still join over Wi-Fi | `run_services` comment "Bluetooth is optional"; check finding `bluetooth-adapter` |

## 3. Languages

The receiver's screens come in eight languages: English, 简体中文, Français, Italiano, 日本語,
Português (Brasil), Русский and Español. Only these screens change language. CarPlay's own
screens come from the iPhone, in the iPhone's language. The log, the terminal output and the
technical text under Details stay in English, so a report reads the same whoever sends it.

### 3.1 How the language is chosen

Settings > Language opens a list: Automatic first, then the eight languages, each named in
its own language. Automatic is the default, and the Settings row shows the language it
found: "Automatic (Français)".

Automatic takes the system's language:
- On Linux, the first of `LC_ALL`, `LC_MESSAGES` and `LANG` that is set and not empty, read
  once when the receiver starts (`system_language` in `crates/carplay/src/settings.rs`).
- On Android, the app's own per-app language if Android has one for it (Android 13 and
  later), else the system's first locale, read when the app starts and again whenever
  Android's configuration changes (`AppLanguage.kt`). The Language setting is the source of
  truth: the app never sets Android's per-app language itself and declares no locale config,
  so Android's settings show no language page for it; one set from outside (`adb shell cmd
  locale set-app-locales`) is what Automatic follows. The same language goes to the app's
  notifications and its own pages (`Native.text`).

A locale names a language by its first part, as `Language::from_locale` reads it
(`crates/carplay-ui/src/i18n.rs`):

| Locale | Language |
| --- | --- |
| `en`, `en_GB.UTF-8`, `C`, `POSIX` | English |
| `zh`, `zh_CN`, `zh_SG`, `zh-Hans`, `zh-Hans-HK` | 简体中文 |
| `zh_TW`, `zh_HK`, `zh_MO`, `zh-Hant` | English: there is no Traditional Chinese catalog, and Simplified characters would be the wrong script |
| `pt`, `pt_BR`, `pt_PT` | Português (Brasil) |
| `fr`, `it`, `ja`, `ru`, `es`, with any region | that language |
| anything else | English |

The choice is kept in `settings.toml` as `language = "fr"`, with the codes `en`, `zh-Hans`,
`fr`, `it`, `ja`, `pt-BR`, `ru` and `es`. Automatic is the key's absence; an unknown code
reads as Automatic, with a warning in the log. The Android app keeps the same codes in its
settings (`Settings.kt`, the `language` preference). Saving a new language alone shows it at
once and restarts nothing, so the note about restarting Wi-Fi and Bluetooth appears only
while another setting has changed (`Settings::restarts`; on Android `Settings.restarts`).

### 3.2 Catalogs

Each language has one file, `crates/carplay-ui/locales/<code>.toml`, compiled into the
binary. `en.toml` is the source, and its header tells translators the format:
- `[settings.language]` followed by `title = "Language"` is the message
  `settings.language.title`. A note above a message says where it shows.
- `{name}` is a placeholder for a value that stays as it is in every language: the
  receiver's or the iPhone's name, a network's name, a number, a code. A placeholder is
  never a word. A sentence that changes with the device has one message per device: `.car`
  on a car's screen, `.tv` on a television.
- A counted number is a plural message: one text per CLDR plural form of the language,
  `{ one = "…", other = "…" }`, picked by `{count}`. English uses one and other; French,
  Italian, Portuguese and Spanish also many (whole millions); Russian one, few, many and
  other; Chinese and Japanese other only.
- `*text*` is semibold, for iPhone labels and the receiver's name; `**` shows an asterisk.
- A message a language lacks shows in English. A key English lacks shows nothing, never the
  key.

The other files are rewritten from `en.toml` with
`cargo test -p carplay-ui --lib -- --ignored sync_catalogs`: new messages come in with
English's text, removed ones go, translations stay. A message whose text is still English's
counts as untranslated unless its key is in the file's `same-as-english` list, for text
that is the same in that language on purpose. `cargo test -p carplay-ui` prints the untranslated
messages, and fails if a catalog's keys, placeholders, semibold parts or plural forms differ
from English's, or if the sources and English's keys differ: a key the code names that
English lacks, or one it has that no code names (`crates/carplay-ui/src/i18n/tests.rs`).

### 3.3 Copy in every language

The rules in section 2 hold in every language, in that language's terms:
- iPhone labels (Settings, General, CarPlay, Available Cars, Pair, Connect to CarPlay,
  Connect) are quoted as iOS shows them on an iPhone set to that language, never
  translated from the English label, and stay in semibold.
- Address the reader, and word buttons, as iOS does in that language.
- Use the language's own quotation marks and punctuation, for example « » in French and
  「」 in Japanese. The test in section 3.4 fails if the fonts lack a character.
- A counted number takes the plural form its language needs; the pairing countdown stays
  "2:41".
- Short sentences, one idea each, no exclamation marks, no blame. A translation may be
  longer than English. The tests that every page fits run in every language, at 800 x 480
  to 1280 x 480 points and in portrait (`crates/carplay-ui/src/home/tests.rs`): no control
  outside the screen, no button label sticking out or broken inside a word, no text cut
  short, no line broken against section 3.4. Text found too long for its place is listed in
  `TOO_LONG` there until it is shortened. Check long translations in the screenshots too,
  which `crates/carplay-media/examples/home_shots.rs` takes per language code.

### 3.4 Fonts

IBM Plex Sans draws Latin and Cyrillic text: it covers all 96 characters of the basic
Cyrillic block (U+0400 to U+045F) that Russian uses. Chinese uses Noto Sans CJK SC and
Japanese Noto Sans CJK JP, Regular and Bold (SIL OFL). Bold stands in for SemiBold, as CSS
would pick it, since Noto Sans CJK has no weight 600. Both are cut down to the characters
of their catalog (144 KB per Chinese file and 114 KB per Japanese one on 2026-11-28, growing
with the catalogs) by `crates/carplay-ui/assets/subset-fonts.sh`,
which needs running again after `zh-Hans.toml` or `ja.toml` changes:
`the_embedded_fonts_draw_every_character_of_every_catalog` in
`crates/carplay-ui/src/theme.rs` fails while a catalog uses a character its fonts lack.

The two draw many of the same characters differently, so the language picks the order:
Japanese text tries Plex, then JP, then SC; every other language Plex, then SC, then JP.
On the Language page each language's name is drawn in that language's own font. In
Chinese and Japanese text on Chinese and Japanese screens, the curly quotes (but an
apostrophe inside a Latin name), the ellipsis and the dashes come from the CJK font first:
Plex draws them narrow, beside full-width Han and kana.

egui breaks a Chinese or Japanese line between any two characters, so text with Han or
kana is broken into lines before egui lays it out (`crates/carplay-ui/src/typeset.rs`),
each line as full as the measured width allows. A line breaks at a space, or after a Han
or kana character, but never inside "CarPlay车载", between a Latin word or number and the
Han or kana after it ("iPhone上", "30个"), or inside a Latin word. No line starts with
closing punctuation (。、，．！？：；」』）】〉》”’… and the like) or ends with opening
punctuation (「『（【〈《“‘). A word wider than the whole line is broken where it has to be.

Names, the receiver's and the iPhones', can hold characters none of these has (kana or Han
the catalogs do not use, Korean, Hebrew, Arabic). Those come from the fonts installed on
the system (Noto on most Linux distributions, `/system/fonts` on Android), read only when
such a name is on screen, after the embedded fonts and in their regular weight for every
role (`crates/carplay-ui/src/fonts.rs`). Colour emoji fonts cannot be drawn and are skipped
for a monochrome one; with none installed, emoji show as boxes. Right-to-left words are not
reordered: each Hebrew or Arabic word reads right to left, but a name's words stay in the
order they are stored.
