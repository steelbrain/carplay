//! The receiver at run time: brings up Wi-Fi, Bluetooth and the CarPlay server, routes
//! sessions to the screen and speakers, and tears everything down on exit.

use std::sync::mpsc as std_mpsc;

use anyhow::Result;
use carplay_media::{UiCommand, UiEvent};
use tokio::sync::{mpsc, watch};

use crate::config::Config;

/// `--preview`: where to serve the browser view, and where its input goes.
#[derive(Debug)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct PreviewOptions {
    /// Address to listen on.
    pub addr: std::net::SocketAddr,
    /// The channel the window's input goes to; the page's taps and keys join it.
    pub input: mpsc::UnboundedSender<UiEvent>,
}

/// Runs until a signal, the window closing, or a fatal error. With a window, a fatal error
/// is shown on the home screen until the window closes. `unreadable` is why the settings
/// file could not be read (`config` is then the defaults): it is shown, and nothing starts.
/// Always asks the window to close before returning.
pub async fn run(
    config: Config,
    ui: Option<std_mpsc::Sender<UiCommand>>,
    ui_events: mpsc::UnboundedReceiver<UiEvent>,
    shutdown: watch::Receiver<bool>,
    preview: Option<PreviewOptions>,
    unreadable: Option<anyhow::Error>,
) -> Result<()> {
    let quit = ui.clone();
    let result = platform::run(config, ui, ui_events, shutdown, preview, unreadable).await;
    if let Some(ui) = quit {
        let _ = ui.send(UiCommand::Quit);
    }
    result
}

/// The CarPlay screen size to use instead of the configured one: the screen's own
/// resolution, when the window fills a screen without a desktop and no size was chosen.
/// Kept within what the receiver supports (320x240 to 3840x2160).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn native_size(screen: &carplay_media::ScreenInfo, chosen: bool) -> Option<(u16, u16)> {
    if chosen || !screen.console {
        return None;
    }
    let (width, height) = screen.resolution?;
    let width = u16::try_from(width.clamp(320, 3840)).ok()?;
    let height = u16::try_from(height.clamp(240, 2160)).ok()?;
    Some((width, height))
}

/// A failure before CarPlay can start stays on the home screen until the window closes.
#[cfg(all(test, target_os = "linux"))]
mod fatal_tests {
    use std::time::Duration;

    use super::{Config, Result, UiCommand, UiEvent, mpsc, run, std_mpsc, watch};

    /// Runs the receiver with a window until the home screen shows why it cannot start,
    /// checks that it waits there, then closes the window. Returns the title, the details
    /// and the run's result.
    async fn shown_until_closed(
        config: Config,
        unreadable: Option<anyhow::Error>,
    ) -> (String, String, Result<()>) {
        let (ui_tx, ui_rx) = std_mpsc::channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (_shutdown, shutdown_rx) = watch::channel(false);
        let app = tokio::spawn(run(
            config,
            Some(ui_tx),
            events_rx,
            shutdown_rx,
            None,
            unreadable,
        ));
        let (finding, ui_rx) = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let command = ui_rx.recv_timeout(left).expect("the home screen");
                if let UiCommand::Home(home) = command
                    && let Some(finding) = home.findings.iter().find(|f| f.id == "cannot-start")
                {
                    assert_eq!(home.findings.len(), 1, "shown alone");
                    assert_eq!(home.connection, carplay_ui::Connection::Stopped);
                    return (finding.clone(), ui_rx);
                }
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!app.is_finished(), "waits for the window to close");
        events_tx.send(UiEvent::Quit).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(10), app)
            .await
            .expect("stops after Quit")
            .unwrap();
        assert!(
            ui_rx.try_iter().any(|c| c == UiCommand::Quit),
            "asks the window to close"
        );
        (
            finding.title.render(carplay_ui::Language::English),
            finding.technical,
            result,
        )
    }

    #[tokio::test]
    async fn unreadable_settings_are_shown_and_nothing_starts() {
        let (title, details, result) = shown_until_closed(
            Config::default(),
            Some(anyhow::anyhow!("reading /etc/carplay.toml: line 3")),
        )
        .await;
        assert_eq!(title, "CarPlay\u{2019}s settings file can\u{2019}t be read");
        assert_eq!(details, "reading /etc/carplay.toml: line 3.");
        assert_eq!(
            result.unwrap_err().to_string(),
            "reading /etc/carplay.toml: line 3"
        );
    }

    /// A state directory of its own for a test, which it removes.
    fn state_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "carplay-fatal-{name}-{}",
            crate::state::random_uuid()
        ))
    }

    #[tokio::test]
    async fn a_missing_identity_is_shown_until_the_window_closes() {
        let dir = state_dir("identity");
        let config = Config {
            identity_dir: Some("/nonexistent/carplay-identity".into()),
            state_dir: Some(dir.clone()),
            ..Config::default()
        };
        let (title, details, result) = shown_until_closed(config, None).await;
        assert_eq!(
            title,
            "CarPlay\u{2019}s MFi identity can\u{2019}t be loaded"
        );
        assert!(
            details.contains("/nonexistent/carplay-identity"),
            "{details}"
        );
        assert!(result.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Runs the receiver without a window until it returns, which it must do at once.
    async fn run_headless(config: Config) -> Result<()> {
        let (_shutdown, shutdown_rx) = watch::channel(false);
        let (_events, events_rx) = mpsc::unbounded_channel();
        tokio::time::timeout(
            Duration::from_secs(10),
            run(config, None, events_rx, shutdown_rx, None, None),
        )
        .await
        .expect("stops at once")
    }

    /// A second receiver on the state of one that runs says so, with the running one's
    /// process ID, and leaves the state alone: its repairs would undo the firewalld and
    /// Bluetooth changes the running one has made.
    #[tokio::test]
    async fn a_second_receiver_on_the_same_state_does_not_start() {
        use crate::pidfile::{AlreadyRunning, PidFile};
        use crate::state::{AdapterSettings, FirewalldRestore, STATE_FILE_NAME, State};

        let dir = state_dir("second");
        let state = State::open(&dir).unwrap();
        state
            .set_firewalld_restore(Some(FirewalldRestore {
                trusted_interface: Some("wlan0".to_owned()),
                ..FirewalldRestore::default()
            }))
            .unwrap();
        state
            .set_bluetooth_restore(Some(AdapterSettings {
                adapter: "hci0".to_owned(),
                pairable: Some(false),
                ..AdapterSettings::default()
            }))
            .unwrap();
        drop(state);
        let saved = std::fs::read(dir.join(STATE_FILE_NAME)).unwrap();
        let running = PidFile::create(&dir).unwrap();
        let config = Config {
            state_dir: Some(dir.clone()),
            ..Config::default()
        };
        let process = format!("process {}", std::process::id());

        let (title, details, result) = shown_until_closed(config.clone(), None).await;
        assert_eq!(title, "CarPlay is already running");
        assert!(details.contains(&process), "{details}");
        assert!(result.unwrap_err().is::<AlreadyRunning>());

        let err = run_headless(config).await.unwrap_err();
        assert!(err.is::<AlreadyRunning>(), "{err:#}");
        assert!(err.to_string().contains(&process), "{err}");
        assert_eq!(
            std::fs::read(dir.join(STATE_FILE_NAME)).unwrap(),
            saved,
            "the state is left as it is"
        );
        drop(running);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A lock that cannot be taken for another reason stops the receiver too: it could not
    /// tell whether another one runs.
    #[tokio::test]
    async fn a_state_that_cannot_be_locked_stops_the_receiver() {
        let dir = state_dir("unlockable");
        drop(crate::state::State::open(&dir).unwrap());
        // Opening it fails, also as root.
        std::fs::create_dir(dir.join(crate::pidfile::PID_FILE_NAME)).unwrap();
        let config = Config {
            state_dir: Some(dir.clone()),
            ..Config::default()
        };
        let (title, details, result) = shown_until_closed(config.clone(), None).await;
        assert_eq!(title, "CarPlay can\u{2019}t open its saved data");
        assert!(details.contains("carplay.pid"), "{details}");
        assert!(result.is_err());
        let err = run_headless(config).await.unwrap_err();
        assert!(format!("{err:#}").contains("carplay.pid"), "{err:#}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod screen_tests {
    use super::native_size;
    use carplay_media::ScreenInfo;

    #[test]
    fn the_screens_own_size_only_on_a_console_without_a_chosen_size() {
        let console = ScreenInfo {
            touchscreen: true,
            console: true,
            resolution: Some((1024, 600)),
        };
        assert_eq!(native_size(&console, false), Some((1024, 600)));
        assert_eq!(native_size(&console, true), None);
        let desktop = ScreenInfo {
            console: false,
            ..console
        };
        assert_eq!(native_size(&desktop, false), None);
        let huge = ScreenInfo {
            resolution: Some((7680, 4320)),
            ..console
        };
        assert_eq!(native_size(&huge, false), Some((3840, 2160)));
        let unknown = ScreenInfo {
            resolution: None,
            ..console
        };
        assert_eq!(native_size(&unknown, false), None);
    }
}

/// Context of an error starting the receiver's own access point or its DHCP server: with
/// `wifi.mode = "auto"` the receiver then tries the network this computer is on
/// ([`retry_on_computers_network`]).
#[derive(Debug)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct OwnApFailed(pub(crate) String);

impl std::fmt::Display for OwnApFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether the receiver, after `err` ended a run, starts again on the network this
/// computer is on: its own network failed to start ([`OwnApFailed`]) under
/// `wifi.mode = "auto"`, for the first time this run (`failed_before`), and it was not
/// already on the computer's network (`on_computers_network`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn retry_on_computers_network(
    mode: crate::config::WifiMode,
    on_computers_network: bool,
    failed_before: bool,
    err: &anyhow::Error,
) -> bool {
    mode == crate::config::WifiMode::Auto
        && !on_computers_network
        && !failed_before
        && err.downcast_ref::<OwnApFailed>().is_some()
}

/// Whether an iPhone that does not connect over the network this computer is on leads to
/// one more try of the receiver's own network: the receiver is there
/// only because its own failed to start this run (`own_failed`), and has not tried it again
/// since (`retried`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn retry_own_network(
    on_computers_network: bool,
    own_failed: bool,
    retried: bool,
) -> bool {
    on_computers_network && own_failed && !retried
}

#[cfg(test)]
mod fallback_tests {
    use anyhow::Context as _;

    use super::{OwnApFailed, retry_on_computers_network, retry_own_network};
    use crate::config::WifiMode;

    #[test]
    fn an_iphone_that_does_not_come_over_the_fallback_brings_the_own_network_back_once() {
        assert!(retry_own_network(true, true, false));
        // Once per run.
        assert!(!retry_own_network(true, true, true));
        // On the computer's network by choice or because the own one cannot run here.
        assert!(!retry_own_network(true, false, false));
        // On the receiver's own network already.
        assert!(!retry_own_network(false, true, false));
    }

    #[test]
    fn only_a_failed_own_network_under_auto_moves_to_the_computers_network() {
        let failed: anyhow::Error = Err::<(), _>(std::io::Error::other("hostapd exited (1)"))
            .with_context(|| OwnApFailed("starting the access point on wlan0".into()))
            .unwrap_err();
        assert_eq!(
            format!("{failed:#}"),
            "starting the access point on wlan0: hostapd exited (1)"
        );
        assert!(retry_on_computers_network(
            WifiMode::Auto,
            false,
            false,
            &failed
        ));
        // Only once, only from the own network, only under auto.
        assert!(!retry_on_computers_network(
            WifiMode::Auto,
            false,
            true,
            &failed
        ));
        assert!(!retry_on_computers_network(
            WifiMode::Auto,
            true,
            false,
            &failed
        ));
        for mode in [WifiMode::Dedicated, WifiMode::Virtual, WifiMode::Shared] {
            assert!(!retry_on_computers_network(mode, false, false, &failed));
        }
        // Anything else that ends a run is not the own network failing to start.
        let other = anyhow::anyhow!("reading the MAC address of wlan0");
        assert!(!retry_on_computers_network(
            WifiMode::Auto,
            false,
            false,
            &other
        ));
    }
}

/// What [`run_setup`] did.
#[derive(Debug)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum FixOutcome {
    /// `carplay setup` ran (or had nothing to do); these problems are left, none if empty.
    Fixed(Vec<crate::check::Finding>),
    /// `carplay setup` ran and the receiver is restarting to use what it set up: it stops
    /// as on SIGTERM, then `main` starts this program's file again, with the same
    /// arguments and now with the capabilities. A
    /// window that is still open should close, as when the user closes it.
    Restarting,
    /// The password cannot be asked for here (no pkexec, no desktop session, or no polkit
    /// agent, as over SSH): show this command to run in a terminal, then start again.
    RunInTerminal(String),
    /// Setup failed, or the password prompt was dismissed.
    Failed(String),
}

/// The Fix button. If a problem has [`crate::check::Fix::Setup`], runs `carplay setup` as
/// root through `pkexec` (the desktop asks for the administrator password), then checks
/// again; when the receiver must start again to gain the network capabilities, asks it to
/// restart. Problems fixed by a command come back in [`FixOutcome::Fixed`] for the UI to
/// show. Waits for the password dialog, so call it from a task, not the UI thread.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub async fn run_setup(config: &Config) -> FixOutcome {
    use crate::check::{self, Fix};

    let recheck = |config: Config| async move {
        tokio::task::spawn_blocking(move || check::findings(&config))
            .await
            .unwrap_or_default()
    };
    let findings = recheck(config.clone()).await;
    if !findings.iter().any(|f| f.fix == Some(Fix::Setup)) {
        return FixOutcome::Fixed(findings);
    }
    let command = check::setup_command(&findings);
    let graphical = ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty()));
    let Some(pkexec) = crate::system::find_program("pkexec").filter(|_| graphical) else {
        return FixOutcome::RunInTerminal(command);
    };
    let mut args = vec![
        std::ffi::OsString::from("--disable-internal-agent"),
        crate::privilege::current_exe().into_os_string(),
        "setup".into(),
    ];
    if check::needs_console(&findings) {
        args.push("--console".into());
    }
    let output = match tokio::process::Command::new(&pkexec)
        .args(&args)
        .stdin(std::process::Stdio::null())
        // A receiver that stops while the password is asked for ends the request: setup
        // would otherwise start after it, writing to its closed output.
        .kill_on_drop(true)
        .output()
        .await
    {
        Ok(output) => output,
        Err(err) => {
            tracing::warn!("could not run {}: {err}", pkexec.display());
            return FixOutcome::RunInTerminal(command);
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        // pkexec: 126 when the dialog was dismissed, 127 when not authorized or there is no
        // authentication agent; anything else is setup's own status.
        return match output.status.code() {
            Some(126) => FixOutcome::Failed("the password prompt was dismissed".to_owned()),
            Some(127) if stderr.contains("authentication agent") => {
                FixOutcome::RunInTerminal(command)
            }
            Some(127) => FixOutcome::Failed(format!("not authorized: {stderr}")),
            _ => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let failures: Vec<&str> =
                    stdout.lines().filter(|l| l.starts_with("FAIL")).collect();
                FixOutcome::Failed(format!(
                    "setup failed ({}): {}",
                    output.status,
                    if failures.is_empty() {
                        stderr
                    } else {
                        failures.join("; ")
                    }
                ))
            }
        };
    }
    tracing::info!("carplay setup finished");
    if restart_for_permissions() {
        return FixOutcome::Restarting;
    }
    FixOutcome::Fixed(recheck(config.clone()).await)
}

/// If this program's file has the network permissions this process lacks (setup just
/// ran, here or in a terminal), asks for a restart into it and stops the receiver as
/// SIGTERM does (services are taken down cleanly); `main` then runs it. Returns whether it
/// did.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn restart_for_permissions() -> bool {
    let Some(program) = crate::privilege::restart_target() else {
        return false;
    };
    crate::privilege::request_restart(program, crate::privilege::Restart::ForCapabilities);
    #[cfg(target_os = "linux")]
    let _ = nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::SIGTERM);
    true
}

/// Restart on the home screen: asks `main` to start this program's file again, with the
/// same arguments, once the receiver has stopped. The caller stops it as Quit does
/// (services taken down, the firewall and Bluetooth put back, the state's lock released).
/// The new process gets the capabilities as this one did: a file's capabilities are
/// applied again at the exec, and ambient ones (systemd's `AmbientCapabilities=`) are
/// kept across it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn restart_asked() {
    tracing::info!("Restart on the home screen");
    crate::privilege::request_restart(
        crate::privilege::current_exe(),
        crate::privilege::Restart::Asked,
    );
}

/// The Fix button: runs [`run_setup`] in a task of its own, so the receiver keeps serving
/// while the password dialog is up, and sends the outcome to `done`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn fix_problems(config: &Config, done: mpsc::UnboundedSender<FixOutcome>) {
    let config = config.clone();
    tokio::spawn(async move {
        let _ = done.send(run_setup(&config).await);
    });
}

/// Problems for the home screen from `carplay check`'s probes. Problems found while
/// running (Bluetooth failing to start, the development identity) are added by the
/// receiver itself. Blocks for up to a few hundred milliseconds (it runs `nmcli`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn check_findings(config: &Config) -> Vec<carplay_ui::Finding> {
    ui_findings(&crate::check::findings(config))
}

/// `carplay check`'s findings for the home screen, in plain words ([`plain_words`]), with
/// `carplay check`'s own text (and the command to run, if any) as the technical details:
/// `fixable` when `carplay setup` fixes them. The development identity is left out: the
/// receiver reports it itself (`development-identity`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn ui_findings(findings: &[crate::check::Finding]) -> Vec<carplay_ui::Finding> {
    use crate::check::Fix;
    let restarted = crate::privilege::restarted_for_capabilities();
    findings
        .iter()
        .filter(|f| f.id != "identity-development")
        .map(|f| {
            let fixable = f.fix == Some(Fix::Setup);
            let command = match &f.fix {
                Some(Fix::Command(command)) => format!("To fix: {command}"),
                _ => String::new(),
            };
            let (title, detail, technical) = match plain_words(f.id, fixable, restarted) {
                Some((title, detail)) => (
                    carplay_ui::Text::message(title),
                    carplay_ui::Text::message(detail),
                    format!("{} {command}", f.detail).trim_end().to_owned(),
                ),
                // `carplay check`'s own words, in English as in the terminal.
                None => (
                    carplay_ui::Text::plain(f.title.clone()),
                    carplay_ui::Text::plain(f.detail.clone()),
                    command,
                ),
            };
            carplay_ui::Finding {
                id: f.id.to_owned(),
                title,
                detail,
                fixable,
                technical,
            }
        })
        .collect()
}

