//! `settings.toml` in the state directory: the settings changed on the receiver's own screen.
//! They override the configuration file, setting by setting; a setting the screen never
//! changed keeps the file's value.

use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::config::Config;

/// File name inside the state directory.
pub const SETTINGS_FILE_NAME: &str = "settings.toml";

/// What `settings.toml` holds. Absent fields are not overridden.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Saved {
    /// Replaces `name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub wifi: SavedWifi,
    pub bluetooth: SavedBluetooth,
    pub display: SavedDisplay,
    /// The Language setting: a language's code (`fr`, `zh-Hans`, ...,
    /// [`carplay_ui::Language::code`]). Absent: Automatic, the system's language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// `[wifi]` in `settings.toml`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SavedWifi {
    /// The Wi-Fi network name, from older versions of the screen; read, ignored, not
    /// written again: the network carries the receiver's name, as Bluetooth does.
    #[serde(skip_serializing)]
    pub ssid: Option<String>,
    /// Which network iPhones use, from older versions of the screen. Read so that those
    /// files still load, then ignored and not written again: the receiver picks the
    /// network itself (`network::decide`).
    #[serde(skip_serializing)]
    pub network: Option<SavedNetwork>,
    /// The shared network's name, from older versions; read, ignored, not written again.
    #[serde(skip_serializing)]
    pub shared_ssid: Option<String>,
    /// The shared network's password, from older versions; read, ignored, not written
    /// again (so the next save removes it from the file).
    #[serde(skip_serializing)]
    pub shared_passphrase: Option<String>,
}

impl std::fmt::Debug for SavedWifi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedWifi")
            .field("ssid", &self.ssid)
            .field("network", &self.network)
            .field("shared_ssid", &self.shared_ssid)
            .field(
                "shared_passphrase",
                &self.shared_passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// `wifi.network` in older `settings.toml` files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedNetwork {
    /// The receiver's own network.
    Own,
    /// The host's network (`wifi.mode = "shared"`).
    Shared,
}

/// `[bluetooth]` in `settings.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SavedBluetooth {
    /// Bluetooth visibility, from older versions of the screen: read so those files still
    /// load, then ignored with a warning and not written again. iPhones find the receiver
    /// over Bluetooth only while pairing is open.
    #[serde(skip_serializing)]
    pub discoverable: Option<String>,
}

/// `[display]` in `settings.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SavedDisplay {
    /// Replaces `display.width`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    /// Replaces `display.height`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u16>,
}

impl Saved {
    /// Reads `settings.toml` from `dir`; `None` if there is none.
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(SETTINGS_FILE_NAME);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        toml::from_str(&text)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display()))
    }

    /// Writes `settings.toml` to `dir` (created if needed), atomically, readable by the
    /// owner only.
    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(SETTINGS_FILE_NAME);
        let tmp = path.with_extension("toml.tmp");
        let text = toml::to_string_pretty(self).context("serializing settings")?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut out = options
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        out.write_all(
            b"# Settings changed on the receiver's own screen. They override carplay.toml.\n",
        )?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))
    }

    /// Puts these settings over `config`.
    pub fn apply(&self, config: &mut Config) {
        if let Some(name) = &self.name {
            config.name = Some(name.clone());
        }
        if self.bluetooth.discoverable.is_some() {
            tracing::warn!(
                "settings.toml: bluetooth.discoverable is no longer used and is ignored; \
                 iPhones find the receiver over Bluetooth only while pairing is open"
            );
        }
        if let Some(width) = self.display.width {
            config.display.width = width;
            config.display.size_chosen = true;
        }
        if let Some(height) = self.display.height {
            config.display.height = height;
            config.display.size_chosen = true;
        }
        // Only this file sets the language, so without it the language is Automatic.
        let language = self.language.as_deref().map(|code| {
            carplay_ui::LanguageSetting::from_code(code).unwrap_or_else(|| {
                tracing::warn!(
                    "settings.toml: language {code:?} is not one this version speaks; the \
                     system's language is used"
                );
                carplay_ui::LanguageSetting::Automatic
            })
        });
        config.language = language.unwrap_or_default();
    }

    /// Records what the user changed on the screen: every field of `wanted` that differs
    /// from `shown` (the settings the screen started from).
    pub fn record(&mut self, shown: &carplay_ui::Settings, wanted: &carplay_ui::Settings) {
        if wanted.name != shown.name {
            self.name = Some(wanted.name.clone());
        }
        if wanted.screen_automatic {
            if !shown.screen_automatic {
                // Back to Automatic: the receiver picks the size again.
                self.display = SavedDisplay::default();
            }
        } else if (wanted.screen != shown.screen || shown.screen_automatic)
            && let Some(screen) = wanted.screen
        {
            self.display.width = Some(screen.width);
            self.display.height = Some(screen.height);
        }
        if wanted.language != shown.language {
            self.language = match wanted.language {
                carplay_ui::LanguageSetting::Automatic => None,
                carplay_ui::LanguageSetting::Chosen(language) => Some(language.code().to_owned()),
            };
        }
    }
}

