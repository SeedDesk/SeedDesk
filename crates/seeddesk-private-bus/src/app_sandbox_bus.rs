//! A sandboxed application's private bus.
//!
//! The broker's sandbox rewrite names the launch's private folder
//! ([`seeddesk_core::app_sandbox_launch`]) with `--app-sandbox=`. The holder
//! then runs the bus daemon on the desktop's sandbox configuration
//! (`--sandbox-config-file=`), which includes none of the machine's session
//! configuration and starts only the desktop's own services. The daemon
//! listens in the private folder and keeps its runtime folder there, so
//! nothing inside the sandbox can reach the daemon or add a service for it to
//! start.
//!
//! The program inside the sandbox reaches the bus only through
//! `xdg-dbus-proxy`, which lets it talk to the services the desktop offers a
//! sandboxed application and own nothing but its own application id. The
//! proxy runs in a Bubblewrap of its own that holds the system's programs, the
//! two sockets and the launch's `/.flatpak-info`, and nothing of the
//! application: every service sees the proxy as the caller, and sees a
//! sandboxed application whose identity the program inside cannot change.
//! Because of that, a service that needs the program's own file view reads it
//! from the sandbox's first process, which the holder records in the private
//! folder before the program is released ([`ProgramRelease`]).

use crate::sandbox_network_rules::{self, HostReader, Namespaces, NetworkGuard, Refresh};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::{
    app_sandbox_launch::{self, SandboxLaunch, SandboxProcess},
    descriptor_slots::Slot,
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

const BUBBLEWRAP_PATH: &str = "/usr/bin/bwrap";
const PROXY_PATH: &str = "/usr/bin/xdg-dbus-proxy";
/// Connects a sandbox with internet access to the network (`passt`).
const PASTA_PATH: &str = "/usr/bin/pasta";
/// Starts this executable as the helper that writes a sandbox's network
/// rules ([`sandbox_network_rules`]).
pub(crate) const SANDBOX_NETWORK_RULES_ARGUMENT: &str = "--seeddesk-sandbox-network-rules";
const RULES_HELPER_PATH: &str = "/proc/self/exe";
/// The proxy's socket in the launch's bus folder, which the sandbox sees.
const PROXY_SOCKET: &str = "bus";
const SYSTEM_ALIASES: [&str; 4] = ["/bin", "/lib", "/lib64", "/sbin"];
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Waits for the bus proxy to listen, for Bubblewrap to name the sandbox's
/// first process, and for pasta and the rules helper to finish.
pub(crate) const START: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.sandbox_bus_start");
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
const STOP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.sandbox_bus_proxy_stop");
const MAX_SANDBOX_INFO_BYTES: usize = 4096;

/// Excludes accessibility launcher (account-wide persistent Set, no route) and FileManager1
/// (refuses sandboxed callers; use OpenURI OpenDirectory).
const OFFERED_SERVICES: [&str; 5] = [
    "org.freedesktop.portal.Desktop",
    "org.freedesktop.portal.Documents",
    "org.freedesktop.Notifications",
    "org.freedesktop.ScreenSaver",
    "org.gnome.SessionManager",
];
/// Offered only to an application that declared the keyring capability.
const SECRET_SERVICE: &str = "org.freedesktop.secrets";

#[derive(Debug)]
pub(crate) struct SandboxBus {
    launch: SandboxLaunch,
    proxy_directory: PathBuf,
    configuration: PathBuf,
    secret_service: bool,
    internet: bool,
}

fn private_directory(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("inspect the sandbox bus folder {}", path.display()))?;
    // SAFETY: geteuid only reads this process's identity.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o077 == 0,
        "the sandbox bus folder {} is not private",
        path.display()
    );
    Ok(())
}

impl SandboxBus {
    pub(crate) fn new(
        directory: &Path,
        proxy_directory: Option<&Path>,
        configuration: Option<&Path>,
        deny_keyring: bool,
        internet: bool,
    ) -> Result<Self> {
        let launch = SandboxLaunch::read(directory)?;
        ensure!(
            launch.process.is_none(),
            "the sandboxed launch has already started its program"
        );
        for name in [
            app_sandbox_launch::BUS_DIRECTORY,
            app_sandbox_launch::RUNTIME_DIRECTORY,
        ] {
            private_directory(&directory.join(name))?;
        }
        let proxy_directory = proxy_directory
            .context("a sandboxed launch names no folder for its bus proxy")?
            .to_owned();
        ensure!(
            !proxy_directory.starts_with(directory),
            "the sandbox bus proxy cannot listen in the launch's private folder"
        );
        private_directory(&proxy_directory)?;
        let configuration = configuration
            .context("a sandboxed launch requires the desktop's sandbox bus configuration")?
            .to_owned();
        Ok(Self {
            launch,
            proxy_directory,
            configuration,
            secret_service: !deny_keyring,
            internet,
        })
    }

    pub(crate) fn configuration(&self) -> &Path {
        &self.configuration
    }

    /// Where the daemon listens: only the proxy and the desktop's own
    /// services reach it.
    pub(crate) fn daemon_socket_directory(&self) -> PathBuf {
        self.launch
            .directory
            .join(app_sandbox_launch::BUS_DIRECTORY)
    }

    /// What the daemon, and every service it starts, is told in place of the
    /// launch's own: a runtime folder the sandbox cannot write, and where the
    /// launch's private folder is.
    pub(crate) fn daemon_environment(&self) -> Vec<(OsString, OsString)> {
        vec![
            (
                OsString::from("XDG_RUNTIME_DIR"),
                self.launch
                    .directory
                    .join(app_sandbox_launch::RUNTIME_DIRECTORY)
                    .into_os_string(),
            ),
            (
                OsString::from(app_sandbox_launch::ENVIRONMENT),
                self.launch.directory.clone().into_os_string(),
            ),
        ]
    }

    fn proxy_socket(&self) -> PathBuf {
        self.proxy_directory.join(PROXY_SOCKET)
    }

    pub(crate) fn proxy_rules(&self) -> Vec<OsString> {
        let mut rules = vec![OsString::from("--filter")];
        let application_id = &self.launch.application_id;
        rules.push(OsString::from(format!("--own={application_id}")));
        rules.push(OsString::from(format!("--own={application_id}.*")));
        if self
            .launch
            .directory
            .join(app_sandbox_launch::TRAY)
            .is_file()
        {
            rules.push("--own=org.kde.StatusNotifierItem.*".into());
            rules.push("--talk=org.kde.StatusNotifierWatcher".into());
        }
        let secret = self.secret_service.then_some(SECRET_SERVICE);
        for name in OFFERED_SERVICES.into_iter().chain(secret) {
            rules.push(OsString::from(format!("--talk={name}")));
        }
        rules
    }

    /// The proxy's Bubblewrap: the system's programs, the daemon's folder
    /// read-only, the folder it listens in and the launch's identity at
    /// `/.flatpak-info`, nothing else.
    fn proxy_sandbox_arguments(&self) -> Result<Vec<OsString>> {
        let mut args = Vec::<OsString>::new();
        let mut push = |values: &[&OsStr]| args.extend(values.iter().map(|v| (*v).to_owned()));
        for flag in [
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-uts",
            "--unshare-ipc",
            "--unshare-net",
            "--unshare-cgroup-try",
            "--cap-drop",
            "ALL",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind-try",
            "/etc/ld.so.cache",
            "/etc/ld.so.cache",
        ] {
            push(&[OsStr::new(flag)]);
        }
        for alias in SYSTEM_ALIASES {
            let Ok(metadata) = std::fs::symlink_metadata(alias) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(alias)
                    .with_context(|| format!("read the system alias {alias}"))?;
                push(&[
                    OsStr::new("--symlink"),
                    target.as_os_str(),
                    OsStr::new(alias),
                ]);
            } else if metadata.is_dir() {
                push(&[
                    OsStr::new("--ro-bind"),
                    OsStr::new(alias),
                    OsStr::new(alias),
                ]);
            }
        }
        let daemon = self.daemon_socket_directory();
        let identity = self.launch.directory.join(app_sandbox_launch::IDENTITY);
        push(&[
            OsStr::new("--ro-bind"),
            daemon.as_os_str(),
            daemon.as_os_str(),
        ]);
        push(&[
            OsStr::new("--bind"),
            self.proxy_directory.as_os_str(),
            self.proxy_directory.as_os_str(),
        ]);
        push(&[
            OsStr::new("--ro-bind"),
            identity.as_os_str(),
            OsStr::new("/.flatpak-info"),
        ]);
        push(&[OsStr::new("--")]);
        Ok(args)
    }

    pub(crate) fn start_proxy(&self, bus_address: &OsStr) -> Result<BusProxy> {
        let socket = self.proxy_socket();
        ensure!(
            std::fs::symlink_metadata(&socket).is_err(),
            "the sandbox bus proxy's socket already exists"
        );
        let (ready, ready_child) = std::io::pipe().context("prepare the bus proxy's readiness")?;
        let mut command = Command::new(bubblewrap_program());
        command.args(bubblewrap_prefix_arguments());
        command.args(self.proxy_sandbox_arguments()?);
        command.arg(PROXY_PATH);
        command.arg(format!("--fd={}", Slot::DBUS_PROXY_READY.number()));
        command.arg(bus_address);
        command.arg(&socket);
        command.args(self.proxy_rules());
        command
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        place_descriptor(
            &mut command,
            OwnedFd::from(ready_child),
            Slot::DBUS_PROXY_READY,
        )?;
        let child = command
            .spawn()
            .context("start the sandboxed application's bus proxy")?;
        // The parent's copy of the write end went with the command; only the
        // proxy holds it now, so an early exit reads as end of file.
        drop(command);
        let mut proxy = BusProxy {
            child,
            ready: Some(OwnedFd::from(ready)),
            address: OsString::new(),
            stopped: false,
        };
        let deadline = START.deadline(START_TIMEOUT);
        let ready_fd = proxy.ready.as_ref().expect("a starting proxy's pipe");
        if !seeddesk_wait::ready(
            ready_fd.as_fd(),
            seeddesk_wait::Interest::Readable,
            &START.until(deadline),
        )? {
            proxy.stop();
            bail!("the sandboxed application's bus proxy did not start in time");
        }
        let mut byte = [0_u8; 1];
        let read = File::from(ready_fd.try_clone()?).read(&mut byte)?;
        if read != 1 {
            proxy.stop();
            bail!("the sandboxed application's bus proxy ended before it listened");
        }
        proxy.address = OsString::from(filesystem_path_address(&socket));
        Ok(proxy)
    }

    /// Arranges for `command`, the Bubblewrap the broker built for the
    /// program, to report the sandbox's first process and wait for release.
    pub(crate) fn prepare_program(&self, command: &mut Command) -> Result<ProgramRelease> {
        let (info, info_child) = std::io::pipe().context("prepare the sandbox report")?;
        let (block_child, block) = std::io::pipe().context("prepare the sandbox release")?;
        place_descriptor(command, OwnedFd::from(info_child), Slot::BWRAP_INFO)?;
        place_descriptor(command, OwnedFd::from(block_child), Slot::BWRAP_BLOCK)?;
        Ok(ProgramRelease {
            directory: self.launch.directory.clone(),
            info: Some(OwnedFd::from(info)),
            block: Some(OwnedFd::from(block)),
            held: None,
            network: self.internet.then_some(Network::Internet),
            pasta: vec![OsString::from(PASTA_PATH)],
            rules: vec![
                OsString::from(RULES_HELPER_PATH),
                OsString::from(SANDBOX_NETWORK_RULES_ARGUMENT),
            ],
            host: Arc::new(sandbox_network_rules::host_rules),
            host_changes: None,
        })
    }
}

