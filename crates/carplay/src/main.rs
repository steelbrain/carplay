//! `carplay`: a wireless CarPlay receiver for Linux.
//!
//! Run it on a machine with a Wi-Fi card that can be an access point and a Bluetooth
//! adapter, as a normal user after `carplay setup` (or as root). The iPhone finds it over
//! Bluetooth, joins its Wi-Fi network, and shows CarPlay in a window (or fullscreen on a
//! bare console).

mod app;
mod check;
// Parts of these are only used by the Linux runtime.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod config;
#[cfg(target_os = "linux")]
mod iap2;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod media;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod network;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod pidfile;
#[cfg(target_os = "linux")]
mod preview;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod privilege;
#[cfg(all(test, target_os = "linux"))]
mod screen_bench;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod settings;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod setup;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod shared;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod state;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod system;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod video_dump;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use tokio::sync::watch;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::Config;

#[derive(Debug, Parser)]
#[command(version, about = "Wireless CarPlay receiver for Linux")]
struct Cli {
    /// Configuration file (default: ./carplay.toml, then /etc/carplay/carplay.toml).
    #[arg(short, long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// More logging (-v debug, -vv trace). `RUST_LOG` overrides this.
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the receiver (the default).
    Run {
        /// No window: video is dropped, audio still plays.
        #[arg(long)]
        headless: bool,
        /// Serve a live view of the screen to a web browser at this address, e.g.
        /// 127.0.0.1:8090 (no authentication; reach it through an SSH tunnel).
        #[arg(long, value_name = "ADDR")]
        preview: Option<std::net::SocketAddr>,
        /// Open the window without a frame (no title bar or borders). Move it with the
        /// desktop's own shortcut, such as Alt+drag or Meta+drag.
        #[arg(long)]
        borderless: bool,
        /// Open the window fullscreen on its screen. With --borderless too, the window
        /// also stays without a frame if the desktop takes it out of fullscreen.
        #[arg(long)]
        fullscreen: bool,
    },
    /// Check the identity, hardware and permissions without changing anything.
    Check,
    /// Print an example configuration file with every setting.
    Config,
    /// Forget every paired iPhone (they will pair again on next connection). Refused while
    /// the receiver runs: use Forget on its screen.
    Forget,
    /// Let a new iPhone pair: the running receiver shows up under its name over Bluetooth
    /// for three minutes.
    Pair,
    /// Set this machine up so a normal user can run the receiver (run once, as root, e.g.
    /// with sudo): gives this program file the network capabilities (in place; a new build
    /// needs setup again), adds the user to the `carplay` group, unblocks Wi-Fi and
    /// Bluetooth, and installs the udev, polkit and tmpfiles rules this machine needs.
    Setup {
        /// The user who will run the receiver (default: the one who ran sudo or pkexec).
        #[arg(long, value_name = "NAME")]
        user: Option<String>,
        /// Also allow drawing on a console without a desktop session (adds the user to the
        /// video, render and input groups).
        #[arg(long)]
        console: bool,
    },
}

/// The exit status of `carplay run` when another receiver runs with its state directory
/// ([`pidfile::AlreadyRunning`]). `packaging/carplay.service` does not restart on it
/// (`RestartPreventExitStatus=`): systemd starts the unit again only once its own process
/// has ended, so the lock is another receiver's, and starting again does not end that one.
const ALREADY_RUNNING_STATUS: u8 = 3;

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.verbose);
    // First, while this is the only thread: capabilities are per thread.
    privilege::init();
    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            error!("{err:#}");
            report_error(&mut std::io::stderr(), &err);
            exit_status(&err)
        }
    }
}

/// Prints the error that ended the program. A write that fails is ignored: the terminal
/// the receiver was started from may be closed by now (writes then fail with EIO), and
/// `eprintln!` would panic there.
fn report_error(out: &mut impl std::io::Write, err: &anyhow::Error) {
    let _ = writeln!(out, "error: {err:#}");
}

