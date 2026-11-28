//! Renders the home screen in each of its states to PNG files, through the same SDL painter
//! the window uses (software renderer, hidden window).
//!
//! ```text
//! SDL_VIDEODRIVER=dummy cargo run -p carplay-media --example home_shots -- /tmp/shots
//! SDL_VIDEODRIVER=dummy cargo run -p carplay-media --example home_shots -- /tmp/shots 1280x720 dark
//! SDL_VIDEODRIVER=dummy cargo run -p carplay-media --example home_shots -- /tmp/shots fr ja
//! ```
//!
//! Without sizes it renders 800x480, 1024x600, 1280x720, 1920x720 and 1920x1080; without
//! `dark` or `light`, both; without language codes (`carplay_ui::Language::code`: `en`,
//! `zh-Hans`, `fr`, ...), English. Files are named `WxH-theme-NN-state.png`, with
//! `-<code>` after the theme for a language other than English. The phone names and codes
//! are made-up sample data; the problems use the receiver's messages (`carplay check`'s
//! findings and the Fix button's outcomes in crates/carplay).

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("home_shots needs the Linux SDL backend");
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match linux::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::File;
    use std::io::BufWriter;
    use std::path::{Path, PathBuf};

    use carplay_ui::{
        Connection, Device, Finding, HomeModel, HomeUi, Language, LanguageSetting, Message, Page,
        PairedPhone, ScreenSize, Settings, Text, TextField,
    };

    type Setup = fn(&mut HomeUi);

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let mut args = std::env::args().skip(1);
        let dir = PathBuf::from(
            args.next()
                .ok_or("usage: home_shots DIR [WxH ...] [dark|light] [LANGUAGE ...]")?,
        );
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        let mut themes: Vec<bool> = Vec::new();
        let mut languages: Vec<Language> = Vec::new();
        for arg in args {
            match arg.as_str() {
                "dark" => themes.push(true),
                "light" => themes.push(false),
                code if Language::from_code(code).is_some() => {
                    languages.extend(Language::from_code(code));
                }
                size => {
                    let (w, h) = size.split_once('x').ok_or("size is WxH")?;
                    sizes.push((w.parse()?, h.parse()?));
                }
            }
        }
        if sizes.is_empty() {
            sizes = vec![
                (800, 480),
                (1024, 600),
                (1280, 720),
                (1920, 720),
                (1920, 1080),
            ];
        }
        if themes.is_empty() {
            themes = vec![true, false];
        }
        if languages.is_empty() {
            languages = vec![Language::English];
        }
        std::fs::create_dir_all(&dir)?;
        for (width, height) in sizes {
            for &dark in &themes {
                for &language in &languages {
                    let theme = match (dark, language) {
                        (true, Language::English) => "dark".to_owned(),
                        (false, Language::English) => "light".to_owned(),
                        (true, _) => format!("dark-{}", language.code()),
                        (false, _) => format!("light-{}", language.code()),
                    };
                    for (name, mut model, setup) in shots() {
                        model.dark = dark;
                        model.settings.language = LanguageSetting::Chosen(language);
                        let rgba = carplay_media::render_home(width, height, &model, setup)?;
                        let path = dir.join(format!("{width}x{height}-{theme}-{name}.png"));
                        write_png(&path, width, height, &rgba)?;
                        println!("{}", path.display());
                    }
                }
            }
        }
        Ok(())
    }

    fn write_png(
        path: &Path,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut encoder = png::Encoder::new(BufWriter::new(File::create(path)?), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(rgba)?;
        Ok(())
    }

    fn phone(name: &str, address: &str, connected: bool) -> PairedPhone {
        PairedPhone {
            name: name.to_owned(),
            address: address.to_owned(),
            connected,
            carplay_key: true,
        }
    }

    fn base() -> HomeModel {
        HomeModel {
            receiver_name: "CarPlay".to_owned(),
            connection: Connection::Idle,
            phones: vec![
                phone("Anna\u{2019}s iPhone", "4C:2E:A1:07:9B:32", false),
                phone("Work iPhone", "F0:99:B6:5D:10:C4", false),
            ],
            settings: Settings {
                name: "CarPlay".to_owned(),
                screen: Some(ScreenSize {
                    width: 1024,
                    height: 600,
                }),
                screen_automatic: true,
                language: LanguageSetting::Automatic,
            },
            findings: Vec::new(),
            bluetooth: true,
            dark: true,
            can_quit: true,
            pairing_window_secs: 180,
            platform_settings: None,
            device: Device::Car,
            pairing_name: None,
            confirm_code_here: false,
            system_language: Language::English,
        }
    }

    fn finding(id: &str, title: &str, detail: Text, technical: &str, fixable: bool) -> Finding {
        Finding {
            id: id.to_owned(),
            title: Text::message(title.to_owned()),
            detail,
            fixable,
            technical: technical.to_owned(),
        }
    }

    /// A catalog message without placeholders.
    fn message(key: &str) -> Text {
        Text::message(key.to_owned())
    }

    /// `carplay check`'s finding when the network permissions are not set up.
    fn needs_setup() -> Finding {
        finding(
            "needs-setup",
            "finding.needs-setup.title",
            message("finding.needs-setup.detail"),
            "The access point, DHCP and the Bluetooth car icon need CAP_NET_ADMIN, CAP_NET_RAW \
             and CAP_NET_BIND_SERVICE. Run `sudo /home/me/carplay/carplay setup` once: it gives \
             them to this program file, /home/me/carplay/carplay. A new build, or a copy of the \
             file, has none until setup runs on it.",
            true,
        )
    }

    fn btmgmt() -> Finding {
        finding(
            "btmgmt",
            "finding.btmgmt.title",
            message("finding.btmgmt.detail"),
            "It shows the receiver as a car in the iPhone's Bluetooth list (the Class of \
             Device). To fix: sudo apt install bluez",
            false,
        )
    }

    fn development_identity() -> Finding {
        finding(
            "development-identity",
            "finding.development-identity.title",
            message("finding.development-identity.detail"),
            "This build has no Apple MFi identity; iPhones refuse MFi authentication with the \
             development identity.",
            false,
        )
    }

    /// What the home screen shows while the receiver waits for a fix.
    fn waiting_for_fix(findings: Vec<Finding>) -> HomeModel {
        HomeModel {
            connection: Connection::Starting(message("status.cannot-start-yet")),
            phones: Vec::new(),
            findings,
            ..base()
        }
    }

    fn shots() -> Vec<(&'static str, HomeModel, Setup)> {
        let none: Setup = |_| {};
        let running = HomeModel {
            connection: Connection::CarPlay {
                phone: "Anna\u{2019}s iPhone".to_owned(),
                in_front: false,
            },
            phones: vec![
                phone("Anna\u{2019}s iPhone", "4C:2E:A1:07:9B:32", true),
                phone("Work iPhone", "F0:99:B6:5D:10:C4", false),
            ],
            ..base()
        };
        let setup_in_terminal = finding(
            "setup-in-terminal",
            "finding.setup-in-terminal.title",
            message("finding.setup-in-terminal.detail"),
            "sudo /home/anna/Downloads/carplay-x86_64 setup\n(No password prompt here: \
             pkexec needs a desktop session with a polkit agent.)",
            false,
        );
        vec![
            (
                "01-starting",
                HomeModel {
                    connection: Connection::Starting(message("status.starting")),
                    ..base()
                },
                none,
            ),
            (
                "02-first-run",
                HomeModel {
                    connection: Connection::Pairing { seconds_left: None },
                    phones: Vec::new(),
                    ..base()
                },
                none,
            ),
            (
                "03-pairing-countdown",
                HomeModel {
                    connection: Connection::Pairing {
                        seconds_left: Some(161),
                    },
                    ..base()
                },
                none,
            ),
            (
                "04-pairing-code",
                HomeModel {
                    connection: Connection::PairingCode {
                        code: "482913".to_owned(),
                    },
                    ..base()
                },
                none,
            ),
            (
                "05-connecting",
                HomeModel {
                    connection: Connection::Connecting {
                        phone: None,
                        just_paired: true,
                    },
                    ..base()
                },
                none,
            ),
            (
                "05-reconnecting",
                HomeModel {
                    connection: Connection::Connecting {
                        phone: Some("Anna\u{2019}s iPhone".to_owned()),
                        just_paired: false,
                    },
                    ..base()
                },
                none,
            ),
            ("06-waiting", base(), none),
            (
                "07-waiting-no-phones",
                HomeModel {
                    phones: Vec::new(),
                    ..base()
                },
                none,
            ),
            (
                "08-no-bluetooth",
                HomeModel {
                    bluetooth: false,
                    findings: vec![finding(
                        "bluetooth-unavailable",
                        "finding.bluetooth-unavailable.title",
                        message("finding.bluetooth-unavailable.detail"),
                        "Starting Bluetooth failed: the adapter is blocked by rfkill.",
                        false,
                    )],
                    ..base()
                },
                none,
            ),
            ("09-carplay-running", running.clone(), none),
            (
                "10-carplay-starting",
                HomeModel {
                    connection: Connection::CarPlay {
                        phone: "Anna\u{2019}s iPhone".to_owned(),
                        in_front: true,
                    },
                    ..running.clone()
                },
                none,
            ),
            (
                "11-problems-banner",
                HomeModel {
                    findings: vec![development_identity(), btmgmt()],
                    ..base()
                },
                none,
            ),
            (
                "12-code-and-problem",
                HomeModel {
                    connection: Connection::PairingCode {
                        code: "482913".to_owned(),
                    },
                    findings: vec![btmgmt()],
                    ..base()
                },
                none,
            ),
            ("13-settings", base(), |ui| ui.set_page(Page::Settings)),
            ("14-edit-name", base(), |ui| {
                ui.set_page(Page::Edit(TextField::Name));
            }),
            ("15-edit-name-physical-keyboard", base(), |ui| {
                ui.set_physical_keyboard(true);
                ui.set_page(Page::Edit(TextField::Name));
            }),
            ("17-screen-size", base(), |ui| ui.set_page(Page::ScreenSize)),
            (
                "17b-language",
                HomeModel {
                    system_language: Language::Japanese,
                    ..base()
                },
                |ui| ui.set_page(Page::Language),
            ),
            ("18-phone", running, |ui| {
                ui.set_page(Page::Phone("4C:2E:A1:07:9B:32".to_owned()));
            }),
            (
                "19-problems",
                HomeModel {
                    findings: vec![needs_setup(), btmgmt()],
                    ..base()
                },
                |ui| ui.set_page(Page::Problems),
            ),
            (
                "20-problems-details",
                HomeModel {
                    findings: vec![needs_setup(), btmgmt()],
                    ..base()
                },
                |ui| {
                    ui.open_details("needs-setup");
                    ui.set_page(Page::Problems);
                },
            ),
            ("21-needs-setup", waiting_for_fix(vec![needs_setup()]), none),
            (
                "22-setup-in-terminal",
                waiting_for_fix(vec![setup_in_terminal, needs_setup()]),
                |ui| {
                    ui.open_details("setup-in-terminal");
                    ui.set_page(Page::Problems);
                },
            ),
            (
                "23-setup-failed",
                waiting_for_fix(vec![
                    finding(
                        "setup-failed",
                        "finding.setup-failed.title",
                        message("finding.setup-failed.detail"),
                        "Setup stopped: the password prompt was dismissed.",
                        false,
                    ),
                    needs_setup(),
                ]),
                none,
            ),
            (
                "24-network-failed",
                waiting_for_fix(vec![finding(
                    "network-failed",
                    "finding.network-failed.title",
                    Message::new("finding.network-failed.detail-seconds")
                        .with("count", 30_u32)
                        .into(),
                    "starting the access point on wlan0: timed out: hostapd did not enable the \
                     AP within 10 s (state: COUNTRY_UPDATE)",
                    false,
                )]),
                |ui| {
                    ui.open_details("network-failed");
                    ui.set_page(Page::Problems);
                },
            ),
            (
                "25-cannot-start-settings",
                cannot_start(finding(
                    "cannot-start",
                    "finding.cannot-start.settings-file.title",
                    message("finding.cannot-start.settings-file.detail"),
                    "reading /home/anna/.config/carplay/carplay.toml: TOML parse error at line \
                     3, column 8: invalid string, expected `\"`.",
                    false,
                )),
                |ui| {
                    ui.open_details("cannot-start");
                    ui.set_page(Page::Problems);
                },
            ),
            (
                "26-cannot-start-state",
                cannot_start(finding(
                    "cannot-start",
                    "finding.cannot-start.state.title",
                    message("finding.cannot-start.state.detail"),
                    "creating /home/anna/.local/state/carplay: Permission denied (os error 13).",
                    false,
                )),
                none,
            ),
            // Names in scripts IBM Plex Sans lacks: in the system's fonts where installed
            // (Noto CJK, Noto Hebrew and Arabic, a monochrome emoji font), else boxes.
            ("27-names-in-other-scripts", other_scripts(), none),
            ("28-phone-in-other-script", other_scripts(), |ui| {
                ui.set_page(Page::Phone("5A:31:C2:88:04:E7".to_owned()));
            }),
            (
                "29-pairing-name-in-other-script",
                HomeModel {
                    connection: Connection::Pairing {
                        seconds_left: Some(161),
                    },
                    ..other_scripts()
                },
                none,
            ),
        ]
    }

    /// Japanese, Hebrew, Arabic and Korean names (with an emoji), as iPhones name themselves.
    fn other_scripts() -> HomeModel {
        HomeModel {
            receiver_name: "\u{30cf}\u{30a4}\u{30a8}\u{30fc}\u{30b9}".to_owned(),
            connection: Connection::CarPlay {
                phone: "\u{30a2}\u{30f3}\u{30ca}\u{306e}iPhone".to_owned(),
                in_front: false,
            },
            phones: vec![
                phone(
                    "\u{30a2}\u{30f3}\u{30ca}\u{306e}iPhone",
                    "4C:2E:A1:07:9B:32",
                    true,
                ),
                phone(
                    "iPhone \u{5e9}\u{5dc} \u{5d3}\u{5e0}\u{5d4}",
                    "F0:99:B6:5D:10:C4",
                    false,
                ),
                phone(
                    "iPhone \u{633}\u{627}\u{631}\u{629}",
                    "5A:31:C2:88:04:E7",
                    false,
                ),
                phone(
                    "\u{bbfc}\u{c9c0}\u{c758} iPhone \u{1f697}",
                    "9E:62:0B:D4:13:A8",
                    false,
                ),
            ],
            ..base()
        }
    }

    /// What the home screen shows after a failure that stops the receiver
    /// (crates/carplay/src/app.rs, `show_fatal`).
    fn cannot_start(finding: Finding) -> HomeModel {
        HomeModel {
            connection: Connection::Stopped,
            phones: Vec::new(),
            findings: vec![finding],
            ..base()
        }
    }
}