/// Bubblewrap through the account's namespace helper where it is installed,
/// as the broker starts the program's.
fn bubblewrap_program() -> PathBuf {
    let helper = Path::new(seeddesk_core::sandbox::USER_NAMESPACE_EXEC);
    let executable =
        std::ffi::CString::new(seeddesk_core::sandbox::USER_NAMESPACE_EXEC).is_ok_and(|path| {
            // SAFETY: `path` is a valid NUL-terminated string; faccessat only
            // queries this process's effective execute permission.
            unsafe {
                libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0
            }
        });
    if helper.is_file() && executable {
        helper.to_owned()
    } else {
        PathBuf::from(BUBBLEWRAP_PATH)
    }
}

fn bubblewrap_prefix_arguments() -> Vec<OsString> {
    if bubblewrap_program() == Path::new(BUBBLEWRAP_PATH) {
        Vec::new()
    } else {
        vec![OsString::from(BUBBLEWRAP_PATH)]
    }
}

fn filesystem_path_address(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut address = String::from("unix:path=");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/_-.\\*".contains(byte) {
            address.push(char::from(*byte));
        } else {
            use std::fmt::Write;
            write!(address, "%{byte:02x}").expect("write a filesystem address into a string");
        }
    }
    address
}

/// Hands descriptor to the child at slot's number until spawned or dropped.
/// First duplicates it above every slot so placing one fd cannot overwrite another slot's fd.
fn place_descriptor(command: &mut Command, descriptor: OwnedFd, slot: Slot) -> Result<()> {
    let number = slot.number();
    // SAFETY: F_DUPFD_CLOEXEC duplicates this owned, open descriptor.
    let raised = unsafe {
        libc::fcntl(
            descriptor.as_raw_fd(),
            libc::F_DUPFD_CLOEXEC,
            seeddesk_core::descriptor_slots::SPAWNER_PRIVATE_FLOOR,
        )
    };
    ensure!(
        raised >= 0,
        "prepare a descriptor for the sandbox: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: the successful fcntl returned a new descriptor owned only here.
    let raised = unsafe { OwnedFd::from_raw_fd(raised) };
    drop(descriptor);
    // SAFETY: pre_exec runs after fork and before exec. dup2 uses no shared
    // process state; the closure owns the descriptor it duplicates, which
    // lies above every slot number.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(raised.as_raw_fd(), number) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

/// The running bus proxy. It ends when this is stopped or dropped.
pub(crate) struct BusProxy {
    child: Child,
    ready: Option<OwnedFd>,
    address: OsString,
    stopped: bool,
}

impl BusProxy {
    pub(crate) fn address(&self) -> &OsStr {
        &self.address
    }

    pub(crate) fn stop(&mut self) {
        if std::mem::replace(&mut self.stopped, true) {
            return;
        }
        // Closing the read end tells the proxy to exit.
        drop(self.ready.take());
        let deadline = STOP.deadline(STOP_TIMEOUT);
        match seeddesk_wait::child_exit(&mut self.child, &STOP.until(deadline)) {
            Ok(Some(_)) => {}
            _ => {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }
}

impl Drop for BusProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Holds the sandbox's first process report and Bubblewrap block-fd release.
/// Bubblewrap's first process exits only once released, so dropping without releasing kills the
/// held process before releasing the block fd.
pub(crate) struct ProgramRelease {
    directory: PathBuf,
    info: Option<OwnedFd>,
    block: Option<OwnedFd>,
    held: Option<seeddesk_wait::Process>,
    network: Option<Network>,
    pasta: Vec<OsString>,
    rules: Vec<OsString>,
    host: HostReader,
    /// What announces this computer's address and route changes in place of
    /// the kernel's ([`sandbox_network_rules::host_changes`]).
    host_changes: Option<OwnedFd>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Network {
    /// bwrap nests the process in a child userns after reporting pid, which cannot configure netns;
    /// pass the owning --userns explicitly.
    Internet,
}

/// Passes pid and owning userns owner to pasta: unprivileged bwrap creates netns in an outer userns
/// (needed to mount /dev) and then enters a nested userns after reporting pid, so joining pid's
/// userns could not configure the network.
/// Pasta still uses pid to locate the netns and exit when the sandbox ends.
fn pasta_arguments(pid: u32, owner: &Path) -> Vec<OsString> {
    [
        "--quiet",
        "--config-net",
        "--no-map-gw",
        "--tcp-ports",
        "none",
        "--udp-ports",
        "none",
        "--tcp-ns",
        "none",
        "--udp-ns",
        "none",
        "--dns-forward",
        app_sandbox_launch::NAMESERVER,
        "--userns",
    ]
    .into_iter()
    .map(OsString::from)
    .chain([
        owner.as_os_str().to_owned(),
        OsString::from(pid.to_string()),
    ])
    .collect()
}

/// `NS_GET_USERNS` (`_IO(0xb7, 0x1)`, `linux/nsfs.h`): a new close-on-exec
/// descriptor of the user namespace that owns a namespace.
const NS_GET_USERNS: libc::c_ulong = 0xb701;

fn network_namespace_owner(process: SandboxProcess) -> std::result::Result<Namespaces, String> {
    let network = File::open(format!("/proc/{}/ns/net", process.pid))
        .map_err(|error| format!("the sandbox's network could not be opened ({error})"))?;
    // SAFETY: NS_GET_USERNS reads the open namespace descriptor and returns a
    // new descriptor, or -1.
    let owner = unsafe { libc::ioctl(network.as_raw_fd(), NS_GET_USERNS as _) };
    if owner < 0 {
        return Err(format!(
            "the sandbox network's owner could not be found ({})",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: the successful ioctl returned a new descriptor owned only here.
    let owner = unsafe { OwnedFd::from_raw_fd(owner) };
    // The namespace was opened through the process's ID: it is the sandbox's
    // only while that process is still the one recorded.
    if !process.current() {
        return Err("the sandbox ended before its network was connected".to_owned());
    }
    Ok(Namespaces {
        network: OwnedFd::from(network),
        owner,
    })
}

/// Runs pasta to configure the sandbox's netns; pasta backgrounds itself on success and exits with
/// the sandbox while the app stays held.
/// On failure, records the reason in directory without releasing the app, returning the namespaces
/// for rule setup.
fn connect_network(
    program: &[OsString],
    process: SandboxProcess,
    directory: &Path,
) -> Result<Namespaces> {
    connect_network_once(program, process).or_else(|reason| {
        let _ = app_sandbox_launch::write_network_failure(directory, &reason);
        bail!("the sandbox's internet connection could not be set up: {reason}")
    })
}

fn connect_network_once(
    program: &[OsString],
    process: SandboxProcess,
) -> std::result::Result<Namespaces, String> {
    let (program, leading) = program
        .split_first()
        .ok_or_else(|| "no program connects the sandbox's network".to_owned())?;
    // Pasta opens the owner by path once it started, and closes every
    // descriptor it inherited, so it is named as this process holds it until
    // pasta has finished.
    let namespaces = network_namespace_owner(process)?;
    let owner_path = PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        namespaces.owner.as_raw_fd()
    ));
    let mut child = Command::new(program)
        .args(leading)
        .args(pasta_arguments(process.pid, &owner_path))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            format!("pasta could not be started ({error}); is the passt package installed?")
        })?;
    let deadline = START.deadline(START_TIMEOUT);
    let status = match seeddesk_wait::child_exit(&mut child, &START.until(deadline)) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("pasta did not finish setting up the connection in time".to_owned());
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("pasta could not be waited for ({error})"));
        }
    };
    if status.success() {
        return Ok(namespaces);
    }
    // A failed pasta stays in the foreground, so its error output ends with it.
    let mut said = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr
            .take(app_sandbox_launch::MAX_NETWORK_FAILURE_BYTES as u64 * 8)
            .read_to_end(&mut said);
    }
    let said = String::from_utf8_lossy(&said);
    let lines = said
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.contains("syslog"))
        .collect::<Vec<_>>();
    Err(if lines.is_empty() {
        format!("pasta ended without connecting it ({status})")
    } else {
        lines.join("; ")
    })
}

fn sandbox_child(report: &[u8]) -> Option<u32> {
    let value: serde_json::Value = serde_json::from_slice(report).ok()?;
    value
        .get("child-pid")?
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid != 0)
}