/// What a `carplay check` finding means for someone in the car, and what to do: the
/// catalog keys of a title and of one or two sentences (`docs/design/ui.md` 2, the
/// `finding` group of `crates/carplay-ui/locales/en.toml`). `fixable`: the Fix button fixes
/// it.
/// `restarted`: this process is the receiver starting itself again after setup
/// ([`crate::privilege::restarted_for_capabilities`]). `None` for an id without plain
/// words, which keeps `carplay check`'s own text.
fn plain_words(id: &str, fixable: bool, restarted: bool) -> Option<(&'static str, &'static str)> {
    Some(match (id, fixable) {
        // The restart happened and did not bring them; starting it the same way again
        // would not either (`privilege::restart_gains`).
        ("restart", _) if restarted => (
            "finding.restart.title-again",
            "finding.restart.detail-again",
        ),
        ("needs-setup", _) => ("finding.needs-setup.title", "finding.needs-setup.detail"),
        ("group", _) => ("finding.group.title", "finding.group.detail"),
        ("restart", _) => ("finding.restart.title", "finding.restart.detail"),
        ("nosuid", _) => ("finding.nosuid.title", "finding.nosuid.detail"),
        ("permissions-shared", true) => (
            "finding.permissions-shared.title",
            "finding.permissions-shared.detail-fix",
        ),
        ("permissions-shared", false) => (
            "finding.permissions-shared.title",
            "finding.permissions-shared.detail",
        ),
        ("identity", _) => ("finding.identity.title", "finding.identity.detail"),
        ("key-file-mode", _) => (
            "finding.key-file-mode.title",
            "finding.key-file-mode.detail",
        ),
        ("state", _) => ("finding.state.title", "finding.state.detail"),
        ("wifi", _) => ("finding.wifi.title", "finding.wifi.detail"),
        ("ap-program", _) => ("finding.ap-program.title", "finding.ap-program.detail"),
        ("rfkill-wifi", true) => (
            "finding.rfkill-wifi.title-fix",
            "finding.rfkill-wifi.detail-fix",
        ),
        ("rfkill-wifi", false) => ("finding.rfkill-wifi.title", "finding.rfkill-wifi.detail"),
        ("network-fallback", _) => (
            "finding.network-fallback.title",
            "finding.network-fallback.detail",
        ),
        ("shared-network", _) => (
            "finding.shared-network.title",
            "finding.shared-network.detail",
        ),
        ("networkmanager", true) => (
            "finding.networkmanager.title",
            "finding.networkmanager.detail",
        ),
        ("networkmanager-udev", true) => (
            "finding.networkmanager-udev.title",
            "finding.networkmanager-udev.detail",
        ),
        ("firewalld", true) => ("finding.firewalld.title", "finding.firewalld.detail"),
        // The receiver opens only firewalld while it runs, else iptables' INPUT chain; Details
        // names the chain that drops the iPhone (`check::nftables_finding`).
        ("nftables", _) => ("finding.nftables.title", "finding.nftables.detail"),
        ("xtables-lock", true) => ("finding.xtables-lock.title", "finding.xtables-lock.detail"),
        ("rfkill-bluetooth", true) => (
            "finding.rfkill-bluetooth.title-fix",
            "finding.rfkill-bluetooth.detail-fix",
        ),
        ("rfkill-bluetooth", false) => (
            "finding.rfkill-bluetooth.title",
            "finding.rfkill-bluetooth.detail",
        ),
        ("bluetooth-adapter", _) => (
            "finding.bluetooth-adapter.title",
            "finding.bluetooth-adapter.detail",
        ),
        ("bluetoothd", true) => (
            "finding.bluetoothd.title-fix",
            "finding.bluetoothd.detail-fix",
        ),
        ("bluetoothd", false) => ("finding.bluetoothd.title", "finding.bluetoothd.detail"),
        ("btmgmt", _) => ("finding.btmgmt.title", "finding.btmgmt.detail"),
        ("console-access", true) => (
            "finding.console-access.title",
            "finding.console-access.detail-fix",
        ),
        ("console-access", false) => (
            "finding.console-access.title",
            "finding.console-access.detail",
        ),
        ("audio-root", _) => ("finding.audio-root.title", "finding.audio-root.detail"),
        _ => return None,
    })
}

#[cfg(test)]
mod plain_words_tests {
    use super::plain_words;

    /// The English words of the title and the detail.
    fn english(keys: (&str, &str)) -> (String, String) {
        let text = |key| carplay_ui::i18n::text(carplay_ui::Language::English, key, &[]);
        (text(keys.0), text(keys.1))
    }

    #[test]
    fn the_nftables_warning_has_plain_words() {
        let (title, detail) = english(plain_words("nftables", false, false).unwrap());
        for text in [&title, &detail] {
            assert!(
                !text.contains("nftables") && !text.contains("iptables"),
                "{text}"
            );
        }
        assert!(!detail.contains("Fix"), "there is no Fix for it: {detail}");
    }

    #[test]
    fn restart_says_close_and_open_only_before_the_restart() {
        let (_, before) = english(plain_words("restart", false, false).unwrap());
        assert!(before.contains("open it again"), "{before}");
        let (title, after) = english(plain_words("restart", false, true).unwrap());
        assert!(
            !after.contains("open it again") && after.contains("started again"),
            "{title}: {after}"
        );
        // Other findings read the same after the restart.
        assert_eq!(
            plain_words("needs-setup", true, true),
            plain_words("needs-setup", true, false)
        );
    }
}

/// Whether the process whose `/proc/<pid>/status` is `status` ignores SIGHUP: bit 0 of
/// its `SigIgn` mask (signal 1). `false` when the line is missing or does not parse.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn ignores_hangup(status: &str) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .is_some_and(|mask| mask & 1 != 0)
}

#[cfg(test)]
mod hangup_tests {
    use super::ignores_hangup;

