//! `carplay setup`: the one-time system changes that let a normal user run the receiver.
//!
//! Runs as root (sudo, or pkexec from the Fix button). Every step looks first and changes
//! only what is missing, so running it again is harmless, and says what it did:
//!
//! 1. gives the program file it was started from (`/proc/self/exe`, never a path from an
//!    argument or the environment) the network capabilities as file capabilities, in
//!    place: its owner and mode stay as they are. It refuses a file that belongs to
//!    someone other than root or the user, one others may write to, and a file system
//!    that would not keep or apply them (mounted `nosuid`, no extended attributes);
//! 2. removes the copy earlier versions of setup installed as `/usr/local/bin/carplay`
//!    (root-owned, mode 755: every account could read the MFi key built into it), when it
//!    is clearly that copy;
//! 3. creates the `carplay` group and adds the user (the program keeps its capabilities
//!    only for members; polkit grants them the NetworkManager and firewalld actions);
//! 4. with `--console`, adds the user to `video`, `render` and `input` (drawing on a
//!    console without a desktop session);
//! 5. unblocks Wi-Fi and Bluetooth that are blocked in software (rfkill);
//! 6. starts and enables bluetoothd if it is installed but not running;
//! 7. with NetworkManager, installs the udev rule that keeps it off `carplay*` interfaces;
//! 8. with NetworkManager or firewalld, installs the polkit rule for the `carplay` group;
//! 9. with legacy iptables, makes its lock file readable (now and at every boot);
//! 10. if iPhones paired while the receiver ran as root, lets the `carplay` group read its
//!     state directory, so the user's receiver takes over those iPhones at its first
//!     start (`state::carry_over`) instead of pairing them again; from a login made after
//!     step 3 added the user, since a process reads by the groups its login has.
//!
//! Missing packages are not installed: it prints the command for this distribution.
//! `docs/linux.md` lists what it changes.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Options of `carplay setup`.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The user who will run the receiver; default: the one who ran sudo or pkexec.
    pub user: Option<String>,
    /// Also give access to the display and input devices for drawing on a console.
    pub console: bool,
}

/// Groups that give a console session the GPU and input devices.
pub const CONSOLE_GROUPS: [&str; 3] = ["video", "render", "input"];

/// Runs every step and prints a report. Returns `false` if a step failed.
#[cfg(target_os = "linux")]
pub fn run(options: &Options) -> Result<bool> {
    linux::run(options)
}

#[cfg(not(target_os = "linux"))]
pub fn run(_options: &Options) -> Result<bool> {
    anyhow::bail!("`carplay setup` is for Linux; the receiver runs on Linux only")
}

/// Prints a line of setup's report. A write that fails is ignored: when the receiver that
/// runs setup through pkexec (the Fix button) quits meanwhile, the pipe it read from is
/// closed, and `println!` would panic there and end setup between two steps.
fn say(line: std::fmt::Arguments<'_>) {
    say_to(&mut std::io::stdout().lock(), line);
}

fn say_to(out: &mut impl std::io::Write, line: std::fmt::Arguments<'_>) {
    let _ = writeln!(out, "{line}");
}

/// Where earlier versions of setup installed a copy of the program (step 2).
const OLD_COPY_DIR: &str = "/usr/local/bin";
const OLD_COPY_NAME: &str = "carplay";
/// Where the README had the boot unit (`packaging/carplay.service`) installed, when that
/// unit started the program as `/usr/local/bin/carplay`.
const UNIT_PATH: &str = "/etc/systemd/system/carplay.service";

/// The path of the program setup runs from, from the `/proc/self/exe` link `link`, if
/// that path still names the file the process runs (`names_it`). Otherwise the file was
/// moved, replaced or deleted after setup started, and the capabilities would go on a
/// file nobody starts.
fn program_path(link: PathBuf, names_it: bool) -> Result<PathBuf, String> {
    if names_it {
        return Ok(link);
    }
    let text = link.to_string_lossy();
    Err(match text.strip_suffix(" (deleted)") {
        Some(path) => format!(
            "{path} was replaced or deleted after setup started; run setup again from the \
             file that is there now"
        ),
        None => format!(
            "{text} is no longer the file setup was started from (it was moved or replaced); \
             run setup again"
        ),
    })
}

/// What setup found at `/usr/local/bin/carplay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Independent facts, each checked on its own.
struct OldCopy {
    /// Only root can change the entries of its directory, so what was looked at stays
    /// what is removed.
    dir_root_only: bool,
    kind: FileKind,
    root_owned: bool,
    /// It is the file setup runs from.
    this_program: bool,
    /// It has exactly the file capabilities setup gives.
    our_capabilities: bool,
    /// It holds the same bytes as the program setup runs from (how the receiver used to
    /// tell its installed copy was the same build).
    same_build: bool,
    /// The boot unit at [`UNIT_PATH`] starts it.
    in_unit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Regular,
    Symlink,
    Other,
}