impl ProgramRelease {
    /// Reads bwrap's child-pid report (completing once JSON parses, without waiting for EOF since
    /// bwrap blocks until release), records it, and sets up network and rules before releasing.
    /// On error the program never runs and dropping the release ends the sandbox.
    pub(crate) fn record_and_release(&mut self) -> Result<(SandboxProcess, Option<NetworkGuard>)> {
        let info = File::from(self.info.take().context("the sandbox report was taken")?);
        let deadline = START.deadline(START_TIMEOUT);
        let mut report = Vec::new();
        let child = loop {
            if !seeddesk_wait::ready(
                info.as_fd(),
                seeddesk_wait::Interest::Readable,
                &START.until(deadline),
            )? {
                bail!("the application sandbox did not report its first process in time");
            }
            let mut chunk = [0_u8; 512];
            let read = (&info).read(&mut chunk)?;
            if read == 0 {
                bail!("the application sandbox ended before it reported its first process");
            }
            report.extend_from_slice(&chunk[..read]);
            ensure!(
                report.len() <= MAX_SANDBOX_INFO_BYTES,
                "the application sandbox's report is oversized"
            );
            if let Some(child) = sandbox_child(&report) {
                break child;
            }
        };
        self.held = seeddesk_wait::Process::pin(child)?;
        let process = SandboxProcess::observe(child)
            .context("the application sandbox's first process ended before it was recorded")?;
        app_sandbox_launch::write_process(&self.directory, process)?;
        let guard = match self.network {
            Some(Network::Internet) => {
                let namespaces = connect_network(&self.pasta, process, &self.directory)?;
                Some(self.close_own_addresses(namespaces)?)
            }
            None => None,
        };
        let block = File::from(self.block.take().context("the sandbox release was taken")?);
        (&block)
            .write_all(&[1])
            .context("release the sandboxed program")?;
        self.held = None;
        Ok((process, guard))
    }

    /// Refuses host addresses inside namespaces and keeps rules updated; listens for host changes
    /// before reading networks so none are missed in between.
    /// Failures are recorded in the launch directory as when pasta fails.
    fn close_own_addresses(&mut self, namespaces: Namespaces) -> Result<NetworkGuard> {
        self.close_own_addresses_once(namespaces).or_else(|reason| {
            let reason =
                format!("this computer's own addresses could not be closed to the app ({reason})");
            let _ = app_sandbox_launch::write_network_failure(&self.directory, &reason);
            bail!("{reason}")
        })
    }

    fn close_own_addresses_once(
        &mut self,
        namespaces: Namespaces,
    ) -> std::result::Result<NetworkGuard, String> {
        let wake = match self.host_changes.take() {
            Some(wake) => wake,
            None => sandbox_network_rules::host_changes().map_err(|error| {
                format!("this computer's changes could not be followed ({error})")
            })?,
        };
        let applied = (self.host)()
            .map_err(|error| format!("this computer's addresses could not be read ({error})"))?;
        let refusals = applied.iter().copied().collect::<Vec<_>>();
        sandbox_network_rules::run_rules_helper(&self.rules, &namespaces, &refusals)?;
        let sandbox = self
            .held
            .as_ref()
            .ok_or_else(|| "the sandbox ended before its rules were written".to_owned())?
            .as_fd()
            .try_clone_to_owned()
            .map_err(|error| format!("the sandbox could not be kept ({error})"))?;
        NetworkGuard::start(
            Refresh {
                program: self.rules.clone(),
                namespaces,
                applied,
                host: Arc::clone(&self.host),
                sandbox: seeddesk_wait::Process::from_pidfd(sandbox),
                directory: self.directory.clone(),
            },
            wake,
        )
        .map_err(|error| format!("their upkeep could not be started ({error})"))
    }
}