    #[test]
    fn sighup_ignored_is_read_from_the_status_file() {
        // `nohup sleep 1` and an ordinary shell, as Linux prints them.
        let nohup = "Name:\tsleep\nSigBlk:\t0000000000000000\nSigIgn:\t0000000000000001\n\
                     SigCgt:\t0000000000000000\n";
        assert!(ignores_hangup(nohup));
        let shell = "SigPnd:\t0000000000000000\nSigIgn:\t0000000000384004\n\
                     SigCgt:\t000000004b813efb\n";
        assert!(!ignores_hangup(shell));
        // SIGPIPE (bit 12) alone, as every Rust program ignores it.
        assert!(!ignores_hangup("SigIgn:\t0000000000001000\n"));
        assert!(!ignores_hangup(""));
        assert!(!ignores_hangup("SigIgn:\tnot hex\n"));
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::{Config, PreviewOptions, Result, UiCommand, UiEvent, mpsc, std_mpsc, watch};

    #[allow(clippy::unused_async)] // Same signature as the Linux runtime.
    pub async fn run(
        _config: Config,
        _ui: Option<std_mpsc::Sender<UiCommand>>,
        _ui_events: mpsc::UnboundedReceiver<UiEvent>,
        _shutdown: watch::Receiver<bool>,
        _preview: Option<PreviewOptions>,
        unreadable: Option<anyhow::Error>,
    ) -> Result<()> {
        if let Some(err) = unreadable {
            return Err(err);
        }
        anyhow::bail!("the receiver runs on Linux only (it drives Wi-Fi and BlueZ directly)")
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fmt::Write as _;
    use std::net::{IpAddr, SocketAddr};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use anyhow::{Context as _, Result};
    use carplay_airplay::info::{DisplayInfo, MacAddress, ReceiverInfo, default_audio_formats};
    use carplay_airplay::invite::{self, CONTROL_SERVICE_TYPE};
    use carplay_airplay::session::{SessionEvent, SessionHandle, SessionId};
    use carplay_airplay::{Receiver, ReceiverServices};
    use carplay_bluetooth::{
        AdapterRestore, Bluetooth, BluetoothEvent, Iap2Connection, PairedDevice,
    };
    use carplay_hap::AccessoryIdentity;
    use carplay_iap2::accessory::{WifiCredentials, WifiSecurity};
    use carplay_iap2::shared_network::ConnectionWatch;
    use carplay_mfi::SoftwareCoprocessor;
    use carplay_net::ap::{AccessPoint, ApConfig, ApEvent, Backend, channel_frequency};
    use carplay_net::dhcp::{DhcpConfig, DhcpServer};
    use carplay_net::firewall::{FirewallHole, FirewalldChanges};
    use carplay_net::mdns::{BrowseEvent, Mdns, ServiceHandle, ServiceSpec};
    use carplay_net::radio::CountrySource;
    use carplay_ui::{Connection, Finding, HomeAction, Message, PairedPhone, Text};
    use futures::StreamExt as _;
    use tokio::signal::unix::{Signal, SignalKind, signal};
    use tracing::{debug, info, warn};

    use super::{Config, PreviewOptions, UiCommand, UiEvent, mpsc, std_mpsc, watch};
    use crate::config::WifiBackend;
    use crate::iap2::{self, Iap2Setup};
    use crate::media::Media;
    use crate::network::{self, Choice, NoNetwork, Plan};
    use crate::pidfile::{AlreadyRunning, PidFile};
    use crate::preview::{InputSink, Preview, PreviewInput};
    use crate::shared::{Change, Shared};
    use crate::state::{AdapterSettings, FirewalldRestore, State};
    use carplay_metadata::metadata::Metadata;

    /// The AirPlay control port. Phones find it through Bonjour, so it need not be fixed,
    /// but 7000 is what every receiver uses.
    const CONTROL_PORT: u16 = 7000;
    /// Prefix length of the access point's network.
    const PREFIX_LEN: u8 = 24;
    /// How long a Bluetooth pairing window stays open.
    const PAIRING_WINDOW: Duration = Duration::from_secs(180);
    /// While no iPhone has paired yet, the window is renewed this long before BlueZ would
    /// close it.
    const PAIRING_RENEW_MARGIN: Duration = Duration::from_secs(30);
    /// After an iPhone pairs, the window stays open at least this long for the move to
    /// Wi-Fi.
    const PAIRING_HANDOFF: Duration = Duration::from_secs(60);
    /// How long to wait before trying again when the pairing window cannot be opened while
    /// no iPhone has paired (Bluetooth off, adapter gone).
    const PAIRING_RETRY: Duration = Duration::from_secs(30);
    /// Upper bound for the Bluetooth shutdown: putting the Class of Device back can wait
    /// out a page in progress.
    const BLUETOOTH_STOP: Duration = Duration::from_secs(15);
    /// Upper bound for the access point's shutdown: its program gets 5 s to exit after
    /// SIGTERM, then the interface is put back. Cut short, the putting back would go on
    /// in the background while the next start sets the interface up again.
    const AP_STOP: Duration = Duration::from_secs(10);
    /// Upper bound for the CarPlay server's connections to close at shutdown.
    const SESSIONS_STOP: Duration = Duration::from_secs(2);
    /// How often to try reaching a known iPhone over Bluetooth while idle.
    const RECONNECT_INTERVAL: Duration = Duration::from_secs(15);
    /// Invites to a phone that advertised `_carplay-ctrl._tcp`, and the gap between them.
    const INVITE_ATTEMPTS: u32 = 5;
    const INVITE_GAP: Duration = Duration::from_secs(2);
    /// How often to look at the host's Wi-Fi connection when running beside it, or at the
    /// host's network when the iPhone is sent there (`follow_shared`).
    const STATION_CHECK_INTERVAL: Duration = Duration::from_secs(5);
    /// How long the host's Wi-Fi connection may be down before CarPlay's network pauses so
    /// it can reconnect on any channel (only while no phone is connected).
    const STATION_LOST_GRACE: Duration = Duration::from_secs(20);
    /// How long CarPlay's network stays paused waiting for the host to reconnect.
    const STATION_RECONNECT_WAIT: Duration = Duration::from_secs(30);
    /// After Disconnect on the home screen, how long the receiver does not call iPhones
    /// back (over Bluetooth or with an invite). A phone can still connect by itself.
    const DISCONNECT_HOLD_OFF: Duration = Duration::from_secs(120);
    /// How long the home screen shows a pairing code.
    const CODE_SHOWN: Duration = Duration::from_secs(60);
    /// How long the home screen says "Connecting" after a phone paired.
    const CONNECTING_SHOWN: Duration = Duration::from_secs(90);
    /// Ids of the problems the receiver finds while running.
    const BLUETOOTH_FINDING: &str = "bluetooth-unavailable";
    const IDENTITY_FINDING: &str = "development-identity";
    const SETTINGS_FINDING: &str = "settings-not-saved";
    /// Something stopped the receiver that nothing on the home screen can fix.
    const FATAL_FINDING: &str = "cannot-start";
    /// The network did not start (the error is the detail).
    const NETWORK_FINDING: &str = "network-failed";
    /// After Fix: the password cannot be asked for here, or setup did not finish.
    const SETUP_TERMINAL_FINDING: &str = "setup-in-terminal";
    const SETUP_FAILED_FINDING: &str = "setup-failed";
    /// On a shared network, the iPhone did not connect after being asked.
    const SHARED_FINDING: &str = "shared-network-no-connection";
    /// The receiver's own network did not start, so the network this computer is on is
    /// used instead.
    const AP_FAILED_FINDING: &str = "own-network-failed";
    /// Findings `carplay check` does not make, kept when its findings are refreshed.
    const KEPT_FINDINGS: [&str; 9] = [
        AP_FAILED_FINDING,
        BLUETOOTH_FINDING,
        IDENTITY_FINDING,
        SETTINGS_FINDING,
        NETWORK_FINDING,
        SETUP_TERMINAL_FINDING,
        SETUP_FAILED_FINDING,
        SHARED_FINDING,
        iap2::NO_NETWORK_FINDING,
    ];
    /// How often the problems are checked again while the receiver waits for a fix.
    const RECHECK_INTERVAL: Duration = Duration::from_secs(5);

    /// Why `run_services` returned without an error.
    enum Exit {
        /// Asked to stop.
        Stopped,
        /// Start the network again, for example on the channel the host's Wi-Fi moved to.
        /// With `wait_for`, first give that interface time to reconnect.
        Restart { wait_for: Option<String> },
        /// Settings changed on the home screen: start again with this configuration.
        Reconfigure(Box<Config>),
        /// On this computer's network because the receiver's own failed to start, an
        /// iPhone did not connect: try the receiver's own network once more.
        TryOwnNetwork,
    }

    /// Everything that asks the receiver to stop: SIGINT, SIGTERM, SIGHUP (the terminal it
    /// runs in closed) and the UI's shutdown flag. Set up once, so a signal is never missed
    /// between restarts.
    struct Stop {
        shutdown: watch::Receiver<bool>,
        interrupt: Signal,
        terminate: Signal,
        /// `None` when SIGHUP was ignored as the receiver started ([`hangup`]).
        hangup: Option<Signal>,
        /// `SIGUSR1`, sent by `carplay pair`.
        pair: Signal,
    }

    /// What [`Stop::next`] was asked for.
    enum Request {
        Stop,
        /// `carplay pair` asked for a pairing window.
        Pair,
    }

    impl Stop {
        fn new(shutdown: watch::Receiver<bool>) -> Result<Self> {
            let hangup = hangup().context("SIGHUP handler")?;
            if hangup.is_none() {
                info!("SIGHUP is ignored (nohup): closing the terminal does not stop CarPlay");
            }
            Ok(Self {
                shutdown,
                interrupt: signal(SignalKind::interrupt()).context("SIGINT handler")?,
                terminate: signal(SignalKind::terminate()).context("SIGTERM handler")?,
                hangup,
                pair: signal(SignalKind::user_defined1()).context("SIGUSR1 handler")?,
            })
        }

        /// Resolves when a stop is requested. Cancel-safe.
        async fn requested(&mut self) {
            loop {
                if let Request::Stop = self.next().await {
                    return;
                }
                info!("`carplay pair` ignored while the network restarts");
            }
        }

        /// Resolves with the next stop or pairing request. Cancel-safe.
        async fn next(&mut self) -> Request {
            loop {
                tokio::select! {
                    _ = self.interrupt.recv() => { info!("SIGINT"); return Request::Stop; }
                    _ = self.terminate.recv() => { info!("SIGTERM"); return Request::Stop; }
                    () = next_signal(self.hangup.as_mut()) => {
                        info!("SIGHUP: the terminal CarPlay runs in closed");
                        return Request::Stop;
                    }
                    Some(()) = self.pair.recv() => return Request::Pair,
                    changed = self.shutdown.changed() => {
                        if changed.is_err() || *self.shutdown.borrow() { return Request::Stop; }
                    }
                }
            }
        }
    }

    pub async fn run(
        mut config: Config,
        ui: Option<std_mpsc::Sender<UiCommand>>,
        mut ui_events: mpsc::UnboundedReceiver<UiEvent>,
        shutdown: watch::Receiver<bool>,
        preview: Option<PreviewOptions>,
        unreadable: Option<anyhow::Error>,
    ) -> Result<()> {
        // With a window, problems that stop the network are shown with Fix instead of
        // ending the receiver, and failures nothing can fix are shown until it closes.
        let has_window = ui.is_some();
        let mut media = Media::new(ui, config.audio.playback, config.audio.microphone);
        if has_window {
            adopt_screen(&mut config, &mut media).await;
        }
        let system_language = crate::settings::system_language(|name| std::env::var(name).ok());
        info!(language = system_language.code(), "the system's language");
        media.update_home(|home| {
            config.name().clone_into(&mut home.receiver_name);
            home.system_language = system_language;
            home.settings.language = config.language;
            home.dark = config.display.night_mode.unwrap_or(true);
            home.can_quit = true;
            home.pairing_window_secs = u32::try_from(PAIRING_WINDOW.as_secs()).unwrap_or(u32::MAX);
            home.bluetooth = config.bluetooth.enabled;
            // The defaults stand in for unreadable settings: checking them says nothing.
            if unreadable.is_none() {
                home.findings = super::check_findings(&config);
            }
        });
        let signals = shutdown.clone();
        let result = match unreadable {
            Some(error) => {
                // Its input channel would keep the wait below from seeing the window close.
                drop(preview);
                Err(Fatal {
                    what: SETTINGS_FILE,
                    error,
                })
            }
            None => {
                serve(
                    config,
                    has_window,
                    &mut media,
                    &mut ui_events,
                    shutdown,
                    preview,
                )
                .await
            }
        };
        let Err(fatal) = result else {
            return Ok(());
        };
        if has_window {
            show_fatal(&mut media, &fatal);
            if media.has_window() {
                info!(
                    "CarPlay cannot start ({:#}); the window says why until it is closed",
                    fatal.error
                );
                wait_for_quit(&mut ui_events, signals).await;
            }
        }
        Err(fatal.error)
    }

    /// What the home screen says about a failure that stops the receiver: the catalog keys
    /// of a title and a sentence, as in [`Finding`]. The screen adds what to do (fix it,
    /// start again).
    type Failure = (&'static str, &'static str);

    const SETTINGS_FILE: Failure = (
        "finding.cannot-start.settings-file.title",
        "finding.cannot-start.settings-file.detail",
    );
    const PREVIEW: Failure = (
        "finding.cannot-start.preview.title",
        "finding.cannot-start.preview.detail",
    );
    const IDENTITY: Failure = (
        "finding.cannot-start.identity.title",
        "finding.cannot-start.identity.detail",
    );
    const STATE: Failure = (
        "finding.cannot-start.state.title",
        "finding.cannot-start.state.detail",
    );
    const ALREADY_RUNNING: Failure = (
        "finding.cannot-start.already-running.title",
        "finding.cannot-start.already-running.detail",
    );
    const WIFI_ADDRESS: Failure = (
        "finding.cannot-start.wifi-address.title",
        "finding.cannot-start.wifi-address.detail",
    );
    const OTHER: Failure = (
        "finding.cannot-start.general.title",
        "finding.cannot-start.general.detail",
    );

    #[test]
    fn every_failure_has_its_words_in_the_catalog() {
        for (title, detail) in [
            SETTINGS_FILE,
            PREVIEW,
            IDENTITY,
            STATE,
            ALREADY_RUNNING,
            WIFI_ADDRESS,
            OTHER,
        ] {
            assert!(carplay_ui::i18n::has_message(title), "{title}");
            assert!(carplay_ui::i18n::has_message(detail), "{detail}");
        }
    }

    /// A failure that stops the receiver, and what the home screen says about it.
    struct Fatal {
        what: Failure,
        error: anyhow::Error,
    }

    impl From<anyhow::Error> for Fatal {
        fn from(error: anyhow::Error) -> Self {
            Self { what: OTHER, error }
        }
    }

    /// Turns an error into a [`Fatal`] the home screen describes as `what`.
    fn fatal(what: Failure) -> impl FnOnce(anyhow::Error) -> Fatal {
        move |error| Fatal { what, error }
    }

    /// Locks the state directory `dir` for this receiver ([`PidFile`]), creating it if need
    /// be. Without the lock it does not start, also when the lock cannot be taken (a
    /// read-only directory, say): it could not tell whether another receiver runs there.
    fn lock_state(dir: &std::path::Path) -> Result<PidFile, Fatal> {
        crate::state::create_private_dir(dir)
            .and_then(|()| PidFile::create(dir))
            .map_err(|error| Fatal {
                what: if error.is::<AlreadyRunning>() {
                    ALREADY_RUNNING
                } else {
                    STATE
                },
                error,
            })
    }

    /// Shows a failure that stops the receiver, alone: the checks' problems would offer a
    /// Fix that nothing is left to carry out.
    fn show_fatal(media: &mut Media, fatal: &Fatal) {
        let (title, detail) = fatal.what;
        media.update_home(|home| {
            home.findings = vec![Finding {
                id: FATAL_FINDING.to_owned(),
                title: Text::message(title),
                detail: Text::message(detail),
                fixable: false,
                technical: format!("{:#}.", fatal.error),
            }];
            home.connection = Connection::Stopped;
        });
    }

    /// Waits for the window to close or Quit, SIGINT, SIGTERM or SIGHUP (handlers set up
    /// earlier stay in place, so the signals must be taken here), or the main thread's
    /// shutdown.
    async fn wait_for_quit(
        ui_events: &mut mpsc::UnboundedReceiver<UiEvent>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let mut interrupt = signal(SignalKind::interrupt()).ok();
        let mut terminate = signal(SignalKind::terminate()).ok();
        let mut hangup = hangup().ok().flatten();
        loop {
            tokio::select! {
                () = next_signal(interrupt.as_mut()) => return,
                () = next_signal(terminate.as_mut()) => return,
                () = next_signal(hangup.as_mut()) => return,
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                event = ui_events.recv() => match event {
                    None | Some(UiEvent::Quit | UiEvent::Home(HomeAction::Quit)) => return,
                    // Pressed on Settings just before the receiver stopped (the page closes then).
                    Some(UiEvent::Home(HomeAction::Restart)) => {
                        super::restart_asked();
                        return;
                    }
                    Some(_) => {}
                },
            }
        }
    }

    /// Resolves at `deadline`; never without one.
    async fn sleep_until_some(deadline: Option<tokio::time::Instant>) {
        match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    }

    /// Resolves when `signal` arrives; never without a handler.
    async fn next_signal(signal: Option<&mut Signal>) {
        match signal {
            Some(signal) => {
                signal.recv().await;
            }
            None => std::future::pending().await,
        }
    }

    /// SIGHUP, which ends the receiver as SIGTERM does: closing the terminal it was started
    /// from sends it. `None` when SIGHUP was ignored as the receiver started (`nohup`), so
    /// it stays ignored; a handler set up here would replace that.
    fn hangup() -> std::io::Result<Option<Signal>> {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        if super::ignores_hangup(&status) {
            return Ok(None);
        }
        signal(SignalKind::hangup()).map(Some)
    }

    /// Starts the receiver and runs it until asked to stop. Errors are failures nothing on
    /// the home screen can fix.
    #[allow(clippy::too_many_lines)]
    async fn serve(
        mut config: Config,
        has_window: bool,
        media: &mut Media,
        ui_events: &mut mpsc::UnboundedReceiver<UiEvent>,
        shutdown: watch::Receiver<bool>,
        preview: Option<PreviewOptions>,
    ) -> Result<(), Fatal> {
        let mut stop = Stop::new(shutdown)?;
        // First, before anything reads or changes the state: a receiver already running
        // with it would have its firewalld and Bluetooth changes undone by this one's
        // repairs, and the two would write over each other's state. Written once SIGUSR1 is
        // handled: by default it would end the process.
        let _pid_file = lock_state(&config.state_dir())?;
        let metadata = Metadata::new();
        metadata.set("receiver", receiver_metadata(&config));
        let preview = match preview {
            Some(options) => {
                let sink = InputSink {
                    events: options.input,
                    width: config.display.width,
                    height: config.display.height,
                };
                Some(
                    Preview::start(options.addr, sink, metadata.clone())
                        .await
                        .map_err(fatal(PREVIEW))?,
                )
            }
            None => None,
        };
        media.set_connection(Connection::Starting(Text::message("status.starting")));

        // Identity and state first: without them nothing else is worth starting.
        let (identity, identity_source) = config.load_identity().map_err(fatal(IDENTITY))?;
        info!(
            from = %identity_source,
            common_name = identity.common_name(),
            "MFi identity loaded"
        );
        if identity_source == crate::config::IdentitySource::Embedded
            && carplay_mfi::embedded::SOURCE == carplay_mfi::embedded::EmbeddedSource::Development
        {
            warn!(
                "running with the development identity: iPhones will refuse MFi \
                 authentication; use a build with a real identity (or identity_dir)"
            );
            media.update_home(|home| {
                home.findings.push(Finding {
                    id: IDENTITY_FINDING.to_owned(),
                    title: Text::message("finding.development-identity.title"),
                    detail: Text::message("finding.development-identity.detail"),
                    fixable: false,
                    technical: "This build has no Apple MFi identity; iPhones refuse MFi \
                                authentication with the development identity."
                        .to_owned(),
                });
            });
        }
        let coprocessor = Arc::new(SoftwareCoprocessor::new(identity));
        let state = Arc::new(State::open(&config.state_dir()).map_err(fatal(STATE))?);
        let accessory = Arc::new(state.accessory_identity());
        info!(
            state = %state.path().display(),
            pairing_id = accessory.pairing_id(),
            paired_phones = state.paired_count(),
            "receiver identity"
        );

        // Once running beside the host's Wi-Fi, later restarts stay beside it.
        let mut beside: Option<String> = None;
        // The receiver's own network failed to start this run (`wifi.mode = "auto"` then
        // uses the network this computer is on), until a Fix asks to try again.
        let mut ap_failed: Option<String> = None;
        // The receiver's own network was tried again after an iPhone did not come over the
        // computer's; once per run.
        let mut own_retried = false;
        // Network failures in a row, for how long to wait before trying again.
        let mut failures: u32 = 0;
        loop {
            // What the settings page starts from, also while waiting for a fix.
            media.update_home(|home| home.settings = crate::settings::for_screen(&config));
            if has_window && blocked(media.home()) {
                match wait_for_fix(&mut config, media, ui_events, &mut stop, None).await {
                    Wait::Stop => return Ok(()),
                    Wait::Retry => {}
                    Wait::Reconfigure(next) => {
                        apply_settings(&mut config, *next, media, &metadata, preview.as_ref());
                        continue;
                    }
                }
            }
            // The receiver's own access point, or the network this computer is on (see
            // `network::decide`); a network that cannot be used stops here, before
            // Bluetooth starts.
            let own_ap = network::own_ap(&config, beside.as_deref(), ap_failed.as_deref());
            let (plan, shared) = match network::choose(&config, &own_ap) {
                Ok(choice) => chosen(choice),
                Err(err) if has_window => {
                    log_no_network(&err);
                    failures += 1;
                    let retry_in = retry_delay(failures);
                    show_network_failure(media, &config, &err, retry_in).await;
                    match wait_for_fix(&mut config, media, ui_events, &mut stop, Some(retry_in))
                        .await
                    {
                        Wait::Stop => return Ok(()),
                        Wait::Retry => {
                            ap_failed = None;
                            continue;
                        }
                        Wait::Reconfigure(next) => {
                            apply_settings(&mut config, *next, media, &metadata, preview.as_ref());
                            continue;
                        }
                    }
                }
                Err(err) => {
                    log_no_network(&err);
                    return Err(err.into());
                }
            };
            show_own_network_failed(media, shared.as_ref(), ap_failed.as_deref());
            if shared.is_none() {
                // That an iPhone did not come over this computer's network: not this one's.
                media.update_home(|home| home.findings.retain(|f| f.id != SHARED_FINDING));
            }
            let radio = plan.parent.as_deref().unwrap_or(&plan.interface);
            let naming_mac = carplay_net::wifi::permanent_address(radio)
                .map_or_else(|| carplay_net::iface::mac_address(radio), Ok)
                .with_context(|| format!("reading the MAC address of {radio}"))
                .map_err(fatal(WIFI_ADDRESS))?;
            let ssid = config
                .wifi
                .ssid
                .clone()
                .unwrap_or_else(|| config.default_ssid());
            media.update_home(|home| {
                config.name().clone_into(&mut home.receiver_name);
                home.settings = crate::settings::for_screen(&config);
            });
            let passphrase = config
                .wifi
                .passphrase
                .clone()
                .unwrap_or_else(|| state.wifi_passphrase());

            let mut services = Services::default();
            let result = run_services(
                &mut config,
                &mut services,
                media,
                Startup {
                    plan: &plan,
                    shared: shared.as_ref(),
                    naming_mac,
                    ssid: &ssid,
                    passphrase: &passphrase,
                    coprocessor: coprocessor.clone(),
                    state: state.clone(),
                    accessory: accessory.clone(),
                    metadata: metadata.clone(),
                    retry_own: super::retry_own_network(
                        shared.is_some(),
                        ap_failed.is_some(),
                        own_retried,
                    ),
                    failures: &mut failures,
                },
                ui_events,
                &mut stop,
                preview.as_ref(),
            )
            .await;
            match result {
                Ok(Exit::Restart { wait_for }) => {
                    media.set_connection(Connection::Starting(Text::message(
                        "status.restarting-wifi",
                    )));
                    services.stop().await;
                    beside.clone_from(&plan.parent);
                    if let Some(interface) = wait_for
                        && !wait_for_station(&interface, &mut stop).await
                    {
                        return Ok(());
                    }
                }
                Ok(Exit::TryOwnNetwork) => {
                    media.set_connection(Connection::Starting(Text::message(
                        "status.starting-own-wifi",
                    )));
                    services.stop().await;
                    ap_failed = None;
                    own_retried = true;
                }
                Ok(Exit::Reconfigure(next)) => {
                    media.set_connection(Connection::Starting(Text::message(
                        "status.saving-settings",
                    )));
                    services.stop().await;
                    beside.clone_from(&plan.parent);
                    apply_settings(&mut config, *next, media, &metadata, preview.as_ref());
                }
                // `wifi.mode = "auto"`: the receiver's own network did not start, so the
                // network this computer is on is tried instead.
                Err(err)
                    if super::retry_on_computers_network(
                        config.wifi.mode,
                        shared.is_some(),
                        ap_failed.is_some(),
                        &err,
                    ) =>
                {
                    services.stop().await;
                    warn!("{err:#}; trying the network this computer is on instead");
                    ap_failed = Some(format!("{err:#}"));
                }
                Err(err) if has_window => {
                    // Not the session that may have run until now (the access point program
                    // can exit under one).
                    media.set_connection(Connection::Starting(Text::message(
                        "status.restarting-wifi",
                    )));
                    services.stop().await;
                    failures += 1;
                    let retry_in = retry_delay(failures);
                    show_network_failure(media, &config, &err, retry_in).await;
                    match wait_for_fix(&mut config, media, ui_events, &mut stop, Some(retry_in))
                        .await
                    {
                        Wait::Stop => return Ok(()),
                        Wait::Retry => ap_failed = None,
                        Wait::Reconfigure(next) => {
                            apply_settings(&mut config, *next, media, &metadata, preview.as_ref());
                        }
                    }
                }
                other => {
                    media.set_connection(Connection::Starting(Text::message("status.stopping")));
                    services.stop().await;
                    return Ok(other.map(drop)?);
                }
            }
        }
    }

    /// Saves the settings the home screen sent. A new language alone takes effect at once:
    /// the home screen shows it, and nothing restarts. Any other change needs Wi-Fi and
    /// Bluetooth restarted: the configuration to restart with comes back. A failure to
    /// save is shown on the home screen.
    fn save_settings(
        config: &mut Config,
        media: &mut Media,
        wanted: &carplay_ui::Settings,
    ) -> Option<Config> {
        let shown = media.home().settings.clone();
        match crate::settings::save(config, &shown, wanted) {
            Ok(Some(next)) if !wanted.restarts(&shown) => {
                info!(language = next.language.code(), "language saved");
                config.language = next.language;
                media.update_home(|home| {
                    home.settings.language = next.language;
                    home.findings.retain(|f| f.id != SETTINGS_FINDING);
                });
                None
            }
            Ok(next) => next,
            Err(err) => {
                show_settings_error(media, &err);
                None
            }
        }
    }

    /// Says on the home screen that settings could not be saved.
    fn show_settings_error(media: &mut Media, err: &anyhow::Error) {
        warn!("settings not saved: {err:#}");
        media.update_home(|home| {
            home.findings.retain(|f| f.id != SETTINGS_FINDING);
            home.findings.push(Finding {
                id: SETTINGS_FINDING.to_owned(),
                title: Text::message("finding.settings-not-saved.title"),
                detail: Text::message("finding.settings-not-saved.detail"),
                fixable: false,
                technical: format!("{err:#}."),
            });
        });
    }

    /// Waits briefly for the window (it opens alongside) to say what screen it found. On a
    /// screen without a desktop the window fills the screen, so unless a size was chosen
    /// CarPlay gets the screen's own resolution.
    async fn adopt_screen(config: &mut Config, media: &mut Media) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while carplay_media::screen_info().is_none() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let Some(screen) = carplay_media::screen_info() else {
            return;
        };
        if let Some(size) = super::native_size(&screen, config.display.size_chosen) {
            info!(
                width = size.0,
                height = size.1,
                "CarPlay at the screen's own resolution"
            );
            (config.display.width, config.display.height) = size;
            media.set_screen_size(size.0, size.1);
        }
    }

    /// Starts using the settings saved on the home screen; the preview page, if any, maps
    /// its taps onto a new screen size.
    fn apply_settings(
        config: &mut Config,
        next: Config,
        media: &mut Media,
        metadata: &Metadata,
        preview: Option<&Preview>,
    ) {
        let resized = (next.display.width, next.display.height)
            != (config.display.width, config.display.height);
        *config = next;
        if resized {
            media.set_screen_size(config.display.width, config.display.height);
            if let Some(preview) = preview {
                preview.set_screen_size(config.display.width, config.display.height);
            }
        }
        media.update_home(|home| {
            home.findings.retain(|f| f.id != SETTINGS_FINDING);
        });
        metadata.set("receiver", receiver_metadata(config));
    }

    /// What the preview page shows about the receiver.
    fn receiver_metadata(config: &Config) -> serde_json::Value {
        serde_json::json!({
            "name": config.name(),
            "width": config.display.width,
            "height": config.display.height,
            "hostApp": config
                .host_app
                .enabled
                .then(|| config.host_label()),
        })
    }

    /// What [`wait_for_fix`] ended with.
    enum Wait {
        /// Asked to stop (or restarting after setup).
        Stop,
        /// What stopped the network is gone: start it again.
        Retry,
        /// Settings were saved on the home screen: start again with them.
        Reconfigure(Box<Config>),
    }

    /// Whether the home screen shows a problem that keeps the network from starting.
    fn blocked(home: &carplay_ui::HomeModel) -> bool {
        home.findings
            .iter()
            .any(|f| crate::check::NETWORK_BLOCKERS.contains(&f.id.as_str()))
    }

    /// `carplay check`'s findings, checked again off the async threads.
    async fn recheck(config: &Config) -> Vec<Finding> {
        let config = config.clone();
        tokio::task::spawn_blocking(move || super::check_findings(&config))
            .await
            .unwrap_or_default()
    }

    /// Replaces `carplay check`'s findings on the home screen, keeping the receiver's own.
    fn replace_check_findings(media: &mut Media, found: Vec<Finding>) {
        media.update_home(|home| {
            home.findings
                .retain(|f| KEPT_FINDINGS.contains(&f.id.as_str()));
            home.findings.extend(found);
        });
    }

    /// How long to wait before starting the network again after `failures` failures in a
    /// row that no check explains: 30 s, doubling, at most 5 minutes.
    fn retry_delay(failures: u32) -> Duration {
        let doubled = 30_u64 << failures.saturating_sub(1).min(4);
        Duration::from_secs(doubled.min(300))
    }

    /// What the home screen says about trying again after `delay`: in seconds under a
    /// minute, else in whole minutes ("30 seconds", "1 minute", "4 minutes").
    fn retry_words(delay: Duration) -> Text {
        let secs = delay.as_secs();
        let message = if secs < 60 {
            Message::new("finding.network-failed.detail-seconds").with("count", secs)
        } else {
            Message::new("finding.network-failed.detail-minutes").with("count", secs / 60)
        };
        message.into()
    }

    /// Shows that the network did not start, with what the checks find. If they explain
    /// it, the network starts again once they no longer do; else after `retry_in`.
    async fn show_network_failure(
        media: &mut Media,
        config: &Config,
        err: &anyhow::Error,
        retry_in: Duration,
    ) {
        warn!("the network did not start: {err:#}");
        let found = recheck(config).await;
        replace_check_findings(media, found);
        let detail = if blocked(media.home()) {
            Text::message("finding.network-failed.detail-blocked")
        } else {
            info!(
                seconds = retry_in.as_secs(),
                "nothing found explains it; trying again later"
            );
            retry_words(retry_in)
        };
        media.update_home(|home| {
            home.findings.retain(|f| f.id != NETWORK_FINDING);
            home.findings.insert(
                0,
                Finding {
                    id: NETWORK_FINDING.to_owned(),
                    title: Text::message("finding.network-failed.title"),
                    detail,
                    fixable: false,
                    technical: format!("{err:#}"),
                },
            );
        });
    }

    /// Shows what the Fix button did. Returns whether the receiver is restarting.
    fn show_fix_outcome(media: &mut Media, outcome: super::FixOutcome) -> bool {
        use super::FixOutcome;
        let note = |id: &str, title: &'static str, detail: &'static str, technical| Finding {
            id: id.to_owned(),
            title: Text::message(title),
            detail: Text::message(detail),
            fixable: false,
            technical,
        };
        let without_notes = |findings: &mut Vec<Finding>| {
            findings.retain(|f| f.id != SETUP_TERMINAL_FINDING && f.id != SETUP_FAILED_FINDING);
        };
        match outcome {
            FixOutcome::Restarting => {
                info!("setup done; restarting with the network permissions");
                media.set_connection(Connection::Starting(Text::message("status.setup-done")));
                return true;
            }
            FixOutcome::Fixed(left) => {
                info!(problems_left = left.len(), "setup done");
                replace_check_findings(media, super::ui_findings(&left));
                media.update_home(|home| without_notes(&mut home.findings));
            }
            FixOutcome::RunInTerminal(command) => {
                info!(%command, "no password prompt here; showing the setup command");
                media.update_home(|home| {
                    without_notes(&mut home.findings);
                    home.findings.insert(
                        0,
                        note(
                            SETUP_TERMINAL_FINDING,
                            "finding.setup-in-terminal.title",
                            "finding.setup-in-terminal.detail",
                            format!(
                                "{command}\n(No password prompt here: pkexec needs a desktop \
                                 session with a polkit agent.)"
                            ),
                        ),
                    );
                });
            }
            FixOutcome::Failed(reason) => {
                warn!("setup did not finish: {reason}");
                media.update_home(|home| {
                    without_notes(&mut home.findings);
                    home.findings.insert(
                        0,
                        note(
                            SETUP_FAILED_FINDING,
                            "finding.setup-failed.title",
                            "finding.setup-failed.detail",
                            format!("Setup stopped: {reason}."),
                        ),
                    );
                });
            }
        }
        false
    }

    /// The window stays on the home screen with the problems while the network cannot
    /// start: Fix runs `carplay setup`, and the problems are checked again every few
    /// seconds, so a switch turned on or setup run in a terminal is noticed. Returns when
    /// asked to stop, or when nothing blocks the network any more.
    async fn wait_for_fix(
        config: &mut Config,
        media: &mut Media,
        ui_events: &mut mpsc::UnboundedReceiver<UiEvent>,
        stop: &mut Stop,
        retry_in: Option<Duration>,
    ) -> Wait {
        info!("waiting for the problems on the home screen to be fixed");
        let waiting = || Connection::Starting(Text::message("status.cannot-start-yet"));
        media.set_connection(waiting());
        // Problems the checks find are checked again until they are gone; a failure no
        // check explains is tried again after `retry_in`.
        let watch_checks = blocked(media.home());
        let retry_at = retry_in
            .filter(|_| !watch_checks)
            .map(|delay| tokio::time::Instant::now() + delay);
        let (done_tx, mut done) = mpsc::unbounded_channel();
        let mut fixing = false;
        let mut restarting = false;
        let mut tick = tokio::time::interval(RECHECK_INTERVAL);
        tick.reset();
        // The network starts again: the failure that brought the wait is no longer shown.
        let without_failure = |media: &mut Media| {
            media.update_home(|home| home.findings.retain(|f| f.id != NETWORK_FINDING));
        };
        let retry = |media: &mut Media| {
            without_failure(media);
            Wait::Retry
        };
        // The window's events end without Quit when it fails; the receiver then runs on
        // headless (`main`) and goes on waiting. Closing the window sends Quit and stops.
        let mut window_events = true;
        loop {
            tokio::select! {
                () = stop.requested() => return Wait::Stop,
                Some(outcome) = done.recv() => {
                    fixing = false;
                    let fixed = matches!(outcome, super::FixOutcome::Fixed(_));
                    if show_fix_outcome(media, outcome) {
                        restarting = true;
                        continue;
                    }
                    if fixed && !blocked(media.home()) {
                        return retry(media);
                    }
                    media.set_connection(waiting());
                }
                _ = tick.tick(), if watch_checks && !fixing && !restarting => {
                    let found = recheck(config).await;
                    replace_check_findings(media, found);
                    if super::restart_for_permissions() {
                        restarting = true;
                        show_fix_outcome(media, super::FixOutcome::Restarting);
                    } else if !blocked(media.home()) {
                        info!("nothing blocks the network any more; starting it");
                        return retry(media);
                    }
                }
                () = sleep_until_some(retry_at), if !fixing && !restarting => {
                    info!("starting the network again");
                    return retry(media);
                }
                event = ui_events.recv(), if window_events => match event {
                    None => window_events = false,
                    Some(UiEvent::Quit | UiEvent::Home(HomeAction::Quit)) => return Wait::Stop,
                    Some(UiEvent::Home(HomeAction::Restart)) => {
                        super::restart_asked();
                        return Wait::Stop;
                    }
                    Some(UiEvent::Home(HomeAction::FixProblems)) => {
                        if !fixing && !restarting {
                            fixing = true;
                            media.set_connection(Connection::Starting(Text::message("status.fixing")));
                            super::fix_problems(config, done_tx.clone());
                        }
                    }
                    Some(UiEvent::Home(HomeAction::SaveSettings(wanted))) => {
                        if let Some(next) = save_settings(config, media, &wanted) {
                            info!("settings saved; starting the network with them");
                            without_failure(media);
                            return Wait::Reconfigure(Box::new(next));
                        }
                    }
                    Some(UiEvent::Home(action)) => {
                        debug!(?action, "not available until the network runs");
                    }
                    Some(event) => media.on_ui_event(&event),
                },
            }
        }
    }

    /// The plan to run, and the network this computer is on if that is used; logs which
    /// network was chosen and why.
    fn chosen(choice: Choice) -> (Plan, Option<Shared>) {
        match choice {
            Choice::OwnAp(plan) => {
                info!("the receiver's own Wi-Fi network: {}", plan.summary);
                info!(
                    "Wi-Fi channel {} ({}): {}",
                    plan.channel, plan.band, plan.channel_reason
                );
                if let Some(country) = &plan.country {
                    let text = network::country_text(country);
                    if country.is_guess() {
                        warn!("Wi-Fi country {text}");
                    } else {
                        info!("Wi-Fi country {text}");
                    }
                }
                (plan, None)
            }
            Choice::Shared { shared, fallback } => {
                if !fallback.is_empty() {
                    let reasons: Vec<String> = fallback.iter().map(ToString::to_string).collect();
                    info!(
                        "the receiver's own Wi-Fi network cannot run here ({}); using the \
                         network this computer is on instead",
                        reasons.join("; ")
                    );
                }
                info!("{}", shared.summary());
                (shared.plan(), Some(shared))
            }
        }
    }

    /// Logs why the network this computer is on could not be used either (the home screen
    /// and the error say it in plain words).
    fn log_no_network(err: &anyhow::Error) {
        if let Some(NoNetwork {
            shared: Some(shared),
            ..
        }) = err.downcast_ref::<NoNetwork>()
        {
            info!("the network this computer is on cannot be used: {shared:#}");
        }
    }

    /// Says on the home screen that the receiver's own network did not start (`failed`),
    /// so the iPhone is sent to the network this computer is on.
    fn show_own_network_failed(media: &mut Media, shared: Option<&Shared>, failed: Option<&str>) {
        media.update_home(|home| {
            home.findings.retain(|f| f.id != AP_FAILED_FINDING);
            if let (Some(shared), Some(failed)) = (shared, failed) {
                home.findings.push(Finding {
                    id: AP_FAILED_FINDING.to_owned(),
                    title: Text::message("finding.own-network-failed.title"),
                    detail: match shared.ssid() {
                        Some(ssid) => Message::new("finding.own-network-failed.detail-network")
                            .with("network", ssid)
                            .into(),
                        None => Text::message("finding.own-network-failed.detail"),
                    },
                    fixable: false,
                    technical: format!(
                        "CarPlay's own Wi-Fi network did not start ({failed}). {}",
                        shared.fallback_sentence()
                    ),
                });
            }
        });
    }

    /// Waits up to [`STATION_RECONNECT_WAIT`] for `interface` to connect to a network.
    /// Returns `false` if asked to stop meanwhile.
    async fn wait_for_station(interface: &str, stop: &mut Stop) -> bool {
        info!(%interface, "waiting up to {} s for the host's Wi-Fi to reconnect", STATION_RECONNECT_WAIT.as_secs());
        let deadline = Instant::now() + STATION_RECONNECT_WAIT;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        while Instant::now() < deadline {
            tokio::select! {
                () = stop.requested() => return false,
                _ = tick.tick() => {
                    if carplay_net::wifi::interface(interface)
                        .is_ok_and(|w| w.station_channel().is_some())
                    {
                        info!(%interface, "the host's Wi-Fi is connected again");
                        return true;
                    }
                }
            }
        }
        info!(%interface, "the host's Wi-Fi did not reconnect; starting CarPlay's network anyway");
        true
    }

    struct Startup<'a> {
        plan: &'a Plan,
        /// On a shared network: the host's network, instead of an access point.
        shared: Option<&'a Shared>,
        /// The radio's permanent address, for names that must not change.
        naming_mac: [u8; 6],
        ssid: &'a str,
        passphrase: &'a str,
        coprocessor: Arc<SoftwareCoprocessor>,
        state: Arc<State>,
        accessory: Arc<AccessoryIdentity>,
        metadata: Metadata,
        /// On this computer's network after the receiver's own failed to start, and not yet
        /// tried again: an iPhone that does not connect leads to [`Exit::TryOwnNetwork`].
        retry_own: bool,
        /// Network failures in a row: none once the network runs.
        failures: &'a mut u32,
    }