/// The exit status for the error that ended the program: [`ALREADY_RUNNING_STATUS`] when
/// another receiver holds the state, else 1.
fn exit_status(err: &anyhow::Error) -> ExitCode {
    if err.is::<pidfile::AlreadyRunning>() {
        ExitCode::from(ALREADY_RUNNING_STATUS)
    } else {
        ExitCode::FAILURE
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    match cli.command.unwrap_or(Command::Run {
        headless: false,
        preview: None,
        borderless: false,
        fullscreen: false,
    }) {
        Command::Config => {
            print!("{}", config::EXAMPLE);
            Ok(ExitCode::SUCCESS)
        }
        Command::Check => {
            let (config, path) = Config::discover(cli.config.as_deref())?;
            Ok(if check::run(&config, path.as_deref()) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Forget => {
            let (config, _) = Config::discover(cli.config.as_deref())?;
            pidfile::ensure_not_running(
                &config.state_dir(),
                "forget an iPhone with Forget on the receiver's screen",
            )?;
            let state = state::State::open(&config.state_dir())?;
            let count = state.paired_count();
            state.forget_phones()?;
            println!(
                "Forgot {count} paired iPhone(s). On the iPhone, also remove this car under \
                 Settings > General > CarPlay."
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Pair => {
            let (config, _) = Config::discover(cli.config.as_deref())?;
            let pid = pidfile::request_pairing(&config.state_dir())?;
            println!(
                "Asked the receiver (process {pid}) to open Bluetooth pairing for 3 minutes; \
                 its screen and log say when it is open. On the iPhone, open Settings > \
                 General > CarPlay and choose {}.",
                config.name()
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Setup { user, console } => {
            let ok = setup::run(&setup::Options { user, console })?;
            Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Run {
            headless,
            preview,
            borderless,
            fullscreen,
        } => {
            // A settings file that cannot be read is shown in the window (with the
            // defaults, which start nothing); without one, it ends the run here.
            let (config, unreadable) = match Config::discover(cli.config.as_deref()) {
                Ok((mut config, path)) => {
                    if let Some(path) = &path {
                        info!(config = %path.display(), "loaded configuration");
                    }
                    // A receiver running with this state keeps it in memory: this one leaves
                    // it alone and stops at the lock, saying so (`PidFile` in `app.rs`).
                    if !pidfile::is_running(&config.state_dir()) {
                        config = carry_over_root_pairings(config, cli.config.as_deref());
                        config = with_name_code(config);
                        report_findings(&config, headless || !config.display.enabled)?;
                    }
                    (config, None)
                }
                Err(err) if !headless => (Config::default(), Some(err)),
                Err(err) => return Err(err),
            };
            let window = Window {
                borderless,
                fullscreen,
            };
            let result = run(config, headless, preview, window, unreadable);
            // The Fix button may have asked to start this program's file again, now that it
            // has the capabilities, or Restart on the home screen. The receiver has stopped:
            // its window is closed and the state's lock released, so the new process starts
            // as this one did and opens its own window.
            if let Some(err) = privilege::restart_if_requested() {
                return Err(err).context("restarting the receiver");
            }
            result?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The configuration with this install's name code, made now on the first start (the
/// state is created early for it), so the first start already uses `CarPlay-XXXXX`. If the
/// state cannot be opened, the run reports that itself.
fn with_name_code(mut config: Config) -> Config {
    if config.has_name_code() {
        return config;
    }
    match state::State::open(&config.state_dir()) {
        Ok(state) => config.set_name_code(&state.name_code()),
        Err(err) => warn!("{err:#}"),
    }
    config
}

/// As a normal user with nothing paired yet, takes over the iPhones paired while the
/// receiver ran as root (`state::carry_over`; `carplay setup` makes them readable), with
/// the settings saved on the screen then, which the returned configuration includes.
fn carry_over_root_pairings(config: Config, explicit: Option<&std::path::Path>) -> Config {
    if config::is_root() {
        return config;
    }
    let from = std::path::Path::new(state::ROOT_STATE_DIR);
    match state::carry_over(from, &config.state_dir()) {
        Ok(0) => config,
        Ok(count) => {
            info!(
                count,
                from = %from.display(),
                "took over the iPhones paired while CarPlay ran as root"
            );
            Config::discover(explicit).map_or(config, |(config, _)| config)
        }
        Err(err) if is_permission_denied(&err) => {
            let member = privilege::user_name().is_some_and(|user| {
                privilege::group_membership(&user) == privilege::GroupMembership::Member
            });
            warn!(
                "the iPhones paired while CarPlay ran as root cannot carry over ({err:#}); {}",
                root_state_advice(member, privilege::group_in_this_process())
            );
            config
        }
        Err(err) => {
            warn!("could not take over the iPhones paired as root: {err:#}");
            config
        }
    }
}

fn is_permission_denied(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
    })
}

/// What to do when root's state may not be read, for a user who is a `member` of the
/// `carplay` group by the user database, and whose process has that group (`in_process`)
/// or not: the kernel checks the groups a login got when it started.
fn root_state_advice(member: bool, in_process: bool) -> String {
    let setup = privilege::setup_command(false);
    if in_process {
        format!(
            "setup lets the {} group read it, but it is private again (CarPlay ran as root \
             since, or before there was anything to share); run `{setup}` again, then start \
             CarPlay",
            privilege::GROUP
        )
    } else if member {
        format!(
            "log out and back in, then start CarPlay: this login started before setup added \
             you to the {} group, and only a login made since has it",
            privilege::GROUP
        )
    } else {
        format!("run `{setup}`, then log out and back in and start CarPlay")
    }
}

/// As a normal user, logs what `carplay check` would report. Without a window, stops with
/// the setup command if the network permissions are missing: nothing on the network side
/// could start. As root, says nothing, as before.
fn report_findings(config: &Config, headless: bool) -> Result<()> {
    if config::is_root() {
        return Ok(());
    }
    let findings = check::findings(config);
    for finding in &findings {
        let fix = match &finding.fix {
            Some(check::Fix::Setup) => format!(" Fix: {}", check::setup_command(&findings)),
            Some(check::Fix::Command(command)) => format!(" Fix: {command}"),
            None => String::new(),
        };
        match finding.severity {
            check::Severity::Error => error!(id = finding.id, "{finding}{fix}"),
            check::Severity::Warning => warn!(id = finding.id, "{finding}{fix}"),
        }
    }
    if headless
        && let Some(missing) = findings
            .iter()
            .find(|f| check::PRIVILEGE_IDS.contains(&f.id))
    {
        if missing.fix == Some(check::Fix::Setup) {
            anyhow::bail!(
                "the receiver needs network permissions it does not have; run `{}` once, then \
                 start it again",
                check::setup_command(&findings)
            );
        }
        anyhow::bail!("the receiver needs network permissions it does not have: {missing}");
    }
    Ok(())
}

fn init_logging(verbose: u8) {
    let default = match verbose {
        0 => "info",
        1 => {
            "info,carplay=debug,carplay_airplay=debug,carplay_iap2=debug,carplay_net=debug,carplay_bluetooth=debug,carplay_media=debug,carplay_hap=debug"
        }
        _ => "debug,carplay=trace,carplay_airplay=trace,carplay_iap2=trace",
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(verbose > 0)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        // A line that cannot be written is dropped. Otherwise tracing-subscriber reports
        // the failure with `eprintln!`, which panics when stderr fails as well: once the
        // terminal the receiver was started from is closed, every line would panic the
        // thread logging it, in the middle of the receiver's shutdown.
        .log_internal_errors(false)
        .try_init();
}

/// How `carplay run` opens its window (flags only, no settings).
#[derive(Debug, Clone, Copy)]
struct Window {
    /// `--borderless`: no frame.
    borderless: bool,
    /// `--fullscreen`: fullscreen on its screen.
    fullscreen: bool,
}

/// How long the receiver may take to stop once asked. Cut short, it leaves the system as
/// it was then (the interface handed over, the firewall open). `Services::stop` in
/// `app.rs` takes the services down one after another, each within its own bound: CarPlay
/// connections 2 s, mDNS goodbye and shutdown 5 s each, Bluetooth 15 s, DHCP 5 s, firewall
/// 5 s, access point 10 s, 47 s at worst. `packaging/carplay.service` waits longer still (`TimeoutStopSec`).
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(50);

/// Runs the receiver. The window (if any) needs the main thread, so the async runtime runs
/// on worker threads and the two talk through channels.
fn run(
    config: Config,
    headless: bool,
    preview: Option<std::net::SocketAddr>,
    window: Window,
    unreadable: Option<anyhow::Error>,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("carplay")
        .build()
        .context("starting the async runtime")?;

    let show_ui = config.display.enabled && !headless;
    let (ui_tx, ui_rx) = std::sync::mpsc::channel();
    let (ui_events_tx, ui_events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let ui_config = carplay_media::UiConfig {
        width: u32::from(config.display.width),
        height: u32::from(config.display.height),
        fullscreen: config.display.fullscreen || window.fullscreen,
        borderless: window.borderless,
        title: config.name().to_owned(),
    };

    let app = runtime.spawn(app::run(
        config,
        show_ui.then(|| ui_tx.clone()),
        ui_events_rx,
        shutdown_rx,
        preview.map(|addr| app::PreviewOptions {
            addr,
            input: ui_events_tx.clone(),
        }),
        unreadable,
    ));
    drop(ui_tx);

    if show_ui {
        // Blocks until the window closes or the app sends Quit (it does on every exit).
        if let Err(err) = carplay_media::run_ui(ui_config, ui_rx, ui_events_tx) {
            warn!("no window ({err}); running headless");
            runtime.block_on(shutdown_tx.closed());
        }
        // The user closed the window, or the app is stopping: either way, stop.
        let _ = shutdown_tx.send(true);
    } else {
        drop(ui_rx);
        drop(ui_events_tx);
        // The app handles SIGINT, SIGTERM and SIGHUP itself; it drops its receiver when it
        // returns.
        runtime.block_on(shutdown_tx.closed());
    }

    let result = runtime.block_on(async {
        match tokio::time::timeout(SHUTDOWN_LIMIT, app).await {
            Ok(Ok(result)) => result,
            Ok(Err(join)) => Err(anyhow::anyhow!("receiver task failed: {join}")),
            Err(_) => Err(anyhow::anyhow!(
                "shutdown took longer than {} s",
                SHUTDOWN_LIMIT.as_secs()
            )),
        }
    });
    runtime.shutdown_timeout(Duration::from_secs(2));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_reported_also_when_nobody_reads_it_any_more() {
        let err = anyhow::anyhow!("no Wi-Fi adapter").context("starting the receiver");
        let mut out = Vec::new();
        report_error(&mut out, &err);
        assert_eq!(out, b"error: starting the receiver: no Wi-Fi adapter\n");
        // As a closed terminal's or pipe's: the write fails, and nothing panics.
        let (reader, mut writer) = std::io::pipe().unwrap();
        drop(reader);
        report_error(&mut writer, &err);
    }

    #[test]
    fn another_receiver_running_has_an_exit_status_of_its_own() {
        let running = anyhow::Error::new(pidfile::AlreadyRunning {
            pid: Some(4242),
            path: "/var/lib/carplay/carplay.pid".into(),
        });
        assert_eq!(
            exit_status(&running),
            ExitCode::from(ALREADY_RUNNING_STATUS)
        );
        assert_eq!(
            exit_status(&running.context("starting the receiver")),
            ExitCode::from(ALREADY_RUNNING_STATUS)
        );
        assert_eq!(
            exit_status(&anyhow::anyhow!("no Wi-Fi adapter")),
            ExitCode::FAILURE
        );
        // The unit's RestartPreventExitStatus= names it.
        let unit = include_str!("../../../packaging/carplay.service");
        assert!(
            unit.lines()
                .any(|line| line == format!("RestartPreventExitStatus={ALREADY_RUNNING_STATUS}")),
            "{unit}"
        );
    }

    #[test]
    fn unreadable_root_pairings_say_what_to_do() {
        let denied =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .context("reading /var/lib/carplay/state.toml");
        assert!(is_permission_denied(&denied));
        let missing = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(!is_permission_denied(&missing));
        assert!(!is_permission_denied(&anyhow::anyhow!("no file")));
        // Added by setup, from a login made before.
        let relogin = root_state_advice(true, false);
        assert!(relogin.starts_with("log out and back in"), "{relogin}");
        // Not in the group yet: setup, then a new login.
        let setup = root_state_advice(false, false);
        assert!(
            setup.starts_with("run `sudo ") && setup.contains(" setup`, then log out and back in"),
            "{setup}"
        );
        // The login has the group: only setup shares it again.
        let again = root_state_advice(true, true);
        assert!(
            again.contains("setup` again") && !again.contains("log out"),
            "{again}"
        );
    }
}