impl Drop for ProgramRelease {
    fn drop(&mut self) {
        let Some(held) = self.held.take() else {
            return;
        };
        if self.block.is_some() {
            // SAFETY: pidfd_send_signal reads only the pinned process's open
            // descriptor; the signal information pointer may be null.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    held.as_fd().as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::egress_proxy::LocalNetwork;
    use std::{net::IpAddr, os::unix::fs::PermissionsExt};

    fn launch_folder(application_id: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let private = root.path().join("1-sandbox");
        let proxy = root.path().join("1").join("bus");
        for directory in [
            private.clone(),
            private.join(app_sandbox_launch::BUS_DIRECTORY),
            private.join(app_sandbox_launch::RUNTIME_DIRECTORY),
            proxy.clone(),
        ] {
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::set_permissions(
            root.path().join("1"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            private.join(app_sandbox_launch::IDENTITY),
            app_sandbox_launch::identity_text(application_id),
        )
        .unwrap();
        (root, private, proxy)
    }

    #[test]
    fn the_proxy_lets_the_program_reach_only_the_offered_services_and_its_own_name() {
        seeddesk_test_seal::seal_test!();
        let (_root, private, proxy) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let configuration = Path::new("/run/user/1000/seeddesk/catalog/sandbox-bus.conf");
        let bus =
            SandboxBus::new(&private, Some(&proxy), Some(configuration), true, false).unwrap();
        let rules = bus
            .proxy_rules()
            .into_iter()
            .map(|rule| rule.into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(rules[0], "--filter");
        assert!(rules.contains(&"--own=org.seeddesk.app.repo.notes_0a1b2c".to_owned()));
        assert!(rules.contains(&"--own=org.seeddesk.app.repo.notes_0a1b2c.*".to_owned()));
        // Every change to the offered services changes this list on purpose.
        let offered = [
            "org.freedesktop.portal.Desktop",
            "org.freedesktop.portal.Documents",
            "org.freedesktop.Notifications",
            "org.freedesktop.ScreenSaver",
            "org.gnome.SessionManager",
        ];
        let talked = |rules: &[String]| {
            let mut names = rules
                .iter()
                .filter_map(|rule| rule.strip_prefix("--talk="))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        let sorted = |names: &[&str]| {
            let mut names = names
                .iter()
                .map(|&name| name.to_owned())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        assert_eq!(talked(&rules), sorted(&offered));
        for refused in [
            "org.freedesktop.impl.portal.PermissionStore",
            "org.freedesktop.secrets",
            "org.freedesktop.Application",
            "org.a11y.Bus",
            "org.freedesktop.FileManager1",
        ] {
            assert!(
                !rules.iter().any(|rule| rule.ends_with(refused)),
                "{refused} {rules:?}"
            );
        }
        assert_eq!(
            rules
                .iter()
                .filter(|rule| rule.starts_with("--own="))
                .count(),
            2
        );
        let keyring =
            SandboxBus::new(&private, Some(&proxy), Some(configuration), false, false).unwrap();
        let keyring_rules = keyring
            .proxy_rules()
            .into_iter()
            .map(|rule| rule.into_string().unwrap())
            .collect::<Vec<_>>();
        let with_secrets = offered
            .into_iter()
            .chain(["org.freedesktop.secrets"])
            .collect::<Vec<_>>();
        assert_eq!(talked(&keyring_rules), sorted(&with_secrets));

        let environment = bus.daemon_environment();
        assert!(environment.contains(&(
            OsString::from("XDG_RUNTIME_DIR"),
            private.join("runtime").into_os_string()
        )));
        assert!(environment.contains(&(
            OsString::from(app_sandbox_launch::ENVIRONMENT),
            private.clone().into_os_string()
        )));
        assert_eq!(bus.daemon_socket_directory(), private.join("bus"));
        assert_eq!(bus.configuration(), configuration);
    }

    #[test]
    fn a_sandboxed_bus_needs_its_configuration_and_a_proxy_folder_outside_the_private_one() {
        seeddesk_test_seal::seal_test!();
        let (_root, private, proxy) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let configuration = Path::new("/trusted/sandbox-bus.conf");
        assert!(SandboxBus::new(&private, Some(&proxy), None, true, false).is_err());
        assert!(SandboxBus::new(&private, None, Some(configuration), true, false).is_err());
        assert!(SandboxBus::new(
            &private,
            Some(&private.join("bus")),
            Some(configuration),
            true,
            false,
        )
        .is_err());
        app_sandbox_launch::write_process(
            &private,
            SandboxProcess::observe(std::process::id()).unwrap(),
        )
        .unwrap();
        assert!(SandboxBus::new(&private, Some(&proxy), Some(configuration), true, false).is_err());
    }

    /// The policy of the desktop's `write_sandbox_bus_configuration`, copied
    /// by hand because this crate cannot depend on the desktop's; change both
    /// together.
    fn sandbox_bus_configuration(directory: &Path, services: &Path) -> PathBuf {
        let configuration = directory.join("sandbox-bus.conf");
        seeddesk_atomic_file::write(
            &configuration,
            format!(
                "<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth>\n\
                 <servicedir>{}</servicedir>\n\
                 <policy context=\"default\"><allow send_destination=\"*\"/>\
                 <allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>\n",
                services.display()
            ),
        )
        .unwrap();
        configuration
    }

    use crate::bus_call;

    #[test]
    fn a_sandboxed_program_reaches_its_bus_only_through_the_proxy_as_its_sandbox() {
        seeddesk_test_seal::seal_test!();
        use crate::dbus::{Connection, Message, Value};
        let application_id = "org.seeddesk.app.repo.notes_0a1b2c";
        let (root, private, proxy_directory) = launch_folder(application_id);
        let services = root.path().join("services");
        std::fs::create_dir(&services).unwrap();
        let configuration = sandbox_bus_configuration(root.path(), &services);
        // A service file where the stock session configuration would look:
        // below the daemon's own runtime folder. Nothing may start it.
        let planted = private.join("runtime/dbus-1/services");
        std::fs::create_dir_all(&planted).unwrap();
        seeddesk_atomic_file::write(
            planted.join("org.example.Planted.service"),
            "[D-BUS Service]\nName=org.example.Planted\nExec=/bin/true\n",
        )
        .unwrap();
        let sandbox = SandboxBus::new(
            &private,
            Some(&proxy_directory),
            Some(&configuration),
            true,
            false,
        )
        .unwrap();
        let bus = crate::SessionBus::start_with_environment(
            Some(sandbox.configuration()),
            Some(&sandbox.daemon_socket_directory()),
            crate::service_relay_launcher::BusPolicyOptions::default(),
            &sandbox.daemon_environment(),
        )
        .unwrap();
        assert!(bus.socket().starts_with(private.join("bus")));
        // SAFETY: getuid only reads the test account's identity.
        let uid = unsafe { libc::getuid() };
        let mut trusted = Connection::open(bus.socket(), uid).unwrap();
        let error = bus_call(
            &mut trusted,
            "StartServiceByName",
            vec![Value::Str("org.example.Planted".into()), Value::Uint32(0)],
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("ServiceUnknown"), "{error:#}");
        for name in [
            "org.freedesktop.impl.portal.PermissionStore",
            "org.freedesktop.Notifications",
        ] {
            bus_call(
                &mut trusted,
                "RequestName",
                vec![Value::Str(name.into()), Value::Uint32(4)],
            )
            .unwrap();
        }

        let mut proxy = sandbox.start_proxy(bus.address()).unwrap();
        let socket = proxy_directory.join(PROXY_SOCKET);
        assert_eq!(
            proxy.address(),
            OsStr::new(&filesystem_path_address(&socket))
        );
        let mut program = Connection::open(&socket, uid).unwrap();
        let has_owner = |connection: &mut Connection, name: &str| {
            bus_call(connection, "NameHasOwner", vec![Value::Str(name.into())])
                .unwrap()
                .body
        };
        assert_eq!(
            has_owner(&mut program, "org.freedesktop.Notifications"),
            vec![Value::Bool(true)]
        );
        assert_eq!(
            has_owner(&mut program, "org.freedesktop.impl.portal.PermissionStore"),
            vec![Value::Bool(false)]
        );
        assert!(bus_call(
            &mut program,
            "RequestName",
            vec![Value::Str("org.example.Other".into()), Value::Uint32(4)],
        )
        .is_err());
        assert_eq!(
            bus_call(
                &mut program,
                "RequestName",
                vec![Value::Str(application_id.into()), Value::Uint32(4)],
            )
            .unwrap()
            .body,
            vec![Value::Uint32(1)]
        );
        // A message from the program carrying an outstanding call's serial is delivered only as
        // that call's reply.
        // A new call with that serial to an allowed service passes the proxy, and the bus itself
        // refuses it.
        let mut caller = Connection::open(bus.socket(), uid).unwrap();
        let call_program = |caller: &mut Connection, program: &mut Connection, member: &str| {
            let serial = caller
                .send(Message::call(
                    application_id,
                    "/",
                    "org.example.Test",
                    member,
                ))
                .unwrap();
            caller.flush().unwrap();
            let call = 'reading: loop {
                for message in program.receive().unwrap() {
                    if message.member.as_deref() == Some(member) {
                        break 'reading message;
                    }
                }
                program.wait(None);
            };
            (serial, call)
        };
        let (_, pending_call) = call_program(&mut caller, &mut program, "Pending");
        let mut forged = Message::call(
            "org.freedesktop.Notifications",
            "/",
            "org.example.Test",
            "Forged",
        );
        forged.reply_serial = Some(pending_call.serial);
        let serial = program.send(forged).unwrap();
        let error = program.await_reply(serial).unwrap_err();
        assert!(
            error
                .downcast_ref::<crate::dbus::RemoteRefusal>()
                .is_some_and(crate::dbus::RemoteRefusal::access_denied),
            "{error:#}"
        );
        // A real answer passes. It answers a new call: a proxy may count the
        // first message carrying a call's serial as that call's answer.
        let (answered, answered_call) = call_program(&mut caller, &mut program, "Answered");
        program
            .send(Message::reply_to(
                &answered_call,
                vec![Value::Str("answer".into())],
            ))
            .unwrap();
        program.flush().unwrap();
        assert_eq!(
            caller.await_reply(answered).unwrap().body,
            vec![Value::Str("answer".into())]
        );
        // Every service sees the proxy as the caller, in a sandbox naming the
        // launch's application.
        let owner = bus_call(
            &mut trusted,
            "GetNameOwner",
            vec![Value::Str(application_id.into())],
        )
        .unwrap();
        let owner = owner.body[0].as_str().unwrap().to_owned();
        let pid = bus_call(
            &mut trusted,
            "GetConnectionUnixProcessID",
            vec![Value::Str(owner)],
        )
        .unwrap()
        .body[0]
            .as_i64()
            .and_then(|pid| u32::try_from(pid).ok())
            .unwrap();
        assert_ne!(pid, std::process::id());
        assert_eq!(
            app_sandbox_launch::process_application_id(pid)
                .unwrap()
                .as_deref(),
            Some(application_id)
        );
        // The proxy's view holds only what it needs: folders beside the two
        // sockets, here the desktop's service folder, are not in it.
        assert!(services.is_dir());
        assert!(!Path::new(&format!("/proc/{pid}/root"))
            .join(services.strip_prefix("/").unwrap())
            .exists());
        let watcher = "org.kde.StatusNotifierWatcher";
        let item = "org.kde.StatusNotifierItem.i1_1";
        let own = |connection: &mut Connection, name: &str| {
            bus_call(
                connection,
                "RequestName",
                vec![Value::Str(name.into()), Value::Uint32(4)],
            )
        };
        let mut host = Connection::open(bus.socket(), uid).unwrap();
        own(&mut host, watcher).unwrap();
        assert_eq!(has_owner(&mut program, watcher), vec![Value::Bool(false)]);
        assert!(own(&mut program, item).is_err());
        assert!(app_sandbox_launch::tray_bus_directories(root.path())
            .next()
            .is_none());
        proxy.stop();
        assert!(bus_call(&mut program, "GetId", Vec::new()).is_err());

        // The same daemon behind a newly authorized proxy. The watcher is
        // accessible in both directions, other private names stay hidden.
        std::fs::File::create_new(private.join(app_sandbox_launch::TRAY)).unwrap();
        assert_eq!(
            app_sandbox_launch::tray_bus_directories(root.path()).collect::<Vec<_>>(),
            [private.join("bus")]
        );
        let mut proxy = sandbox.start_proxy(bus.address()).unwrap();
        let mut program = Connection::open(&socket, uid).unwrap();
        assert_eq!(has_owner(&mut program, watcher), vec![Value::Bool(true)]);
        assert_eq!(
            has_owner(&mut program, "org.freedesktop.impl.portal.PermissionStore"),
            vec![Value::Bool(false)]
        );
        assert_eq!(
            own(&mut program, item).unwrap().body,
            vec![Value::Uint32(1)]
        );
        let exchange = |from: &mut Connection, to: &mut Connection, message: Message| {
            let member = message.member.clone();
            let serial = from.send(message).unwrap();
            from.flush().unwrap();
            let call = loop {
                if let Some(call) = to
                    .receive()
                    .unwrap()
                    .into_iter()
                    .find(|m| m.member == member)
                {
                    break call;
                }
                to.wait(None);
            };
            to.send(Message::reply_to(&call, vec![])).unwrap();
            to.flush().unwrap();
            from.await_reply(serial).unwrap();
        };
        exchange(
            &mut program,
            &mut host,
            Message::call(
                watcher,
                "/StatusNotifierWatcher",
                watcher,
                "RegisterStatusNotifierItem",
            )
            .with_body(vec![Value::Str(item.into())]),
        );
        drop(host);
        let mut host = Connection::open(bus.socket(), uid).unwrap();
        own(&mut host, watcher).unwrap();
        assert_eq!(has_owner(&mut host, item), vec![Value::Bool(true)]);
        exchange(
            &mut host,
            &mut program,
            Message::call(
                item,
                "/StatusNotifierItem",
                "org.kde.StatusNotifierItem",
                "Activate",
            ),
        );
        exchange(
            &mut host,
            &mut program,
            Message::call(item, "/Menu", "com.canonical.dbusmenu", "Event"),
        );
        proxy.stop();
        assert!(bus_call(&mut program, "GetId", Vec::new()).is_err());
    }

    #[test]
    fn the_program_runs_only_once_its_sandbox_is_recorded() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let sandbox = SandboxBus::new(
            &private,
            Some(&proxy_directory),
            Some(Path::new("/trusted/sandbox-bus.conf")),
            true,
            false,
        )
        .unwrap();
        let result = root.path().join("result");
        let mut command = Command::new(bubblewrap_program());
        command.args(bubblewrap_prefix_arguments());
        command.args([
            "--die-with-parent",
            "--unshare-user",
            "--unshare-pid",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--info-fd",
            &Slot::BWRAP_INFO.number().to_string(),
            "--block-fd",
            &Slot::BWRAP_BLOCK.number().to_string(),
            "--bind",
        ]);
        command.arg(root.path()).arg(root.path());
        command.args(["--", "/bin/sh", "-c"]);
        command.arg(format!(
            "if test -e '{}'; then echo recorded; else echo early; fi > '{}'",
            private.join(app_sandbox_launch::PROCESS).display(),
            result.display()
        ));
        let mut release = sandbox.prepare_program(&mut command).unwrap();
        let mut child = command.spawn().unwrap();
        drop(command);
        let (process, guard) = release.record_and_release().unwrap();
        assert!(guard.is_none());
        assert_ne!(process.pid, child.id());
        assert!(child.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(&result).unwrap(), "recorded\n");
        assert_eq!(
            SandboxLaunch::read(&private).unwrap().process,
            Some(process)
        );
    }

    enum Connector {
        /// A stand-in for pasta: it records what it was told and the user
        /// namespace it was told to join, and then marks the network
        /// connected, or fails as pasta does.
        StandIn {
            succeeds: bool,
        },
        Pasta {
            pid_file: PathBuf,
        },
    }

    enum RulesWriter {
        /// A stand-in: each run appends what it was told and a `---` line to
        /// `told-rules`, records the namespaces it runs in, and marks the
        /// rules written; it fails as the helper does while `refuse` exists.
        StandIn,
        Helper,
        HelperBesideTestLink,
    }

    fn test_entry(entry: &str) -> Vec<OsString> {
        vec![
            std::env::current_exe().unwrap().into_os_string(),
            OsString::from("--exact"),
            OsString::from(entry),
            OsString::from("--ignored"),
            OsString::from("--nocapture"),
            OsString::from("--test-threads=1"),
        ]
    }

    const RULES_HELPER: &str = "app_sandbox_bus::tests::network_rules_helper";
    const RULES_HELPER_BESIDE_A_TEST_LINK: &str =
        "app_sandbox_bus::tests::network_rules_helper_beside_a_test_link";

    /// A sandbox Bubblewrap holds until it is released, made as the broker
    /// makes an application's, ended when this is dropped, and the reader of
    /// what its program says, kept so no line read ahead is lost.
    struct HeldSandbox(Child, Option<std::io::BufReader<std::process::ChildStdout>>);

    impl HeldSandbox {
        fn said(&mut self) -> String {
            use std::io::BufRead;
            let reader = self
                .1
                .get_or_insert_with(|| std::io::BufReader::new(self.0.stdout.take().unwrap()));
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            line
        }

        fn finish(&mut self) -> std::process::ExitStatus {
            drop(self.0.stdin.take());
            self.0.wait().unwrap()
        }
    }

    impl Drop for HeldSandbox {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn reports_its_network(root: &Path) -> String {
        format!(
            "if test -e '{connected}'; then echo connected; \
             elif awk '$2 == \"00000000\" {{ found = 1 }} END {{ exit !found }}' /proc/net/route; \
             then echo routed; \
             else echo early; fi; \
             if test -e '{ruled}'; then echo ruled; else echo unruled; fi",
            connected = root.join("connected").display(),
            ruled = root.join("ruled").display(),
        )
    }

    fn probes(addresses: &[String]) -> String {
        format!(
            "for address in {}; do \
             if said=$( {{ exec 3<>/dev/udp/$address/9; }} 2>&1 ); \
             then echo \"$address connects\"; \
             else echo \"$address ${{said##*: }}\"; fi; \
             done",
            addresses.join(" ")
        )
    }

    fn datagram_probes(addresses: &[String]) -> String {
        format!(
            "for address in {}; do \
             if said=$( {{ exec 3<>/dev/udp/$address/9 && printf x >&3; }} 2>&1 ); \
             then echo \"$address sends\"; \
             else echo \"$address ${{said##*: }}\"; fi; \
             done",
            addresses.join(" ")
        )
    }

    const NETWORK_PROBES: &str = "SEEDDESK_TEST_NETWORK_PROBES";

    fn program_probes(probes: &[&str]) -> String {
        format!(
            "{NETWORK_PROBES}=\"{}\" '{}' --exact app_sandbox_bus::tests::network_probes \
             --ignored --nocapture --test-threads=1 2>&1 >/dev/null",
            probes.join(" "),
            std::env::current_exe().unwrap().display()
        )
    }

    /// A host reader answering the rules of a computer whose interfaces hold
    /// `host` and whose default route leaves through interfaces with `open`.
    fn fixed_host(host: Vec<LocalNetwork>, open: Vec<LocalNetwork>) -> HostReader {
        Arc::new(move || Ok(sandbox_network_rules::rules(&host, &open)))
    }

    /// A laptop on Wi-Fi with a VPN address and a container network.
    fn laptop() -> (Vec<LocalNetwork>, Vec<LocalNetwork>) {
        let wlan = vec![LocalNetwork::new("192.168.1.10".parse().unwrap(), 24)];
        let mut host = vec![
            LocalNetwork::new("127.0.0.1".parse().unwrap(), 8),
            LocalNetwork::new("100.101.102.103".parse().unwrap(), 32),
            LocalNetwork::new("172.17.0.1".parse().unwrap(), 16),
        ];
        host.extend(wlan.iter().copied());
        (host, wlan)
    }

    fn this_computer_with(extra: Vec<LocalNetwork>) -> HostReader {
        Arc::new(move || {
            let mut host = seeddesk_core::egress_proxy::local_networks()?;
            host.extend(extra.iter().copied());
            Ok(sandbox_network_rules::rules(
                &host,
                &sandbox_network_rules::default_route_prefixes()?,
            ))
        })
    }

    fn networked_sandbox(
        root: &Path,
        private: &Path,
        proxy_directory: &Path,
        connector: &Connector,
        rules: &RulesWriter,
        host: HostReader,
        program: &str,
    ) -> (ProgramRelease, HeldSandbox) {
        let sandbox = SandboxBus::new(
            private,
            Some(proxy_directory),
            Some(Path::new("/trusted/sandbox-bus.conf")),
            true,
            true,
        )
        .unwrap();
        let pasta = match connector {
            Connector::StandIn { succeeds } => {
                let stand_in = root.join("pasta");
                let ending = if *succeeds {
                    format!("touch '{}'\n", root.join("connected").display())
                } else {
                    "echo 'Failed to send 42 bytes to syslog' >&2\necho 'Failed to open() /dev/net/tun: No such file or directory' >&2\nexit 3\n".to_owned()
                };
                seeddesk_atomic_file::write(
                    &stand_in,
                    format!(
                        "#!/bin/sh\n\
                         printf '%s\\n' \"$@\" > '{told}.new' && mv -- '{told}.new' '{told}'\n\
                         while [ \"$#\" -gt 1 ]; do\n\
                         if [ \"$1\" = --userns ]; then readlink -- \"$2\" > '{owner}.new' && mv -- '{owner}.new' '{owner}'; fi\n\
                         shift\n\
                         done\n\
                         {ending}",
                        told = root.join("told").display(),
                        owner = root.join("owner").display(),
                    ),
                )
                .unwrap();
                // Run by the shell rather than executed itself: a file just
                // written cannot be executed while another thread's fork
                // still holds it open.
                vec![OsString::from("/bin/sh"), stand_in.into_os_string()]
            }
            Connector::Pasta { pid_file } => vec![
                OsString::from(PASTA_PATH),
                OsString::from("--pid"),
                pid_file.clone().into_os_string(),
            ],
        };
        let rules = match rules {
            RulesWriter::StandIn => {
                let stand_in = root.join("rules-helper");
                seeddesk_atomic_file::write(
                    &stand_in,
                    format!(
                        "#!/bin/sh\n\
                         PATH=/usr/bin:/bin\n\
                         {{ test ! -e '{told}' || cat '{told}'; cat; echo ---; }} > '{told}.new' && mv -- '{told}.new' '{told}'\n\
                         readlink /proc/self/ns/net > '{net}.new' && mv -- '{net}.new' '{net}'\n\
                         readlink /proc/self/ns/user > '{user}.new' && mv -- '{user}.new' '{user}'\n\
                         if test -e '{refuse}'; then\n\
                         echo \"the sandbox's refusals could not be written (Operation not permitted)\" >&2\n\
                         exit 1\n\
                         fi\n\
                         touch '{ruled}'\n",
                        told = root.join("told-rules").display(),
                        net = root.join("rules-net").display(),
                        user = root.join("rules-user").display(),
                        refuse = root.join("refuse").display(),
                        ruled = root.join("ruled").display(),
                    ),
                )
                .unwrap();
                vec![OsString::from("/bin/sh"), stand_in.into_os_string()]
            }
            RulesWriter::Helper => test_entry(RULES_HELPER),
            RulesWriter::HelperBesideTestLink => test_entry(RULES_HELPER_BESIDE_A_TEST_LINK),
        };
        let mut command = Command::new(bubblewrap_program());
        command.args(bubblewrap_prefix_arguments());
        command.args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-uts",
            "--unshare-ipc",
            "--cap-drop",
            "ALL",
            "--unshare-net",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--info-fd",
            &Slot::BWRAP_INFO.number().to_string(),
            "--block-fd",
            &Slot::BWRAP_BLOCK.number().to_string(),
            "--bind",
        ]);
        command.arg(root).arg(root);
        command.args(["--", "/bin/bash", "-c"]);
        command.arg(format!("{program}\ncat > /dev/null"));
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut release = sandbox.prepare_program(&mut command).unwrap();
        release.pasta = pasta;
        release.rules = rules;
        release.host = host;
        let child = command.spawn().unwrap();
        drop(command);
        (release, HeldSandbox(child, None))
    }

    fn user_namespaces(process: SandboxProcess) -> (u64, u64) {
        let owner = network_namespace_owner(process).unwrap().owner;
        let owner = File::from(owner).metadata().unwrap().ino();
        let own = std::fs::metadata(format!("/proc/{}/ns/user", process.pid))
            .unwrap()
            .ino();
        (owner, own)
    }

    #[test]
    #[ignore = "owned subprocess entry: the network rules helper of a test sandbox"]
    fn network_rules_helper() {
        std::process::exit(sandbox_network_rules::run_helper());
    }

    /// The IPv4 address of the sandbox's own dummy link, standing for the
    /// address of this computer pasta copies into a sandbox.
    const TEST_LINK_ADDRESS: &str = "10.99.0.2";

    const TEST_LINK_ADDRESS_V6: &str = "fd00:99::2";

    /// Adds a dummy link (TEST_LINK_ADDRESS/24, TEST_LINK_ADDRESS_V6/64, IPv4 test routes, and
    /// ::/0) once to stand in for pasta's interface.
    /// Loopback traffic is accepted by design, so egress refusals only show on packets routed
    /// through another interface.
    #[test]
    #[ignore = "owned subprocess entry: the network rules helper of a test sandbox with a dummy link"]
    fn network_rules_helper_beside_a_test_link() {
        let status = sandbox_network_rules::run_helper();
        // A later rewrite of the same sandbox's rules finds the link made.
        if status == 0 && sandbox_network_rules::test_link_index().is_none() {
            let routes = [
                ("192.0.2.0", 24),
                ("198.51.100.0", 24),
                ("169.254.0.0", 16),
                ("203.0.113.0", 24),
                ("198.18.0.0", 22),
            ]
            .map(|(network, prefix_len)| (network.parse().unwrap(), prefix_len));
            if let Err(error) = sandbox_network_rules::add_test_link(
                TEST_LINK_ADDRESS.parse().unwrap(),
                24,
                &routes,
                TEST_LINK_ADDRESS_V6.parse().unwrap(),
                64,
            ) {
                eprintln!("the sandbox's test link could not be made ({error})");
                std::process::exit(1);
            }
        }
        std::process::exit(status);
    }

    /// Subprocess probe runner reading NETWORK_PROBES (<kind>:<iface>:<addr> or own:<addr>) and
    /// writing <kind> <addr> <outcome> to stderr.
    /// Supports bound (SO_BINDTODEVICE), unicast-if (IP_UNICAST_IF), pktinfo
    /// (IP_PKTINFO/IPV6_PKTINFO), tcp-bound, and own (local UDP recv).
    #[test]
    #[ignore = "owned subprocess entry: the network probes of a test sandbox's program"]
    fn network_probes() {
        let probes = std::env::var(NETWORK_PROBES).unwrap_or_default();
        for probe in probes.split_whitespace() {
            let (kind, rest) = probe.split_once(':').unwrap_or((probe, ""));
            let (interface, address) = if kind == "own" {
                ("", rest)
            } else {
                rest.split_once(':').unwrap_or(("", rest))
            };
            let outcome = match address.parse::<IpAddr>() {
                Err(_) => "names no IP address".to_owned(),
                Ok(address) => match network_probe(kind, interface, address) {
                    Ok(outcome) => outcome.to_owned(),
                    Err(error) => match error.raw_os_error() {
                        Some(libc::EPERM) => "EPERM".to_owned(),
                        Some(libc::ECONNREFUSED) => "ECONNREFUSED".to_owned(),
                        _ => error.to_string(),
                    },
                },
            };
            eprintln!("{kind} {address} {outcome}");
        }
        std::process::exit(0);
    }

    /// A step that prepares a probe; its failure is no outcome of the probe.
    fn prepared<T>(result: std::io::Result<T>) -> std::io::Result<T> {
        result.map_err(|error| std::io::Error::other(format!("could not be prepared ({error})")))
    }

    fn socket_address(target: std::net::SocketAddrV4) -> libc::sockaddr_in {
        libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: target.port().to_be(),
            sin_addr: libc::in_addr {
                s_addr: u32::from(*target.ip()).to_be(),
            },
            sin_zero: [0; 8],
        }
    }

    fn socket_address_v6(target: std::net::SocketAddrV6) -> libc::sockaddr_in6 {
        libc::sockaddr_in6 {
            sin6_family: libc::AF_INET6 as libc::sa_family_t,
            sin6_port: target.port().to_be(),
            sin6_flowinfo: 0,
            sin6_addr: libc::in6_addr {
                s6_addr: target.ip().octets(),
            },
            sin6_scope_id: target.scope_id(),
        }
    }

    fn interface_index(interface: &str) -> std::io::Result<u32> {
        let name = std::ffi::CString::new(interface).map_err(std::io::Error::other)?;
        // SAFETY: the name is a live, zero-terminated string.
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if index == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(index)
    }

    fn set_socket_option(
        socket: std::os::fd::RawFd,
        level: libc::c_int,
        name: libc::c_int,
        value: &[u8],
    ) -> std::io::Result<()> {
        // SAFETY: the value is live for its given length.
        let set = unsafe {
            libc::setsockopt(
                socket,
                level,
                name,
                value.as_ptr().cast(),
                value.len() as libc::socklen_t,
            )
        };
        if set < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn tie_to_interface(socket: std::os::fd::RawFd, interface: &str) -> std::io::Result<()> {
        set_socket_option(
            socket,
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            interface.as_bytes(),
        )
    }

    fn send_through_interface(
        socket: std::os::fd::RawFd,
        target: std::net::SocketAddrV4,
        index: u32,
    ) -> std::io::Result<()> {
        let mut address = socket_address(target);
        let mut byte = *b"x";
        let mut part = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: byte.len(),
        };
        // Aligned for a cmsghdr, and larger than one carrying an in_pktinfo.
        let mut control = [0_u64; 8];
        let information = std::mem::size_of::<libc::in_pktinfo>() as libc::c_uint;
        // SAFETY: an all-zero msghdr is a valid value of the type.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_name = (&raw mut address).cast();
        message.msg_namelen = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        message.msg_iov = &raw mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        // SAFETY: CMSG_SPACE only computes a length.
        message.msg_controllen = unsafe { libc::CMSG_SPACE(information) } as usize;
        // SAFETY: the control buffer holds one aligned header and its data,
        // which CMSG_FIRSTHDR and CMSG_DATA point into.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&raw const message);
            (*header).cmsg_level = libc::IPPROTO_IP;
            (*header).cmsg_type = libc::IP_PKTINFO;
            (*header).cmsg_len = libc::CMSG_LEN(information) as usize;
            std::ptr::write_unaligned(
                libc::CMSG_DATA(header).cast::<libc::in_pktinfo>(),
                libc::in_pktinfo {
                    ipi_ifindex: index as libc::c_int,
                    ipi_spec_dst: libc::in_addr { s_addr: 0 },
                    ipi_addr: libc::in_addr { s_addr: 0 },
                },
            );
        }
        // SAFETY: the message and everything it points at are live.
        if unsafe { libc::sendmsg(socket, &raw const message, 0) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn send_through_interface_v6(
        socket: std::os::fd::RawFd,
        target: std::net::SocketAddrV6,
        index: u32,
    ) -> std::io::Result<()> {
        let mut address = socket_address_v6(target);
        let mut byte = *b"x";
        let mut part = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: byte.len(),
        };
        // Aligned for a cmsghdr, and larger than one carrying an in6_pktinfo.
        let mut control = [0_u64; 8];
        let information = std::mem::size_of::<libc::in6_pktinfo>() as libc::c_uint;
        // SAFETY: an all-zero msghdr is a valid value of the type.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_name = (&raw mut address).cast();
        message.msg_namelen = std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t;
        message.msg_iov = &raw mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        // SAFETY: CMSG_SPACE only computes a length.
        message.msg_controllen = unsafe { libc::CMSG_SPACE(information) } as usize;
        // SAFETY: the control buffer holds one aligned header and its data,
        // which CMSG_FIRSTHDR and CMSG_DATA point into.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&raw const message);
            (*header).cmsg_level = libc::IPPROTO_IPV6;
            (*header).cmsg_type = libc::IPV6_PKTINFO;
            (*header).cmsg_len = libc::CMSG_LEN(information) as usize;
            std::ptr::write_unaligned(
                libc::CMSG_DATA(header).cast::<libc::in6_pktinfo>(),
                libc::in6_pktinfo {
                    ipi6_addr: libc::in6_addr { s6_addr: [0; 16] },
                    ipi6_ifindex: index,
                },
            );
        }
        // SAFETY: the message and everything it points at are live.
        if unsafe { libc::sendmsg(socket, &raw const message, 0) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn network_probe(
        kind: &str,
        interface: &str,
        address: IpAddr,
    ) -> std::io::Result<&'static str> {
        let target = std::net::SocketAddr::new(address, 9);
        let datagram = || match address {
            IpAddr::V4(_) => prepared(std::net::UdpSocket::bind("0.0.0.0:0")),
            IpAddr::V6(_) => prepared(std::net::UdpSocket::bind("[::]:0")),
        };
        match kind {
            "bound" => {
                let socket = datagram()?;
                prepared(tie_to_interface(socket.as_raw_fd(), interface))?;
                socket.send_to(b"x", target)?;
                Ok("sends")
            }
            "unicast-if" => {
                let IpAddr::V4(_) = address else {
                    return Err(std::io::Error::other("unicast-if probe is IPv4 only"));
                };
                let socket = datagram()?;
                // IPv4 takes the interface index in network byte order.
                let index = prepared(interface_index(interface))?.to_be();
                prepared(set_socket_option(
                    socket.as_raw_fd(),
                    libc::IPPROTO_IP,
                    libc::IP_UNICAST_IF,
                    &index.to_ne_bytes(),
                ))?;
                socket.send_to(b"x", target)?;
                Ok("sends")
            }
            "pktinfo" => {
                let socket = datagram()?;
                let index = prepared(interface_index(interface))?;
                match target {
                    std::net::SocketAddr::V4(v4) => {
                        send_through_interface(socket.as_raw_fd(), v4, index)?;
                    }
                    std::net::SocketAddr::V6(v6) => {
                        send_through_interface_v6(socket.as_raw_fd(), v6, index)?;
                    }
                }
                Ok("sends")
            }
            "tcp-bound" => {
                let family = match target {
                    std::net::SocketAddr::V4(_) => libc::AF_INET,
                    std::net::SocketAddr::V6(_) => libc::AF_INET6,
                };
                // SAFETY: socket has no memory preconditions; the result is
                // checked.
                let raw =
                    unsafe { libc::socket(family, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
                if raw < 0 {
                    return prepared(Err(std::io::Error::last_os_error()));
                }
                // SAFETY: `raw` is a fresh descriptor owned only here.
                let socket = unsafe { OwnedFd::from_raw_fd(raw) };
                prepared(tie_to_interface(socket.as_raw_fd(), interface))?;
                // SAFETY: the address is a live sockaddr_in or sockaddr_in6 of
                // the given size; the connection's own outcome is waited for.
                let connected = match target {
                    std::net::SocketAddr::V4(v4) => {
                        let address = socket_address(v4);
                        unsafe {
                            libc::connect(
                                socket.as_raw_fd(),
                                (&raw const address).cast(),
                                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                            )
                        }
                    }
                    std::net::SocketAddr::V6(v6) => {
                        let address = socket_address_v6(v6);
                        unsafe {
                            libc::connect(
                                socket.as_raw_fd(),
                                (&raw const address).cast(),
                                std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                            )
                        }
                    }
                };
                if connected < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok("connects")
            }
            "own" => {
                let listener = prepared(std::net::UdpSocket::bind((address, 0)))?;
                let to = prepared(listener.local_addr())?;
                datagram()?.send_to(b"x", to)?;
                listener.recv(&mut [0; 1])?;
                Ok("received")
            }
            _ => Err(std::io::Error::other("is no probe")),
        }
    }

    #[test]
    fn a_sandbox_with_internet_runs_its_program_only_once_its_network_is_connected() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let (host, open) = laptop();
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::StandIn { succeeds: true },
            &RulesWriter::StandIn,
            fixed_host(host, open),
            &reports_its_network(root.path()),
        );
        let (process, _guard) = release.record_and_release().unwrap();
        assert_eq!(sandbox.said(), "connected\n");
        let told = std::fs::read_to_string(root.path().join("told")).unwrap();
        let told = told.lines().collect::<Vec<_>>();
        let at = told.iter().position(|argument| *argument == "--userns");
        let owner_path = at.and_then(|at| told.get(at + 1)).unwrap();
        assert_eq!(
            told,
            pasta_arguments(process.pid, Path::new(owner_path))
                .iter()
                .map(|argument| argument.to_str().unwrap())
                .collect::<Vec<_>>()
        );
        assert_eq!(told.last().copied(), Some(process.pid.to_string().as_str()));
        // Pasta is told to join the user namespace that owns the sandbox's
        // network, which the program, running now, is no longer in.
        let (owner, own) = user_namespaces(process);
        assert_eq!(
            std::fs::read_to_string(root.path().join("owner")).unwrap(),
            format!("user:[{owner}]\n")
        );
        assert_ne!(own, owner);
        assert!(sandbox.finish().success());
    }

    #[test]
    fn a_sandbox_with_internet_refuses_this_computers_addresses_before_its_program_runs() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let (host, open) = laptop();
        let wanted = sandbox_network_rules::rules(&host, &open);
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::StandIn { succeeds: true },
            &RulesWriter::StandIn,
            fixed_host(host, open),
            &reports_its_network(root.path()),
        );
        let (process, guard) = release.record_and_release().unwrap();
        assert!(guard.is_some());
        assert_eq!(sandbox.said(), "connected\n");
        assert_eq!(sandbox.said(), "ruled\n");
        let wanted = wanted.into_iter().collect::<Vec<_>>();
        assert_eq!(
            std::fs::read_to_string(root.path().join("told-rules")).unwrap(),
            format!("{}---\n", sandbox_network_rules::refusals_text(&wanted))
        );
        let network = std::fs::read_link(format!("/proc/{}/ns/net", process.pid)).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("rules-net")).unwrap(),
            format!("{}\n", network.display())
        );
        let (owner, _) = user_namespaces(process);
        assert_eq!(
            std::fs::read_to_string(root.path().join("rules-user")).unwrap(),
            format!("user:[{owner}]\n")
        );
        assert!(sandbox.finish().success());
    }

    #[test]
    fn a_sandbox_whose_network_cannot_be_connected_never_runs_its_program() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let (host, open) = laptop();
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::StandIn { succeeds: false },
            &RulesWriter::StandIn,
            fixed_host(host, open),
            &reports_its_network(root.path()),
        );
        assert!(release.record_and_release().is_err());
        // The program was held, and the release ends it rather than let it
        // go: Bubblewrap ends once its sandbox has, and nothing ran.
        drop(release);
        assert!(!sandbox.0.wait().unwrap().success());
        assert_eq!(sandbox.said(), "");
        // The person is told why, in what pasta said, without its noise.
        assert_eq!(
            app_sandbox_launch::network_failure(&private).as_deref(),
            Some("Failed to open() /dev/net/tun: No such file or directory")
        );
    }

    #[test]
    fn a_sandbox_whose_own_addresses_cannot_be_refused_never_runs_its_program() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        seeddesk_atomic_file::write(root.path().join("refuse"), "").unwrap();
        let (host, open) = laptop();
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::StandIn { succeeds: true },
            &RulesWriter::StandIn,
            fixed_host(host, open),
            &reports_its_network(root.path()),
        );
        assert!(release.record_and_release().is_err());
        drop(release);
        assert!(!sandbox.0.wait().unwrap().success());
        assert_eq!(sandbox.said(), "");
        assert_eq!(
            app_sandbox_launch::network_failure(&private).as_deref(),
            Some(
                "this computer's own addresses could not be closed to the app \
                 (the sandbox's refusals could not be written (Operation not permitted))"
            )
        );
    }

    #[test]
    fn the_rules_refuse_this_computers_addresses_inside_the_sandbox() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        // Extra test host networks beyond real interfaces: a host-only address, an interface
        // subnet, a link-local range beside which the nameserver must stay reachable, and the dummy
        // link address standing in for pasta's copied host address.
        let host = this_computer_with(vec![
            LocalNetwork::new("192.0.2.55".parse().unwrap(), 32),
            LocalNetwork::new("198.51.100.1".parse().unwrap(), 24),
            LocalNetwork::new("169.254.7.7".parse().unwrap(), 16),
            LocalNetwork::new(TEST_LINK_ADDRESS.parse().unwrap(), 32),
        ]);
        let first = [
            "192.0.2.55",
            "198.51.100.7",
            "169.254.7.7",
            "203.0.113.1",
            "169.254.1.1",
            "127.0.0.1",
        ]
        .map(str::to_owned);
        let link = sandbox_network_rules::TEST_LINK;
        let bound = [
            format!("bound:{link}:192.0.2.55"),
            format!("unicast-if:{link}:192.0.2.55"),
            format!("pktinfo:{link}:192.0.2.55"),
            format!("tcp-bound:{link}:192.0.2.55"),
            format!("own:{TEST_LINK_ADDRESS}"),
            format!("bound:{link}:127.0.0.1"),
            format!("unicast-if:{link}:127.0.0.1"),
            format!("pktinfo:{link}:127.0.0.1"),
            format!("bound:{link}:127.1.2.3"),
            format!("tcp-bound:{link}:127.0.0.1"),
            format!("bound:{link}:::1"),
            format!("pktinfo:{link}:::1"),
            "own:127.0.0.1".to_owned(),
            "own:::1".to_owned(),
        ];
        let later = ["198.18.3.232", "198.18.3.250"].map(str::to_owned);
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::StandIn { succeeds: true },
            &RulesWriter::HelperBesideTestLink,
            Arc::clone(&host),
            &format!(
                "{}\n{}\nread -r _\n{}",
                datagram_probes(&first),
                program_probes(&bound.iter().map(String::as_str).collect::<Vec<_>>()),
                datagram_probes(&later)
            ),
        );
        let (process, _guard) = match release.record_and_release() {
            Ok(released) => released,
            Err(error) => panic!(
                "{error:#}: {:?}",
                app_sandbox_launch::network_failure(&private)
            ),
        };
        let said = (0..first.len() + bound.len())
            .map(|_| sandbox.said())
            .collect::<Vec<_>>();
        // The datagram to the sandbox's own address and the one to the
        // nameserver are the probes that fail if the chain holds its rules in
        // another order than written.
        assert_eq!(
            said,
            [
                "192.0.2.55 Operation not permitted\n",
                "198.51.100.7 Operation not permitted\n",
                "169.254.7.7 Operation not permitted\n",
                "203.0.113.1 sends\n",
                "169.254.1.1 sends\n",
                "127.0.0.1 sends\n",
                "bound 192.0.2.55 EPERM\n",
                "unicast-if 192.0.2.55 EPERM\n",
                "pktinfo 192.0.2.55 EPERM\n",
                "tcp-bound 192.0.2.55 ECONNREFUSED\n",
                "own 10.99.0.2 received\n",
                "bound 127.0.0.1 EPERM\n",
                "unicast-if 127.0.0.1 EPERM\n",
                "pktinfo 127.0.0.1 EPERM\n",
                "bound 127.1.2.3 EPERM\n",
                "tcp-bound 127.0.0.1 ECONNREFUSED\n",
                "bound ::1 EPERM\n",
                "pktinfo ::1 EPERM\n",
                "own 127.0.0.1 received\n",
                "own ::1 received\n",
            ]
        );

        // The helper is told the same set and 1,000 more refusals, whole: a
        // batch larger than a netlink socket's default send buffer
        // (`net.core.wmem_default`), which asks for one acknowledgement only.
        let start = u32::from(std::net::Ipv4Addr::new(198, 18, 0, 1));
        let mut refusals = host().unwrap();
        refusals.extend((0..1000).map(|n| {
            sandbox_network_rules::Rule::refuse(IpAddr::V4(std::net::Ipv4Addr::from(start + n)), 32)
        }));
        let refusals = refusals.into_iter().collect::<Vec<_>>();
        let bytes = sandbox_network_rules::batch(&refusals).bytes.len();
        assert!(bytes > 212_992, "{bytes}");
        let namespaces = network_namespace_owner(process).unwrap();
        if let Err(reason) = sandbox_network_rules::run_rules_helper(
            &test_entry(RULES_HELPER_BESIDE_A_TEST_LINK),
            &namespaces,
            &refusals,
        ) {
            if reason.contains("Message too long") {
                let found = std::fs::read_to_string("/proc/sys/net/core/wmem_max").map_or_else(
                    |error| format!("unreadable here ({error})"),
                    |value| value.trim().to_owned(),
                );
                panic!(
                    "the helper could not send its batch of {bytes} bytes in one write: \
                     net.core.wmem_max is {found}, and this test needs about 144 KB \
                     ({} bytes) or more ({reason})",
                    (bytes + 32).div_ceil(2)
                );
            }
            panic!("{reason}");
        }
        sandbox
            .0
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"go\n")
            .unwrap();
        assert_eq!(sandbox.said(), "198.18.3.232 Operation not permitted\n");
        assert_eq!(sandbox.said(), "198.18.3.250 sends\n");
        assert!(sandbox.finish().success());
    }

    fn changing_host(
        rules: Arc<std::sync::Mutex<std::collections::BTreeSet<sandbox_network_rules::Rule>>>,
    ) -> (HostReader, std::sync::mpsc::Receiver<()>) {
        let (read, reads) = std::sync::mpsc::channel();
        let read = std::sync::Mutex::new(read);
        let host: HostReader = Arc::new(move || {
            let rules = rules.lock().unwrap().clone();
            let _ = read.lock().unwrap().send(());
            Ok(rules)
        });
        (host, reads)
    }

    #[test]
    fn the_rules_are_rewritten_whole_only_when_they_changed() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let (mut host, open) = laptop();
        let first = sandbox_network_rules::rules(&host, &open);
        let current = Arc::new(std::sync::Mutex::new(first.clone()));
        let (reader, reads) = changing_host(Arc::clone(&current));
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::StandIn { succeeds: true },
            &RulesWriter::StandIn,
            reader,
            &reports_its_network(root.path()),
        );
        let (announce, heard) = std::os::unix::net::UnixDatagram::pair().unwrap();
        release.host_changes = Some(OwnedFd::from(heard));
        let (_, guard) = release.record_and_release().unwrap();
        reads.recv().unwrap();
        assert_eq!(sandbox.said(), "connected\n");

        // An announcement that changes nothing runs nothing.
        announce.send(b"x").unwrap();
        reads.recv().unwrap();
        host.retain(|network| network.prefix_len() != 16);
        host.push(LocalNetwork::new("10.8.0.6".parse().unwrap(), 24));
        let changed = sandbox_network_rules::rules(&host, &open);
        *current.lock().unwrap() = changed.clone();
        announce.send(b"x").unwrap();
        reads.recv().unwrap();
        // The refresh that read the change ran its helper, with the whole new
        // set, before it waited again, and so before it reads for this
        // announcement.
        announce.send(b"x").unwrap();
        reads.recv().unwrap();

        let first = first.into_iter().collect::<Vec<_>>();
        let changed = changed.into_iter().collect::<Vec<_>>();
        assert_eq!(
            std::fs::read_to_string(root.path().join("told-rules")).unwrap(),
            format!(
                "{}---\n{}---\n",
                sandbox_network_rules::refusals_text(&first),
                sandbox_network_rules::refusals_text(&changed),
            )
        );
        drop(guard);
        assert!(sandbox.finish().success());
    }

    #[test]
    fn a_sandbox_whose_rules_cannot_be_kept_current_is_ended() {
        seeddesk_test_seal::seal_test!();
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let (mut host, open) = laptop();
        let current = Arc::new(std::sync::Mutex::new(sandbox_network_rules::rules(
            &host, &open,
        )));
        let (reader, reads) = changing_host(Arc::clone(&current));
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::StandIn { succeeds: true },
            &RulesWriter::StandIn,
            reader,
            &reports_its_network(root.path()),
        );
        let (announce, heard) = std::os::unix::net::UnixDatagram::pair().unwrap();
        release.host_changes = Some(OwnedFd::from(heard));
        let (_, guard) = release.record_and_release().unwrap();
        reads.recv().unwrap();
        assert_eq!(sandbox.said(), "connected\n");

        seeddesk_atomic_file::write(root.path().join("refuse"), "").unwrap();
        host.push(LocalNetwork::new("10.8.0.6".parse().unwrap(), 24));
        *current.lock().unwrap() = sandbox_network_rules::rules(&host, &open);
        announce.send(b"x").unwrap();
        // The program does not run on without its rules: it is ended while
        // its input, which it waits on, stays open.
        let _input = sandbox.0.stdin.take();
        assert!(!sandbox.0.wait().unwrap().success());
        assert_eq!(
            app_sandbox_launch::network_failure(&private).as_deref(),
            Some(
                "this computer's own addresses could not be kept closed to the app \
                 (the sandbox's refusals could not be written (Operation not permitted))"
            )
        );
        drop(guard);
    }

    /// Bounds the wait for pasta to notice its sandbox ended, which it checks
    /// once a second.
    const PASTA_END: seeddesk_core::clock::Watchdog =
        seeddesk_core::clock::Watchdog::named("test.sandbox_pasta_end");

    /// An address on the network pasta copies into the sandbox, the first
    /// IPv4 network of an interface with a default route, that is none of
    /// this computer's own.
    fn neighbour_on_the_local_network() -> String {
        let own = seeddesk_core::egress_proxy::local_networks().unwrap();
        let network = sandbox_network_rules::default_route_prefixes()
            .unwrap()
            .into_iter()
            .find(|network| network.address().is_ipv4() && network.prefix_len() <= 30)
            .expect("pasta copies an IPv4 network with a default route");
        let IpAddr::V4(address) = network.address() else {
            unreachable!("an IPv4 network")
        };
        let mask = u32::MAX
            .checked_shl(32 - u32::from(network.prefix_len()))
            .unwrap_or(0);
        let first = u32::from(address) & mask;
        (1..=!mask - 1)
            .map(|host| IpAddr::V4(std::net::Ipv4Addr::from(first | host)))
            .find(|candidate| own.iter().all(|own| own.address() != *candidate))
            .expect("a free address on the local network")
            .to_string()
    }

    #[test]
    fn the_real_pasta_connects_a_sandbox_with_internet_and_ends_with_it() {
        seeddesk_test_seal::seal_test!(network_tap);
        let (root, private, proxy_directory) = launch_folder("org.seeddesk.app.repo.notes_0a1b2c");
        let pid_file = root.path().join("pasta.pid");
        let addresses = [
            neighbour_on_the_local_network(),
            app_sandbox_launch::NAMESERVER.to_owned(),
        ];
        let (mut release, mut sandbox) = networked_sandbox(
            root.path(),
            &private,
            &proxy_directory,
            &Connector::Pasta {
                pid_file: pid_file.clone(),
            },
            &RulesWriter::Helper,
            this_computer_with(vec![LocalNetwork::new("192.0.2.55".parse().unwrap(), 32)]),
            &format!(
                "{}\n{}\n{}\n\
                 interface=$(awk '$2 == \"00000000\" {{ print $1; exit }}' /proc/net/route)\n{}",
                reports_its_network(root.path()),
                probes(&addresses),
                datagram_probes(&["192.0.2.55".to_owned()]),
                program_probes(&["bound:$interface:192.0.2.55"])
            ),
        );
        let _guard = match release.record_and_release() {
            Ok((_, guard)) => guard,
            Err(error) => panic!(
                "{error:#}: {:?}",
                app_sandbox_launch::network_failure(&private)
            ),
        };
        assert_eq!(sandbox.said(), "routed\n");
        assert_eq!(sandbox.said(), "unruled\n");
        assert_eq!(sandbox.said(), format!("{} connects\n", addresses[0]));
        assert_eq!(sandbox.said(), format!("{} connects\n", addresses[1]));
        assert_eq!(sandbox.said(), "192.0.2.55 Operation not permitted\n");
        assert_eq!(sandbox.said(), "bound 192.0.2.55 EPERM\n");
        let pasta = std::fs::read_to_string(&pid_file).unwrap();
        let pasta = seeddesk_wait::Process::pin(pasta.trim().parse().unwrap())
            .unwrap()
            .expect("pasta runs while its sandbox does");
        assert!(!pasta.ended().unwrap());
        assert!(sandbox.finish().success());
        let deadline = PASTA_END.deadline(Duration::from_secs(60));
        assert!(
            pasta.wait(&PASTA_END.until(deadline)).unwrap(),
            "pasta outlived its sandbox"
        );
    }

    #[test]
    fn pasta_forwards_no_port_and_maps_nothing_back_to_this_computer() {
        seeddesk_test_seal::seal_test!();
        let arguments = pasta_arguments(4242, Path::new("/proc/7/fd/9"))
            .into_iter()
            .map(|argument| argument.into_string().unwrap())
            .collect::<Vec<_>>();
        for (option, value) in [
            ("--tcp-ports", "none"),
            ("--udp-ports", "none"),
            ("--tcp-ns", "none"),
            ("--udp-ns", "none"),
            ("--dns-forward", app_sandbox_launch::NAMESERVER),
            ("--userns", "/proc/7/fd/9"),
        ] {
            let at = arguments.iter().position(|argument| argument == option);
            assert_eq!(
                at.and_then(|at| arguments.get(at + 1)).map(String::as_str),
                Some(value),
                "{option}"
            );
        }
        assert!(arguments.contains(&"--no-map-gw".to_owned()));
        assert!(arguments.contains(&"--config-net".to_owned()));
        assert_eq!(arguments.last().map(String::as_str), Some("4242"));
    }

    #[test]
    fn the_sandbox_report_names_its_first_process() {
        seeddesk_test_seal::seal_test!();
        assert_eq!(
            sandbox_child(b"{\n    \"child-pid\": 4242\n}\n"),
            Some(4242)
        );
        assert_eq!(
            sandbox_child(b"{\n    \"child-pid\": 4242,\n    \"cgroup-namespace\": 1\n}\n"),
            Some(4242)
        );
        assert_eq!(sandbox_child(b"{\n    \"child-pid\": 42"), None);
        assert_eq!(sandbox_child(b"{\"child-pid\": 0}"), None);
    }

    #[test]
    fn the_proxy_address_names_its_socket_path() {
        seeddesk_test_seal::seal_test!();
        assert_eq!(
            filesystem_path_address(Path::new("/run/seeddesk/launches/1f/bus/bus")),
            "unix:path=/run/seeddesk/launches/1f/bus/bus"
        );
        assert_eq!(
            filesystem_path_address(Path::new("/tmp/a b")),
            "unix:path=/tmp/a%20b"
        );
    }
}