    /// Everything that must be undone on exit, in the order it is undone.
    #[derive(Default)]
    struct Services {
        /// Every open connection to the CarPlay server, and the phone's address.
        sessions: std::collections::HashMap<SessionId, (SessionHandle, SocketAddr)>,
        receiver: Option<tokio::task::JoinHandle<()>>,
        /// The CarPlay server's events once the main loop has stopped reading them: they
        /// start the connections it has not seen, which are closed from there.
        events: Option<mpsc::UnboundedReceiver<SessionEvent>>,
        /// iAP2 connections over Bluetooth; each holds a `Bluetooth` handle.
        iap2_tasks: Vec<tokio::task::JoinHandle<()>>,
        /// Calls to BlueZ made off the main loop ([`spawn_bluez`]); each holds a `Bluetooth`
        /// handle.
        bluez_calls: Vec<tokio::task::JoinHandle<()>>,
        mdns: Option<(Mdns, Option<ServiceHandle>)>,
        /// Runs the Bluetooth pairing window; holds a `Bluetooth` handle.
        pairing_task: Option<tokio::task::JoinHandle<()>>,
        bluetooth: Option<Arc<Bluetooth>>,
        /// Where a pairing window's settings are kept while it is open.
        state: Option<Arc<State>>,
        dhcp: Option<DhcpServer>,
        firewall: Option<Firewall>,
        ap: Option<AccessPoint>,
    }

    impl Services {
        async fn stop(&mut self) {
            for (_, (session, _)) in self.sessions.drain() {
                session.close();
            }
            if let Some(receiver) = self.receiver.take() {
                receiver.abort();
            }
            // A connection opened after the main loop last read the events would serve on.
            // Each is closed as its start comes in; the channel closes with the last one.
            if let Some(mut events) = self.events.take() {
                let close_all = async {
                    while let Some(event) = events.recv().await {
                        if let SessionEvent::Started { handle, .. } = event {
                            handle.close();
                        }
                    }
                };
                if tokio::time::timeout(SESSIONS_STOP, close_all)
                    .await
                    .is_err()
                {
                    warn!("CarPlay connections still open at shutdown");
                }
            }
            // Wait for the aborted tasks to drop what they hold (the Bluetooth handle).
            for task in self.iap2_tasks.drain(..).chain(self.bluez_calls.drain(..)) {
                task.abort();
                let _ = task.await;
            }
            if let Some((mdns, handle)) = self.mdns.take() {
                if let Some(handle) = handle {
                    let _ = timeout("mDNS goodbye", mdns.unregister(&handle)).await;
                }
                if let Some(Err(err)) = timeout("mDNS shutdown", mdns.shutdown()).await {
                    warn!(%err, "mDNS shutdown");
                }
            }
            if let Some(task) = self.pairing_task.take() {
                // Safe to cut short: what a window change has done so far stays with the
                // `Bluetooth`, whose shutdown below puts it back.
                task.abort();
                let _ = task.await;
            }
            if let Some(bluetooth) = self.bluetooth.take() {
                // If a task that is winding down still holds it, its Drop restores the
                // adapter in the background instead.
                if let Ok(bluetooth) = Arc::try_unwrap(bluetooth) {
                    match tokio::time::timeout(BLUETOOTH_STOP, bluetooth.shutdown()).await {
                        Ok(Ok(())) => {
                            // Any pairing window is closed and its settings are back.
                            if let Some(state) = &self.state
                                && let Err(err) = state.set_bluetooth_restore(None)
                            {
                                warn!("{err:#}");
                            }
                        }
                        // The record stays, so the next start puts the adapter back.
                        Ok(Err(err)) => warn!(%err, "Bluetooth shutdown"),
                        Err(_) => warn!("Bluetooth shutdown timed out"),
                    }
                } else {
                    warn!("Bluetooth still in use at shutdown");
                }
            }
            if let Some(dhcp) = self.dhcp.take() {
                let _ = timeout("DHCP shutdown", dhcp.shutdown()).await;
            }
            if let Some(firewall) = self.firewall.take() {
                firewall.close().await;
            }
            if let Some(ap) = self.ap.take() {
                match tokio::time::timeout(AP_STOP, ap.shutdown()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => warn!(%err, "access point shutdown"),
                    Err(_) => warn!("access point shutdown timed out"),
                }
            }
            info!("stopped");
        }
    }

    async fn timeout<T>(what: &str, future: impl Future<Output = T>) -> Option<T> {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .inspect_err(|_| warn!("{what} timed out"))
            .ok()
    }

    /// What the firewall's task is asked to do.
    enum Pass {
        Admit(IpAddr),
        Release(IpAddr),
    }

    /// The firewall hole, in a task of its own. On a shared network it admits each phone
    /// that connects and releases it when its session ends, in the order asked, so the main
    /// loop, which carries the session's picture, sound and touches, never waits for
    /// iptables (up to 2 s for the xtables lock) or firewall-cmd (with firewalld, two runs
    /// of a Python program per phone). When firewalld reloads or restarts, which drops the
    /// hole's changes there, it makes them again, and when firewalld starts under a hole of
    /// iptables rules, it makes the hole there too. The hole closes once the requests end.
    struct Firewall {
        requests: mpsc::UnboundedSender<Pass>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Firewall {
        fn start(mut hole: FirewallHole) -> Self {
            let (requests, mut asked) = mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                loop {
                    let pass = tokio::select! {
                        pass = asked.recv() => pass,
                        () = hole.reloaded() => {
                            if let Err(err) = hole.reapply().await {
                                warn!("could not open the firewall again after firewalld reloaded, restarted or started: {err}");
                            }
                            continue;
                        }
                    };
                    let Some(pass) = pass else { break };
                    match pass {
                        Pass::Admit(phone) => {
                            if let Err(err) = hole.admit(phone).await {
                                warn!(%phone, "could not admit the iPhone through the firewall: {err}");
                            }
                        }
                        Pass::Release(phone) => {
                            if let Err(err) = hole.release(phone).await {
                                warn!(%phone, "could not close the firewall to the iPhone: {err}");
                            }
                        }
                    }
                }
                if let Err(err) = hole.close().await {
                    warn!(%err, "firewall restore");
                }
            });
            Self { requests, task }
        }

        /// Admits everything `phone` sends, after what was asked before.
        fn admit(&self, phone: IpAddr) {
            let _ = self.requests.send(Pass::Admit(phone));
        }

        /// Stops admitting `phone`; nothing happens if it was not admitted.
        fn release(&self, phone: IpAddr) {
            let _ = self.requests.send(Pass::Release(phone));
        }