/// What to do with what is at `/usr/local/bin/carplay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Setup runs from it: an administrator put this program there.
    ThisProgram,
    /// The copy an earlier setup installed, with how it was recognized.
    Remove(&'static str),
    /// Anything else, with why it stays.
    Keep(&'static str),
}

/// Only a regular, root-owned file that has setup's capabilities or is this same build is
/// the copy an earlier setup left; anything else there is someone's own and stays.
fn verdict(old: OldCopy) -> Verdict {
    if old.this_program {
        return Verdict::ThisProgram;
    }
    if !old.dir_root_only {
        return Verdict::Keep("users other than root can change /usr/local/bin");
    }
    match old.kind {
        FileKind::Regular => {}
        FileKind::Symlink => return Verdict::Keep("it is a symbolic link, not a copy setup made"),
        FileKind::Other => return Verdict::Keep("it is not a regular file"),
    }
    if !old.root_owned {
        return Verdict::Keep("it is not owned by root, so setup did not install it");
    }
    let how = if old.our_capabilities {
        "it has the network capabilities setup gave it"
    } else if old.same_build {
        "it is this same build"
    } else {
        return Verdict::Keep(
            "it has no network capabilities and is another build or program; remove it \
             yourself if it is an old copy of CarPlay",
        );
    };
    if old.in_unit {
        return Verdict::Keep(
            "/etc/systemd/system/carplay.service starts it; point the unit's ExecStart at the \
             program's new place first",
        );
    }
    Verdict::Remove(how)
}

/// Whether the unit file `unit` starts `program` (its `ExecStart=`, after systemd's
/// prefixes such as `-`).
fn unit_starts(unit: &str, program: &Path) -> bool {
    let Some(program) = program.to_str() else {
        return false;
    };
    unit.lines().any(|line| {
        line.trim_start()
            .strip_prefix("ExecStart")
            .and_then(|rest| rest.trim_start().strip_prefix('='))
            .is_some_and(|command| {
                command
                    .trim_start()
                    .trim_start_matches(['@', '-', ':', '+', '!'])
                    .split_whitespace()
                    .next()
                    == Some(program)
            })
    })
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::{self, File};
    use std::os::unix::fs::{
        FileExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
    };
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use anyhow::{Context as _, Result, bail};
    use nix::unistd::{Group, Uid, User};
    use rustix::fs::{AtFlags, Mode, OFlags, StatVfsMountFlags};
    use rustix::io::Errno;

    use super::{
        CONSOLE_GROUPS, FileKind, OLD_COPY_DIR, OLD_COPY_NAME, OldCopy, Options, UNIT_PATH, Verdict,
    };
    use crate::privilege::{
        self, FileCaps, GROUP, GroupMembership, fd_file_caps, set_fd_file_caps, shell_word,
    };
    use crate::system::{self, Package};

    /// A change made.
    fn done(what: &str, detail: impl AsRef<str>) {
        super::say(format_args!("done  {what:<12} {}", detail.as_ref()));
    }

    /// Nothing to change.
    fn ok(what: &str, detail: impl AsRef<str>) {
        super::say(format_args!("ok    {what:<12} {}", detail.as_ref()));
    }

    /// Left for the user.
    fn todo(what: &str, detail: impl AsRef<str>) {
        super::say(format_args!("todo  {what:<12} {}", detail.as_ref()));
    }

    /// Whether any step failed.
    struct Report {
        failed: bool,
    }

    impl Report {
        fn step(&mut self, what: &str, result: Result<()>) {
            if let Err(err) = result {
                self.failed = true;
                super::say(format_args!("FAIL  {what:<12} {err:#}"));
            }
        }
    }

    pub(super) fn run(options: &Options) -> Result<bool> {
        if !nix::unistd::geteuid().is_root() {
            bail!(
                "`carplay setup` changes system files and must run as root: {}",
                privilege::setup_command(options.console)
            );
        }
        let user = target_user(options)?;
        let program = this_program();
        let shown = program
            .as_ref()
            .map_or_else(|_| privilege::current_exe(), |p| p.path.clone());
        super::say(format_args!(
            "Setting up {} for {}:",
            shown.display(),
            user.name
        ));
        let mut report = Report { failed: false };
        match &program {
            Ok(program) => {
                let result = bounding_set_allows(program)
                    .and_then(|()| set_capabilities(program, (user.uid.as_raw(), &user.name)));
                report.step("program", result);
                let result = remove_old_copy(program);
                report.step("old copy", result);
            }
            Err(err) => report.step("program", Err(anyhow::anyhow!("{err:#}"))),
        }
        let result = add_to_group(&user);
        let added = matches!(result, Ok(true));
        report.step("group", result.map(drop));
        let result = share_root_pairings();
        // The kernel checks the groups a process has, which a login gets when it starts, so
        // the user's receiver reads root's state only from a login made after this.
        let relogin_for_pairings = added && matches!(result, Ok(true));
        report.step("pairings", result.map(drop));
        if options.console {
            let result = add_console_groups(&user);
            report.step("console", result);
        }
        let result = unblock_radios();
        report.step("rfkill", result);
        let result = start_bluetooth();
        report.step("bluetooth", result);
        let networkmanager = system::networkmanager_installed();
        if networkmanager {
            let result = install_udev_rule();
            report.step("udev rule", result);
        }
        if networkmanager || system::firewalld_installed() {
            let result = install_polkit_rule();
            report.step("polkit rule", result);
        }
        if system::iptables_legacy() == Some(true) {
            let result = open_xtables_lock();
            report.step("iptables", result);
        }
        let missing = system::missing_packages();
        if missing.is_empty() {
            ok("packages", "everything the receiver runs is installed");
        } else {
            let names: Vec<&str> = missing.iter().map(|p| package_label(*p)).collect();
            todo(
                "packages",
                format!(
                    "missing {}; install with: {}",
                    names.join(", "),
                    system::install_command(system::distro(), &missing)
                ),
            );
        }
        super::say(format_args!(""));
        if report.failed {
            super::say(format_args!("Some steps failed; see above."));
        } else {
            let relogin: Vec<&str> = [
                (options.console, "for the console groups"),
                (
                    relogin_for_pairings,
                    "for the iPhones paired as root to carry over",
                ),
            ]
            .into_iter()
            .filter_map(|(needed, why)| needed.then_some(why))
            .collect();
            super::say(format_args!(
                "Done. Start the receiver as {}: {}{}",
                user.name,
                shell_word(&shown),
                if relogin.is_empty() {
                    String::new()
                } else {
                    format!(" (log out and back in first, {})", relogin.join(" and "))
                }
            ));
        }
        Ok(!report.failed)
    }

    fn package_label(package: Package) -> &'static str {
        match package {
            Package::WpaSupplicant => "wpa_supplicant (or hostapd)",
            Package::Bluez => "bluetoothd",
            Package::Btmgmt => "btmgmt",
            Package::Iw => "iw",
        }
    }

    /// `--user`, else whoever ran pkexec or sudo.
    fn target_user(options: &Options) -> Result<User> {
        let user = if let Some(name) = &options.user {
            User::from_name(name)?.with_context(|| format!("no user named {name}"))?
        } else if let Some(uid) = env_uid("PKEXEC_UID").or_else(|| env_uid("SUDO_UID")) {
            User::from_uid(Uid::from_raw(uid))?.with_context(|| format!("no user with ID {uid}"))?
        } else {
            bail!(
                "could not tell which user will run the receiver; run this with sudo from \
                 that user's account, or pass --user NAME"
            );
        };
        if user.uid.is_root() {
            bail!(
                "the receiver already runs as root without setup; to run it as a normal user, \
                 run this with sudo from that user's account, or pass --user NAME"
            );
        }
        Ok(user)
    }

    fn env_uid(name: &str) -> Option<u32> {
        std::env::var(name).ok()?.trim().parse().ok()
    }

    /// The program file this process was started from, open, so that every check and
    /// change below is made on that file and no path is looked up again in between; and
    /// the path that names it, for messages.
    pub(super) struct Program {
        pub(super) file: File,
        pub(super) path: PathBuf,
        pub(super) meta: fs::Metadata,
    }

    /// Opens `/proc/self/exe`: the file the kernel started this process from. Setup runs
    /// as root, so the file that gets capabilities is never one an argument or the
    /// environment names.
    pub(super) fn this_program() -> Result<Program> {
        const EXE: &str = "/proc/self/exe";
        let file = File::open(EXE).context("opening this program's file, /proc/self/exe")?;
        let meta = file.metadata().context("reading this program's file")?;
        let link = fs::read_link(EXE).context("reading the path of this program")?;
        let names_it = fs::metadata(&link).is_ok_and(|named| same_file(&named, &meta));
        let path = super::program_path(link, names_it).map_err(anyhow::Error::msg)?;
        Ok(Program { file, path, meta })
    }

    fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
        (a.dev(), a.ino()) == (b.dev(), b.ino())
    }

    /// The kernel refuses to start a program whose file capabilities (with the effective
    /// bit, as setup writes them) it cannot all grant, which is the case where the
    /// capability bounding set lacks one (a container, a service setting). Setup's own set
    /// stands for that of the session the receiver runs in.
    pub(super) fn bounding_set_allows(program: &Program) -> Result<()> {
        let missing = privilege::not_in_bounding_set();
        if missing.is_empty() {
            return Ok(());
        }
        let names: Vec<&str> = missing.iter().map(|cap| cap.name()).collect();
        bail!(
            "{} is not in this system's capability bounding set (a container or a service \
             setting), and the kernel refuses to start a program whose file capabilities it \
             cannot all grant: {} would not start at all. Run setup in a normal login session \
             of the computer the receiver runs on",
            names.join(", "),
            program.path.display()
        )
    }

    /// Step 1: the network capabilities on the program file itself, for `user` (name and
    /// ID) to run. Its owner and mode stay as they are. The kernel clears them on a
    /// `write`, a truncation or a change of owner, but not on a write through a shared
    /// memory mapping: whoever may write to the file can change the program and keep them,
    /// past the group check the program makes itself. So the file must belong to root or
    /// to `user`, and nobody else may write to it.
    pub(super) fn set_capabilities(program: &Program, user: (u32, &str)) -> Result<()> {
        let shown = program.path.display();
        let (uid, name) = user;
        let owner = program.meta.uid();
        if owner != 0 && owner != uid {
            let owner_name = User::from_uid(Uid::from_raw(owner))
                .ok()
                .flatten()
                .map_or_else(|| owner.to_string(), |u| u.name);
            bail!(
                "{shown} belongs to {owner_name}, who could change the program and keep its \
                 capabilities; it must belong to {name}, who runs it, or to root. Copy it as \
                 {name} and run setup from the copy, or run `sudo chown {name} {}`, then setup \
                 again",
                shell_word(&program.path)
            );
        }
        let mode = program.meta.mode() & 0o7777;
        if mode & 0o022 != 0 {
            bail!(
                "{shown} can be written by users other than its owner (mode {mode:o}), which a \
                 program with capabilities must not be; run `chmod go-w {}`, then setup again",
                shell_word(&program.path)
            );
        }
        let vfs = rustix::fs::fstatvfs(&program.file)
            .with_context(|| format!("reading the file system of {shown}"))?;
        if vfs.f_flag.contains(StatVfsMountFlags::NOSUID) {
            bail!(
                "{shown} is on a file system mounted nosuid, where the kernel ignores file \
                 capabilities. {}",
                privilege::MOVE_HINT
            );
        }
        let caps = FileCaps::needed();
        if fd_file_caps(&program.file) == Some(caps) {
            ok(
                "program",
                format!("{shown} has {}", privilege::needed_text()),
            );
            return Ok(());
        }
        match set_fd_file_caps(&program.file, caps) {
            Ok(()) => {}
            Err(Errno::OPNOTSUPP) => bail!(
                "the file system of {shown} has no extended attributes, so it cannot keep file \
                 capabilities. {}",
                privilege::MOVE_HINT
            ),
            Err(err) => {
                return Err(err).with_context(|| format!("setting file capabilities on {shown}"));
            }
        }
        if fd_file_caps(&program.file) != Some(caps) {
            bail!(
                "{shown} does not keep file capabilities (its file system drops them). {}",
                privilege::MOVE_HINT
            );
        }
        done(
            "program",
            format!(
                "{shown}: {} (owner and mode unchanged)",
                privilege::needed_text()
            ),
        );
        Ok(())
    }

    /// Step 2: earlier versions of setup copied the program to `/usr/local/bin/carplay`,
    /// root-owned and mode 755, so every account could read the MFi key built into it.
    /// That copy is removed; anything else there stays, and setup says why.
    fn remove_old_copy(program: &Program) -> Result<()> {
        remove_old_copy_in(Path::new(OLD_COPY_DIR), program)
    }

    /// [`remove_old_copy`] for the directory `dir_path`.
    pub(super) fn remove_old_copy_in(dir_path: &Path, program: &Program) -> Result<()> {
        let path = dir_path.join(OLD_COPY_NAME);
        let shown = path.display();
        let dir = match rustix::fs::open(
            dir_path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(dir) => File::from(dir),
            Err(Errno::NOENT) => return Ok(()),
            Err(err) => {
                return Err(err).with_context(|| format!("opening {}", dir_path.display()));
            }
        };
        // The entry itself: a symbolic link is looked at, not followed.
        let entry = match rustix::fs::openat(
            &dir,
            OLD_COPY_NAME,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(entry) => File::from(entry),
            Err(Errno::NOENT) => return Ok(()),
            Err(err) => return Err(err).with_context(|| format!("looking at {shown}")),
        };
        let in_unit =
            fs::read_to_string(UNIT_PATH).is_ok_and(|unit| super::unit_starts(&unit, &path));
        let old = inspect(&dir, &entry, program, in_unit)
            .with_context(|| format!("looking at {shown}"))?;
        match super::verdict(old) {
            Verdict::ThisProgram => ok("old copy", format!("this program is {shown} itself")),
            Verdict::Keep(why) => todo("old copy", format!("left {shown} in place: {why}")),
            Verdict::Remove(how) => {
                rustix::fs::unlinkat(&dir, OLD_COPY_NAME, AtFlags::empty())
                    .with_context(|| format!("removing {shown}"))?;
                done(
                    "old copy",
                    format!(
                        "removed {shown}, the copy an earlier setup installed ({how}); the \
                         program keeps the capabilities itself now"
                    ),
                );
            }
        }
        Ok(())
    }

    /// What `entry` (opened `O_PATH` in `dir`) is.
    fn inspect(dir: &File, entry: &File, program: &Program, in_unit: bool) -> Result<OldCopy> {
        let dir_meta = dir.metadata()?;
        let meta = entry.metadata()?;
        let file_type = meta.file_type();
        let kind = if file_type.is_file() {
            FileKind::Regular
        } else if file_type.is_symlink() {
            FileKind::Symlink
        } else {
            FileKind::Other
        };
        let mut old = OldCopy {
            dir_root_only: dir_meta.uid() == 0 && dir_meta.mode() & 0o022 == 0,
            kind,
            root_owned: meta.uid() == 0,
            this_program: same_file(&meta, &program.meta),
            our_capabilities: false,
            same_build: false,
            in_unit,
        };
        // Read only where nobody but root can have put it, and only a regular file (no
        // device or FIFO is opened as root).
        if old.dir_root_only && kind == FileKind::Regular && old.root_owned && !old.this_program {
            let file = File::from(rustix::fs::openat(
                dir,
                OLD_COPY_NAME,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )?);
            if !same_file(&file.metadata()?, &meta) {
                bail!("it changed while setup looked at it");
            }
            old.our_capabilities = fd_file_caps(&file) == Some(FileCaps::needed());
            old.same_build = !old.our_capabilities && same_contents(&file, &program.file)?;
        }
        Ok(old)
    }

    /// Whether two files hold the same bytes.
    fn same_contents(a: &File, b: &File) -> std::io::Result<bool> {
        if a.metadata()?.len() != b.metadata()?.len() {
            return Ok(false);
        }
        let (mut buf_a, mut buf_b) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
        let mut offset = 0u64;
        loop {
            let n = read_full_at(a, &mut buf_a, offset)?;
            let m = read_full_at(b, &mut buf_b, offset)?;
            if n != m || buf_a.get(..n) != buf_b.get(..m) {
                return Ok(false);
            }
            if n == 0 {
                return Ok(true);
            }
            offset = offset.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        }
    }

    /// Reads from `offset` until `buf` is full or the file ends.
    fn read_full_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let mut filled = 0;
        while let Some(rest) = buf.get_mut(filled..).filter(|rest| !rest.is_empty()) {
            let at = offset.saturating_add(u64::try_from(filled).unwrap_or(u64::MAX));
            match file.read_at(rest, at)? {
                0 => break,
                n => filled += n,
            }
        }
        Ok(filled)
    }

    /// Returns whether it added the user now.
    fn add_to_group(user: &User) -> Result<bool> {
        match privilege::group_membership(&user.name) {
            GroupMembership::Member => {
                ok("group", format!("{} is in {GROUP}", user.name));
                return Ok(false);
            }
            GroupMembership::NoGroup => {
                run_tool("groupadd", &["--system", GROUP])?;
                done("group", format!("created the {GROUP} group"));
            }
            GroupMembership::NotMember => {}
        }
        run_tool("usermod", &["-a", "-G", GROUP, &user.name])?;
        done("group", format!("added {} to {GROUP}", user.name));
        Ok(true)
    }

    fn add_console_groups(user: &User) -> Result<()> {
        let mut added = Vec::new();
        let mut present = Vec::new();
        for name in CONSOLE_GROUPS {
            let Ok(Some(group)) = Group::from_name(name) else {
                continue;
            };
            if in_group(user, &group) {
                present.push(name);
            } else {
                added.push(name);
            }
        }
        if added.is_empty() {
            if present.is_empty() {
                todo(
                    "console",
                    format!(
                        "this system has none of the groups {}",
                        CONSOLE_GROUPS.join(", ")
                    ),
                );
            } else {
                ok(
                    "console",
                    format!("{} is in {}", user.name, present.join(", ")),
                );
            }
            return Ok(());
        }
        run_tool("usermod", &["-a", "-G", &added.join(","), &user.name])?;
        done(
            "console",
            format!(
                "added {} to {} (takes effect at the next login)",
                user.name,
                added.join(", ")
            ),
        );
        Ok(())
    }

    fn in_group(user: &User, group: &Group) -> bool {
        let Ok(name) = std::ffi::CString::new(user.name.as_str()) else {
            return false;
        };
        user.gid == group.gid
            || nix::unistd::getgrouplist(&name, user.gid).is_ok_and(|g| g.contains(&group.gid))
    }

    fn unblock_radios() -> Result<()> {
        let switches = system::rfkill_switches();
        let mut unblocked = Vec::new();
        for switch in switches.iter().filter(|s| s.soft) {
            let soft = switch.path.join("soft");
            fs::write(&soft, "0").with_context(|| format!("writing {}", soft.display()))?;
            unblocked.push(format!("{} ({})", switch.name, switch.kind));
        }
        let hard: Vec<String> = switches
            .iter()
            .filter(|s| s.hard)
            .map(|s| format!("{} ({})", s.name, s.kind))
            .collect();
        if !unblocked.is_empty() {
            done("rfkill", format!("unblocked {}", unblocked.join(", ")));
        }
        if !hard.is_empty() {
            todo(
                "rfkill",
                format!(
                    "{} switched off in hardware (a switch, key or firmware setting); setup \
                     cannot change that",
                    hard.join(", ")
                ),
            );
        }
        if unblocked.is_empty() && hard.is_empty() {
            ok("rfkill", "Wi-Fi and Bluetooth are not blocked");
        }
        Ok(())
    }

    fn start_bluetooth() -> Result<()> {
        if system::process_running("bluetoothd") {
            ok("bluetooth", "bluetoothd is running");
            return Ok(());
        }
        if !system::bluetoothd_installed() {
            // Reported with the missing packages.
            return Ok(());
        }
        if system::find_program("systemctl").is_none() {
            todo("bluetooth", "start bluetoothd with your init system");
            return Ok(());
        }
        run_tool("systemctl", &["enable", "--now", "bluetooth.service"])?;
        done("bluetooth", "started and enabled bluetooth.service");
        Ok(())
    }

    fn install_udev_rule() -> Result<()> {
        use carplay_net::ap::udev;
        let changed = write_if_different(
            Path::new(udev::PERSISTENT_RULE_PATH),
            &udev::persistent_rule(),
            0o644,
        )?;
        if changed {
            // udev also notices on its own; this makes it immediate.
            let _ = run_tool("udevadm", &["control", "--reload"]);
            done(
                "udev rule",
                format!(
                    "{}: NetworkManager leaves carplay* interfaces alone",
                    udev::PERSISTENT_RULE_PATH
                ),
            );
        } else {
            ok("udev rule", udev::PERSISTENT_RULE_PATH);
        }
        Ok(())
    }

    /// Step 10: the state kept while the receiver ran as root, readable by the `carplay`
    /// group (directory 750, files 640, root-owned), so the user's receiver can copy it.
    /// Only root writes in that directory; anything there that is not a plain file or
    /// directory is left alone. Returns whether there is such a state with an iPhone
    /// paired, which is when the user's receiver takes it over.
    ///
    /// The kernel lets a process read it by the groups that process has, which come from
    /// its login, not by the user database: a user setup has just added to the group reads
    /// it only from a login made since.
    fn share_root_pairings() -> Result<bool> {
        use crate::state::{ROOT_STATE_DIR, STATE_FILE_NAME};

        let dir = Path::new(ROOT_STATE_DIR);
        let state = dir.join(STATE_FILE_NAME);
        // Any start as root writes a state; one with nothing paired has nothing to carry.
        if !fs::symlink_metadata(&state).is_ok_and(|m| m.is_file())
            || crate::state::pairings_to_carry(dir) == 0
        {
            ok("pairings", "none made while CarPlay ran as root");
            return Ok(false);
        }
        let group = Group::from_name(GROUP)?.with_context(|| format!("no group {GROUP}"))?;
        let gid = group.gid.as_raw();
        let settings = dir.join(crate::settings::SETTINGS_FILE_NAME);
        let mut changed = false;
        for (path, mode) in [
            (dir, 0o750),
            (state.as_path(), 0o640),
            (settings.as_path(), 0o640),
        ] {
            let Ok(meta) = fs::symlink_metadata(path) else {
                continue;
            };
            if !(meta.is_file() || meta.is_dir()) {
                continue;
            }
            if meta.uid() == 0 && meta.gid() == gid && meta.mode() & 0o7777 == mode {
                continue;
            }
            std::os::unix::fs::lchown(path, Some(0), Some(gid))
                .with_context(|| format!("changing the group of {}", path.display()))?;
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
                .with_context(|| format!("changing the mode of {}", path.display()))?;
            changed = true;
        }
        let what = format!(
            "{GROUP} can read {}: the iPhones paired while CarPlay ran as root carry over at the \
             receiver's first start as the user from a login that has the {GROUP} group (log \
             out and back in after being added to it)",
            dir.display()
        );
        if changed {
            done("pairings", what);
        } else {
            ok("pairings", what);
        }
        Ok(true)
    }

    fn install_polkit_rule() -> Result<()> {
        let mut written = Vec::new();
        let mut present = Vec::new();
        let rule = Path::new(system::POLKIT_RULE_PATH);
        if write_if_different(rule, &system::polkit_rule(GROUP), 0o644)? {
            written.push(system::POLKIT_RULE_PATH);
        } else {
            present.push(system::POLKIT_RULE_PATH);
        }
        if Path::new(system::POLKIT_LOCALAUTHORITY_DIR).is_dir() {
            let pkla = Path::new(system::POLKIT_PKLA_PATH);
            if write_if_different(pkla, &system::polkit_pkla(GROUP), 0o644)? {
                written.push(system::POLKIT_PKLA_PATH);
            } else {
                present.push(system::POLKIT_PKLA_PATH);
            }
        }
        if written.is_empty() {
            ok("polkit rule", present.join(", "));
        } else {
            done(
                "polkit rule",
                format!(
                    "{}: members of {GROUP} may hand the Wi-Fi interface over from \
                     NetworkManager and open firewalld on it",
                    written.join(", ")
                ),
            );
        }
        Ok(())
    }

    fn open_xtables_lock() -> Result<()> {
        let entry = Path::new(system::TMPFILES_PATH);
        let changed = write_if_different(entry, &system::tmpfiles_entry(), 0o644)?;
        let lock = Path::new(system::XTABLES_LOCK);
        let readable = fs::metadata(lock).is_ok_and(|m| m.permissions().mode() & 0o004 != 0);
        if !readable {
            if lock.exists() {
                fs::set_permissions(lock, fs::Permissions::from_mode(0o644))
                    .with_context(|| format!("changing the mode of {}", lock.display()))?;
            } else {
                fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .mode(0o644)
                    .open(lock)
                    .with_context(|| format!("creating {}", lock.display()))?;
                fs::set_permissions(lock, fs::Permissions::from_mode(0o644))
                    .with_context(|| format!("changing the mode of {}", lock.display()))?;
            }
        }
        if changed || !readable {
            done(
                "iptables",
                format!(
                    "{} readable by everyone (now, and at boot through {})",
                    system::XTABLES_LOCK,
                    system::TMPFILES_PATH
                ),
            );
        } else {
            ok("iptables", format!("{} is readable", system::XTABLES_LOCK));
        }
        Ok(())
    }

    /// Writes `contents` to `path` (creating its directory) unless it already holds
    /// exactly that. Returns whether it wrote.
    fn write_if_different(path: &Path, contents: &str, mode: u32) -> Result<bool> {
        if fs::read_to_string(path).is_ok_and(|current| current == contents) {
            return Ok(false);
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::write(path, contents).with_context(|| format!("writing {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("changing the mode of {}", path.display()))?;
        Ok(true)
    }

    fn run_tool(program: &str, args: &[&str]) -> Result<()> {
        let path = system::find_program(program).with_context(|| format!("{program} not found"))?;
        let output = Command::new(&path)
            .args(args)
            .output()
            .with_context(|| format!("running {program}"))?;
        if output.status.success() {
            Ok(())
        } else {
            bail!(
                "`{program} {}` failed ({}): {}",
                args.join(" "),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use std::fs::{self, File};
        use std::io::Write as _;
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        use std::path::{Path, PathBuf};

        use rustix::fs::StatVfsMountFlags;

        use super::{
            Program, bounding_set_allows, remove_old_copy_in, set_capabilities, this_program,
        };
        use crate::privilege::{FileCaps, fd_file_caps, set_fd_file_caps};
        use crate::state::random_uuid;

        /// The steps that write capabilities need `CAP_SETFCAP` (the container check runs
        /// as root); elsewhere they are skipped.
        fn root() -> bool {
            let root = nix::unistd::geteuid().is_root();
            if !root {
                eprintln!("skipped: needs root");
            }
            root
        }

        fn scratch_dir(name: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("carplay-setup-{name}-{}", random_uuid()));
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            dir
        }

        fn program_at(path: &Path, contents: &[u8], mode: u32) -> Program {
            fs::write(path, contents).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            let file = File::open(path).unwrap();
            let meta = file.metadata().unwrap();
            Program {
                file,
                path: path.to_owned(),
                meta,
            }
        }

        fn give_caps(path: &Path) {
            set_fd_file_caps(File::open(path).unwrap(), FileCaps::needed()).unwrap();
        }

        #[test]
        fn setup_works_on_the_file_this_process_runs() {
            let program = this_program().unwrap();
            assert_eq!(program.path, crate::privilege::current_exe());
            let running = fs::metadata("/proc/self/exe").unwrap();
            assert_eq!(
                (program.meta.dev(), program.meta.ino()),
                (running.dev(), running.ino())
            );
        }

        #[test]
        fn no_capabilities_the_kernel_could_not_all_grant() {
            let program = this_program().unwrap();
            let missing = crate::privilege::not_in_bounding_set();
            match bounding_set_allows(&program) {
                Ok(()) => assert_eq!(missing, []),
                // The test container: its bounding set lacks cap_net_admin.
                Err(err) => {
                    let err = err.to_string();
                    assert!(
                        !missing.is_empty() && err.contains(missing[0].name()),
                        "{err}"
                    );
                    assert!(err.contains("would not start at all"), "{err}");
                }
            }
        }

        #[test]
        fn no_capabilities_where_the_file_system_is_mounted_nosuid() {
            // Containers and most systems mount /dev/shm nosuid.
            let shm = Path::new("/dev/shm");
            if !rustix::fs::statvfs(shm)
                .is_ok_and(|vfs| vfs.f_flag.contains(StatVfsMountFlags::NOSUID))
            {
                eprintln!("skipped: /dev/shm is not mounted nosuid here");
                return;
            }
            let path = shm.join(format!("carplay-setup-{}", random_uuid()));
            let program = program_at(&path, b"program", 0o700);
            let me = nix::unistd::getuid().as_raw();
            let err = set_capabilities(&program, (me, "me"))
                .unwrap_err()
                .to_string();
            fs::remove_file(&path).unwrap();
            assert!(
                err.contains("is on a file system mounted nosuid") && err.contains("~/.local/bin"),
                "{err}"
            );
            assert_eq!(fd_file_caps(&program.file), None);
        }

        #[test]
        fn capabilities_go_on_the_file_in_place_and_a_write_clears_them() {
            if !root() {
                return;
            }
            let dir = scratch_dir("caps");
            let path = dir.join("carplay");
            let program = program_at(&path, b"program", 0o700);
            std::os::unix::fs::chown(&path, Some(1000), Some(1000)).unwrap();
            let program = Program {
                meta: program.file.metadata().unwrap(),
                ..program
            };
            let user = (1000, "me");
            // Someone else's file: its owner could change the program and keep them.
            let err = set_capabilities(&program, (1001, "car"))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("it must belong to car, who runs it, or to root")
                    && err.contains("sudo chown car "),
                "{err}"
            );
            assert_eq!(fd_file_caps(&program.file), None);
            set_capabilities(&program, user).unwrap();
            assert_eq!(fd_file_caps(&program.file), Some(FileCaps::needed()));
            let meta = fs::metadata(&path).unwrap();
            assert_eq!(
                (meta.uid(), meta.gid(), meta.mode() & 0o7777),
                (1000, 1000, 0o700),
                "owner and mode as they were"
            );
            // Again: nothing to change.
            set_capabilities(&program, user).unwrap();
            assert_eq!(fd_file_caps(&program.file), Some(FileCaps::needed()));
            // A change of owner clears them (the kernel).
            std::os::unix::fs::chown(&path, Some(1000), Some(1000)).unwrap();
            assert_eq!(fd_file_caps(&program.file), None);
            set_capabilities(&program, user).unwrap();
            assert_eq!(fd_file_caps(&program.file), Some(FileCaps::needed()));
            // A write clears them (the kernel; a write through a shared mapping does not).
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"!")
                .unwrap();
            assert_eq!(fd_file_caps(&program.file), None);
            // A file others may write to is refused and left as it is.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o770)).unwrap();
            let program = Program {
                meta: program.file.metadata().unwrap(),
                ..program
            };
            let err = set_capabilities(&program, user).unwrap_err().to_string();
            assert!(err.contains("chmod go-w"), "{err}");
            assert_eq!(fd_file_caps(&program.file), None);
            // Root's own file is fine for any user.
            let root_owned = program_at(&dir.join("root-owned"), b"program", 0o755);
            set_capabilities(&root_owned, user).unwrap();
            assert_eq!(fd_file_caps(&root_owned.file), Some(FileCaps::needed()));
            fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn only_the_copy_an_earlier_setup_made_is_removed() {
            if !root() {
                return;
            }
            let dir = scratch_dir("old-copy");
            let program = program_at(&dir.join("program"), b"this build", 0o700);
            let old = dir.join("carplay");
            // Nothing there.
            remove_old_copy_in(&dir, &program).unwrap();
            // As an earlier setup left it: root:root 755, with the capabilities.
            fs::write(&old, b"an older build").unwrap();
            fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
            give_caps(&old);
            remove_old_copy_in(&dir, &program).unwrap();
            assert!(!old.exists(), "removed");
            // This same build, without them.
            fs::write(&old, b"this build").unwrap();
            remove_old_copy_in(&dir, &program).unwrap();
            assert!(!old.exists(), "removed");
            // Another build without them: someone's own.
            fs::write(&old, b"another build").unwrap();
            remove_old_copy_in(&dir, &program).unwrap();
            assert!(old.exists(), "kept");
            // With them, but not root's.
            std::os::unix::fs::chown(&old, Some(1000), Some(1000)).unwrap();
            give_caps(&old);
            remove_old_copy_in(&dir, &program).unwrap();
            assert!(old.exists(), "kept");
            fs::remove_file(&old).unwrap();
            // A symbolic link, even to a copy with the capabilities.
            let target = dir.join("target");
            fs::write(&target, b"an older build").unwrap();
            give_caps(&target);
            std::os::unix::fs::symlink(&target, &old).unwrap();
            remove_old_copy_in(&dir, &program).unwrap();
            assert!(old.symlink_metadata().is_ok(), "kept");
            assert!(target.exists());
            fs::remove_file(&old).unwrap();
            // The file setup itself runs from.
            let program = program_at(&old, b"this build", 0o755);
            give_caps(&old);
            remove_old_copy_in(&dir, &program).unwrap();
            assert!(old.exists(), "kept");
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{FileKind, OldCopy, Verdict, program_path, say_to, unit_starts, verdict};

    #[test]
    fn the_report_goes_on_when_nobody_reads_it_any_more() {
        let mut out = Vec::new();
        say_to(
            &mut out,
            format_args!("ok    {:<12} {}", "rfkill", "not blocked"),
        );
        assert_eq!(out, b"ok    rfkill       not blocked\n");
        // As the Fix button's pipe once the receiver has quit: the write fails with EPIPE
        // (Rust programs ignore SIGPIPE), and the next step still runs.
        let (reader, mut writer) = std::io::pipe().unwrap();
        drop(reader);
        let failed = std::io::Write::write_all(&mut writer, b"x\n").unwrap_err();
        assert_eq!(failed.kind(), std::io::ErrorKind::BrokenPipe);
        say_to(
            &mut writer,
            format_args!("done  {:<12} {}", "group", "added"),
        );
        say_to(
            &mut writer,
            format_args!("ok    {:<12} {}", "bluetooth", "running"),
        );
    }

    #[test]
    fn the_program_path_must_still_name_the_running_file() {
        let link = PathBuf::from("/home/me/carplay/carplay");
        assert_eq!(program_path(link.clone(), true), Ok(link.clone()));
        let moved = program_path(link, false).unwrap_err();
        assert!(
            moved.starts_with("/home/me/carplay/carplay is no longer the file"),
            "{moved}"
        );
        // Replaced by a new build after setup started: the kernel marks the old file.
        let replaced =
            program_path(PathBuf::from("/home/me/carplay/carplay (deleted)"), false).unwrap_err();
        assert!(
            replaced.starts_with("/home/me/carplay/carplay was replaced or deleted"),
            "{replaced}"
        );
    }

    #[test]
    fn only_a_copy_setup_made_counts_as_one() {
        let ours = OldCopy {
            dir_root_only: true,
            kind: FileKind::Regular,
            root_owned: true,
            this_program: false,
            our_capabilities: true,
            same_build: false,
            in_unit: false,
        };
        assert_eq!(
            verdict(ours),
            Verdict::Remove("it has the network capabilities setup gave it")
        );
        let same = OldCopy {
            our_capabilities: false,
            same_build: true,
            ..ours
        };
        assert_eq!(verdict(same), Verdict::Remove("it is this same build"));
        let kept = [
            (
                OldCopy {
                    our_capabilities: false,
                    ..ours
                },
                "is another build",
            ),
            (
                OldCopy {
                    root_owned: false,
                    ..ours
                },
                "not owned by root",
            ),
            (
                OldCopy {
                    kind: FileKind::Symlink,
                    ..ours
                },
                "symbolic link",
            ),
            (
                OldCopy {
                    kind: FileKind::Other,
                    ..ours
                },
                "not a regular file",
            ),
            (
                OldCopy {
                    dir_root_only: false,
                    ..ours
                },
                "other than root",
            ),
            (
                OldCopy {
                    in_unit: true,
                    ..ours
                },
                "carplay.service starts it",
            ),
            (
                OldCopy {
                    in_unit: true,
                    ..same
                },
                "carplay.service starts it",
            ),
        ];
        for (old, why) in kept {
            assert!(
                matches!(verdict(old), Verdict::Keep(reason) if reason.contains(why)),
                "{old:?}: {:?}",
                verdict(old)
            );
        }
        assert_eq!(
            verdict(OldCopy {
                this_program: true,
                ..ours
            }),
            Verdict::ThisProgram
        );
    }

    #[test]
    fn a_unit_that_starts_the_old_copy_keeps_it() {
        let old = Path::new("/usr/local/bin/carplay");
        assert!(unit_starts(
            "[Service]\nExecStart=/usr/local/bin/carplay\n",
            old
        ));
        assert!(unit_starts(
            "[Service]\nExecStart = -/usr/local/bin/carplay run --headless\n",
            old
        ));
        assert!(!unit_starts(
            "[Service]\n# ExecStart=/usr/local/bin/carplay\nExecStart=/usr/local/sbin/carplay\n",
            old
        ));
        assert!(!unit_starts(
            "ExecStartPre=/usr/local/bin/carplay check\n",
            old
        ));
        assert!(!unit_starts(
            "ExecStart=/usr/local/bin/carplay-other\n",
            old
        ));
        // The unit this repository ships starts the program from elsewhere.
        assert!(!unit_starts(
            include_str!("../../../packaging/carplay.service"),
            old
        ));
    }
}