/// The settings the home screen shows for `config`. The network is not a setting: the
/// receiver picks it itself (`network::decide`), and its own network carries the receiver's
/// name, so the screen offers neither.
pub fn for_screen(config: &Config) -> carplay_ui::Settings {
    carplay_ui::Settings {
        name: config.name().to_owned(),
        screen: Some(carplay_ui::ScreenSize {
            width: config.display.width,
            height: config.display.height,
        }),
        screen_automatic: !config.display.size_chosen,
        language: config.language,
    }
}

/// The system's language for the home screen's Automatic: the first of `LC_ALL`,
/// `LC_MESSAGES` and `LANG` that is set and not empty (as POSIX orders them), in the
/// screens' languages ([`carplay_ui::Language::from_locale`]); English when none is set or
/// the screens do not speak it. `var` reads an environment variable.
pub fn system_language(var: impl Fn(&str) -> Option<String>) -> carplay_ui::Language {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|name| var(name).filter(|value| !value.is_empty()))
        .and_then(|locale| carplay_ui::Language::from_locale(&locale))
        .unwrap_or_default()
}

/// Saves what changed between `shown` and `wanted` to `settings.toml` in `config`'s state
/// directory and returns the configuration with it applied, or `None` if nothing changed.
/// Nothing is written if the result would not be a valid configuration.
pub fn save(
    config: &Config,
    shown: &carplay_ui::Settings,
    wanted: &carplay_ui::Settings,
) -> Result<Option<Config>> {
    let dir = config.state_dir();
    let mut saved = Saved::load(&dir)?.unwrap_or_default();
    let before = saved.clone();
    saved.record(shown, wanted);
    if saved == before {
        return Ok(None);
    }
    let mut next = config.clone();
    saved.apply(&mut next);
    if wanted.screen_automatic && !shown.screen_automatic {
        // Back to the size from before the saved settings (the configuration file's or the
        // default), or the screen's own resolution where the receiver picks it (no desktop,
        // no size in the file).
        let base = config.display.base_size.unwrap_or(crate::config::BaseSize {
            width: next.display.width,
            height: next.display.height,
            chosen: false,
        });
        (next.display.width, next.display.height) = (base.width, base.height);
        next.display.size_chosen = base.chosen;
        if let Some(size) = carplay_media::screen_info()
            .and_then(|screen| crate::app::native_size(&screen, base.chosen))
        {
            (next.display.width, next.display.height) = size;
        }
    }
    next.validate()?;
    saved.save(&dir)?;
    Ok(Some(next))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "carplay-settings-{name}-{}",
            crate::state::random_uuid()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn records_only_what_changed_and_round_trips() {
        let dir = temp_dir("round-trip");
        let config = Config {
            state_dir: Some(dir.clone()),
            ..Config::default()
        };
        let shown = for_screen(&config);
        assert!(save(&config, &shown, &shown).unwrap().is_none());
        assert!(!dir.join(SETTINGS_FILE_NAME).exists());

        let wanted = carplay_ui::Settings {
            name: "Van".to_owned(),
            ..shown.clone()
        };
        let next = save(&config, &shown, &wanted).unwrap().unwrap();
        assert_eq!(next.name(), "Van");
        assert_eq!(next.retired_keys(), []);
        assert_eq!(next.display.width, 1024, "the default size, unchanged");
        let saved = Saved::load(&dir).unwrap().unwrap();
        assert_eq!(saved.name.as_deref(), Some("Van"));
        assert_eq!(
            saved.display,
            SavedDisplay::default(),
            "unchanged: not saved"
        );
        let text = std::fs::read_to_string(dir.join(SETTINGS_FILE_NAME)).unwrap();
        assert!(text.contains("name = \"Van\""), "{text}");
        assert!(!text.contains("discoverable"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_override_the_file_and_an_older_saved_ssid_is_ignored() {
        let mut config: Config = toml::from_str(
            "name = \"File\"\n[wifi]\nssid = \"FileNet\"\n[display]\nwidth = 1280\nheight = 720",
        )
        .unwrap();
        let saved: Saved = toml::from_str(
            "[wifi]\nssid = \"\"\n[display]\nwidth = 1920\nheight = 720\n[bluetooth]\ndiscoverable = \"always\"",
        )
        .unwrap();
        saved.apply(&mut config);
        config.validate().unwrap();
        assert_eq!(config.name(), "File", "not overridden");
        assert_eq!(
            config.wifi.ssid.as_deref(),
            Some("FileNet"),
            "the file's, for developers"
        );
        assert_eq!((config.display.width, config.display.height), (1920, 720));
        assert_eq!(config.retired_keys(), [], "ignored, not applied");
        let text = toml::to_string(&saved).unwrap();
        assert!(!text.contains("discoverable"), "not written again: {text}");
        assert!(!text.contains("ssid"), "not written again: {text}");
        assert!(toml::from_str::<Saved>("bogus = 1").is_err());
    }

    #[test]
    fn older_network_settings_load_and_are_dropped() {
        let dir = temp_dir("older-network");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(SETTINGS_FILE_NAME);
        std::fs::write(
            &path,
            "name = \"Van\"\n[wifi]\nnetwork = \"shared\"\nshared_ssid = \"Home\"\n\
             shared_passphrase = \"correct horse\"\n",
        )
        .unwrap();
        let config: Config = toml::from_str(&format!(
            "state_dir = {:?}\n[wifi]\nmode = \"dedicated\"",
            dir.display().to_string()
        ))
        .unwrap();
        let saved = Saved::load(&dir).unwrap().unwrap();
        assert_eq!(saved.wifi.network, Some(SavedNetwork::Shared));
        assert!(!format!("{saved:?}").contains("correct horse"));
        let mut applied = config.clone();
        saved.apply(&mut applied);
        assert_eq!(applied.name(), "Van");
        assert_eq!(
            applied.wifi.mode,
            crate::config::WifiMode::Dedicated,
            "the file's mode"
        );
        assert_eq!(applied.wifi.shared, crate::config::SharedConfig::default());

        // The screen has no network settings; the next save leaves the old keys out, and
        // the file stays private.
        let shown = for_screen(&applied);
        let wanted = carplay_ui::Settings {
            name: "Bus".to_owned(),
            ..shown.clone()
        };
        let next = save(&applied, &shown, &wanted).unwrap().unwrap();
        assert_eq!(next.name(), "Bus");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("name = \"Bus\""), "{text}");
        for old in ["network", "shared", "correct horse"] {
            assert!(!text.contains(old), "{old}: {text}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_chosen_screen_size_and_back_to_automatic() {
        let dir = temp_dir("screen");
        let mut config = Config {
            state_dir: Some(dir.clone()),
            ..Config::default()
        };
        // As `Config::discover` leaves it, with a size from the configuration file.
        (config.display.width, config.display.height) = (1024, 600);
        config.display.base_size = Some(crate::config::BaseSize {
            width: 1024,
            height: 600,
            chosen: false,
        });
        let shown = for_screen(&config);
        assert!(shown.screen_automatic);
        let wanted = carplay_ui::Settings {
            screen: Some(carplay_ui::ScreenSize {
                width: 1280,
                height: 720,
            }),
            screen_automatic: false,
            ..shown.clone()
        };
        let next = save(&config, &shown, &wanted).unwrap().unwrap();
        assert!(next.display.size_chosen);
        assert_eq!((next.display.width, next.display.height), (1280, 720));

        let shown = for_screen(&next);
        assert!(!shown.screen_automatic);
        let wanted = carplay_ui::Settings {
            screen_automatic: true,
            ..shown.clone()
        };
        let back = save(&next, &shown, &wanted).unwrap().unwrap();
        assert!(!back.display.size_chosen);
        // At once, not at the next start (no screen here to take the resolution of).
        assert_eq!((back.display.width, back.display.height), (1024, 600));
        assert_eq!(
            Saved::load(&dir).unwrap().unwrap().display,
            SavedDisplay::default()
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_language_is_saved_and_back_to_automatic_removes_it() {
        use carplay_ui::{Language, LanguageSetting};
        let dir = temp_dir("language");
        let config = Config {
            state_dir: Some(dir.clone()),
            ..Config::default()
        };
        let shown = for_screen(&config);
        assert_eq!(shown.language, LanguageSetting::Automatic);
        let wanted = carplay_ui::Settings {
            language: LanguageSetting::Chosen(Language::ChineseSimplified),
            ..shown.clone()
        };
        let next = save(&config, &shown, &wanted).unwrap().unwrap();
        assert_eq!(
            next.language,
            LanguageSetting::Chosen(Language::ChineseSimplified)
        );
        assert!(
            !wanted.restarts(&shown),
            "a language alone restarts nothing"
        );
        let text = std::fs::read_to_string(dir.join(SETTINGS_FILE_NAME)).unwrap();
        assert!(text.contains("language = \"zh-Hans\""), "{text}");
        assert!(!text.contains("name"), "only what changed: {text}");

        // Read back at the next start.
        let mut started = Config::default();
        Saved::load(&dir).unwrap().unwrap().apply(&mut started);
        assert_eq!(for_screen(&started).language, wanted.language);

        let shown = for_screen(&next);
        let automatic = carplay_ui::Settings {
            language: LanguageSetting::Automatic,
            ..shown.clone()
        };
        let back = save(&next, &shown, &automatic).unwrap().unwrap();
        assert_eq!(back.language, LanguageSetting::Automatic);
        assert_eq!(Saved::load(&dir).unwrap().unwrap().language, None);

        // A language a later version wrote is left alone: the system's is used.
        let mut config = Config::default();
        let saved: Saved = toml::from_str("language = \"tlh\"").unwrap();
        saved.apply(&mut config);
        assert_eq!(config.language, LanguageSetting::Automatic);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_system_language_comes_from_lc_all_lc_messages_then_lang() {
        use carplay_ui::Language;
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        let cases: [(&[(&str, &str)], Language); 7] = [
            (&[], Language::English),
            (&[("LANG", "fr_FR.UTF-8")], Language::French),
            (
                &[("LANG", "fr_FR.UTF-8"), ("LC_MESSAGES", "ja_JP.UTF-8")],
                Language::Japanese,
            ),
            (
                &[
                    ("LANG", "fr_FR.UTF-8"),
                    ("LC_MESSAGES", "ja_JP.UTF-8"),
                    ("LC_ALL", "ru_RU.UTF-8"),
                ],
                Language::Russian,
            ),
            // Set but empty: the next one.
            (
                &[("LC_ALL", ""), ("LANG", "pt_PT.UTF-8")],
                Language::PortugueseBrazil,
            ),
            // The first that is set decides, even in a language the screens lack.
            (
                &[("LC_ALL", "de_DE.UTF-8"), ("LANG", "es_ES.UTF-8")],
                Language::English,
            ),
            (&[("LANG", "zh_TW.UTF-8")], Language::English),
        ];
        for (vars, language) in cases {
            assert_eq!(system_language(env(vars)), language, "{vars:?}");
        }
    }

    #[test]
    fn invalid_settings_are_not_saved() {
        let dir = temp_dir("invalid");
        let config = Config {
            state_dir: Some(dir.clone()),
            ..Config::default()
        };
        let shown = for_screen(&config);
        let wanted = carplay_ui::Settings {
            name: "x".repeat(40),
            ..shown.clone()
        };
        assert!(save(&config, &shown, &wanted).is_err());
        assert!(!dir.join(SETTINGS_FILE_NAME).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