        /// Finishes what was asked and closes the hole, within the 5 s the other stop steps
        /// get. Cut short, the hole is put back as it is dropped (`FirewallHole` does that
        /// at once), before the next start opens one again.
        async fn close(self) {
            let Self { requests, mut task } = self;
            drop(requests);
            if timeout("firewall restore", &mut task).await.is_none() {
                task.abort();
                let _ = task.await;
            }
        }
    }

    /// Runs a call to BlueZ in a task of its own, so the main loop, which carries the
    /// session's picture, sound and touches, never waits for bluetoothd: a disconnect is
    /// answered once the link is down (BlueZ first gives the profiles 2 s), and bluer waits
    /// up to 120 s for any answer. `tasks` keeps it, so a stop waits for it to let go of its
    /// `Bluetooth` handle.
    fn spawn_bluez(
        tasks: &mut Vec<tokio::task::JoinHandle<()>>,
        call: impl Future<Output = ()> + Send + 'static,
    ) {
        tasks.retain(|task| !task.is_finished());
        tasks.push(tokio::spawn(call));
    }

    /// Starts the receiver's own access point, its firewall hole and DHCP. Returns the
    /// access point's address and its events.
    async fn start_access_point(
        config: &Config,
        services: &mut Services,
        plan: &Plan,
        state: &Arc<State>,
        ssid: &str,
        passphrase: &str,
    ) -> Result<([u8; 6], tokio::sync::broadcast::Receiver<ApEvent>)> {
        let interface = plan.interface.as_str();
        let address = config.ap_address();
        let mut ap_config =
            ApConfig::new(interface, ssid, passphrase).with_band(plan.band, plan.channel);
        ap_config.parent.clone_from(&plan.parent);
        ap_config.backend = match config.wifi.backend {
            WifiBackend::Auto => Backend::Auto,
            WifiBackend::Hostapd => Backend::Hostapd,
            WifiBackend::WpaSupplicant => Backend::WpaSupplicant,
        };
        // The plan's country: configured, the kernel's, the time zone's, or a guess (see
        // `carplay_net::radio`). hostapd and wpa_supplicant set it as the regulatory
        // domain before they start.
        let country = plan.country.as_ref().map_or_else(
            || carplay_net::radio::FALLBACK_COUNTRY.to_owned(),
            |c| c.code.clone(),
        );
        ap_config.country_code.clone_from(&country);
        ap_config.address = address;
        ap_config.prefix_len = PREFIX_LEN;
        info!(interface, ssid, channel = plan.channel, %country, %address, "starting the access point");
        let ap = AccessPoint::start(ap_config).await.with_context(|| {
            super::OwnApFailed(format!("starting the access point on {interface}"))
        })?;
        let ap_events = ap.subscribe();
        // The access point's own address; the same as the radio's unless it runs on a
        // virtual interface.
        let wifi_mac = ap.bssid();
        services.ap = Some(ap);
        // Phones must reach DHCP, mDNS and the CarPlay ports through any host firewall.
        match FirewallHole::open(interface, firewalld_recorder(state)).await {
            Ok(hole) => services.firewall = hole.map(Firewall::start),
            Err(err) => warn!(
                "could not open the firewall on {interface} ({err}); if phones cannot connect, \
                 allow inbound traffic on {interface}"
            ),
        }
        services.dhcp = Some(
            DhcpServer::spawn(DhcpConfig::new(interface, address, PREFIX_LEN))
                .with_context(|| super::OwnApFailed("starting the DHCP server".to_owned()))?,
        );
        Ok((wifi_mac, ap_events))
    }

    #[allow(clippy::too_many_lines)]
    async fn run_services(
        config: &mut Config,
        services: &mut Services,
        media: &mut Media,
        startup: Startup<'_>,
        ui_events: &mut mpsc::UnboundedReceiver<UiEvent>,
        stop: &mut Stop,
        preview: Option<&Preview>,
    ) -> Result<Exit> {
        let Startup {
            plan,
            shared,
            naming_mac,
            ssid,
            passphrase,
            coprocessor,
            state,
            accessory,
            metadata,
            retry_own,
            failures,
        } = startup;

        // Bluetooth is optional: without it a phone that already knows the network can
        // still connect, so a failure is logged rather than fatal.
        let mut connections = None;
        let mut bt_events = None;
        if config.bluetooth.enabled {
            let repair = state.bluetooth_restore();
            let bt_config = carplay_bluetooth::BluetoothConfig {
                adapter: config.bluetooth.adapter.clone(),
                alias: config.name().to_owned(),
                repair: repair.as_ref().map(adapter_restore),
            };
            match Bluetooth::start(bt_config).await {
                Ok((bluetooth, incoming)) => {
                    // Settings a crashed pairing window left behind are back now, or still
                    // pending in `bluetooth` if some could not be put back.
                    if repair.as_ref().is_some_and(|r| {
                        adapter_restore(r).applies_to(bluetooth.adapter_name(), bluetooth.address())
                    }) {
                        sync_restore_record(&bluetooth, &state).await;
                    }
                    trust_known_phones(&bluetooth, &state).await;
                    bt_events = Some(bluetooth.events());
                    services.bluetooth = Some(Arc::new(bluetooth));
                    services.state = Some(state.clone());
                    connections = Some(incoming);
                    media.update_home(|home| {
                        home.bluetooth = true;
                        home.findings.retain(|f| f.id != BLUETOOTH_FINDING);
                    });
                }
                Err(err) => {
                    warn!("Bluetooth unavailable, continuing without it: {err}");
                    media.update_home(|home| {
                        home.bluetooth = false;
                        home.findings.retain(|f| f.id != BLUETOOTH_FINDING);
                        home.findings.push(Finding {
                            id: BLUETOOTH_FINDING.to_owned(),
                            title: Text::message("finding.bluetooth-unavailable.title"),
                            detail: Text::message("finding.bluetooth-unavailable.detail"),
                            fixable: false,
                            technical: format!("Starting Bluetooth failed: {err}."),
                        });
                    });
                }
            }
        } else {
            media.update_home(|home| home.bluetooth = false);
        }
        let bt_address = services.bluetooth.as_ref().map(|bt| bt.address());
        // The pairing window runs in its own task, so slow adapter changes never hold up
        // the session.
        let (pairing_open_tx, mut pairing_open) = watch::channel(PairingWindow::default());
        // iPhones with no CarPlay pairing may pair over Wi-Fi only while it is open (and
        // shortly after): anyone who reaches the control port knows the setup code.
        let new_phones = carplay_airplay::PairingWindow::default();
        let mut pairing = services.bluetooth.as_ref().map(|bt| {
            let (tx, rx) = mpsc::unbounded_channel();
            services.pairing_task = Some(tokio::spawn(run_pairing(
                bt.clone(),
                state.clone(),
                rx,
                pairing_open_tx,
            )));
            tx
        });

        // The access point and DHCP, or on a shared network the host's network as it is.
        let interface = plan.interface.as_str();
        repair_firewalld(&state).await;
        let (wifi_mac, mut ap_events) = if let Some(shared) = shared {
            services.firewall = shared
                .open_firewall(CONTROL_PORT, firewalld_recorder(&state))
                .await
                .map(Firewall::start);
            (shared.mac()?, None)
        } else {
            // The access point program makes the country the kernel's regulatory domain
            // until reboot, before it can fail to start. If the receiver chose the country
            // itself, the next start must not take it for the kernel's.
            let self_set = match &plan.country {
                None => Some(carplay_net::radio::FALLBACK_COUNTRY),
                Some(c) => matches!(
                    c.source,
                    CountrySource::TimeZone(_) | CountrySource::Guess(_)
                )
                .then_some(c.code.as_str()),
            };
            if let Err(err) = state.set_ap_country(self_set) {
                warn!("could not record the access point's country: {err:#}");
            }
            let (mac, events) =
                start_access_point(config, services, plan, &state, ssid, passphrase).await?;
            (mac, Some(events))
        };

        // The CarPlay server.
        let (width_mm, height_mm) = config.display.physical_mm();
        let info = ReceiverInfo {
            device_id: MacAddress(wifi_mac),
            pairing_id: accessory.pairing_id().to_owned(),
            public_key: accessory.public_key().to_bytes(),
            name: config.name().to_owned(),
            model: "Linux".to_owned(),
            manufacturer: "carplay-rs".to_owned(),
            source_version: carplay_airplay::info::SOURCE_VERSION.to_owned(),
            firmware_revision: env!("CARGO_PKG_VERSION").to_owned(),
            bluetooth_address: bt_address.map(MacAddress),
            display: DisplayInfo {
                uuid: display_uuid(&accessory),
                width_pixels: config.display.width,
                height_pixels: config.display.height,
                width_mm,
                height_mm,
                max_fps: config.display.fps,
                input: config
                    .display
                    .input
                    .resolve(carplay_media::screen_info().map(|screen| screen.touchscreen)),
            },
            audio_formats: default_audio_formats(),
            night_mode: config.display.night_mode.unwrap_or(false),
            right_hand_drive: config.display.right_hand_drive,
            oem_app: config.host_app.oem_app(config.short_name())?,
        };
        let (receiver, mut session_events) = Receiver::bind_on(
            ReceiverServices {
                info: info.clone(),
                identity: accessory.clone(),
                store: state.clone(),
                coprocessor: coprocessor.clone(),
                pairing: new_phones.clone(),
            },
            CONTROL_PORT,
            Some(interface),
        )
        .with_context(|| format!("listening on {interface} port {CONTROL_PORT}"))?;
        media.set_playback_clock(receiver.playback_clock());
        services.receiver = Some(tokio::spawn(receiver.serve()));

        // Bonjour on the access point only; on a shared network only if asked for, since
        // every Apple device there would see it.
        let mut browser = None;
        if shared.is_none_or(|shared| shared.bonjour) {
            let mdns = Mdns::new(interface).context("starting mDNS")?;
            let airplay = mdns
                .register(&ServiceSpec {
                    instance_name: config.name().to_owned(),
                    service_type: "_airplay._tcp".into(),
                    port: CONTROL_PORT,
                    txt: info
                        .txt_record()
                        .into_iter()
                        .map(|(k, v)| (k, v.into_bytes()))
                        .collect(),
                    host_name: host_name(config.name(), naming_mac),
                })
                .context("advertising _airplay._tcp")?;
            let found = mdns
                .browse(CONTROL_SERVICE_TYPE)
                .context("browsing for iPhones")?;
            browser = Some(found);
            services.mdns = Some((mdns, Some(airplay)));
        }

        // What the iAP2 accessory hands the phone. It also watches whether the phone opens a
        // session after being asked to.
        let (sessions_started, sessions) = watch::channel(0u64);
        let mut iap2_setup = Iap2Setup::new(
            &info,
            bt_address.unwrap_or_default(),
            match shared {
                Some(shared) => shared.access_point(),
                None => iap2::AccessPoint {
                    wifi: Some(WifiCredentials {
                        ssid: ssid.to_owned(),
                        passphrase: passphrase.to_owned(),
                        channel: plan.channel,
                        security: WifiSecurity::Wpa2Personal,
                    }),
                    addresses: interface_addresses(interface),
                    ask: None,
                },
            },
            CONTROL_PORT,
            coprocessor,
            state.clone(),
            sessions,
        )?
        .with_metadata(metadata.clone());
        // On a shared network, why the phone may not connect after being asked.
        let (no_connection_tx, mut no_connection) = mpsc::unbounded_channel::<String>();
        if let Some(shared) = shared {
            iap2_setup = iap2_setup.with_connection_watch(
                // Renamed once the phone names its own network.
                ConnectionWatch::new(shared.ssid().unwrap_or_default()),
                no_connection_tx,
            );
        }
        let iap2_setup = Arc::new(iap2_setup);
        let mut without_network = iap2_setup.without_network();
        // On the network this computer is on: the host's network as last read, which the
        // iPhone is sent to.
        let mut following = shared.cloned();

        let mut waiting = Waiting::default();
        media.set_connection(waiting.connection());
        // BlueZ's paired devices as last read, and where a read of them sends what it found
        // ([`refresh_phones`]). Read here once before any session.
        let mut bonded = match services.bluetooth.as_deref() {
            Some(bt) => bt.paired_devices().await.unwrap_or_default(),
            None => Vec::new(),
        };
        let (bonded_read, mut bonded_found) = mpsc::unbounded_channel();
        show_phones(media, &bonded, &state, &waiting);
        info!(name = config.name(), "ready; waiting for an iPhone");
        *failures = 0;
        // Pairing countdowns and timeouts on the home screen, while there are any.
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // After Disconnect on the home screen, no calls to phones until then.
        let mut hold_off: Option<Instant> = None;

        // The session on screen, as `Media` chooses it.
        let mut active: Option<SessionId> = None;
        // The pairing each other connection verified with, for when it takes the screen.
        let mut controllers: std::collections::HashMap<SessionId, String> =
            std::collections::HashMap::new();
        // Shared network: the phone asked to be admitted through the firewall for each
        // session (releasing one that was not admitted does nothing).
        let mut admitted: std::collections::HashMap<SessionId, IpAddr> =
            std::collections::HashMap::new();
        let host_label = config
            .host_app
            .enabled
            .then(|| config.host_label().to_owned());
        // The phone confirmed it gave the screen to the host screen (so a later report that
        // it owns the screen again means it took it back).
        let mut host_screen_confirmed = false;
        // The phone repeats the same modes every few seconds; log only a change at info.
        let mut last_modes: Option<plist::Dictionary> = None;
        // The iAP2 accessory running inside the current session's tunnel.
        let mut tunnel: Option<Tunnel> = None;
        let (iap2_done_tx, mut iap2_done) = mpsc::unbounded_channel::<[u8; 6]>();
        let mut iap2_live: usize = 0;
        let mut reconnect = tokio::time::interval(RECONNECT_INTERVAL);
        reconnect.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_invite: Option<Instant> = None;
        // Running beside the host's Wi-Fi: follow its connection.
        let mut station_check = tokio::time::interval(STATION_CHECK_INTERVAL);
        let ap_freq = channel_frequency(plan.band, plan.channel);
        // Only a connection seen while running counts as lost when it goes away.
        let mut station_seen = false;
        let mut station_lost_since: Option<Instant> = None;

        // The Fix button's setup runs in a task of its own; its outcome comes back here.
        let (fix_done, mut fixes) = mpsc::unbounded_channel();
        let mut fixing = false;

        let exit = loop {
            tokio::select! {
                Some(outcome) = fixes.recv() => {
                    fixing = false;
                    show_fix_outcome(media, outcome);
                }
                Some(event) = session_events.recv() => {
                    let shown = active;
                    media.on_session_event(&event);
                    active = media.session_id();
                    if active != shown {
                        // One that gave up the screen before SETUP may take it back at SETUP.
                        if let Some(previous) = shown
                            && services.sessions.contains_key(&previous)
                            && let Some(controller) = waiting.session.take().and_then(|phone| phone.controller)
                        {
                            controllers.insert(previous, controller);
                        }
                        if let Some(session) = active {
                            if let Some(pairing) = &pairing {
                                let _ = pairing.send(PairingCommand::SessionStarted);
                            }
                            waiting.session = Some(SessionPhone {
                                controller: controllers.remove(&session),
                                ..SessionPhone::default()
                            });
                            waiting.code = None;
                            waiting.connecting = None;
                            // It opened while another session was on screen.
                            if !matches!(event, SessionEvent::Started { .. })
                                && let Some((handle, peer)) = services.sessions.get(&session)
                            {
                                record_metadata(&metadata, &SessionEvent::Started { session, handle: handle.clone(), peer: *peer });
                            }
                        } else {
                            waiting.session = None;
                            iap2_setup.clear_reported();
                        }
                        media.set_connection(waiting.connection());
                        if active.is_none() {
                            refresh_phones(media, services, &state, &waiting, &bonded, &bonded_read);
                        }
                    }
                    // Only the session on screen shows on the preview page and in its metadata.
                    let session = session_of(&event);
                    if shown == Some(session) || active == Some(session) {
                        record_metadata(&metadata, &event);
                        if let Some(preview) = preview {
                            feed_preview(preview, &event);
                        }
                    }
                    match event {
                        SessionEvent::Started { session, handle, peer } => {
                            info!(session = session.0, %peer, "iPhone connected");
                            sessions_started.send_modify(|n| *n += 1);
                            if shared.is_some() {
                                // Its media streams arrive on ports chosen per session.
                                if let Some(firewall) = &services.firewall {
                                    firewall.admit(peer.ip());
                                    admitted.insert(session, peer.ip());
                                }
                                media.update_home(|home| home.findings.retain(|f| f.id != SHARED_FINDING));
                            }
                            services.sessions.insert(session, (handle, peer));
                        }
                        // Only after pair-verify against a stored pairing.
                        SessionEvent::Verified { session, controller } => {
                            if active == Some(session) {
                                if let Some(current) = waiting.session.as_mut() {
                                    current.controller = Some(controller);
                                    link_pairing(&state, current);
                                }
                            } else {
                                controllers.insert(session, controller);
                            }
                        }
                        SessionEvent::Phone { session, info: phone } => {
                            info!(name = ?phone.name, model = ?phone.model, os = ?phone.os_version, "phone details");
                            if let Some(bt) = &phone.device_id
                                && let Err(err) = state.remember_phone(bt, phone.name.as_deref())
                            {
                                warn!("{err:#}");
                            }
                            if active == Some(session)
                                && let Some(current) = waiting.session.as_mut()
                            {
                                current.name.clone_from(&phone.name);
                                current.address = phone.device_id.as_deref().map(str::to_ascii_uppercase);
                                link_pairing(&state, current);
                                media.set_connection(waiting.connection());
                            }
                            refresh_phones(media, services, &state, &waiting, &bonded, &bonded_read);
                        }
                        SessionEvent::ModesChanged { session, modes } if active == Some(session) => {
                            if last_modes.as_ref() == Some(&modes) {
                                debug!("phone repeated its resource ownership");
                            } else {
                                info!(?modes, "phone reported resource ownership");
                                last_modes = Some(modes.clone());
                            }
                            if media.host_screen_open() {
                                match screen_owner(&modes) {
                                    Some(ENTITY_ACCESSORY) => host_screen_confirmed = true,
                                    Some(ENTITY_CONTROLLER) if host_screen_confirmed => {
                                        info!("the phone took the screen back from the host screen");
                                        media.host_screen_taken_by_phone();
                                        metadata.set("hostScreen", serde_json::Value::Null);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        SessionEvent::RequestUi { session, url } if active == Some(session) => {
                            if let Some(label) = &host_label {
                                info!(?url, "host app opened on the phone");
                                host_screen_confirmed = false;
                                media.open_host_screen();
                                if media.host_screen_open() {
                                    metadata.set(
                                        "hostScreen",
                                        serde_json::json!({ "open": true, "label": label }),
                                    );
                                }
                            }
                        }
                        SessionEvent::DisableBluetooth { session, device_id } => {
                            // The phone moves everything to Wi-Fi; Bluetooth would otherwise
                            // compete for audio (HFP).
                            if let (Some(bt), Some(peer)) = (&services.bluetooth, bluetooth_to_drop(active, session, &device_id)) {
                                info!(%device_id, "phone asked to drop Bluetooth");
                                let bt = bt.clone();
                                spawn_bluez(&mut services.bluez_calls, async move {
                                    if let Err(err) = bt.disconnect(peer.0).await {
                                        debug!(%err, "Bluetooth disconnect");
                                    }
                                });
                            }
                        }
                        SessionEvent::Iap2TunnelOpened { session } => {
                            if active == Some(session)
                                && let Some((handle, _)) = services.sessions.get(&session)
                            {
                                tunnel = Some(Tunnel::start(session, handle.clone(), iap2_setup.clone()));
                            }
                        }
                        SessionEvent::Iap2Data { session, data } => {
                            if let Some(t) = &tunnel
                                && t.session == session
                            {
                                t.push(data);
                            }
                        }
                        SessionEvent::Iap2TunnelClosed { session } => {
                            if tunnel.as_ref().is_some_and(|t| t.session == session) {
                                tunnel = None;
                            }
                        }
                        SessionEvent::Ended { session, reason } => {
                            info!(session = session.0, reason, "session ended");
                            last_modes = None;
                            // The phone's address may belong to another device later.
                            if let Some(ip) = admitted.remove(&session)
                                && !admitted.values().any(|other| *other == ip)
                                && let Some(firewall) = &services.firewall
                            {
                                firewall.release(ip);
                            }
                            if tunnel.as_ref().is_some_and(|t| t.session == session) {
                                tunnel = None;
                            }
                            services.sessions.remove(&session);
                            controllers.remove(&session);
                        }
                        _ => {}
                    }
                }
                Some(event) = ui_events.recv() => {
                    let action = match event {
                        UiEvent::Quit => {
                            info!("window closed");
                            break Ok(Exit::Stopped);
                        }
                        UiEvent::Home(action) => action,
                        event => {
                            let host_screen_was_open = media.host_screen_open();
                            media.on_ui_event(&event);
                            if host_screen_was_open && !media.host_screen_open() {
                                info!("back to CarPlay from the home screen");
                                metadata.set("hostScreen", serde_json::Value::Null);
                            }
                            continue;
                        }
                    };
                    match action {
                        HomeAction::OpenPairing => {
                            if let Some(pairing) = &pairing {
                                info!("Pair a new iPhone: opening Bluetooth pairing");
                                let _ = pairing.send(PairingCommand::Open);
                            } else {
                                warn!("Pair a new iPhone: Bluetooth pairing is not running");
                            }
                        }
                        HomeAction::ReturnToCarPlay => {
                            if media.host_screen_open() {
                                media.close_host_screen();
                                info!("back to CarPlay from the home screen");
                                metadata.set("hostScreen", serde_json::Value::Null);
                            }
                        }
                        HomeAction::Disconnect => {
                            if let Some((session, _)) = active.and_then(|id| services.sessions.get(&id)) {
                                info!("Disconnect on the home screen: ending the session");
                                hold_off = Some(Instant::now() + DISCONNECT_HOLD_OFF);
                                session.close();
                            }
                        }
                        HomeAction::Forget(address) => {
                            let session = active.and_then(|id| services.sessions.get(&id)).map(|(handle, _)| handle);
                            forget_phone(&address, &state, session, &waiting);
                            if let (Some(bt), Ok(mac)) = (&services.bluetooth, address.parse::<MacAddress>()) {
                                let bt = bt.clone();
                                spawn_bluez(&mut services.bluez_calls, async move {
                                    if let Err(err) = bt.remove_device(mac.0).await {
                                        warn!(address = %mac, "could not remove the Bluetooth pairing: {err}");
                                    }
                                });
                            }
                            refresh_phones(media, services, &state, &waiting, &bonded, &bonded_read);
                        }
                        HomeAction::SaveSettings(wanted) => {
                            if let Some(next) = save_settings(config, media, &wanted) {
                                info!("settings saved; restarting Wi-Fi and Bluetooth");
                                break Ok(Exit::Reconfigure(Box::new(next)));
                            }
                        }
                        HomeAction::FixProblems => {
                            if !fixing {
                                fixing = true;
                                super::fix_problems(config, fix_done.clone());
                            }
                        }
                        // Stops as Quit does; `main` then starts the program again.
                        HomeAction::Restart => {
                            super::restart_asked();
                            break Ok(Exit::Stopped);
                        }
                        HomeAction::Quit => {
                            info!("Quit on the home screen");
                            break Ok(Exit::Stopped);
                        }
                        // Linux has no platform page (`HomeModel::platform_settings` is None).
                        HomeAction::OpenPlatformSettings => {}
                    }
                }
                Some(event) = next_found(&mut browser) => {
                    if let BrowseEvent::Resolved(phone) = event {
                        debug!(name = phone.instance_name, addrs = ?phone.addrs, "found _carplay-ctrl");
                        let recently = last_invite.is_some_and(|t| t.elapsed() < Duration::from_secs(10));
                        let held = hold_off.is_some_and(|t| Instant::now() < t);
                        if active.is_none() && !recently && !held {
                            last_invite = Some(Instant::now());
                            tokio::spawn(invite_phone(phone.socket_addrs(), MacAddress(wifi_mac)));
                        }
                    }
                }
                // The keyboard knob's tilts, repeats and long Back.
                () = sleep_until(media.knob_deadline()) => {
                    let host_screen_was_open = media.host_screen_open();
                    media.on_knob_timeout();
                    if !host_screen_was_open && media.host_screen_open() {
                        host_screen_confirmed = false;
                        metadata.set(
                            "hostScreen",
                            serde_json::json!({ "open": true, "label": host_label }),
                        );
                    }
                }
                Some(connection) = recv_connection(&mut connections) => {
                    let peer = connection.peer;
                    info!(peer = %MacAddress(peer), "iAP2 connection over Bluetooth");
                    if let Some(pairing) = &pairing {
                        let _ = pairing.send(PairingCommand::PhoneConnected);
                    }
                    iap2_live += 1;
                    let setup = iap2_setup.clone();
                    let done = Iap2Done { done: iap2_done_tx.clone(), peer };
                    let bluetooth = services.bluetooth.clone();
                    services.iap2_tasks.retain(|t| !t.is_finished());
                    services.iap2_tasks.push(tokio::spawn(async move {
                        let _done = done;
                        serve_bluetooth(connection, &setup, bluetooth.as_deref()).await;
                    }));
                }
                Some(devices) = bonded_found.recv() => {
                    bonded = devices;
                    show_phones(media, &bonded, &state, &waiting);
                }
                Some(peer) = iap2_done.recv() => {
                    iap2_live = iap2_live.saturating_sub(1);
                    debug!(peer = %MacAddress(peer), "iAP2 task finished");
                }
                Some(event) = recv_bt_event(&mut bt_events) => match event {
                    BluetoothEvent::PasskeyConfirmation { peer, passkey } => {
                        info!(peer = %MacAddress(peer), "pairing code {passkey:06}: check it matches the phone");
                        waiting.code = Some((passkey, Instant::now()));
                        media.set_connection(waiting.connection());
                    }
                    BluetoothEvent::Paired { peer } => {
                        if let Some(pairing) = &pairing {
                            let _ = pairing.send(PairingCommand::Paired);
                        }
                        // The adapter is this computer's: headphones or a mouse paired in its
                        // Bluetooth settings report the same. iPhones pair with CarPlay only
                        // while its window is open.
                        if !waiting.window.open {
                            info!(peer = %MacAddress(peer), "a device paired with this computer outside CarPlay's pairing window; not taken for an iPhone");
                            continue;
                        }
                        info!(peer = %MacAddress(peer), "paired over Bluetooth");
                        if let Err(err) = state.remember_phone(&MacAddress(peer).to_string(), None) {
                            warn!("{err:#}");
                        }
                        waiting.code = None;
                        if active.is_none() {
                            waiting.connecting = Some(Instant::now());
                        }
                        media.set_connection(waiting.connection());
                        refresh_phones(media, services, &state, &waiting, &bonded, &bonded_read);
                    }
                    other => debug!(%other, "Bluetooth"),
                },
                // A Bluetooth link has no network to send the iPhone to, or none does any more.
                Ok(()) = without_network.changed() => {
                    let finding = iap2::no_network_finding(&without_network.borrow_and_update());
                    media.update_home(|home| {
                        home.findings.retain(|f| f.id != iap2::NO_NETWORK_FINDING);
                        home.findings.extend(finding);
                    });
                }
                Some(message) = no_connection.recv() => {
                    // The host's network as it is now may be why.
                    let sent_to = following.as_ref().map(|shared| shared.addresses.clone()).unwrap_or_default();
                    let change = following.as_mut().map_or(Change::Same, |shared| {
                        follow_shared(shared, &iap2_setup, services.mdns.as_ref())
                    });
                    if let Change::Moved(why) = &change
                        && active.is_none()
                    {
                        info!("{why}; starting CarPlay again on the network this computer is on now");
                        break Ok(Exit::Restart { wait_for: None });
                    }
                    let missed = following.as_ref().map_or(Missed::Unreached, |shared| {
                        Missed::of(shared, &change, &sent_to)
                    });
                    let technical = missed.technical(&message);
                    warn!("{technical}");
                    metadata.log("network", "noConnection", serde_json::json!(technical));
                    // A remembered network the iPhone did not come over: ask next time.
                    if matches!(missed, Missed::Unreached)
                        && let Some(shared) = shared.filter(|shared| shared.remembered)
                        && let Some(ssid) = shared.ssid()
                    {
                        match state.forget_network(ssid) {
                            Ok(true) => info!(ssid, "forgot the remembered network; the next iPhone is asked"),
                            Ok(false) => {}
                            Err(err) => warn!("{err:#}"),
                        }
                    }
                    // Not when the iPhone is only sent to this computer's new address.
                    if active.is_none() && retry_own && !matches!(missed, Missed::Readdressed { .. }) {
                        info!(
                            "the iPhone did not connect over this computer's network; trying \
                             the receiver's own network again"
                        );
                        break Ok(Exit::TryOwnNetwork);
                    }
                    if active.is_none() {
                        media.update_home(|home| {
                            home.findings.retain(|f| f.id != SHARED_FINDING);
                            home.findings.push(Finding {
                                id: SHARED_FINDING.to_owned(),
                                title: Text::message(
                                    "finding.shared-network-no-connection.title",
                                ),
                                detail: Text::message(missed.detail()),
                                fixable: false,
                                technical,
                            });
                        });
                    }
                }
                Some(event) = recv_ap_event(&mut ap_events) => match event {
                    ApEvent::StationConnected(mac) => info!(station = %MacAddress(mac), "joined the access point"),
                    ApEvent::StationDisconnected(mac) => info!(station = %MacAddress(mac), "left the access point"),
                    ApEvent::ProgramExited { code } => break Err(anyhow::anyhow!("the access point program exited ({code:?}); the access point is down")),
                    other => warn!(?other, "access point"),
                },
                request = stop.next() => {
                    if let Request::Stop = request {
                        break Ok(Exit::Stopped);
                    }
                    if let Some(pairing) = &pairing {
                        info!("`carplay pair`: opening Bluetooth pairing");
                        let _ = pairing.send(PairingCommand::Open);
                    } else {
                        warn!("`carplay pair`: Bluetooth pairing is not running");
                    }
                }
                changed = pairing_open.changed(), if pairing.is_some() => {
                    if changed.is_err() {
                        warn!("Bluetooth pairing stopped");
                        pairing = None;
                        new_phones.set_open(false);
                        continue;
                    }
                    waiting.window = *pairing_open.borrow();
                    new_phones.set_open(waiting.window.open);
                    media.set_connection(waiting.connection());
                }
                _ = tick.tick(), if waiting.changes_with_time() => {
                    waiting.expire();
                    media.set_connection(waiting.connection());
                }
                _ = reconnect.tick() => {
                    if active.is_none() && iap2_live == 0
                        && hold_off.is_none_or(|t| Instant::now() >= t)
                        && let Some(bt) = &services.bluetooth
                    {
                        dial_known_phones(bt.clone(), &state, &iap2_setup, &iap2_done_tx, &mut iap2_live, &mut services.iap2_tasks);
                    }
                }
                _ = station_check.tick(), if plan.parent.is_some() || following.is_some() => {
                    if let Some(current) = following.as_mut() {
                        if let Change::Moved(why) = follow_shared(current, &iap2_setup, services.mdns.as_ref())
                            && active.is_none()
                        {
                            info!("{why}; starting CarPlay again on the network this computer is on now");
                            break Ok(Exit::Restart { wait_for: None });
                        }
                        continue;
                    }
                    let Some(parent) = &plan.parent else { continue };
                    match carplay_net::wifi::interface(parent).map(|w| w.station_channel()) {
                        Ok(Some(station)) => {
                            station_seen = true;
                            station_lost_since = None;
                            if station.freq_mhz != ap_freq && active.is_none() {
                                info!(%parent, freq = station.freq_mhz, "the host's Wi-Fi is on another channel now; moving CarPlay's network there");
                                break Ok(Exit::Restart { wait_for: None });
                            }
                        }
                        Ok(None) if station_seen => {
                            let since = *station_lost_since.get_or_insert_with(Instant::now);
                            if since.elapsed() >= STATION_LOST_GRACE && active.is_none() {
                                info!(%parent, "the host's Wi-Fi connection dropped; pausing CarPlay's network so the host can reconnect on any channel");
                                break Ok(Exit::Restart { wait_for: Some(parent.clone()) });
                            }
                        }
                        Ok(None) => {}
                        Err(err) => debug!(%err, "reading the host's Wi-Fi state"),
                    }
                }
            }
        };
        services.events = Some(session_events);
        // The Bluetooth links end with the run (`Services::stop` aborts them).
        media.update_home(|home| home.findings.retain(|f| f.id != iap2::NO_NETWORK_FINDING));
        // The sessions end with the CarPlay server (`Services::stop` closes them), but no
        // one reports it any more: the screen, the speakers and the microphone stop now.
        if let Some(session) = media.end_sessions() {
            let ended = SessionEvent::Ended {
                session,
                reason: "the CarPlay server stopped".to_owned(),
            };
            record_metadata(&metadata, &ended);
            if let Some(preview) = preview {
                feed_preview(preview, &ended);
            }
            iap2_setup.clear_reported();
            // No phone runs CarPlay any more, also while the network waits to start again.
            media.update_home(|home| home.phones.iter_mut().for_each(|p| p.connected = false));
        }
        exit
    }

    /// Reads the host's network ([`Shared::look`]) into `shared` ([`Shared::follow`]). When
    /// the iPhone is to be sent to other addresses or on another channel, it is from now on
    /// ([`Iap2Setup::set_access_point`]), and Bonjour, if it runs, announces the addresses at
    /// once (it would within 5 s). The log says what changed.
    fn follow_shared(
        shared: &mut Shared,
        iap2_setup: &Iap2Setup,
        mdns: Option<&(Mdns, Option<ServiceHandle>)>,
    ) -> Change {
        let look = shared.look();
        let was_away = shared.away_since.is_some();
        let change = shared.follow(&look, Instant::now());
        match &change {
            Change::Away if !was_away => info!(
                interface = shared.interface,
                "this computer is off its network; the iPhone is sent there again once it is back"
            ),
            Change::Same if was_away => {
                info!(
                    interface = shared.interface,
                    "this computer is back on its network"
                );
            }
            Change::Offer => {
                let addresses: Vec<String> =
                    shared.addresses.iter().map(ToString::to_string).collect();
                info!(
                    interface = shared.interface,
                    channel = ?shared.host_channel,
                    "the network this computer is on changed; the iPhone is sent to {} now",
                    addresses.join(", ")
                );
                iap2_setup.set_access_point(shared.access_point());
                if let Some((mdns, Some(airplay))) = mdns
                    && let Err(err) = mdns.announce(airplay)
                {
                    debug!(%err, "announcing the new addresses");
                }
            }
            _ => {}
        }
        change
    }

    /// Why an iPhone sent to the network this computer is on did not connect.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Missed {
        /// This computer is off the network (`Shared::away_reason`).
        HostAway(String),
        /// This computer's addresses changed after the iPhone was sent to the old ones; it
        /// is sent to the new ones from now on.
        Readdressed { from: Vec<IpAddr>, to: Vec<IpAddr> },
        /// Neither: the iPhone is not on the network, or the network keeps devices apart
        /// (the watch's message).
        Unreached,
    }

    impl Missed {
        /// Why, from the host's network as `shared` has it now: `change` is what reading it
        /// just found, and `sent_to` the addresses the iPhone was sent to before.
        fn of(shared: &Shared, change: &Change, sent_to: &[IpAddr]) -> Self {
            if *change == Change::Offer && shared.addresses != sent_to {
                return Self::Readdressed {
                    from: sent_to.to_vec(),
                    to: shared.addresses.clone(),
                };
            }
            shared.away_reason().map_or(Self::Unreached, Self::HostAway)
        }

        /// What the home screen says: the key of the finding's detail in the catalog.
        fn detail(&self) -> &'static str {
            match self {
                Self::HostAway(_) => "finding.shared-network-no-connection.detail-away",
                Self::Readdressed { .. } => {
                    "finding.shared-network-no-connection.detail-readdressed"
                }
                Self::Unreached => "finding.shared-network-no-connection.detail",
            }
        }

        /// The details and the log line; `message` is the watch's.
        fn technical(&self, message: &str) -> String {
            let wait = carplay_iap2::shared_network::NO_CONNECTION_WAIT.as_secs();
            let list = |addresses: &[IpAddr]| {
                addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            match self {
                Self::HostAway(reason) => {
                    format!("The iPhone did not connect within {wait} s: {reason}.")
                }
                Self::Readdressed { from, to } => format!(
                    "The iPhone did not connect within {wait} s: it was sent to {}, and this \
                     computer is at {} now.",
                    list(from),
                    list(to)
                ),
                Self::Unreached => sentence(message),
            }
        }
    }

    /// An iAP2 accessory on the session's tunnel. Dropping it stops the accessory.
    struct Tunnel {
        session: SessionId,
        inbound: mpsc::UnboundedSender<bytes::Bytes>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Tunnel {
        fn start(session: SessionId, handle: SessionHandle, setup: Arc<Iap2Setup>) -> Self {
            info!(
                session = session.0,
                "starting iAP2 over the CarPlay session"
            );
            let (inbound, rx) = mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                if let Err(err) = iap2::serve_tunnel(rx, handle, &setup).await {
                    warn!(session = session.0, "iAP2 over the session ended: {err:#}");
                }
            });
            Self {
                session,
                inbound,
                task,
            }
        }

        fn push(&self, data: bytes::Bytes) {
            let _ = self.inbound.send(data);
        }
    }

    impl Drop for Tunnel {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// `modesChanged` entity values.
    const ENTITY_CONTROLLER: i64 = 1;
    const ENTITY_ACCESSORY: i64 = 2;

    /// Who owns the main screen (resource 1) in a `modesChanged` report.
    fn screen_owner(modes: &plist::Dictionary) -> Option<i64> {
        modes
            .get("resources")?
            .as_array()?
            .iter()
            .filter_map(plist::Value::as_dictionary)
            .find(|r| {
                r.get("resourceID")
                    .and_then(plist::Value::as_signed_integer)
                    == Some(1)
            })?
            .get("entity")?
            .as_signed_integer()
    }

    /// The phone a `disableBluetooth` from `session` asks to drop from Bluetooth: only the
    /// session on screen, `active`, may ask. That is the connection holding the receiver's
    /// one session, the only one whose phone commands the server passes on.
    fn bluetooth_to_drop(
        active: Option<SessionId>,
        session: SessionId,
        device_id: &str,
    ) -> Option<MacAddress> {
        if active != Some(session) {
            debug!(
                session = session.0,
                "disableBluetooth from a session not on screen; ignored"
            );
            return None;
        }
        device_id.parse().ok()
    }

    /// The session an event is about.
    fn session_of(event: &SessionEvent) -> SessionId {
        match event {
            SessionEvent::Started { session, .. }
            | SessionEvent::Verified { session, .. }
            | SessionEvent::Phone { session, .. }
            | SessionEvent::VideoConfig { session, .. }
            | SessionEvent::VideoFrame { session, .. }
            | SessionEvent::VideoStopped { session }
            | SessionEvent::AudioStarted { session, .. }
            | SessionEvent::Audio { session, .. }
            | SessionEvent::AudioStopped { session, .. }
            | SessionEvent::ModesChanged { session, .. }
            | SessionEvent::DisableBluetooth { session, .. }
            | SessionEvent::DuckAudio { session, .. }
            | SessionEvent::UnduckAudio { session, .. }
            | SessionEvent::RequestUi { session, .. }
            | SessionEvent::PhoneCommand { session, .. }
            | SessionEvent::Iap2TunnelOpened { session }
            | SessionEvent::Iap2TunnelClosed { session }
            | SessionEvent::Iap2Data { session, .. }
            | SessionEvent::Ended { session, .. } => *session,
        }
    }

    /// Passes what a session reports, besides video and audio data, to the metadata
    /// document.
    fn record_metadata(metadata: &Metadata, event: &SessionEvent) {
        use serde_json::{Map, Value, json};
        match event {
            SessionEvent::Started { session, peer, .. } => {
                metadata.set(
                    "session",
                    json!({ "id": session.0, "peer": peer.to_string() }),
                );
                metadata.set("hostScreen", Value::Null);
                metadata.log("session", "started", json!(peer.to_string()));
            }
            SessionEvent::Phone { info, .. } => metadata.set(
                "phone",
                json!({
                    "name": info.name,
                    "model": info.model,
                    "osVersion": info.os_version,
                    "sourceVersion": info.source_version,
                    "bluetoothAddress": info.device_id,
                }),
            ),
            SessionEvent::VideoConfig { codec, .. } => {
                metadata.set("video", json!({ "codec": format!("{codec:?}") }));
            }
            SessionEvent::VideoStopped { .. } => metadata.set("video", Value::Null),
            SessionEvent::AudioStarted { stream, .. } => {
                let mut update = Map::new();
                update.insert(
                    stream.id.0.to_string(),
                    json!({
                        "type": stream.stream_type,
                        "audioType": stream.audio_type,
                        "format": format!("{:?}", stream.format),
                        "microphone": stream.wants_microphone,
                    }),
                );
                metadata.merge("audio", Value::Object(update));
            }
            SessionEvent::AudioStopped { stream, .. } => {
                let mut update = Map::new();
                update.insert(stream.0.to_string(), Value::Null);
                metadata.merge("audio", Value::Object(update));
            }
            SessionEvent::DuckAudio {
                duration_ms,
                volume_db,
                ..
            } => metadata.set(
                "ducking",
                json!({ "volumeDb": volume_db, "durationMs": duration_ms }),
            ),
            SessionEvent::UnduckAudio { .. } => metadata.set("ducking", Value::Null),
            SessionEvent::ModesChanged { modes, .. } => {
                let modes = carplay_metadata::metadata::dictionary_to_json(modes);
                metadata.log("session", "modesChanged", modes.clone());
                metadata.set("modes", modes);
            }
            SessionEvent::DisableBluetooth { device_id, .. } => {
                metadata.log("session", "disableBluetooth", json!(device_id));
            }
            SessionEvent::RequestUi { url, .. } => {
                metadata.log("session", "requestUI", json!({ "url": url }));
            }
            SessionEvent::PhoneCommand { kind, params, .. } => {
                metadata.log(
                    "session",
                    kind,
                    carplay_metadata::metadata::dictionary_to_json(params),
                );
            }
            SessionEvent::Iap2TunnelOpened { .. } => {
                metadata.log("session", "iap2TunnelOpened", Value::Null);
            }
            SessionEvent::Iap2TunnelClosed { .. } => {
                metadata.log("session", "iap2TunnelClosed", Value::Null);
            }
            SessionEvent::Ended { reason, .. } => {
                metadata.clear(&[
                    "session",
                    "phone",
                    "video",
                    "audio",
                    "ducking",
                    "modes",
                    "hostScreen",
                ]);
                metadata.log("session", "ended", json!(reason));
            }
            _ => {}
        }
    }

    fn feed_preview(preview: &Preview, event: &SessionEvent) {
        match event {
            SessionEvent::VideoConfig { codec, record, .. } => preview.send(PreviewInput::Config {
                codec: crate::media::video_codec(*codec),
                record: record.clone(),
            }),
            SessionEvent::VideoFrame { data, .. } => {
                preview.send(PreviewInput::Frame(data.clone()));
            }
            SessionEvent::VideoStopped { .. } | SessionEvent::Ended { .. } => {
                preview.send(PreviewInput::Stop);
            }
            _ => {}
        }
    }

    async fn recv_connection(
        connections: &mut Option<mpsc::Receiver<Iap2Connection>>,
    ) -> Option<Iap2Connection> {
        match connections {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }

    async fn recv_ap_event(
        events: &mut Option<tokio::sync::broadcast::Receiver<ApEvent>>,
    ) -> Option<ApEvent> {
        let Some(rx) = events else {
            return std::future::pending().await;
        };
        loop {
            match rx.recv().await {
                Ok(event) => return Some(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    *events = None;
                    return std::future::pending().await;
                }
            }
        }
    }

    /// The next iPhone Bonjour found, if Bonjour runs.
    async fn next_found<S: futures::Stream + Unpin>(browser: &mut Option<S>) -> Option<S::Item> {
        match browser {
            Some(browser) => browser.next().await,
            None => std::future::pending().await,
        }
    }

    /// `text` as a sentence: capitalized, with a full stop.
    fn sentence(text: &str) -> String {
        let mut chars = text.chars();
        let mut out: String = chars
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default();
        out.push_str(chars.as_str());
        if !out.ends_with('.') {
            out.push('.');
        }
        out
    }

    async fn recv_bt_event(
        events: &mut Option<tokio::sync::broadcast::Receiver<BluetoothEvent>>,
    ) -> Option<BluetoothEvent> {
        let Some(rx) = events else {
            return std::future::pending().await;
        };
        loop {
            match rx.recv().await {
                Ok(event) => return Some(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    *events = None;
                    return std::future::pending().await;
                }
            }
        }
    }

    /// Serves an iAP2 connection over Bluetooth. If the phone ignored the request to start
    /// CarPlay or went quiet during the bootstrap, drops the Bluetooth link so the next
    /// connection (the phone's, or our next dial) asks again.
    async fn serve_bluetooth(
        connection: Iap2Connection,
        setup: &Iap2Setup,
        bluetooth: Option<&Bluetooth>,
    ) {
        let peer = connection.peer;
        match iap2::serve(connection, setup).await {
            Ok(iap2::Ended::Closed) => {}
            Ok(
                iap2::Ended::StartIgnored
                | iap2::Ended::BootstrapStalled
                | iap2::Ended::Readdressed,
            ) => {
                if let Some(bluetooth) = bluetooth {
                    info!(peer = %MacAddress(peer), "dropping Bluetooth so the phone is asked again");
                    if let Err(err) = bluetooth.disconnect(peer).await {
                        debug!(%err, "Bluetooth disconnect");
                    }
                }
            }
            Err(err) => warn!(peer = %MacAddress(peer), "iAP2 session ended: {err:#}"),
        }
    }

    /// Whether the Bluetooth pairing window is open, as the pairing task reports it.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    struct PairingWindow {
        open: bool,
        /// When it closes; `None` while it is renewed until the first iPhone connects.
        closes_at: Option<Instant>,
    }

    /// The running session's phone, as far as it has told us.
    #[derive(Debug, Default)]
    struct SessionPhone {
        name: Option<String>,
        /// Bluetooth address, upper case.
        address: Option<String>,
        /// CarPlay pairing identifier from pair-verify.
        controller: Option<String>,
    }

    /// What the home screen says about pairing and connecting.
    #[derive(Debug, Default)]
    struct Waiting {
        window: PairingWindow,
        /// A pairing code being confirmed, and since when.
        code: Option<(u32, Instant)>,
        /// An iPhone paired (since then), until a session starts.
        connecting: Option<Instant>,
        /// A session is running with this phone.
        session: Option<SessionPhone>,
    }

    impl Waiting {
        fn connection(&self) -> Connection {
            if let Some(phone) = &self.session {
                return Connection::CarPlay {
                    phone: phone.name.clone().unwrap_or_else(|| "iPhone".to_owned()),
                    in_front: true,
                };
            }
            if let Some((code, _)) = self.code {
                return Connection::PairingCode {
                    code: format!("{code:06}"),
                };
            }
            // Set only when an iPhone pairs in the window; a known one reconnecting goes
            // from waiting straight to its session.
            if self.connecting.is_some() {
                return Connection::Connecting {
                    phone: None,
                    just_paired: true,
                };
            }
            if self.window.open {
                let seconds_left = self.window.closes_at.map(|at| {
                    let left = at.saturating_duration_since(Instant::now());
                    u32::try_from(left.as_millis().div_ceil(1000)).unwrap_or(u32::MAX)
                });
                return Connection::Pairing { seconds_left };
            }
            Connection::Idle
        }

        /// Whether [`connection`](Self::connection) or [`expire`](Self::expire) can give
        /// something new as time passes: the pairing countdown runs, or a pairing code or
        /// "Connecting" is shown.
        fn changes_with_time(&self) -> bool {
            self.code.is_some()
                || self.connecting.is_some()
                || (self.window.open && self.window.closes_at.is_some())
        }

        /// Drops a pairing code or "Connecting" that has been shown too long.
        fn expire(&mut self) {
            if self.code.is_some_and(|(_, at)| at.elapsed() > CODE_SHOWN) {
                self.code = None;
            }
            if self
                .connecting
                .is_some_and(|at| at.elapsed() > CONNECTING_SHOWN)
            {
                self.connecting = None;
            }
        }
    }

    /// Ties the session's phone to its CarPlay pairing once both are known, so forgetting
    /// the phone removes the pairing too.
    fn link_pairing(state: &State, phone: &SessionPhone) {
        if let (Some(address), Some(id)) = (&phone.address, &phone.controller)
            && let Err(err) = state.link_pairing(address, id)
        {
            warn!("{err:#}");
        }
    }

    /// Shows the paired phones at once ([`show_phones`], with BlueZ's names as last read,
    /// `bonded`), then reads BlueZ's paired devices again off the main loop
    /// ([`spawn_bluez`]): they come back on `read`, for `show_phones` again.
    fn refresh_phones(
        media: &mut Media,
        services: &mut Services,
        state: &State,
        waiting: &Waiting,
        bonded: &[PairedDevice],
        read: &mpsc::UnboundedSender<Vec<PairedDevice>>,
    ) {
        show_phones(media, bonded, state, waiting);
        if let Some(bt) = &services.bluetooth {
            let (bt, read) = (bt.clone(), read.clone());
            spawn_bluez(&mut services.bluez_calls, async move {
                let _ = read.send(bt.paired_devices().await.unwrap_or_default());
            });
        }
    }

    /// The paired phones for the home screen: the iPhones this receiver knows, most recent
    /// first and the connected one at the top, named as they last reported (else as BlueZ
    /// knows them, `bonded`).
    fn show_phones(media: &mut Media, bonded: &[PairedDevice], state: &State, waiting: &Waiting) {
        let connected = waiting.session.as_ref().and_then(|s| s.address.clone());
        let mut phones: Vec<PairedPhone> = state
            .known_phones()
            .into_iter()
            .map(|known| {
                let alias = bonded
                    .iter()
                    .find(|d| {
                        carplay_bluetooth::format_address(d.address) == known.bluetooth_address
                    })
                    .map(|d| d.name.clone());
                PairedPhone {
                    name: known
                        .name
                        .clone()
                        .or(alias)
                        .unwrap_or_else(|| "iPhone".to_owned()),
                    connected: connected.as_deref() == Some(known.bluetooth_address.as_str()),
                    carplay_key: known
                        .pairing_id
                        .as_deref()
                        .is_some_and(|id| state.has_pairing(id)),
                    address: known.bluetooth_address,
                }
            })
            .collect();
        phones.sort_by_key(|p| !p.connected);
        media.update_home(|home| home.phones = phones);
    }

    /// Forget on the home screen: ends the phone's session if it is the connected one,
    /// removes its entry and its CarPlay pairing. Its Bluetooth pairing is the caller's to
    /// remove.
    fn forget_phone(
        address: &str,
        state: &State,
        session: Option<&SessionHandle>,
        waiting: &Waiting,
    ) {
        let connected = waiting
            .session
            .as_ref()
            .and_then(|s| s.address.as_deref())
            .is_some_and(|a| a.eq_ignore_ascii_case(address));
        if connected && let Some(session) = session {
            info!(%address, "ending the session of the iPhone being forgotten");
            session.close();
        }
        match state.forget_phone(address) {
            Ok(pairing) => info!(%address, carplay_pairing_removed = pairing, "forgot the iPhone"),
            Err(err) => warn!("{err:#}"),
        }
    }

    async fn sleep_until(deadline: Option<Instant>) {
        match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
            None => std::future::pending().await,
        }
    }

    /// What the main loop tells the pairing task.
    #[derive(Debug, Clone, Copy)]
    enum PairingCommand {
        /// Open the window for [`PAIRING_WINDOW`], or renew it.
        Open,
        /// A device finished pairing (any device, not only an iPhone).
        Paired,
        /// An iPhone opened iAP2 over Bluetooth.
        PhoneConnected,
        /// A CarPlay session started.
        SessionStarted,
    }

    /// Runs the Bluetooth pairing window until `commands` closes: open from the start
    /// while no iPhone has paired (renewed until an iPhone connects), open on request,
    /// closed [`PAIRING_WINDOW`] later or once a phone that paired in it starts a session.
    /// Publishes whether it is open on `open`.
    ///
    /// Cancel-safe: aborting it part way leaves what the adapter still needs put back with
    /// the `Bluetooth`, whose shutdown does it.
    async fn run_pairing(
        bt: Arc<Bluetooth>,
        state: Arc<State>,
        mut commands: mpsc::UnboundedReceiver<PairingCommand>,
        open: watch::Sender<PairingWindow>,
    ) {
        let mut pairing = Pairing::default();
        if bt
            .paired_devices()
            .await
            .is_ok_and(|phones| phones.is_empty())
        {
            info!("no iPhone has paired yet: Bluetooth pairing stays open until one connects");
            pairing.open(&bt, &state, true).await;
        }
        open.send_replace(pairing.window());
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    None => break,
                    Some(PairingCommand::Open) => {
                        pairing.open(&bt, &state, false).await;
                    }
                    Some(PairingCommand::Paired) => pairing.on_paired(),
                    Some(PairingCommand::PhoneConnected) => pairing.on_phone(),
                    Some(PairingCommand::SessionStarted) => pairing.on_session(&bt, &state).await,
                },
                () = sleep_until(pairing.deadline) => pairing.on_deadline(&bt, &state).await,
            }
            open.send_if_modified(|was| {
                let now = pairing.window();
                std::mem::replace(was, now) != now
            });
        }
    }

    /// The Bluetooth pairing window, as the pairing task tracks it.
    #[derive(Debug, Default)]
    struct Pairing {
        /// The window is open.
        open: bool,
        /// When to close it, renew it (`until_paired`), or retry opening it.
        deadline: Option<Instant>,
        /// Renew the window until an iPhone connects: none has paired yet.
        until_paired: bool,
        /// A device paired while the window was open.
        paired: bool,
    }

    impl Pairing {
        /// What the home screen shows: open, and until when unless it renews itself. While
        /// closed, `deadline` is only when to retry opening it.
        fn window(&self) -> PairingWindow {
            PairingWindow {
                open: self.open,
                closes_at: self.deadline.filter(|_| self.open && !self.until_paired),
            }
        }

        /// Opens the window, or renews it if open. Returns whether it is open now (`false`
        /// on error, or after Bluetooth shut down).
        async fn open(&mut self, bt: &Bluetooth, state: &State, until_paired: bool) -> bool {
            let result = bt
                .open_pairing_window(PAIRING_WINDOW, |restore| {
                    if let Err(err) = state.set_bluetooth_restore(Some(adapter_settings(restore))) {
                        warn!("{err:#}");
                    }
                })
                .await;
            sync_restore_record(bt, state).await;
            match result {
                Ok(true) => {
                    if !until_paired {
                        // A request is for the next phone; one that paired before does not
                        // close it.
                        self.paired = false;
                    }
                    self.until_paired = until_paired || (self.open && self.until_paired);
                    self.open = true;
                    let open_for = if self.until_paired {
                        PAIRING_WINDOW.saturating_sub(PAIRING_RENEW_MARGIN)
                    } else {
                        PAIRING_WINDOW
                    };
                    self.deadline = Some(Instant::now() + open_for);
                }
                Ok(false) => {}
                Err(err) => {
                    warn!("could not open Bluetooth pairing: {err}");
                    if until_paired || self.until_paired {
                        self.until_paired = true;
                        self.deadline = Some(Instant::now() + PAIRING_RETRY);
                    }
                    // A failed renewal on request keeps the open window's own deadline.
                }
            }
            self.open
        }

        /// Closes the window and puts the adapter back.
        async fn close(&mut self, bt: &Bluetooth, state: &State) {
            *self = Self::default();
            if let Err(err) = bt.close_pairing_window().await {
                warn!("could not fully close Bluetooth pairing; will retry: {err}");
            }
            sync_restore_record(bt, state).await;
        }

        async fn on_deadline(&mut self, bt: &Bluetooth, state: &State) {
            if self.until_paired {
                self.open(bt, state, true).await;
            } else if self.open {
                self.close(bt, state).await;
            } else {
                self.deadline = None;
            }
        }

        /// A device paired: keep the window a little longer for the move to Wi-Fi.
        fn on_paired(&mut self) {
            if self.open {
                self.paired = true;
                if let Some(deadline) = self.deadline.as_mut() {
                    *deadline = (*deadline).max(Instant::now() + PAIRING_HANDOFF);
                }
            }
        }

        /// An iPhone reached us over Bluetooth: stop renewing; the window ends as usual.
        fn on_phone(&mut self) {
            if !std::mem::take(&mut self.until_paired) {
                return;
            }
            let handoff = Instant::now() + PAIRING_HANDOFF;
            self.deadline = self
                .open
                .then(|| self.deadline.map_or(handoff, |d| d.max(handoff)));
        }

        /// A CarPlay session started: the window has done its job if a device paired in it,
        /// or if it was open only because no iPhone had connected yet.
        async fn on_session(&mut self, bt: &Bluetooth, state: &State) {
            let first_phone = std::mem::take(&mut self.until_paired);
            if self.open && (self.paired || first_phone) {
                self.close(bt, state).await;
            } else if !self.open {
                self.deadline = None;
            }
        }
    }

    /// Stores what the adapter still needs put back, or clears the record when nothing does.
    async fn sync_restore_record(bt: &Bluetooth, state: &State) {
        let pending = bt.pending_restore().await.map(|r| adapter_settings(&r));
        if let Err(err) = state.set_bluetooth_restore(pending) {
            warn!("{err:#}");
        }
    }

    fn adapter_settings(restore: &AdapterRestore) -> AdapterSettings {
        AdapterSettings {
            adapter: restore.adapter.clone(),
            address: restore.address.map(|a| MacAddress(a).to_string()),
            alias: restore.alias.clone(),
            pairable: restore.pairable.map(|(on, _)| on),
            pairable_timeout: restore.pairable.map(|(_, secs)| secs),
            discoverable: restore.discoverable.map(|(on, _)| on),
            discoverable_timeout: restore.discoverable.map(|(_, secs)| secs),
            class: restore.class,
            window_alias: restore.window_alias.clone(),
            window_timeout: restore.window_timeout,
        }
    }

    fn adapter_restore(settings: &AdapterSettings) -> AdapterRestore {
        AdapterRestore {
            adapter: settings.adapter.clone(),
            address: settings
                .address
                .as_deref()
                .and_then(|a| a.parse::<MacAddress>().ok())
                .map(|m| m.0),
            alias: settings.alias.clone(),
            pairable: settings.pairable.zip(settings.pairable_timeout),
            discoverable: settings.discoverable.zip(settings.discoverable_timeout),
            class: settings.class,
            window_alias: settings.window_alias.clone(),
            window_timeout: settings.window_timeout,
        }
    }

    /// Takes out what a run that was killed left changed in firewalld (firewalld keeps it
    /// until it restarts), then forgets the record.
    async fn repair_firewalld(state: &State) {
        let Some(left) = state.firewalld_restore() else {
            return;
        };
        let changes = FirewalldChanges {
            trusted_interface: left.trusted_interface,
            previous_zone: left.previous_zone,
            port_zone: left.port_zone,
            port: left.port,
            trusted_sources: left.trusted_sources,
        };
        if let Err(err) = carplay_net::firewall::undo_firewalld(&changes).await {
            warn!("could not take out every firewalld change an earlier run left: {err}");
        }
        if let Err(err) = state.set_firewalld_restore(None) {
            warn!("{err:#}");
        }
    }

    /// Keeps what a firewall hole changes in firewalld in the state, for `repair_firewalld`.
    fn firewalld_recorder(
        state: &Arc<State>,
    ) -> impl FnMut(Option<&FirewalldChanges>) + Send + Sync + 'static {
        let state = state.clone();
        move |changes| {
            let restore = changes.map(|c| FirewalldRestore {
                trusted_interface: c.trusted_interface.clone(),
                previous_zone: c.previous_zone.clone(),
                port_zone: c.port_zone.clone(),
                port: c.port,
                trusted_sources: c.trusted_sources.clone(),
            });
            if let Err(err) = state.set_firewalld_restore(restore) {
                warn!("could not record the firewalld changes: {err:#}");
            }
        }
    }

    /// Marks the iPhones this receiver knows as trusted, so they can connect without a
    /// pairing agent (phones paired before pairing windows existed were not marked).
    async fn trust_known_phones(bt: &Bluetooth, state: &State) {
        for phone in state.known_phones() {
            if let Ok(mac) = phone.bluetooth_address.parse::<MacAddress>()
                && let Err(err) = bt.trust(mac.0).await
            {
                debug!(peer = %mac, %err, "could not mark the phone trusted");
            }
        }
    }

    /// Dials the known iPhones over Bluetooth, most recently seen first, and serves the
    /// first that answers: a phone that paired before reconnects to us only if we call it.
    fn dial_known_phones(
        bluetooth: Arc<Bluetooth>,
        state: &State,
        setup: &Arc<Iap2Setup>,
        done: &mpsc::UnboundedSender<[u8; 6]>,
        live: &mut usize,
        tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    ) {
        let phones: Vec<[u8; 6]> = state
            .known_phones()
            .iter()
            .filter_map(|p| p.bluetooth_address.parse::<MacAddress>().ok())
            .map(|m| m.0)
            .collect();
        if phones.is_empty() {
            return;
        }
        *live += 1;
        let setup = setup.clone();
        let done = Iap2Done {
            done: done.clone(),
            peer: [0; 6],
        };
        tasks.retain(|t| !t.is_finished());
        tasks.push(tokio::spawn(async move {
            let mut done = done;
            for peer in phones {
                match bluetooth.connect_iap2(peer).await {
                    Ok(connection) => {
                        info!(peer = %MacAddress(peer), "reached iPhone over Bluetooth");
                        done.peer = peer;
                        serve_bluetooth(connection, &setup, Some(&bluetooth)).await;
                        break;
                    }
                    Err(err) => debug!(peer = %MacAddress(peer), %err, "iPhone not reachable"),
                }
            }
        }));
    }

    /// Tells the main loop that an iAP2 task over Bluetooth is over, with the phone it
    /// served (zeros for none), once dropped: however the task ends, a panic or an abort
    /// included (made before the task and moved into it, it goes with the task even when
    /// that never ran), so the count of live links (`iap2_live`), which holds back dialing
    /// the known phones while it is above zero, comes down again.
    struct Iap2Done {
        done: mpsc::UnboundedSender<[u8; 6]>,
        peer: [u8; 6],
    }

    impl Drop for Iap2Done {
        fn drop(&mut self) {
            let _ = self.done.send(self.peer);
        }
    }

    async fn invite_phone(targets: Vec<SocketAddr>, device_id: MacAddress) {
        for attempt in 1..=INVITE_ATTEMPTS {
            for target in &targets {
                match invite::send_invite(*target, device_id, carplay_airplay::info::SOURCE_VERSION)
                    .await
                {
                    Ok(status) => {
                        info!(%target, status, "invited the iPhone to connect");
                        if (200..300).contains(&status) {
                            return;
                        }
                    }
                    Err(err) => debug!(%target, attempt, %err, "invite failed"),
                }
            }
            tokio::time::sleep(INVITE_GAP).await;
        }
        warn!("the iPhone did not accept the invite");
    }

    fn interface_addresses(interface: &str) -> Vec<IpAddr> {
        let mut out: Vec<IpAddr> = carplay_net::iface::ipv4_addresses(interface)
            .unwrap_or_default()
            .into_iter()
            .map(|cidr| IpAddr::V4(cidr.address))
            .collect();
        out.extend(
            carplay_net::iface::ipv6_link_local_addresses(interface)
                .unwrap_or_default()
                .into_iter()
                .map(IpAddr::V6),
        );
        out
    }

    /// A stable display UUID derived from the pairing identity, so the phone sees the same
    /// screen across restarts.
    fn display_uuid(accessory: &AccessoryIdentity) -> String {
        let key = accessory.public_key().to_bytes();
        let mut b = [0u8; 16];
        b.copy_from_slice(&key[..16]);
        b[6] = (b[6] & 0x0F) | 0x40;
        b[8] = (b[8] & 0x3F) | 0x80;
        let h = b.iter().fold(String::new(), |mut out, x| {
            let _ = write!(out, "{x:02x}");
            out
        });
        format!(
            "{}-{}-{}-{}-{}",
            &h[0..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..32]
        )
    }

    /// An mDNS host name: the configured name reduced to letters, digits and dashes, plus the
    /// end of the MAC so two receivers on one network differ.
    fn host_name(name: &str, mac: [u8; 6]) -> String {
        let mut base: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        base = base.trim_matches('-').to_owned();
        if base.is_empty() {
            base = "carplay".into();
        }
        base.truncate(40);
        format!("{base}-{:02x}{:02x}{:02x}", mac[3], mac[4], mac[5])
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// An iAP2 task that panics still tells the main loop it is over, as one that ends
        /// does; before, the send came after `serve_bluetooth` returned, so a panic left the
        /// count of live links up and the known phones were not dialed again that run.
        #[tokio::test]
        async fn an_iap2_task_that_panics_is_counted_as_done() {
            let (done, mut finished) = mpsc::unbounded_channel();
            let done = Iap2Done {
                done,
                peer: [2, 0, 0, 0, 0, 7],
            };
            let task = tokio::spawn(async move {
                let _done = done;
                tokio::task::yield_now().await;
                panic!("a bug while serving the phone");
            });
            assert!(task.await.unwrap_err().is_panic());
            assert_eq!(finished.recv().await, Some([2, 0, 0, 0, 0, 7]));
            // Aborted (`Services::stop`), here before it ever ran, the same.
            let (done, mut finished) = mpsc::unbounded_channel();
            let done = Iap2Done { done, peer: [0; 6] };
            let task = tokio::spawn(async move {
                let _done = done;
                std::future::pending::<()>().await;
            });
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            assert_eq!(finished.recv().await, Some([0; 6]));
        }

        /// A connection the main loop has not heard of when the receiver stops is closed
        /// with the others, not left serving the phone.
        #[tokio::test]
        async fn stopping_closes_a_connection_the_loop_has_not_seen() {
            let identity = Arc::new(AccessoryIdentity::new(
                "2B9A4C7E-1F3D-4E5A-8B6C-0D1E2F3A4B5C",
                [7; 32],
            ));
            let info = ReceiverInfo {
                device_id: MacAddress([2, 0, 0, 0, 0, 1]),
                pairing_id: identity.pairing_id().to_owned(),
                public_key: identity.public_key().to_bytes(),
                name: "Sim Car".into(),
                model: "CarPlay".into(),
                manufacturer: "Test".into(),
                source_version: carplay_airplay::info::SOURCE_VERSION.into(),
                firmware_revision: "0.1.0".into(),
                bluetooth_address: None,
                display: DisplayInfo {
                    uuid: display_uuid(&identity),
                    width_pixels: 800,
                    height_pixels: 480,
                    width_mm: 154,
                    height_mm: 92,
                    max_fps: 60,
                    input: carplay_airplay::info::InputMode::default(),
                },
                audio_formats: default_audio_formats(),
                night_mode: false,
                right_hand_drive: false,
                oem_app: None,
            };
            let (receiver, events) = Receiver::bind(
                ReceiverServices {
                    info,
                    identity,
                    store: Arc::new(carplay_hap::MemoryPairingStore::new()),
                    coprocessor: Arc::new(carplay_mfi::testing::coprocessor()),
                    pairing: carplay_airplay::PairingWindow::default(),
                },
                0,
            )
            .unwrap();
            let control = SocketAddr::from(([127, 0, 0, 1], receiver.local_addr().unwrap().port()));
            let mut services = Services {
                receiver: Some(tokio::spawn(receiver.serve())),
                events: Some(events),
                ..Services::default()
            };
            let mut phone = carplay_sim::ControlClient::connect(control).await.unwrap();
            // Answered (unpaired, so refused), so the receiver has reported the connection;
            // nothing read that.
            let answered = |result| matches!(result, Err(carplay_sim::SimError::Status { .. }));
            assert!(answered(phone.info().await));
            services.stop().await;
            let after = tokio::time::timeout(Duration::from_secs(5), phone.info())
                .await
                .expect("an answer or the connection closed");
            assert!(!answered(after), "the connection is closed");
        }

        /// Only the session on screen, which holds the receiver's session, has the phone it
        /// names dropped from Bluetooth; it dropped whichever phone any session named.
        #[test]
        fn a_disable_bluetooth_from_another_session_is_ignored() {
            let phone = "4C:90:BB:44:B8:73";
            assert_eq!(
                bluetooth_to_drop(Some(SessionId(1)), SessionId(1), phone),
                Some(MacAddress([0x4C, 0x90, 0xBB, 0x44, 0xB8, 0x73]))
            );
            assert_eq!(
                bluetooth_to_drop(Some(SessionId(1)), SessionId(2), phone),
                None
            );
            assert_eq!(bluetooth_to_drop(None, SessionId(2), phone), None);
            assert_eq!(
                bluetooth_to_drop(Some(SessionId(1)), SessionId(1), "not an address"),
                None
            );
        }

        fn stop_requests() -> (watch::Sender<bool>, Stop) {
            let (shutdown_tx, shutdown) = watch::channel(false);
            let stop = Stop {
                shutdown,
                interrupt: signal(SignalKind::interrupt()).unwrap(),
                terminate: signal(SignalKind::terminate()).unwrap(),
                // A SIGHUP sent by a test reaches only the process it runs in
                // (`a_hangup_stops_the_receiver_unless_it_was_ignored_at_start`).
                hangup: None,
                pair: signal(SignalKind::user_defined1()).unwrap(),
            };
            (shutdown_tx, stop)
        }

        /// Set in the process `hangup_in_a_process_of_its_own` runs in.
        const HANGUP_CHILD: &str = "CARPLAY_TEST_HANGUP_CHILD";

        /// Runs `hangup_in_a_process_of_its_own` in a process of its own, through `sh`,
        /// which ignores SIGHUP first when `ignored` (as `nohup` does); returns what it
        /// printed. A SIGHUP nothing handles ends that process, which fails this.
        fn hangup_child(ignored: bool) -> String {
            let module = module_path!()
                .split_once("::")
                .map_or(module_path!(), |(_, module)| module);
            let trap = if ignored { "trap '' HUP; " } else { "" };
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{trap}exec \"$0\" \"$@\""))
                .arg(std::env::current_exe().unwrap())
                .arg(format!("{module}::hangup_in_a_process_of_its_own"))
                .args(["--exact", "--ignored", "--nocapture"])
                .env(HANGUP_CHILD, "1")
                .output()
                .unwrap();
            let printed = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(output.status.success(), "{:?}: {printed}", output.status);
            printed
        }

        /// Closing the terminal stops the receiver cleanly (SIGHUP), unless it was started
        /// with SIGHUP ignored (`nohup`): then it keeps running.
        #[test]
        fn a_hangup_stops_the_receiver_unless_it_was_ignored_at_start() {
            let handled = hangup_child(false);
            assert!(handled.contains("hangup: stop requested"), "{handled}");
            let ignored = hangup_child(true);
            assert!(ignored.contains("hangup: still running"), "{ignored}");
        }

        /// Sends itself SIGHUP and says whether the receiver's stop requests saw it.
        #[test]
        #[ignore = "run in a process of its own by a_hangup_stops_the_receiver_unless_it_was_ignored_at_start"]
        fn hangup_in_a_process_of_its_own() {
            if std::env::var_os(HANGUP_CHILD).is_none() {
                return;
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let (_shutdown, shutdown) = watch::channel(false);
                let mut stop = Stop::new(shutdown).unwrap();
                nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::SIGHUP).unwrap();
                let stopped = tokio::time::timeout(Duration::from_secs(2), stop.requested())
                    .await
                    .is_ok();
                println!(
                    "hangup: {}",
                    if stopped {
                        "stop requested"
                    } else {
                        "still running"
                    }
                );
            });
        }

        /// Set, to the state directory to use, in the process `restart_in_a_process_of_its_own`
        /// runs in.
        const RESTART_CHILD: &str = "CARPLAY_TEST_RESTART_CHILD";

        /// Restart on Settings ends the run as Quit does, the state's lock released, and then
        /// the program runs again in the same process, with the same arguments and
        /// environment, but without the mark of a restart for capabilities, and the new run
        /// can lock the state: it is not refused as a second receiver.
        #[test]
        fn restart_ends_the_run_and_starts_the_program_again() {
            let module = module_path!()
                .split_once("::")
                .map_or(module_path!(), |(_, module)| module);
            let dir = std::env::temp_dir()
                .join(format!("carplay-restart-{}", crate::state::random_uuid()));
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg(format!("{module}::restart_in_a_process_of_its_own"))
                .args(["--exact", "--ignored", "--nocapture"])
                .env(RESTART_CHILD, &dir)
                // As if it were itself a restart for capabilities: Restart does not pass that on.
                .env(crate::privilege::RESTARTED_ENV, "1")
                .output()
                .unwrap();
            let printed = String::from_utf8_lossy(&output.stdout).into_owned();
            let _ = std::fs::remove_dir_all(&dir);
            assert!(output.status.success(), "{:?}: {printed}", output.status);
            assert!(
                printed
                    .contains("restart: stopped with the state locked until then; starting again"),
                "{printed}"
            );
            assert!(
                printed.contains(
                    "restart: started again: same process true, same arguments true, \
                     marked false, pid file removed true, state locked true"
                ),
                "{printed}"
            );
        }

        /// First run: the receiver waits for a fix, its state locked, and Restart is pressed;
        /// it stops, and starts its own file again as `main` does. Second run (the same
        /// process, found by the file the first wrote): says what it was started with.
        #[test]
        #[ignore = "run in a process of its own by restart_ends_the_run_and_starts_the_program_again"]
        fn restart_in_a_process_of_its_own() {
            let Some(dir) = std::env::var_os(RESTART_CHILD).map(std::path::PathBuf::from) else {
                return;
            };
            let started = dir.join("first-run");
            let this_run = format!(
                "{}\n{:?}",
                std::process::id(),
                std::env::args_os().collect::<Vec<_>>()
            );
            if let Ok(first) = std::fs::read_to_string(&started) {
                let (pid, args) = first.split_once('\n').unwrap();
                let (this_pid, this_args) = this_run.split_once('\n').unwrap();
                let removed = !dir.join(crate::pidfile::PID_FILE_NAME).exists();
                let locked = PidFile::create(&dir).is_ok();
                println!(
                    "restart: started again: same process {}, same arguments {}, marked {}, \
                     pid file removed {removed}, state locked {locked}",
                    pid == this_pid,
                    args == this_args,
                    crate::privilege::restarted_for_capabilities(),
                );
                return;
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let (stopped, held) = runtime.block_on(async {
                let (ui, _window) = std_mpsc::channel();
                let mut media = Media::new(Some(ui), false, false);
                // A problem that keeps the network from starting: the receiver waits for a
                // fix before it touches Wi-Fi or Bluetooth.
                media.update_home(|home| {
                    home.findings.push(Finding {
                        id: "wifi".to_owned(),
                        title: Text::plain("No Wi-Fi interface can be used"),
                        detail: Text::plain(""),
                        fixable: false,
                        technical: String::new(),
                    });
                });
                let (events, mut ui_events) = mpsc::unbounded_channel();
                let (_shutdown, shutdown) = watch::channel(false);
                let config = Config {
                    state_dir: Some(dir.clone()),
                    ..Config::default()
                };
                let serving = tokio::time::timeout(
                    Duration::from_secs(10),
                    serve(config, true, &mut media, &mut ui_events, shutdown, None),
                );
                let pressing = async {
                    for _ in 0..500 {
                        if crate::pidfile::is_running(&dir) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    let held = crate::pidfile::is_running(&dir);
                    events.send(UiEvent::Home(HomeAction::Restart)).unwrap();
                    held
                };
                let (stopped, held) = tokio::join!(serving, pressing);
                (matches!(stopped, Ok(Ok(()))), held)
            });
            drop(runtime);
            assert!(held, "the state is locked while the receiver runs");
            assert!(stopped, "Restart ends the run as Quit does");
            assert!(!crate::pidfile::is_running(&dir), "the lock is released");
            std::fs::write(&started, &this_run).unwrap();
            println!("restart: stopped with the state locked until then; starting again");
            let err = crate::privilege::restart_if_requested().expect("a restart was asked for");
            panic!("could not start again: {err}");
        }

        /// When the window fails, its events end without Quit and the receiver runs on
        /// headless (`main`): a network that did not start is still tried again, and the
        /// shutdown flag still stops the wait.
        #[tokio::test]
        async fn a_failed_window_leaves_the_wait_for_a_fix_running() {
            let (ui, _window) = std_mpsc::channel();
            let mut media = Media::new(Some(ui), false, false);
            let (events, mut ui_events) = mpsc::unbounded_channel();
            drop(events);
            let (shutdown, mut stop) = stop_requests();
            let mut config = Config::default();
            let wait = tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_fix(
                    &mut config,
                    &mut media,
                    &mut ui_events,
                    &mut stop,
                    Some(Duration::from_millis(200)),
                ),
            )
            .await
            .expect("tried again");
            assert!(matches!(wait, Wait::Retry));

            let waiting = wait_for_fix(
                &mut config,
                &mut media,
                &mut ui_events,
                &mut stop,
                Some(Duration::from_secs(60)),
            );
            shutdown.send_replace(true);
            let wait = tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .expect("stopped");
            assert!(matches!(wait, Wait::Stop));
        }

        /// A new language saved on the home screen shows at once and is kept in the
        /// configuration; nothing starts again for it (the wait goes on until asked to stop).
        #[tokio::test]
        async fn a_new_language_applies_at_once_without_a_restart() {
            use carplay_ui::{Language, LanguageSetting};
            let dir = std::env::temp_dir().join(format!(
                "carplay-wait-language-{}",
                crate::state::random_uuid()
            ));
            let mut config = Config {
                state_dir: Some(dir.clone()),
                ..Config::default()
            };
            let mut media = Media::new(None, false, false);
            media.update_home(|home| home.settings = crate::settings::for_screen(&config));
            let (events, mut ui_events) = mpsc::unbounded_channel();
            let wanted = carplay_ui::Settings {
                language: LanguageSetting::Chosen(Language::Italian),
                ..media.home().settings.clone()
            };
            events
                .send(UiEvent::Home(HomeAction::SaveSettings(wanted)))
                .unwrap();
            let (shutdown, mut stop) = stop_requests();
            let waiting = wait_for_fix(
                &mut config,
                &mut media,
                &mut ui_events,
                &mut stop,
                Some(Duration::from_secs(60)),
            );
            let stopper = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                shutdown.send_replace(true);
            };
            let (wait, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(waiting, stopper)
            })
            .await
            .expect("stopped");
            assert!(matches!(wait, Wait::Stop), "no restart for a language");
            let italian = LanguageSetting::Chosen(Language::Italian);
            assert_eq!(media.home().settings.language, italian);
            assert_eq!(config.language, italian);
            assert_eq!(crate::settings::for_screen(&config).language, italian);
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// Settings saved while the network waits after a failure start it again, so the
        /// failure leaves the home screen as on a retry: nothing removes it once it runs.
        #[tokio::test]
        async fn settings_saved_during_the_wait_take_the_failure_off_the_screen() {
            let dir = std::env::temp_dir().join(format!(
                "carplay-wait-settings-{}",
                crate::state::random_uuid()
            ));
            let mut config = Config {
                state_dir: Some(dir.clone()),
                ..Config::default()
            };
            let mut media = Media::new(None, false, false);
            media.update_home(|home| {
                home.settings = crate::settings::for_screen(&config);
                home.findings.push(Finding {
                    id: NETWORK_FINDING.to_owned(),
                    title: Text::message("finding.network-failed.title"),
                    detail: retry_words(Duration::from_secs(30)),
                    fixable: false,
                    technical: "hostapd exited (1)".to_owned(),
                });
            });
            let (events, mut ui_events) = mpsc::unbounded_channel();
            let wanted = carplay_ui::Settings {
                name: "Van".to_owned(),
                ..media.home().settings.clone()
            };
            events
                .send(UiEvent::Home(HomeAction::SaveSettings(wanted)))
                .unwrap();
            let (_shutdown, mut stop) = stop_requests();
            let wait = tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_fix(
                    &mut config,
                    &mut media,
                    &mut ui_events,
                    &mut stop,
                    Some(Duration::from_secs(60)),
                ),
            )
            .await
            .expect("settings saved");
            assert!(matches!(wait, Wait::Reconfigure(next) if next.name() == "Van"));
            assert!(
                !media
                    .home()
                    .findings
                    .iter()
                    .any(|f| f.id == NETWORK_FINDING),
                "{:?}",
                media.home().findings
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// What the home screen says when an iPhone sent to this computer's network did not
        /// connect: the host's network as it is now may be why, before the network itself.
        #[test]
        fn an_iphone_that_did_not_connect_is_explained_by_the_host_first() {
            use carplay_iap2::shared_network::{HostNetwork, NetworkSecurity};
            let config: Config = toml::from_str("[wifi]\nmode = \"shared\"").unwrap();
            let mut shared = Shared::choose(
                &config,
                "wlan0",
                true,
                &HostNetwork {
                    ssid: Some(b"Home".to_vec()),
                    channel: Some(149),
                    security: Some(NetworkSecurity::WpaPersonal),
                    passphrase: Some("correct horse".into()),
                },
                None,
                [IpAddr::from([192, 168, 1, 219])],
                &[],
            )
            .unwrap();
            let message = carplay_iap2::shared_network::no_connection_message("Home");
            let sent = shared.addresses.clone();
            let unreached = Missed::of(&shared, &Change::Same, &sent);
            assert_eq!(unreached, Missed::Unreached);
            assert!(unreached.technical(&message).contains("client isolation"));
            let english = |missed: &Missed| {
                Text::message(missed.detail()).render(carplay_ui::Language::English)
            };
            assert!(english(&unreached).contains("reach each other"));

            // The address changed since the iPhone was sent to the old one.
            let look = crate::shared::Look {
                connected: true,
                ssid: Some(b"Home".to_vec()),
                channel: Some(149),
                addresses: vec![IpAddr::from([192, 168, 1, 40])],
                route: None,
            };
            let change = shared.follow(&look, Instant::now());
            let readdressed = Missed::of(&shared, &change, &sent);
            assert!(matches!(readdressed, Missed::Readdressed { .. }));
            let technical = readdressed.technical(&message);
            assert_eq!(
                technical,
                "The iPhone did not connect within 10 s: it was sent to 192.168.1.219, and this \
                 computer is at 192.168.1.40 now."
            );
            assert_eq!(
                english(&readdressed),
                "This computer\u{2019}s address on the network changed while your iPhone was \
                 connecting. Your iPhone is sent to the new one the next time it connects."
            );

            // This computer is off its network.
            let off = crate::shared::Look::default();
            let change = shared.follow(&off, Instant::now());
            let away = Missed::of(&shared, &change, &shared.addresses.clone());
            assert!(matches!(away, Missed::HostAway(_)));
            assert_eq!(
                away.technical(&message),
                "The iPhone did not connect within 10 s: wlan0 is not connected to Wi-Fi, or has \
                 no address on it."
            );
            assert_eq!(
                english(&away),
                "This computer isn\u{2019}t connected to its network right now. Your iPhone is \
                 sent there again once it is."
            );
        }

        #[test]
        fn host_names_are_dns_safe() {
            assert_eq!(host_name("My Car!", [0, 1, 2, 3, 4, 5]), "My-Car-030405");
            assert_eq!(host_name("ü", [0; 6]), "carplay-000000");
        }

        #[test]
        fn display_uuid_is_stable_v4() {
            let identity = AccessoryIdentity::new("X", [3; 32]);
            let a = display_uuid(&identity);
            assert_eq!(a, display_uuid(&identity));
            assert_eq!(a.len(), 36);
            assert_eq!(&a[14..15], "4");
        }

        #[test]
        fn unexplained_network_failures_are_tried_again_less_and_less_often() {
            let said: Vec<String> = (1..=7)
                .map(|n| {
                    let words = retry_words(retry_delay(n)).render(carplay_ui::Language::English);
                    let (when, rest) = words.split_once(". ").unwrap();
                    assert_eq!(rest, "If it keeps happening, Details has the reason.");
                    when.trim_start_matches("CarPlay tries again in ")
                        .to_owned()
                })
                .collect();
            assert_eq!(
                said,
                [
                    "30 seconds",
                    "1 minute",
                    "2 minutes",
                    "4 minutes",
                    "5 minutes",
                    "5 minutes",
                    "5 minutes"
                ]
            );
            assert_eq!(retry_delay(u32::MAX), Duration::from_mins(5));
        }

        /// The home screen's 1 s tick runs only while what it shows can change by itself.
        #[test]
        fn the_home_screen_ticks_only_for_countdowns_and_timeouts() {
            let mut waiting = Waiting::default();
            assert!(!waiting.changes_with_time(), "idle");
            waiting.window = PairingWindow {
                open: true,
                closes_at: None,
            };
            assert!(
                !waiting.changes_with_time(),
                "open until an iPhone connects"
            );
            waiting.window.closes_at = Some(Instant::now() + Duration::from_secs(180));
            assert!(waiting.changes_with_time(), "pairing countdown");
            waiting.window = PairingWindow::default();
            waiting.code = Some((123_456, Instant::now()));
            assert!(waiting.changes_with_time(), "pairing code");
            waiting.code = None;
            waiting.connecting = Some(Instant::now());
            assert!(waiting.changes_with_time(), "connecting");
        }

        /// "Connecting" follows a pairing in the window, so the home screen shows the pairing
        /// guide's last step.
        #[test]
        fn connecting_is_an_iphone_that_just_paired() {
            let waiting = Waiting {
                connecting: Some(Instant::now()),
                ..Waiting::default()
            };
            assert_eq!(
                waiting.connection(),
                Connection::Connecting {
                    phone: None,
                    just_paired: true
                }
            );
        }
    }
}
