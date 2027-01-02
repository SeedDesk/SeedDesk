//! A test sealed off from the machine it runs on.
//!
//! A headless test runs the real broker, the real desktop generation, the real
//! Mutator window and real chat hosts. Each of them, left on the host, finds
//! the person's live desktop session the way it finds its own: through the
//! account's runtime directory below `/run` (the session and application
//! buses, the sound server), through per-user abstract sockets (Task
//! Manager's frame-stall receiver, the broker's services), through the
//! account's home (provider accounts and credentials, the live Mutator's
//! state), through `/proc` (every process the person runs), and through the
//! devices the seat grants the account. And each would read machine state that
//! changes what it does: installed programs and icons, autostart entries, the
//! package manager's upgrades and the installed SeedDesk's private host-package
//! files, including the root spawner's availability marker.
//!
//! [`seal_test!`] runs the test that begins with it in a copy of the test
//! executable that is sealed off from all of that, and everything the test
//! starts — the generation, chat hosts, sandboxes, provider doubles, Wayland
//! clients — inherits the seal:
//!
//! - **user, mount, network, PID and IPC namespaces of its own.** The user
//!   namespace maps exactly the test's own account, so it runs as that account
//!   and reads what that account may read. The network namespace holds only a
//!   loopback interface, so no abstract socket and no port of the host is
//!   reachable. The PID namespace's first process is the seal's own reaper;
//!   `/proc` is that namespace's, so no process of the host is visible or
//!   signalled, and every process the test started dies with it.
//! - **`/run` is empty** but for an empty runtime directory for the account.
//!   An enclosing Mutator sandbox's native Git pin is bound over its adapter
//!   at `/usr/bin/git` before `/run` is hidden; only the executable survives.
//! - **The account's home, `/tmp` and `/var/tmp` are empty**: only what the
//!   test runs from — the checkout, the test executable's directory, the
//!   generation a headless session names — the directory a person named
//!   for pictures ([`FRAME_DIRECTORY`]) and the job run's failure-evidence
//!   directory ([`FAILURE_EVIDENCE`]) are bound back into them where they
//!   lie below one. `/tmp` and `/var/tmp` are the copy's own, so nothing
//!   another test or the live session keeps there is visible and nothing the
//!   copy leaves there outlives it; `HOME`, the XDG directories and the
//!   provider homes are in `/tmp` ([`SEALED_HOME`]), and `TMPDIR` is `/tmp`
//!   itself: the temporary directory a test runner gave the outer test lies
//!   in the host's `/tmp`, which the copy does not see.
//! - **The source checkout's Git storage is read-only**, including a linked
//!   worktree's common storage. Its SeedDesk state is hidden; only the active
//!   scheduler's lease is kept, read-only. Test-owned repositories remain
//!   writable.
//! - **`/dev` holds only** `null`, `zero`, `full`, `random`, `urandom`, `tty`,
//!   a private `pts` and `shm`: no GPU, sound, input, HID or USB device.
//!   An opt-in `seal_test!(network_tap)` additionally keeps `/dev/net/tun`
//!   and adds a private `veth` uplink with a documentation IPv4 address and
//!   default route inside the seal's own network namespace.
//! - **`/sys` is a read-only sysfs of the seal's network namespace.**
//! - [`WITHHELD_HOST_DIRECTORIES`] are empty and [`WITHHELD_HOST_PROGRAMS`]
//!   answer as `true` does. The installed SeedDesk's private files below
//!   `/usr/lib/seeddesk` are hidden along with its state below `/var/lib/seeddesk`.
//! - The environment names none of the live session's rendezvous points
//!   ([`SESSION_VARIABLES`]), no SeedDesk variable but the ones a test runner
//!   sets ([`RUNNER_VARIABLES`]), the directory a person named for
//!   pictures ([`FRAME_DIRECTORY`]) and the failure-evidence directory
//!   ([`FAILURE_EVIDENCE`]), no `XKB_` or `GIT_` variable, and Git reads no
//!   system configuration.
//!
//! What a sealed test still takes from the host is listed under "What a
//! headless test still takes from the host" in `docs/agents/reference/TESTING.md`.
//!
//! This crate is only ever a dev-dependency — of the root package, for the
//! headless session, and of the Mutator, for its headless window — so
//! nothing it holds is compiled into any program SeedDesk runs. It depends on
//! nothing of SeedDesk's.
//!
//! A multi-threaded process cannot enter a new user namespace, and the test
//! harness has started its threads long before a test body runs. So the seal
//! is entered between `fork` and `exec` of a fresh copy of the test
//! executable that runs exactly the one test, and the outer test only relays
//! that copy's output and verdict.
//!
//! Because every sealed test is a whole copy of its executable, a sealed test
//! runs only inside a job the scheduler admitted, and each copy starts
//! only once memory allows it: see [`admission`].

pub mod admission;
pub mod descriptors;
pub mod evidence;
#[cfg(test)]
mod hang_guard_tests;
pub mod media;
mod persistent;
pub mod process;
mod reaper;
mod repository;
#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

use std::ffi::{CStr, CString, OsStr, OsString};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::LazyLock;

use seeddesk_host_paths::package_paths;

/// Set in a sealed test copy: the user namespace of the process that sealed
/// it, which the copy's own must differ from.
pub const SEALED_TEST_ENV: &str = "SEEDDESK_SEALED_TEST";

/// Real clock reads for hang guards only (never test outcomes); Clippy refuses them elsewhere
/// because tests mock seeddesk::clock, and this crate is strictly a dev-dependency.
pub mod hang_guard {
    use std::time::{Duration, Instant};

    /// Watch one sealed operation, including blocking calls and panic cleanup.
    /// The seal supervisor owns process cleanup after expiry.
    pub struct StallGuard {
        finished: Option<std::sync::mpsc::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl StallGuard {
        pub fn start(label: impl Into<String>, budget: Duration) -> Self {
            Self::watch(label.into(), move |waiting| {
                waiting.recv_timeout(budget) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            })
        }

        #[cfg(test)]
        pub(crate) fn expire_when(label: &str, expiry: std::sync::mpsc::Receiver<()>) -> Self {
            Self::watch(label.into(), move |_| expiry.recv().is_ok())
        }

        fn watch(
            label: String,
            wait: impl FnOnce(std::sync::mpsc::Receiver<()>) -> bool + Send + 'static,
        ) -> Self {
            crate::assert_sealed(&label);
            let (finished, waiting) = std::sync::mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("sealed-operation-stall-guard".into())
                .spawn(move || {
                    if wait(waiting) {
                        eprintln!("sealed operation stalled: {label}");
                        std::process::abort();
                    }
                })
                .expect("start the sealed operation stall guard");
            Self {
                finished: Some(finished),
                thread: Some(thread),
            }
        }
    }

    impl Drop for StallGuard {
        fn drop(&mut self) {
            if let Some(finished) = self.finished.take() {
                let _ = finished.send(());
            }
            if let Some(thread) = self.thread.take() {
                thread
                    .join()
                    .expect("join the sealed operation stall guard");
            }
        }
    }

    /// The machine's monotonic clock, for a hang guard.
    #[allow(clippy::disallowed_methods)] // The tests' one real clock read.
    pub fn now() -> Instant {
        Instant::now()
    }

    pub fn deadline(after: Duration) -> Instant {
        now() + after
    }

    pub fn since(earlier: Instant) -> Duration {
        now().saturating_duration_since(earlier)
    }

    pub fn passed(deadline: Instant) -> bool {
        now() >= deadline
    }

    pub fn remaining(deadline: Instant) -> Option<Duration> {
        deadline
            .checked_duration_since(now())
            .filter(|remaining| !remaining.is_zero())
    }
}

/// Host directories covered with an empty mount when present so installed or running host state
/// cannot affect sealed tests.
pub static WITHHELD_HOST_DIRECTORIES: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| withheld_directories(package_paths::all()));

fn withheld_directories(backends: &[package_paths::PackagePaths]) -> Vec<&'static str> {
    [
        "/etc/xdg",
        "/usr/share/applications",
        "/usr/local/share/applications",
        "/usr/share/icons",
        "/usr/local/share/icons",
        "/usr/share/pixmaps",
        "/usr/share/mime",
        // The live SeedDesk session and host logs and crash dumps.
        "/var/lib/seeddesk",
        // The installed SeedDesk's private host-package files (the root spawner
        // and its markers), which a test must never mistake for its own.
        "/usr/lib/seeddesk",
        "/var/log",
        "/var/lib/systemd/coredump",
    ]
    .into_iter()
    .chain(
        backends
            .iter()
            .flat_map(|paths| paths.directories.iter().copied()),
    )
    .collect()
}

/// Host tools masked with true so warning-collector package-manager queries report no upgrades from
/// the host; every backend declares its tools once, including managers masked on unsupported hosts.
pub static WITHHELD_HOST_PROGRAMS: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| withheld_programs(package_paths::all()));

fn withheld_programs(backends: &[package_paths::PackagePaths]) -> Vec<&'static str> {
    backends
        .iter()
        .flat_map(|paths| paths.programs)
        .filter(|program| program.withhold)
        .map(|program| program.path)
        .collect()
}

/// The environment variables by which a program finds a live desktop session.
/// None of them reaches a sealed test: each names something the seal has
/// removed, and a test that needs one sets its own.
pub const SESSION_VARIABLES: [&str; 22] = [
    "DBUS_SESSION_BUS_ADDRESS",
    "DBUS_SYSTEM_BUS_ADDRESS",
    "DESKTOP_SESSION",
    "DISPLAY",
    "GDK_BACKEND",
    "GNOME_DESKTOP_SESSION_ID",
    "GPG_AGENT_INFO",
    "PIPEWIRE_REMOTE",
    "PULSE_SERVER",
    "SESSION_MANAGER",
    "SSH_AUTH_SOCK",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "XAUTHORITY",
    "XDG_CONFIG_DIRS",
    "XDG_CURRENT_DESKTOP",
    "XDG_DATA_DIRS",
    "XDG_SEAT",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_ID",
    "XDG_SESSION_TYPE",
    "XDG_VTNR",
];

/// Runner-supplied variables (scripts/test_job_rust.py) kept across the seal, including scheduler
/// admission so child processes do not re-request admission and headless generation selection; all
/// other SEEDDESK_* and SEEDTERM_* vars are stripped as live-session state.
pub const RUNNER_VARIABLES: [&str; 8] = [
    "SEEDDESK_BUILD_ID",
    "SEEDDESK_APP_CATALOG_JSON",
    "SEEDDESK_APP_BUILD_ID",
    "SEEDDESK_SHARED_BUILD_ID",
    "SEEDDESK_HEADLESS_DESKTOP",
    "SEEDDESK_TEST_THEME_CANDIDATES",
    admission::ADMITTED_ENV,
    admission::LEASE_ENV,
];

/// Output-only directory for paint/window test frames (seeddesk_app_commons::frame_png, Mutator
/// frontend/headless/frames.rs), kept writable only under the checkout's .artifacts/. Gate jobs
/// (scripts/test_job_rust.py) never set it so acceptance runs cannot reach host paths.
pub const FRAME_DIRECTORY: &str = "SEEDDESK_APP_FRAME_DIR";

/// Output-only directory set by gate Rust test jobs for bounded failure evidence (see evidence),
/// kept writable only where created under the checkout's .artifacts/.
pub const FAILURE_EVIDENCE: &str = evidence::DIRECTORY;

/// The raw LLVM coverage profile path (`scripts/cargo.sh --rust-coverage-profile-dir`).
/// Its parent directory below the checkout's `.artifacts/` stays writable in sealed tests.
const COVERAGE_PROFILE: &str = "LLVM_PROFILE_FILE";

/// Must be the test's first statement; outer process spawns and relays a sealed child copy.
#[macro_export]
macro_rules! seal_test {
    (rust_toolchain) => {{
        fn sealed_test_marker() {}
        if !$crate::is_sealed() {
            $crate::run_sealed_with_rust_toolchain(&$crate::test_name(
                ::std::any::type_name_of_val(&sealed_test_marker),
            ));
            return;
        }
    }};
    (persistent_filesystem) => {{
        fn sealed_test_marker() {}
        if !$crate::is_sealed() {
            $crate::run_sealed_with_filesystem(&$crate::test_name(::std::any::type_name_of_val(
                &sealed_test_marker,
            )));
            return;
        }
    }};
    (network_tap) => {{
        fn sealed_test_marker() {}
        if !$crate::is_sealed() {
            $crate::run_sealed_with_network_tap(&$crate::test_name(::std::any::type_name_of_val(
                &sealed_test_marker,
            )));
            return;
        }
    }};
    () => {{
        fn sealed_test_marker() {}
        if !$crate::is_sealed() {
            $crate::run_sealed(
                &$crate::test_name(::std::any::type_name_of_val(&sealed_test_marker)),
                &[],
            );
            return;
        }
    }};
    (with $outside:expr) => {{
        fn sealed_test_marker() {}
        if !$crate::is_sealed() {
            let outside = $outside;
            $crate::run_sealed(
                &$crate::test_name(::std::any::type_name_of_val(&sealed_test_marker)),
                &outside.environment(),
            );
            return;
        }
    }};
}

/// The test's name as the harness knows it, from the type name of the
/// function [`seal_test!`] declares inside it: the path without its crate and
/// without that function.
#[doc(hidden)]
pub fn test_name(marker: &str) -> String {
    let path = marker
        .strip_suffix("::sealed_test_marker")
        .unwrap_or_else(|| panic!("{marker} is not a test's seal marker"));
    let (_crate, name) = path
        .split_once("::")
        .unwrap_or_else(|| panic!("{marker} names no test"));
    name.to_owned()
}

pub fn is_sealed() -> bool {
    let Some(outer) = std::env::var_os(SEALED_TEST_ENV) else {
        return false;
    };
    let outer = outer
        .to_str()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("{SEALED_TEST_ENV} names no user namespace: {outer:?}"));
    let own = user_namespace().expect("read this process's user namespace");
    assert_ne!(
        own, outer,
        "{SEALED_TEST_ENV} is set, but this process is in the user namespace it was sealed from"
    );
    true
}

pub fn assert_sealed(what: &str) {
    assert!(
        is_sealed(),
        "{what} runs only sealed off from the host: begin the test with \
         `seeddesk_test_seal::seal_test!()` (see crates/seeddesk-test-seal)"
    );
}

fn user_namespace() -> io::Result<u64> {
    Ok(std::fs::metadata("/proc/self/ns/user")?.ino())
}

/// The account's own home directory, as the account database names it — the
/// one a sealed test finds empty.
pub fn account_home() -> Option<PathBuf> {
    // SAFETY: getuid cannot fail; getpwuid_r writes only into the buffers it
    // is handed, and its result points into them.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let mut buffer = vec![0 as libc::c_char; 16 * 1024];
        let mut result = std::ptr::null_mut();
        let status = libc::getpwuid_r(
            libc::getuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        );
        if status != 0 || result.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        let home = CStr::from_ptr(entry.pw_dir);
        Some(PathBuf::from(OsStr::from_bytes(home.to_bytes())))
    }
}

/// First /run target of /etc/resolv.conf; left as an empty file so the agent sandbox's resolver
/// bind succeeds.
pub fn resolver_stand_in() -> Option<PathBuf> {
    let runtime = Path::new("/run");
    let mut pending = normal_components(Path::new("/etc/resolv.conf"));
    let mut resolved = PathBuf::from("/");
    let mut expansions = 0_u8;
    while let Some(component) = pending.pop_front() {
        resolved.push(component);
        let metadata = std::fs::symlink_metadata(&resolved).ok()?;
        if !metadata.file_type().is_symlink() {
            continue;
        }
        let link = std::fs::read_link(&resolved).ok()?;
        let mut expanded = if link.is_absolute() {
            link
        } else {
            resolved.parent()?.join(link)
        };
        for component in &pending {
            expanded.push(component);
        }
        let expanded = normalized(&expanded);
        if expanded.starts_with(runtime) {
            return Some(expanded);
        }
        expansions += 1;
        if expansions > 40 {
            return None;
        }
        pending = normal_components(&expanded);
        resolved = PathBuf::from("/");
    }
    None
}

fn normal_components(path: &Path) -> std::collections::VecDeque<OsString> {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(component) => Some(component.to_owned()),
            _ => None,
        })
        .collect()
}

fn normalized(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::from("/");
    for component in path.components() {
        match component {
            std::path::Component::Normal(component) => normalized.push(component),
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            _ => {}
        }
    }
    normalized
}

pub fn checkout() -> PathBuf {
    normalized(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// Host paths kept even under emptied home/tmp (checkout, exe dir, SEEDDESK_HEADLESS_DESKTOP,
/// LD_LIBRARY_PATH for Cargo's ~/.rustup libs, FRAME_DIRECTORY, FAILURE_EVIDENCE, and the scheduler
/// lease file). Must be read identically inside the sealed copy so nested-seal tests still find the
/// lease when Git state is under home and proof checks match exactly what was kept.
fn kept_paths(executable: &Path) -> Vec<PathBuf> {
    kept_paths_with(executable, &host_variable)
}

fn kept_paths_with(executable: &Path, variable: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut kept = vec![checkout()];
    kept.extend(executable.parent().map(Path::to_path_buf));
    if let Some(generation) = variable("SEEDDESK_HEADLESS_DESKTOP") {
        kept.extend(Path::new(&generation).parent().map(Path::to_path_buf));
    }
    if let Some(libraries) = variable("LD_LIBRARY_PATH") {
        kept.extend(std::env::split_paths(&libraries));
    }
    kept.extend(frame_directory(variable));
    kept.extend(
        variable(FAILURE_EVIDENCE)
            .map(PathBuf::from)
            .filter(|directory| evidence::acceptable(directory)),
    );
    kept.retain(|path| path.is_absolute() && path.is_dir());
    kept.extend(admission::lease_file().filter(|path| path.is_file()));
    kept
}

fn host_variable(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn frame_directory(variable: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let directory = PathBuf::from(variable(FRAME_DIRECTORY)?);
    Some(directory)
}

fn coverage_profile_directory(variable: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let profile = PathBuf::from(variable(COVERAGE_PROFILE)?);
    if !profile.is_absolute()
        || profile.as_os_str().as_bytes().ends_with(b"/")
        || profile
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    profile.parent().map(Path::to_path_buf)
}

/// Resolves directory strictly under root/.artifacts/ without .. or symlinks at or below
/// .artifacts/. Resolves only Cargo's relocatable checkout alias at root, requiring every component
/// from .artifacts/ down to exist as a real dir when must_exist is true.
fn checkout_artifact_directory(
    directory: &Path,
    root: &Path,
    must_exist: bool,
    label: &str,
) -> io::Result<PathBuf> {
    let refused = || {
        io::Error::other(format!(
            "{label} must name a directory below the checkout's .artifacts/"
        ))
    };
    if !directory.is_absolute()
        || directory
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(refused());
    }
    let root = root.canonicalize()?;
    let directory = normalized(directory);
    // Cargo's relocatable checkout alias and its real root name the same
    // artifacts. Resolve only the checkout alias; reject links below it.
    let named_artifacts = directory
        .ancestors()
        .find(|ancestor| {
            ancestor.file_name() == Some(std::ffi::OsStr::new(".artifacts"))
                && ancestor.parent().is_some_and(|checkout| {
                    (!checkout.starts_with(&root) || checkout == root)
                        && checkout.canonicalize().is_ok_and(|real| real == root)
                })
        })
        .ok_or_else(refused)?;
    let artifacts = root.join(".artifacts");
    let relative = directory
        .strip_prefix(named_artifacts)
        .map_err(|_| refused())?;
    if relative.as_os_str().is_empty() {
        return Err(refused());
    }
    let mut component = artifacts;
    for part in std::iter::once(None).chain(relative.components().map(Some)) {
        if let Some(part) = part {
            component.push(part);
        }
        match std::fs::symlink_metadata(&component) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(refused());
            }
            Ok(_) => {}
            Err(error) if !must_exist && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if must_exist && error.kind() == io::ErrorKind::NotFound => {
                return Err(refused());
            }
            Err(error) => return Err(error),
        }
    }
    Ok(root.join(".artifacts").join(relative))
}

/// Validated existing .artifacts/ output dirs (FRAME_DIRECTORY, FAILURE_EVIDENCE, COVERAGE_PROFILE)
/// kept writable even when checkout lies inside protected Git state.
fn writable_output_paths_with(
    checkout: &Path,
    variable: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(directory) = frame_directory(variable) {
        candidates.push((FRAME_DIRECTORY, directory));
    }
    if let Some(directory) = variable(FAILURE_EVIDENCE)
        .map(PathBuf::from)
        .filter(|directory| evidence::acceptable(directory))
    {
        candidates.push((FAILURE_EVIDENCE, directory));
    }
    if let Some(directory) = coverage_profile_directory(variable) {
        candidates.push((COVERAGE_PROFILE, directory));
    }
    let mut writable = Vec::new();
    for (label, directory) in candidates {
        if let Ok(real) = checkout_artifact_directory(&directory, checkout, true, label) {
            if !writable.contains(&real) {
                writable.push(real);
            }
        }
    }
    writable
}

/// Keep only a directory below this checkout's artifacts, never host state
/// or writable source. Reject symlink components before creating anything.
fn prepare_frame_directory(directory: Option<&Path>, root: &Path) -> io::Result<()> {
    let Some(directory) = directory else {
        return Ok(());
    };
    let target = checkout_artifact_directory(directory, root, false, FRAME_DIRECTORY)?;
    std::fs::create_dir_all(target)
}

/// A bounded readable name with a digest of the exact test and label. The
/// digest keeps labels distinct when punctuation maps to the same prefix.
pub fn frame_file_name(test: Option<&str>, label: &str) -> String {
    let test = match test {
        Some(name) if !name.is_empty() && name != "main" => name,
        _ => "frame",
    };
    // FNV-1a with explicit length framing is stable across compiler releases.
    // This digest distinguishes filenames; it is not a security identity.
    let mut digest = 0xcbf29ce484222325u64;
    for text in [test, label] {
        for byte in (text.len() as u64)
            .to_le_bytes()
            .into_iter()
            .chain(text.bytes())
        {
            digest = (digest ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }
    let part = |text: &str, limit: usize| {
        text.replace("::", ".")
            .chars()
            .take(limit)
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    format!("{}-{}-{:016x}.png", part(test, 96), part(label, 96), digest)
}

pub const SEALED_HOME: &str = "/tmp/sealed-home";

/// Env dirs under SEALED_HOME replacing outer /tmp homes that vanish on mount and avoiding binding
/// developer Cargo/rustup state; inherited cache descriptors also close before exec.
const SEALED_HOMES: [(&str, &str); 8] = [
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_CACHE_HOME", ".cache"),
    ("XDG_DATA_HOME", ".local/share"),
    ("XDG_STATE_HOME", ".local/state"),
    ("CLAUDE_CONFIG_DIR", ".claude"),
    ("CODEX_HOME", ".codex"),
    ("CARGO_HOME", ".cargo"),
    ("RUSTUP_HOME", ".rustup"),
];

/// Runs test name in a sealed copy with environment, relaying output and asserting only that test
/// ran and passed. Refuses unless running in a scheduler-admitted job and waits for memory
/// admission.
pub fn run_sealed(name: &str, environment: &[(&str, OsString)]) {
    admission::require_admission(name);
    prepare_frame_directory(frame_directory(&host_variable).as_deref(), &checkout())
        .unwrap_or_else(|error| panic!("keep the pictures' directory: {error}"));
    let executable = std::env::current_exe().expect("the test executable");
    let seal = Seal::plan(&executable).unwrap_or_else(|error| panic!("plan the seal: {error}"));
    run_planned(name, environment, &executable, seal);
}

const RUST_TOOLCHAIN_ENV: &str = "SEEDDESK_TEST_SEALED_RUST_TOOLCHAIN";
const RUST_TOOLCHAIN_NAME_ENV: &str = "SEEDDESK_TEST_SEALED_RUST_TOOLCHAIN_NAME";

/// One runner-selected installation: its immutable files and logical rustup name.
/// A compiler mount or cache alias need not have the release's directory name.
pub struct RustToolchain {
    pub directory: PathBuf,
    pub name: OsString,
}

fn runner_toolchain(home: &Path, selected: &str) -> io::Result<RustToolchain> {
    let invalid = || io::Error::other("the test runner must name one exact installed Rust release");
    let release = selected.split('-').next().unwrap_or_default();
    if release.split('.').count() != 3
        || release
            .split('.')
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
        || !selected
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(invalid());
    }
    let mut matches = std::fs::read_dir(home.join("toolchains"))?
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name == selected || name.starts_with(&format!("{selected}-")))
                && entry.path().join("bin/rustc").is_file()
                && entry.path().join("bin/rustfmt").is_file()
        })
        .map(|entry| {
            Ok(RustToolchain {
                directory: entry.path().canonicalize()?,
                name: entry.file_name(),
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    if matches.len() != 1 {
        return Err(invalid());
    }
    Ok(matches.remove(0))
}

/// Runs a sealed copy retaining only the immutable toolchain already selected
/// by rust_test_runtime. The runner protects that installation read-only.
#[doc(hidden)]
pub fn run_sealed_with_rust_toolchain(name: &str) {
    admission::require_admission(name);
    prepare_frame_directory(frame_directory(&host_variable).as_deref(), &checkout())
        .expect("keep the pictures' directory");
    let home = std::env::var_os("RUSTUP_HOME").expect("the test runner's private Rust home");
    let selected =
        std::env::var("RUSTUP_TOOLCHAIN").expect("the test runner's selected Rust release");
    let toolchain =
        runner_toolchain(Path::new(&home), &selected).expect("the runner's pinned toolchain");
    let executable = std::env::current_exe().expect("the test executable");
    let checkout = checkout();
    let mut kept = kept_paths(&executable);
    kept.push(toolchain.directory.clone());
    let writable = writable_output_paths_with(&checkout, &host_variable);
    let seal = Seal::plan_with_paths_and_writable(&checkout, &kept, &writable)
        .expect("plan the compiler test's seal");
    run_planned(
        name,
        &[
            (RUST_TOOLCHAIN_ENV, toolchain.directory.into_os_string()),
            (RUST_TOOLCHAIN_NAME_ENV, toolchain.name),
        ],
        &executable,
        seal,
    );
}

/// The read-only public compiler installation requested by
/// `seal_test!(rust_toolchain)`. Link it into a test-owned Rust home, never
/// restore the person's settings or credentials.
pub fn rust_toolchain() -> RustToolchain {
    assert_sealed("the retained test compiler");
    RustToolchain {
        directory: PathBuf::from(
            std::env::var_os(RUST_TOOLCHAIN_ENV).expect("seal_test!(rust_toolchain)"),
        ),
        name: std::env::var_os(RUST_TOOLCHAIN_NAME_ENV).expect("seal_test!(rust_toolchain)"),
    }
}

/// Runs a sealed copy that keeps `/dev/net/tun` and creates an isolated
/// `veth` uplink with a documentation IPv4 address and default route in its
/// own network namespace so `pasta` tests run without reaching the host.
/// Prefer `seal_test!(network_tap)`.
#[doc(hidden)]
pub fn run_sealed_with_network_tap(name: &str) {
    admission::require_admission(name);
    prepare_frame_directory(frame_directory(&host_variable).as_deref(), &checkout())
        .unwrap_or_else(|error| panic!("keep the pictures' directory: {error}"));
    let executable = std::env::current_exe().expect("the test executable");
    let mut seal = Seal::plan(&executable).unwrap_or_else(|error| panic!("plan the seal: {error}"));
    seal.network_tap = true;
    run_planned(name, &[], &executable, seal);
}

/// Runs a sealed copy with one fresh, runner-owned persistent filesystem.
/// Prefer `seal_test!(persistent_filesystem)`. The runner supervises resource
/// ceilings and removes the fixture after all owned descendants have ended.
#[doc(hidden)]
pub fn run_sealed_with_filesystem(name: &str) {
    admission::require_admission(name);
    let fixture = persistent::request()
        .unwrap_or_else(|error| panic!("request a filesystem fixture: {error}"));
    let executable = std::env::current_exe().expect("the test executable");
    let mut seal = Seal::plan(&executable).unwrap_or_else(|error| panic!("plan the seal: {error}"));
    let target = persistent::path().expect("the isolated filesystem fixture path");
    assert!(
        seal.emptied.iter().any(|emptied| target
            .starts_with(Path::new(OsStr::from_bytes(emptied.directory.as_bytes())))),
        "the fixture target must lie in an emptied directory"
    );
    seal.persistent = Some(fixture);
    run_planned(
        name,
        &[(persistent::PATH_ENV, target.into_os_string())],
        &executable,
        seal,
    );
}

/// The fresh persistent directory requested with `seal_test!(persistent_filesystem)`.
/// It is bound only into this copy's emptied account home; caller and owned
/// helpers see its real mountinfo and fdinfo. No live user directory is used.
pub fn persistent_filesystem() -> PathBuf {
    assert_sealed("a persistent filesystem fixture");
    let target = persistent::path().expect("the isolated filesystem fixture path");
    assert_eq!(
        std::env::var_os(persistent::PATH_ENV),
        Some(target.clone().into_os_string()),
        "begin this test with seal_test!(persistent_filesystem)"
    );
    target
}

fn run_planned(name: &str, environment: &[(&str, OsString)], executable: &Path, seal: Seal) {
    let copy = run_copy(name, environment, executable, seal);
    assert!(
        copy.passed(),
        "the sealed copy of {name} {}: {}",
        describe(copy.status),
        copy.summary.as_deref().unwrap_or("it reported no result")
    );
}

/// Runs name expecting failure, redirecting evidence to a .artifacts/ dir instead of the job run's
/// own so fixture self-tests leave the job's evidence dir empty; returns the last 1 MiB of relayed
/// stderr.
#[doc(hidden)]
pub fn run_sealed_expecting_failure(name: &str, evidence: &Path) -> String {
    admission::require_admission(name);
    assert!(
        evidence::acceptable(evidence) && evidence.is_dir(),
        "{} is no existing directory below an .artifacts/",
        evidence.display()
    );
    let executable = std::env::current_exe().expect("the test executable");
    let named = evidence.as_os_str().to_owned();
    let checkout = checkout();
    let variable = |variable: &str| {
        if variable == FAILURE_EVIDENCE {
            Some(named.clone())
        } else {
            host_variable(variable)
        }
    };
    let kept = kept_paths_with(&executable, &variable);
    let writable = writable_output_paths_with(&checkout, &variable);
    let seal = Seal::plan_with_paths_and_writable(&checkout, &kept, &writable)
        .unwrap_or_else(|error| panic!("plan the seal: {error}"));
    let copy = run_copy(name, &[(FAILURE_EVIDENCE, named)], &executable, seal);
    assert!(
        !copy.status.success()
            && copy
                .summary
                .as_deref()
                .is_some_and(|line| line.starts_with("test result: FAILED. 0 passed; 1 failed")),
        "the sealed copy of {name} was expected to fail, but {}: {}",
        describe(copy.status),
        copy.summary.as_deref().unwrap_or("it reported no result")
    );
    copy.errors
}

struct Copy {
    status: ExitStatus,
    summary: Option<String>,
    errors: String,
}

impl Copy {
    fn passed(&self) -> bool {
        self.status.success()
            && self
                .summary
                .as_deref()
                .is_some_and(|line| line.starts_with("test result: ok. 1 passed; 0 failed"))
    }
}

fn run_copy(name: &str, environment: &[(&str, OsString)], executable: &Path, seal: Seal) -> Copy {
    let home = Path::new(SEALED_HOME);
    let mut command = Command::new(executable);
    command
        .args(["--exact", name, "--include-ignored", "--nocapture"])
        .args(["--test-threads=1", "--color=never"])
        .env_clear()
        .envs(sealed_environment(std::env::vars_os()))
        .env("HOME", home)
        // The runner's per-test temporary directory lies in the host's
        // `/tmp`, which the copy does not see; the copy's own is private.
        .env("TMPDIR", "/tmp")
        .env("TMP", "/tmp")
        .env("TEMP", "/tmp")
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", seal.uid))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            SEALED_TEST_ENV,
            user_namespace()
                .expect("read this process's user namespace")
                .to_string(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (variable, relative) in SEALED_HOMES {
        command.env(variable, home.join(relative));
    }
    for (variable, value) in environment {
        command.env(variable, value);
    }
    // SAFETY: `enter` runs between fork and exec, and makes only
    // async-signal-safe system calls on memory prepared before the fork.
    unsafe {
        command.pre_exec(move || seal.enter());
    }
    // Held until the copy has ended, whichever way this test ends.
    let ticket = admission::admit_copy(name);
    let mut child = command.spawn().unwrap_or_else(|error| {
        panic!("start the sealed copy of {name} (this machine must allow user namespaces): {error}")
    });
    ticket.started(child.id());
    let stdout = child.stdout.take().expect("the sealed copy's output");
    let stderr = child.stderr.take().expect("the sealed copy's errors");
    // Relayed through the harness's own printing, so the outer test captures
    // it exactly as it would have captured the test's.
    let errors = std::thread::spawn(move || relay(stderr, false));
    let (summary, _) = relay(stdout, true);
    let status = child.wait().expect("wait for the sealed copy");
    let errors = errors.join().map(|(_, errors)| errors).unwrap_or_default();
    drop(ticket);
    Copy {
        status,
        summary,
        errors,
    }
}

const RELAYED_ERRORS: usize = 1024 * 1024;

fn relay(stream: impl Read, standard_output: bool) -> (Option<String>, String) {
    let mut summary = None;
    let mut relayed = std::collections::VecDeque::new();
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => {
                let relayed = Vec::from(relayed);
                return (summary, String::from_utf8_lossy(&relayed).into_owned());
            }
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        if text.starts_with("test result: ") {
            summary = Some(text.trim_end().to_owned());
        }
        if standard_output {
            print!("{text}");
        } else {
            eprint!("{text}");
        }
        if !standard_output {
            relayed.extend(line.iter().copied());
            let excess = relayed.len().saturating_sub(RELAYED_ERRORS);
            relayed.drain(..excess);
        }
    }
}

fn describe(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(0), _) => "exited without passing".to_owned(),
        (Some(code), _) => format!("failed with exit status {code}"),
        (None, Some(signal)) => format!("was killed by signal {signal}"),
        _ => "ended".to_owned(),
    }
}

fn sealed_environment(
    outer: impl Iterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    outer
        .filter(|(name, _)| {
            let Some(name) = name.to_str() else {
                return false;
            };
            if SESSION_VARIABLES.contains(&name) || name == SEALED_TEST_ENV {
                return false;
            }
            if name.starts_with("SEEDDESK_") || name.starts_with("SEEDTERM_") {
                return RUNNER_VARIABLES.contains(&name)
                    || name == FRAME_DIRECTORY
                    || name == FAILURE_EVIDENCE;
            }
            // The keyboard layout libxkbcommon falls back to and where it
            // reads layouts from, and a repository or configuration Git
            // would be pointed at.
            if name.starts_with("XKB_") || name.starts_with("GIT_") {
                return false;
            }
            true
        })
        .collect()
}

/// Everything the sealed copy's setup needs, prepared before the fork: the
/// child may only make async-signal-safe calls, so it allocates nothing.
struct Seal {
    /// The test process that seals the copy, which the copy dies with.
    outer: libc::pid_t,
    uid: u32,
    uid_map: Vec<u8>,
    gid_map: Vec<u8>,
    working_directory: CString,
    checkout: CString,
    repository: repository::Repository,
    emptied: Vec<Emptied<CString>>,
    /// The sealed home and the directories below it, created in `/tmp`.
    home: Vec<CString>,
    runtime: [CString; 3],
    /// The directories and the empty file that stand for the resolver
    /// configuration `/etc/resolv.conf` reaches below `/run`.
    resolver: Option<(Vec<CString>, CString)>,
    /// An enclosing Mutator sandbox's native Git, restored over its adapter
    /// before the `/run` pin is hidden. Ordinary hosts need no override.
    native_git: Option<CString>,
    devices: Vec<(CString, CString)>,
    withheld: Vec<CString>,
    quiet: Option<CString>,
    answered: Vec<CString>,
    persistent: Option<persistent::Fixture>,
    /// Opt-in network tap mode: binds `/dev/net/tun` into the sealed `/dev`
    /// and sets up an isolated `veth` uplink with an IPv4 default route inside
    /// the seal's own network namespace.
    network_tap: bool,
}

struct Emptied<P> {
    /// The directory's real path, which is emptied.
    directory: P,
    options: &'static CStr,
    /// Every directory the kept paths pass through below it, outermost first.
    directories: Vec<P>,
    /// Where each kept file is bound, created empty first to be bound over.
    files: Vec<P>,
    /// Each kept path: where it is found, and where it is bound in the
    /// emptied directory.
    bindings: Vec<(P, P)>,
}

const MOST_KEPT: usize = 16;

/// How many directories a sealed test empties but for what it keeps: the
/// account's home, `/tmp` and `/var/tmp`.
const MOST_EMPTIED: usize = 3;

const VARIABLE_TEMPORARY: &str = "/var/tmp";

const DEVICES: [&str; 6] = ["null", "zero", "full", "random", "urandom", "tty"];

const OPEN_TREE_CLONE: libc::c_uint = 1;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 4;

impl Seal {
    fn plan(executable: &Path) -> io::Result<Self> {
        let checkout = checkout();
        let kept = kept_paths(executable);
        let writable = writable_output_paths_with(&checkout, &host_variable);
        Self::plan_with_paths_and_writable(&checkout, &kept, &writable)
    }

    #[cfg(test)]
    fn plan_with_paths(checkout: &Path, kept: &[PathBuf]) -> io::Result<Self> {
        let writable = writable_output_paths_with(checkout, &host_variable);
        Self::plan_with_paths_and_writable(checkout, kept, &writable)
    }

    fn plan_with_paths_and_writable(
        checkout: &Path,
        kept: &[PathBuf],
        writable: &[PathBuf],
    ) -> io::Result<Self> {
        let c = path_cstring;
        // SAFETY: neither call can fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let working_directory = c(&std::env::current_dir()?)?;
        let repository = repository::Repository::plan(checkout, kept, writable)?;
        let mut emptied = Vec::new();
        if let Some(home) = account_home() {
            emptied.extend(Self::plan_emptied(&home, c"mode=0700", kept)?);
        }
        let temporary =
            Self::plan_emptied(Path::new("/tmp"), c"mode=1777", kept)?.ok_or_else(|| {
                io::Error::other(
                    "a sealed test runs from /tmp itself, which it empties; \
                     put what it runs from in a directory of its own below /tmp",
                )
            })?;
        emptied.push(temporary);
        // The persistent temporary directory every program on the machine
        // shares, emptied like `/tmp`; a machine without one has none to
        // empty.
        emptied.extend(Self::plan_emptied(
            Path::new(VARIABLE_TEMPORARY),
            c"mode=1777",
            kept,
        )?);
        let emptied = emptied
            .into_iter()
            .map(Emptied::into_cstrings)
            .collect::<io::Result<_>>()?;
        let sealed_home = Path::new(SEALED_HOME);
        let mut home = vec![c(sealed_home)?];
        for (_, relative) in SEALED_HOMES {
            let mut directory = sealed_home.to_path_buf();
            for component in Path::new(relative).components() {
                directory.push(component);
                let directory = c(&directory)?;
                if !home.contains(&directory) {
                    home.push(directory);
                }
            }
        }
        let user = Path::new("/run/user");
        let runtime = [
            c(Path::new("/run"))?,
            c(user)?,
            c(&user.join(uid.to_string()))?,
        ];
        let resolver = match resolver_stand_in() {
            Some(file) => {
                let mut directories = Vec::new();
                let mut directory = PathBuf::from("/run");
                let relative = file
                    .parent()
                    .and_then(|parent| parent.strip_prefix("/run").ok())
                    .unwrap_or(Path::new(""));
                for component in relative.components() {
                    directory.push(component);
                    directories.push(c(&directory)?);
                }
                Some((directories, c(&file)?))
            }
            None => None,
        };
        let native_git = Path::new("/run/seeddesk-native-git");
        let native_git = native_git.is_file().then(|| c(native_git)).transpose()?;
        let devices = DEVICES
            .iter()
            .map(|name| Path::new("/dev").join(name))
            .filter(|path| path.exists())
            .map(|path| Ok((c(&path)?, c(&path)?)))
            .collect::<io::Result<_>>()?;
        let withheld = WITHHELD_HOST_DIRECTORIES
            .iter()
            .map(Path::new)
            .filter(|path| path.is_dir())
            .map(c)
            .collect::<io::Result<_>>()?;
        let quiet = ["/usr/bin/true", "/bin/true"]
            .into_iter()
            .map(Path::new)
            .find(|path| path.is_file())
            .map(c)
            .transpose()?;
        let answered: Vec<CString> = WITHHELD_HOST_PROGRAMS
            .iter()
            .map(Path::new)
            .filter(|path| path.is_file())
            .map(c)
            .collect::<io::Result<_>>()?;
        if !answered.is_empty() && quiet.is_none() {
            return Err(io::Error::other(
                "this machine has no `true` to stand over the host programs a sealed test must not ask",
            ));
        }
        Ok(Self {
            // SAFETY: getpid cannot fail.
            outer: unsafe { libc::getpid() },
            uid,
            uid_map: format!("{uid} {uid} 1\n").into_bytes(),
            gid_map: format!("{gid} {gid} 1\n").into_bytes(),
            working_directory,
            checkout: c(checkout)?,
            repository,
            emptied,
            home,
            runtime,
            resolver,
            native_git,
            devices,
            withheld,
            quiet,
            answered,
            persistent: None,
            network_tap: false,
        })
    }

    /// Plans kept subpaths under directory at both their test-named and canonical paths; returns
    /// None if a kept path contains directory itself, requiring it to stay unemptied.
    fn plan_emptied(
        directory: &Path,
        options: &'static CStr,
        kept: &[PathBuf],
    ) -> io::Result<Option<Emptied<PathBuf>>> {
        if directory == Path::new("/") || !directory.is_dir() {
            return Ok(None);
        }
        let real_directory = directory.canonicalize()?;
        // (where it is found, where it is bound in the emptied directory)
        let mut bindings: Vec<(PathBuf, PathBuf)> = Vec::new();
        for path in kept {
            let real = path.canonicalize()?;
            for spelling in [path, &real] {
                if directory.starts_with(spelling) || real_directory.starts_with(spelling) {
                    return Ok(None);
                }
                let relative = spelling
                    .strip_prefix(directory)
                    .or_else(|_| spelling.strip_prefix(&real_directory));
                let Ok(relative) = relative else {
                    continue;
                };
                if relative
                    .components()
                    .any(|component| !matches!(component, std::path::Component::Normal(_)))
                {
                    return Err(io::Error::other(format!(
                        "{} cannot be kept below the emptied {}",
                        spelling.display(),
                        directory.display()
                    )));
                }
                let target = real_directory.join(relative);
                if !bindings.iter().any(|(_, bound)| bound == &target) {
                    bindings.push((real.clone(), target));
                }
            }
        }
        // A path inside another kept one comes with it.
        let outermost = bindings
            .iter()
            .filter(|(_, target)| {
                !bindings
                    .iter()
                    .any(|(_, other)| other != target && target.starts_with(other))
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut directories = Vec::new();
        let mut files = Vec::new();
        for (source, target) in &outermost {
            let mut below = real_directory.clone();
            let relative = target
                .strip_prefix(&real_directory)
                .unwrap_or(Path::new(""));
            for component in relative.components() {
                below.push(component);
                if below == *target && !source.is_dir() {
                    files.push(below.clone());
                } else if !directories.contains(&below) {
                    directories.push(below.clone());
                }
            }
        }
        Ok(Some(Emptied {
            directory: real_directory,
            options,
            directories,
            files,
            bindings: outermost,
        }))
    }

    /// Sets up namespaces in pre_exec, forks PID-1 reaper (which mounts the seal, forks the test
    /// copy, reaps orphans, and exits with test status to kill the PID namespace), and stays
    /// outside to relay exit status; all three use die_with_parent so killing the test kills the
    /// whole tree.
    fn enter(&self) -> io::Result<()> {
        // SAFETY: every call below is an async-signal-safe system call on
        // memory prepared before the fork; the forks leave processes that do
        // likewise until they exec or exit.
        unsafe {
            die_with_parent()?;
            if libc::getppid() != self.outer {
                libc::_exit(125);
            }
            if libc::unshare(
                libc::CLONE_NEWUSER
                    | libc::CLONE_NEWNS
                    | libc::CLONE_NEWNET
                    | libc::CLONE_NEWPID
                    | libc::CLONE_NEWIPC,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            write_process_file(c"/proc/self/setgroups", b"deny")?;
            write_process_file(c"/proc/self/uid_map", &self.uid_map)?;
            write_process_file(c"/proc/self/gid_map", &self.gid_map)?;
            let reaper = libc::fork();
            if reaper < 0 {
                return Err(io::Error::last_os_error());
            }
            if reaper > 0 {
                close_inherited();
                libc::_exit(exit_code_of(wait_for(reaper)));
            }
            die_with_parent()?;
            self.mount()?;
            bring_up_loopback()?;
            if self.network_tap {
                bring_up_network_tap_uplink()?;
            }
            // Setup is finished. The reaper only waits from here, and must be
            // observable by the unprivileged test and generation it starts.
            reaper::drop_capabilities()?;
            let test = libc::fork();
            if test < 0 {
                return Err(io::Error::last_os_error());
            }
            if test > 0 {
                close_inherited();
                loop {
                    let mut status = 0;
                    let reaped = libc::waitpid(-1, &mut status, 0);
                    if reaped == test {
                        libc::_exit(exit_code_of(status));
                    }
                    if reaped < 0 && *libc::__errno_location() != libc::EINTR {
                        libc::_exit(125);
                    }
                }
            }
            die_with_parent()?;
            if libc::getppid() != 1 {
                libc::_exit(125);
            }
            Ok(())
        }
    }

    /// Mounts the sealed view of the filesystem. Runs as the PID namespace's
    /// first process, which is the one its `/proc` must be mounted from.
    unsafe fn mount(&self) -> io::Result<()> {
        unsafe {
            check(libc::mount(
                std::ptr::null(),
                c"/".as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            ))?;
            // The inherited Git adapter delegates to a pin below /run. Bind
            // that executable at Git's standard location before hiding the
            // pin; retaining /run itself would expose session rendezvous.
            // A nested seal sees native Git already and has no pin to keep.
            if let Some(native) = &self.native_git {
                check(libc::mount(
                    native.as_ptr(),
                    c"/usr/bin/git".as_ptr(),
                    std::ptr::null(),
                    libc::MS_BIND,
                    std::ptr::null(),
                ))?;
            }
            // Protect Git state before cloning kept checkouts: every spelling
            // rebound below a home or temporary directory inherits the same
            // protected submounts instead of another writable view of Git.
            self.repository.mount()?;
            // Clone what is kept of the emptied directories and of `/dev`
            // before any of them is covered.
            let mut kept = [[-1; MOST_KEPT]; MOST_EMPTIED];
            if self.emptied.len() > kept.len() {
                return Err(io::Error::other("too many directories to empty"));
            }
            for (slots, emptied) in kept.iter_mut().zip(&self.emptied) {
                for (slot, (source, _)) in slots.iter_mut().zip(&emptied.bindings) {
                    *slot = clone_tree(source)?;
                }
            }
            let mut devices = [-1; DEVICES.len()];
            for (slot, (source, _)) in devices.iter_mut().zip(&self.devices) {
                *slot = clone_tree(source)?;
            }
            let network_tap_device = if self.network_tap {
                Some(clone_tree(c"/dev/net/tun")?)
            } else {
                None
            };
            check(libc::mount(
                c"proc".as_ptr(),
                c"/proc".as_ptr(),
                c"proc".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                std::ptr::null(),
            ))?;
            check(libc::mount(
                c"sysfs".as_ptr(),
                c"/sys".as_ptr(),
                c"sysfs".as_ptr(),
                libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                std::ptr::null(),
            ))?;

            let [run, user, runtime] = &self.runtime;
            empty(run, c"mode=0755")?;
            make_directory(user, 0o755)?;
            make_directory(runtime, 0o700)?;
            if let Some((directories, file)) = &self.resolver {
                for directory in directories {
                    make_directory(directory, 0o755)?;
                }
                create_file(file)?;
            }

            empty(c"/dev", c"mode=0755")?;
            for (tree, (_, target)) in devices.iter().zip(&self.devices) {
                create_file(target)?;
                attach_tree(*tree, target)?;
            }
            if let Some(tun) = network_tap_device {
                make_directory(c"/dev/net", 0o755)?;
                create_file(c"/dev/net/tun")?;
                attach_tree(tun, c"/dev/net/tun")?;
            }
            make_directory(c"/dev/pts", 0o755)?;
            check(libc::mount(
                c"devpts".as_ptr(),
                c"/dev/pts".as_ptr(),
                c"devpts".as_ptr(),
                libc::MS_NOSUID | libc::MS_NOEXEC,
                c"newinstance,ptmxmode=0666,mode=620".as_ptr().cast(),
            ))?;
            make_directory(c"/dev/shm", 0o1777)?;
            empty(c"/dev/shm", c"mode=1777")?;
            // descriptor-path: in-process the sealed /dev's standard links,
            // which every process resolves in its own table
            for (target, link) in [
                (c"pts/ptmx", c"/dev/ptmx"),
                (c"/proc/self/fd", c"/dev/fd"),
                (c"/proc/self/fd/0", c"/dev/stdin"),
                (c"/proc/self/fd/1", c"/dev/stdout"),
                (c"/proc/self/fd/2", c"/dev/stderr"),
            ] {
                check(libc::symlink(target.as_ptr(), link.as_ptr()))?;
            }

            for (trees, emptied) in kept.iter().zip(&self.emptied) {
                empty(&emptied.directory, emptied.options)?;
                for directory in &emptied.directories {
                    make_directory(directory, 0o755)?;
                }
                for file in &emptied.files {
                    create_file(file)?;
                }
                for (tree, (_, target)) in trees.iter().zip(&emptied.bindings) {
                    attach_tree(*tree, target)?;
                }
            }
            for directory in &self.home {
                make_directory(directory, 0o700)?;
            }
            if let Some(fixture) = &self.persistent {
                use std::os::fd::AsRawFd;
                make_directory(&fixture.target, 0o700)?;
                if libc::fcntl(fixture.tree.as_raw_fd(), libc::F_GETFD) < 0 {
                    return Err(io::Error::last_os_error());
                }
                // The runtime sent a detached copy of only the exact fresh
                // directory. Attach that held mount directly: cloning a
                // directory FD from its earlier namespace would be refused.
                // No allocation parent or checkout spelling becomes writable.
                if libc::syscall(
                    libc::SYS_move_mount,
                    fixture.tree.as_raw_fd(),
                    c"".as_ptr(),
                    libc::AT_FDCWD,
                    fixture.target.as_ptr(),
                    MOVE_MOUNT_F_EMPTY_PATH,
                ) < 0
                {
                    let error = io::Error::last_os_error();
                    let context =
                        b"attach the owned persistent filesystem into the sealed home failed\n";
                    libc::write(2, context.as_ptr().cast(), context.len());
                    return Err(error);
                }
                // An opt-in filesystem fixture is small: the kernel limits
                // every regular file, inherited by every owned helper. The
                // runner additionally supervises aggregate lengths/entries.
                let mut limits: libc::rlimit = std::mem::zeroed();
                check(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limits))?;
                limits.rlim_cur = limits.rlim_cur.min(persistent::MAX_FILE_BYTES);
                limits.rlim_max = limits.rlim_max.min(persistent::MAX_FILE_BYTES);
                check(libc::setrlimit(libc::RLIMIT_FSIZE, &limits))?;
            }
            for directory in &self.withheld {
                empty(directory, c"mode=0755")?;
            }
            if let Some(quiet) = &self.quiet {
                for program in &self.answered {
                    check(libc::mount(
                        quiet.as_ptr(),
                        program.as_ptr(),
                        std::ptr::null(),
                        libc::MS_BIND,
                        std::ptr::null(),
                    ))?;
                }
            }
            // Resolve the working directory again, through what is now
            // mounted where it was; one the seal emptied away leaves the
            // test in its checkout.
            if libc::chdir(self.working_directory.as_ptr()) != 0 {
                check(libc::chdir(self.checkout.as_ptr()))?;
            }
            Ok(())
        }
    }
}

fn path_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path holds a NUL"))
}

impl Emptied<PathBuf> {
    fn into_cstrings(self) -> io::Result<Emptied<CString>> {
        if self.bindings.len() > MOST_KEPT {
            return Err(io::Error::other(format!(
                "a sealed test keeps more than {MOST_KEPT} paths below {}",
                self.directory.display()
            )));
        }
        Ok(Emptied {
            directory: path_cstring(&self.directory)?,
            options: self.options,
            directories: self
                .directories
                .iter()
                .map(|path| path_cstring(path))
                .collect::<io::Result<_>>()?,
            files: self
                .files
                .iter()
                .map(|path| path_cstring(path))
                .collect::<io::Result<_>>()?,
            bindings: self
                .bindings
                .iter()
                .map(|(source, target)| Ok((path_cstring(source)?, path_cstring(target)?)))
                .collect::<io::Result<_>>()?,
        })
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Mounts an empty tmpfs over `directory`.
unsafe fn empty(directory: &CStr, options: &CStr) -> io::Result<()> {
    // SAFETY: both are valid C strings.
    check(unsafe {
        libc::mount(
            c"none".as_ptr(),
            directory.as_ptr(),
            c"tmpfs".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            options.as_ptr().cast(),
        )
    })
}

/// Creates an empty file at `path`.
unsafe fn create_file(path: &CStr) -> io::Result<()> {
    // SAFETY: `path` is a valid C string and the descriptor is closed.
    unsafe {
        let file = libc::open(
            path.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_CLOEXEC,
            0o644,
        );
        if file < 0 {
            return Err(io::Error::last_os_error());
        }
        libc::close(file);
    }
    Ok(())
}

unsafe fn make_directory(directory: &CStr, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: `directory` is a valid C string.
    unsafe {
        if libc::mkdir(directory.as_ptr(), mode) != 0 && *libc::__errno_location() != libc::EEXIST {
            return Err(io::Error::last_os_error());
        }
        // The umask narrowed the mode; say it exactly.
        check(libc::chmod(directory.as_ptr(), mode))
    }
}

/// A detached copy of the mount tree at `path`, to attach elsewhere later.
unsafe fn clone_tree(path: &CStr) -> io::Result<libc::c_int> {
    // SAFETY: `path` is a valid C string.
    let tree = unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            libc::AT_FDCWD,
            path.as_ptr(),
            OPEN_TREE_CLONE | libc::O_CLOEXEC as libc::c_uint | libc::AT_RECURSIVE as libc::c_uint,
        )
    };
    if tree < 0 {
        return Err(io::Error::last_os_error());
    }
    libc::c_int::try_from(tree).map_err(|_| io::Error::other("a descriptor out of range"))
}

unsafe fn attach_tree(tree: libc::c_int, target: &CStr) -> io::Result<()> {
    // SAFETY: `tree` is a descriptor `clone_tree` returned and `target` a
    // valid C string.
    let result = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree,
            c"".as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH,
        )
    };
    // SAFETY: the descriptor is ours and no longer needed.
    unsafe { libc::close(tree) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Brings the network namespace's loopback interface up.
unsafe fn bring_up_loopback() -> io::Result<()> {
    // SAFETY: `lo` is a valid interface name in the current network namespace.
    unsafe { bring_up_interface(c"lo") }
}

/// Brings `name` up in the current network namespace, preserving existing flags.
unsafe fn bring_up_interface(name: &CStr) -> io::Result<()> {
    // SAFETY: `socket` is closed on every path and `request` is initialized
    // with a valid NUL-terminated interface name.
    unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if socket < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut request: libc::ifreq = std::mem::zeroed();
        for (slot, byte) in request.ifr_name.iter_mut().zip(name.to_bytes_with_nul()) {
            *slot = *byte as libc::c_char;
        }
        if libc::ioctl(socket, libc::SIOCGIFFLAGS, &mut request) < 0 {
            let error = io::Error::last_os_error();
            libc::close(socket);
            return Err(error);
        }
        request.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        let result = libc::ioctl(socket, libc::SIOCSIFFLAGS, &request);
        let error = io::Error::last_os_error();
        libc::close(socket);
        if result < 0 {
            return Err(error);
        }
    }
    Ok(())
}

/// Looks up `name`'s kernel interface index via `SIOCGIFINDEX` (async-signal-safe).
unsafe fn interface_index(name: &CStr) -> io::Result<u32> {
    // SAFETY: `socket` is closed on every path and `request` carries a valid
    // NUL-terminated interface name.
    unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if socket < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut request: libc::ifreq = std::mem::zeroed();
        for (slot, byte) in request.ifr_name.iter_mut().zip(name.to_bytes_with_nul()) {
            *slot = *byte as libc::c_char;
        }
        let result = libc::ioctl(socket, libc::SIOCGIFINDEX, &mut request);
        let error = io::Error::last_os_error();
        libc::close(socket);
        if result < 0 {
            return Err(error);
        }
        u32::try_from(request.ifr_ifru.ifru_ifindex)
            .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
    }
}

const NETWORK_TAP_INTERFACE: &CStr = c"seal0";
const NETWORK_TAP_PEER: &CStr = c"seal0p";
/// RFC 5737 TEST-NET-3 documentation network configured on `seal0` for
/// `seal_test!(network_tap)`. Leaves TEST-NET-1 (`192.0.2.0/24`) and
/// TEST-NET-2 (`198.51.100.0/24`) free for refusal tests.
const NETWORK_TAP_ADDRESS: [u8; 4] = std::net::Ipv4Addr::new(203, 0, 113, 1).octets();
const NETWORK_TAP_PREFIX_LEN: u8 = 24;
const NETWORK_TAP_GATEWAY: [u8; 4] = std::net::Ipv4Addr::new(203, 0, 113, 254).octets();

/// Stack-only netlink message builder safe to use in `pre_exec` without heap allocation.
struct NetlinkBuf {
    bytes: [u8; 512],
    len: usize,
}

impl NetlinkBuf {
    fn new() -> Self {
        Self {
            bytes: [0; 512],
            len: 0,
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    fn push(&mut self, data: &[u8]) -> io::Result<()> {
        let end = self
            .len
            .checked_add(data.len())
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EMSGSIZE))?;
        self.bytes[self.len..end].copy_from_slice(data);
        self.len = end;
        Ok(())
    }

    fn pad4(&mut self) -> io::Result<()> {
        let aligned = (self.len + 3) & !3;
        if aligned > self.bytes.len() {
            return Err(io::Error::from_raw_os_error(libc::EMSGSIZE));
        }
        self.bytes[self.len..aligned].fill(0);
        self.len = aligned;
        Ok(())
    }

    fn push_attr(&mut self, kind: u16, value: &[u8]) -> io::Result<()> {
        let attr_len = u16::try_from(4 + value.len())
            .map_err(|_| io::Error::from_raw_os_error(libc::EMSGSIZE))?;
        self.push(&attr_len.to_ne_bytes())?;
        self.push(&kind.to_ne_bytes())?;
        self.push(value)?;
        self.pad4()
    }

    fn push_attr_block(
        &mut self,
        kind: u16,
        fill: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<()> {
        let start = self.len;
        self.push(&[0; 4])?;
        fill(self)?;
        let attr_len = u16::try_from(self.len - start)
            .map_err(|_| io::Error::from_raw_os_error(libc::EMSGSIZE))?;
        self.bytes[start..start + 2].copy_from_slice(&attr_len.to_ne_bytes());
        self.bytes[start + 2..start + 4].copy_from_slice(&kind.to_ne_bytes());
        self.pad4()
    }

    fn push_nested(
        &mut self,
        kind: u16,
        fill: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<()> {
        self.push_attr_block(kind | libc::NLA_F_NESTED as u16, fill)
    }

    fn message(
        kind: u16,
        flags: u16,
        sequence: u32,
        fill: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut buf = Self::new();
        buf.push(&0_u32.to_ne_bytes())?;
        buf.push(&kind.to_ne_bytes())?;
        buf.push(&flags.to_ne_bytes())?;
        buf.push(&sequence.to_ne_bytes())?;
        buf.push(&0_u32.to_ne_bytes())?;
        fill(&mut buf)?;
        let total =
            u32::try_from(buf.len).map_err(|_| io::Error::from_raw_os_error(libc::EMSGSIZE))?;
        buf.bytes[0..4].copy_from_slice(&total.to_ne_bytes());
        Ok(buf)
    }
}

unsafe fn netlink_send_ack(socket: libc::c_int, message: &[u8], sequence: u32) -> io::Result<()> {
    // SAFETY: an all-zero sockaddr_nl with AF_NETLINK addresses the kernel;
    // message and ack buffers are valid stack slices for the duration of the syscalls.
    unsafe {
        let mut kernel: libc::sockaddr_nl = std::mem::zeroed();
        kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        loop {
            let sent = libc::sendto(
                socket,
                message.as_ptr().cast(),
                message.len(),
                0,
                std::ptr::from_ref(&kernel).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            );
            if sent >= 0 {
                if sent as usize != message.len() {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        let mut reply = [0_u8; 4096];
        loop {
            let read = libc::recv(socket, reply.as_mut_ptr().cast(), reply.len(), 0);
            if read < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if read == 0 {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            let mut slice = &reply[..read as usize];
            while slice.len() >= 16 {
                let length = u32::from_ne_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
                if length < 16 || length > slice.len() {
                    return Err(io::Error::from_raw_os_error(libc::EPROTO));
                }
                let kind = u16::from_ne_bytes([slice[4], slice[5]]);
                let seq = u32::from_ne_bytes([slice[8], slice[9], slice[10], slice[11]]);
                if i32::from(kind) == libc::NLMSG_ERROR && seq == sequence {
                    if length < 20 {
                        return Err(io::Error::from_raw_os_error(libc::EPROTO));
                    }
                    let code = i32::from_ne_bytes([slice[16], slice[17], slice[18], slice[19]]);
                    return if code == 0 {
                        Ok(())
                    } else {
                        Err(io::Error::from_raw_os_error(-code))
                    };
                }
                let step = ((length + 3) & !3).min(slice.len());
                slice = &slice[step..];
            }
        }
    }
}

/// Creates a private `veth` pair (`seal0` <-> `seal0p`) inside the seal's own
/// network namespace, brings both ends up so `seal0` has carrier, assigns
/// `203.0.113.1/24` to `seal0`, and installs an IPv4 default route via
/// `203.0.113.254` in `RT_TABLE_MAIN`. Uses `veth` rather than `dummy` so
/// hosts without the `dummy` kernel module still succeed.
unsafe fn bring_up_network_tap_uplink() -> io::Result<()> {
    // From `linux/if_link.h` and `linux/veth.h`.
    const IFLA_IFNAME: u16 = 3;
    const IFLA_LINKINFO: u16 = 18;
    const IFLA_INFO_KIND: u16 = 1;
    const IFLA_INFO_DATA: u16 = 2;
    const VETH_INFO_PEER: u16 = 1;

    // SAFETY: socket is closed via RawSocket on every exit path; all netlink
    // and ioctl calls operate on stack buffers inside the fresh netns.
    let socket = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if socket < 0 {
        return Err(io::Error::last_os_error());
    }
    struct RawSocket(libc::c_int);
    impl Drop for RawSocket {
        fn drop(&mut self) {
            // SAFETY: owns this descriptor exclusively.
            unsafe {
                libc::close(self.0);
            }
        }
    }
    let socket = RawSocket(socket);
    let create =
        (libc::NLM_F_REQUEST | libc::NLM_F_ACK | libc::NLM_F_CREATE | libc::NLM_F_EXCL) as u16;

    // 1. Create veth pair `seal0` <-> `seal0p`. Leave `ifi_flags` zero here
    //    because `veth_open` returns `ENOTCONN` if the peer is brought up
    //    before both ends are linked; `bring_up_interface` brings them up next.
    let link_msg = NetlinkBuf::message(libc::RTM_NEWLINK, create, 1, |buf| {
        // struct ifinfomsg (16 bytes)
        buf.push(&[libc::AF_UNSPEC as u8, 0, 0, 0])?;
        buf.push(&0_i32.to_ne_bytes())?;
        buf.push(&0_u32.to_ne_bytes())?;
        buf.push(&0_u32.to_ne_bytes())?;
        buf.push_attr(IFLA_IFNAME, NETWORK_TAP_INTERFACE.to_bytes_with_nul())?;
        buf.push_nested(IFLA_LINKINFO, |info| {
            info.push_attr(IFLA_INFO_KIND, b"veth\0")?;
            info.push_nested(IFLA_INFO_DATA, |data| {
                data.push_attr_block(VETH_INFO_PEER, |peer| {
                    // Peer's struct ifinfomsg (16 bytes) followed by peer attributes.
                    peer.push(&[libc::AF_UNSPEC as u8, 0, 0, 0])?;
                    peer.push(&0_i32.to_ne_bytes())?;
                    peer.push(&0_u32.to_ne_bytes())?;
                    peer.push(&0_u32.to_ne_bytes())?;
                    peer.push_attr(IFLA_IFNAME, NETWORK_TAP_PEER.to_bytes_with_nul())
                })
            })
        })
    })?;
    // SAFETY: valid netlink socket and stack message buffer.
    unsafe {
        netlink_send_ack(socket.0, link_msg.as_slice(), 1)?;
        bring_up_interface(NETWORK_TAP_PEER)?;
        bring_up_interface(NETWORK_TAP_INTERFACE)?;
    }
    // SAFETY: `seal0` exists in this network namespace.
    let index = unsafe { interface_index(NETWORK_TAP_INTERFACE)? };

    // 2. Assign `203.0.113.1/24` to `seal0`.
    let addr_msg = NetlinkBuf::message(libc::RTM_NEWADDR, create, 2, |buf| {
        // struct ifaddrmsg (8 bytes)
        buf.push(&[
            libc::AF_INET as u8,
            NETWORK_TAP_PREFIX_LEN,
            0,
            libc::RT_SCOPE_UNIVERSE,
        ])?;
        buf.push(&index.to_ne_bytes())?;
        buf.push_attr(libc::IFA_LOCAL, &NETWORK_TAP_ADDRESS)?;
        buf.push_attr(libc::IFA_ADDRESS, &NETWORK_TAP_ADDRESS)
    })?;
    // SAFETY: valid netlink socket and stack message buffer.
    unsafe { netlink_send_ack(socket.0, addr_msg.as_slice(), 2)? };

    // 3. Install IPv4 default route `0.0.0.0/0` via `203.0.113.254` on `seal0`.
    let route_msg = NetlinkBuf::message(libc::RTM_NEWROUTE, create, 3, |buf| {
        // struct rtmsg (12 bytes)
        buf.push(&[
            libc::AF_INET as u8,
            0,
            0,
            0,
            libc::RT_TABLE_MAIN,
            libc::RTPROT_BOOT,
            libc::RT_SCOPE_UNIVERSE,
            libc::RTN_UNICAST,
        ])?;
        buf.push(&0_u32.to_ne_bytes())?;
        buf.push_attr(libc::RTA_GATEWAY, &NETWORK_TAP_GATEWAY)?;
        buf.push_attr(libc::RTA_OIF, &index.to_ne_bytes())
    })?;
    // SAFETY: valid netlink socket and stack message buffer.
    unsafe { netlink_send_ack(socket.0, route_msg.as_slice(), 3) }
}

/// Dies with the process that forked this one, whichever way it ends.
unsafe fn die_with_parent() -> io::Result<()> {
    // SAFETY: prctl with these arguments only sets a signal number.
    check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) })
}

/// Closes every descriptor but the standard three, which a process that only
/// waits must not hold: the harness learns that the test copy started when
/// the last copy of a descriptor the exec closes is gone.
unsafe fn close_inherited() {
    // SAFETY: closing descriptors this process owns.
    unsafe {
        if libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, 0) != 0 {
            for descriptor in 3..4096 {
                libc::close(descriptor);
            }
        }
    }
}

unsafe fn wait_for(process: libc::pid_t) -> libc::c_int {
    let mut status = 0;
    // SAFETY: waiting for a child of this process.
    unsafe {
        while libc::waitpid(process, &mut status, 0) < 0 {
            if *libc::__errno_location() != libc::EINTR {
                return 125 << 8;
            }
        }
    }
    status
}

fn exit_code_of(status: libc::c_int) -> libc::c_int {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        125
    }
}

fn write_process_file(path: &CStr, contents: &[u8]) -> io::Result<()> {
    // SAFETY: `path` is a valid C string and `contents` a live buffer; the
    // descriptor is closed on every path.
    unsafe {
        let descriptor = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        let written = libc::write(descriptor, contents.as_ptr().cast(), contents.len());
        let error = io::Error::last_os_error();
        libc::close(descriptor);
        if usize::try_from(written).ok() != Some(contents.len()) {
            return Err(error);
        }
    }
    Ok(())
}

/// What a test proves the seal with: something of the host's placed on the
/// outer side, and every way a sealed process could reach the host, checked
/// from inside the test and from inside a program it starts.
#[doc(hidden)]
pub mod proof {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
    use std::path::Component;

    const ABSTRACT_WITNESS: &str = "SEEDDESK_SEAL_WITNESS_ABSTRACT";
    const LOOPBACK_WITNESS: &str = "SEEDDESK_SEAL_WITNESS_PORT";

    /// A listening abstract socket and a listening loopback port of the
    /// host's network, standing for a live session's services and anything
    /// else listening on the machine. A sealed test must reach neither.
    pub struct HostWitness {
        name: String,
        _abstract: UnixListener,
        port: u16,
        _loopback: TcpListener,
    }

    impl HostWitness {
        pub fn open() -> Self {
            // A name no other witness on the machine holds: the process and
            // a moment on the real clock, which no harness moves.
            #[allow(clippy::disallowed_methods)]
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let name = format!("seeddesk-seal-witness-{}-{unique}", std::process::id());
            let address = SocketAddr::from_abstract_name(name.as_bytes())
                .expect("an abstract witness address");
            let abstract_listener =
                UnixListener::bind_addr(&address).expect("listen on the abstract witness");
            let loopback = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .expect("listen on the loopback witness");
            let port = loopback.local_addr().expect("the witness port").port();
            Self {
                name,
                _abstract: abstract_listener,
                port,
                _loopback: loopback,
            }
        }

        pub fn environment(&self) -> Vec<(&'static str, OsString)> {
            vec![
                (ABSTRACT_WITNESS, OsString::from(&self.name)),
                (LOOPBACK_WITNESS, OsString::from(self.port.to_string())),
            ]
        }
    }

    const SEALED_DEVICES: [&str; 13] = [
        "fd", "full", "null", "ptmx", "pts", "random", "shm", "stderr", "stdin", "stdout", "tty",
        "urandom", "zero",
    ];

    /// Host log, journal, and coredump paths checked apart from WITHHELD_HOST_DIRECTORIES so
    /// removing a directory from that list or failing to empty /run is caught.
    pub const HOST_RECORDS: [&str; 4] = [
        "/var/log/journal",
        "/run/log/journal",
        "/var/log",
        "/var/lib/systemd/coredump",
    ];

    fn kept_entries(directory: &Path) -> Vec<String> {
        let executable = std::env::current_exe().unwrap_or_default();
        let mut entries = Vec::new();
        for path in kept_paths(&executable) {
            for spelling in [path.clone(), path.canonicalize().unwrap_or(path.clone())] {
                if let Ok(relative) = spelling.strip_prefix(directory) {
                    if let Some(first) = relative.components().next() {
                        let first = first.as_os_str().to_string_lossy().into_owned();
                        if !entries.contains(&first) {
                            entries.push(first);
                        }
                    }
                }
            }
        }
        entries
    }

    fn entries(directory: &str) -> Result<Vec<String>, io::Error> {
        let mut entries = std::fs::read_dir(directory)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort();
        Ok(entries)
    }

    /// Everything of the host this process can reach, one line each; empty
    /// when it is sealed. Reads the witness a [`HostWitness`] placed.
    pub fn host_reach_in_process() -> Vec<String> {
        let mut reached = Vec::new();
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let runtime = format!("/run/user/{uid}");
        let mut run = vec!["user".to_owned()];
        if let Some(resolver) = resolver_stand_in() {
            if let Some(Component::Normal(first)) = resolver
                .strip_prefix("/run")
                .unwrap_or(&resolver)
                .components()
                .next()
            {
                run.push(first.to_string_lossy().into_owned());
            }
            match std::fs::metadata(&resolver) {
                Ok(metadata) if metadata.len() == 0 => {}
                found => reached.push(format!(
                    "the resolver configuration {} is not empty: {found:?}",
                    resolver.display()
                )),
            }
        }
        run.sort();
        for (directory, expected) in [
            ("/run", run),
            ("/run/user", vec![uid.to_string()]),
            (runtime.as_str(), Vec::new()),
        ] {
            match entries(directory) {
                Ok(found) if found == expected => {}
                Ok(found) => reached.push(format!("{directory} holds {found:?}")),
                Err(error) => reached.push(format!("{directory} cannot be listed: {error}")),
            }
        }
        match UnixStream::connect(format!("{runtime}/bus")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => reached.push("the account's session bus answered".to_owned()),
            Err(error) => reached.push(format!("the account's session bus is there: {error}")),
        }
        match std::env::var(ABSTRACT_WITNESS) {
            Ok(name) => {
                let address = SocketAddr::from_abstract_name(name.as_bytes())
                    .expect("an abstract witness address");
                if UnixStream::connect_addr(&address).is_ok() {
                    reached.push("an abstract socket of the host answered".to_owned());
                }
            }
            Err(_) => reached.push("no abstract witness was placed on the host".to_owned()),
        }
        match std::env::var(LOOPBACK_WITNESS).map(|port| port.parse::<u16>()) {
            Ok(Ok(port)) => {
                if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
                    reached.push("a loopback port of the host answered".to_owned());
                }
            }
            _ => reached.push("no loopback witness was placed on the host".to_owned()),
        }
        match std::fs::read_to_string("/proc/net/dev") {
            Ok(table) => {
                let interfaces = table
                    .lines()
                    .skip(2)
                    .filter_map(|line| line.split(':').next())
                    .map(str::trim)
                    .collect::<Vec<_>>();
                if interfaces != ["lo"] {
                    reached.push(format!("the network has the interfaces {interfaces:?}"));
                }
            }
            Err(error) => reached.push(format!("the network's interfaces are unknown: {error}")),
        }
        match entries("/sys/class/net") {
            Ok(found) if found == ["lo"] => {}
            found => reached.push(format!("/sys/class/net holds {found:?}")),
        }
        for directory in WITHHELD_HOST_DIRECTORIES.iter().copied() {
            match entries(directory) {
                Ok(found) if found.is_empty() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                found => reached.push(format!("{directory} holds {found:?}")),
            }
        }
        for directory in HOST_RECORDS {
            match entries(directory) {
                Ok(found) if found.is_empty() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                found => reached.push(format!("{directory} holds {found:?}")),
            }
        }
        reached.extend(host_records_through_their_programs());
        let kept = kept_entries(Path::new(VARIABLE_TEMPORARY));
        match entries(VARIABLE_TEMPORARY) {
            Ok(found) => {
                let foreign = found
                    .into_iter()
                    .filter(|entry| !kept.contains(entry))
                    .collect::<Vec<_>>();
                if !foreign.is_empty() {
                    reached.push(format!("{VARIABLE_TEMPORARY} shows {foreign:?}"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => reached.push(format!("{VARIABLE_TEMPORARY} cannot be listed: {error}")),
        }
        for program in WITHHELD_HOST_PROGRAMS.iter().copied() {
            if !Path::new(program).exists() {
                continue;
            }
            // Every masked program must be quiet, whatever arguments the
            // caller supplies. This also covers querying a foreign backend.
            match Command::new(program)
                .args(["--seeddesk-seal-probe"])
                .output()
            {
                Ok(output) if output.status.success() && output.stdout.is_empty() => {}
                Ok(output) => reached.push(format!(
                    "{program} answered: {}",
                    String::from_utf8_lossy(&output.stdout).trim()
                )),
                Err(error) => reached.push(format!("{program} could not be asked: {error}")),
            }
        }
        match account_home() {
            Some(home) => {
                if std::env::var_os("HOME").as_deref() == Some(home.as_os_str()) {
                    reached.push(format!("HOME is the account's own home {}", home.display()));
                }
                let kept = kept_entries(&home);
                match entries(&home.to_string_lossy()) {
                    Ok(found) => {
                        let foreign = found
                            .into_iter()
                            .filter(|entry| !kept.contains(entry))
                            .collect::<Vec<_>>();
                        if !foreign.is_empty() {
                            reached.push(format!(
                                "the account's home {} shows {foreign:?}",
                                home.display()
                            ));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        reached.push(format!("the account's home cannot be listed: {error}"))
                    }
                }
            }
            None => reached.push("the account has no home to check".to_owned()),
        }
        // The runner's per-test temporary directory lies in the host's /tmp,
        // which the copy does not see.
        for variable in ["TMPDIR", "TMP", "TEMP"] {
            let value = std::env::var_os(variable);
            if value.as_deref() != Some(std::ffi::OsStr::new("/tmp")) {
                reached.push(format!("{variable} is {value:?}, not the copy's own /tmp"));
            }
        }
        // SAFETY: getpid cannot fail.
        let pid = unsafe { libc::getpid() };
        if pid != 2 {
            reached.push(format!(
                "the test runs as process {pid}, not as the second process of a namespace of its own"
            ));
        }
        let others = entries("/proc")
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.parse::<u32>().is_ok_and(|pid| pid > 2))
            .collect::<Vec<_>>();
        if !others.is_empty() {
            reached.push(format!("/proc shows the processes {others:?}"));
        }
        // The first process of the namespace has no parent within it.
        match std::fs::read_to_string("/proc/1/status") {
            Ok(status) if status.lines().any(|line| line == "PPid:\t0") => {}
            found => reached.push(format!(
                "/proc/1 is not the namespace's first process: {found:?}"
            )),
        }
        match entries("/dev") {
            Ok(found) => {
                let foreign = found
                    .into_iter()
                    .filter(|entry| !SEALED_DEVICES.contains(&entry.as_str()))
                    .collect::<Vec<_>>();
                if !foreign.is_empty() {
                    reached.push(format!("/dev holds {foreign:?}"));
                }
            }
            Err(error) => reached.push(format!("/dev cannot be listed: {error}")),
        }
        reached
    }

    /// Probes journalctl, coredumpctl, and systemctl as broker crash capsules and Mutator
    /// diagnostics do (empty when sealed). Failure lines report only how much was read, never
    /// content, because host records hold the user's own data.
    fn host_records_through_their_programs() -> Vec<String> {
        let ask = |program: &str, arguments: &[&str]| {
            Path::new(program).exists().then(|| {
                Command::new(program)
                    .args(arguments)
                    .stdin(Stdio::null())
                    .output()
            })
        };
        let mut reached = Vec::new();
        for (program, arguments) in [
            (
                "/usr/bin/journalctl",
                &[
                    "--no-pager",
                    "--quiet",
                    "--merge",
                    "--lines=1",
                    "--output=json",
                ][..],
            ),
            (
                "/usr/bin/coredumpctl",
                &["--no-pager", "--no-legend", "list"][..],
            ),
        ] {
            match ask(program, arguments) {
                None => {}
                Some(Ok(output)) if output.stdout.is_empty() => {}
                Some(Ok(output)) => reached.push(format!(
                    "{program} read {} bytes of the host's records",
                    output.stdout.len()
                )),
                Some(Err(error)) => reached.push(format!("{program} could not be asked: {error}")),
            }
        }
        for arguments in [
            &["show", "--property=MainPID", "--value", "seeddesk.service"][..],
            &["--user", "show-environment"][..],
        ] {
            match ask("/usr/bin/systemctl", arguments) {
                None => {}
                Some(Ok(output)) if !output.status.success() => {}
                Some(Ok(output)) => reached.push(format!(
                    "a service manager answered `systemctl {}` with {} bytes",
                    arguments.join(" "),
                    output.stdout.len()
                )),
                Some(Err(error)) => {
                    reached.push(format!("/usr/bin/systemctl could not be asked: {error}"))
                }
            }
        }
        reached
    }

    /// What a program this test starts finds of the host: the same checks
    /// [`host_reach_in_process`] makes, made by `python3` from outside this
    /// executable. One line each; empty when it is sealed.
    pub fn host_reach_in_child() -> Vec<String> {
        let home = account_home().unwrap_or_default();
        let output = Command::new("/usr/bin/python3")
            .args(["-B", "-c", CHILD_PROBE])
            .env(
                "SEEDDESK_SEAL_WITHHELD",
                WITHHELD_HOST_DIRECTORIES.join(":"),
            )
            .env(
                "SEEDDESK_SEAL_RUN",
                resolver_stand_in()
                    .and_then(|resolver| {
                        resolver
                            .strip_prefix("/run")
                            .ok()?
                            .components()
                            .next()
                            .map(|first| first.as_os_str().to_owned())
                    })
                    .unwrap_or_default(),
            )
            .env("SEEDDESK_SEAL_RECORDS", HOST_RECORDS.join(":"))
            .env(
                "SEEDDESK_SEAL_VARIABLE_TEMPORARY_KEPT",
                kept_entries(Path::new(VARIABLE_TEMPORARY)).join(":"),
            )
            .arg(&home)
            .args(kept_entries(&home))
            .output()
            .expect("run the probe in a child of the sealed test");
        assert!(
            output.status.success(),
            "the probe failed in a child of the sealed test: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    const CHILD_PROBE: &str = r#"
import os, socket, sys
home, kept = sys.argv[1], set(sys.argv[2:])
uid = os.getuid()
def entries(path):
    try:
        return sorted(os.listdir(path))
    except FileNotFoundError:
        return None
    except OSError as error:
        return [f"<unreadable: {error.strerror}>"]
def report(line):
    print(line)
runtime = f"/run/user/{uid}"
run = sorted(["user"] + [entry for entry in os.environ["SEEDDESK_SEAL_RUN"].split(":") if entry])
for directory, expected in (("/run", run), ("/run/user", [str(uid)]), (runtime, [])):
    if entries(directory) != expected:
        report(f"{directory} holds {entries(directory)}")
def reaches(family, address):
    connection = socket.socket(family, socket.SOCK_STREAM)
    try:
        connection.connect(address)
        return True
    except OSError:
        return False
    finally:
        connection.close()
if os.path.exists(f"{runtime}/bus"):
    report("the account's session bus is there")
name = os.environ.get("SEEDDESK_SEAL_WITNESS_ABSTRACT")
if not name or reaches(socket.AF_UNIX, "\0" + name):
    report("an abstract socket of the host answered")
port = os.environ.get("SEEDDESK_SEAL_WITNESS_PORT")
if not port or reaches(socket.AF_INET, ("127.0.0.1", int(port))):
    report("a loopback port of the host answered")
interfaces = sorted(name for _, name in socket.if_nameindex())
if interfaces != ["lo"]:
    report(f"the network has the interfaces {interfaces}")
for directory in os.environ["SEEDDESK_SEAL_WITHHELD"].split(":"):
    found = entries(directory)
    if found:
        report(f"{directory} holds {found}")
for directory in os.environ["SEEDDESK_SEAL_RECORDS"].split(":"):
    found = entries(directory)
    if found:
        report(f"{directory} holds {found}")
variable_temporary_kept = set(filter(None, os.environ["SEEDDESK_SEAL_VARIABLE_TEMPORARY_KEPT"].split(":")))
foreign = [entry for entry in (entries("/var/tmp") or []) if entry not in variable_temporary_kept]
if foreign:
    report(f"/var/tmp shows {foreign}")
if os.environ.get("HOME") == home:
    report("HOME is the account's own home")
foreign = [entry for entry in (entries(home) or []) if entry not in kept]
if foreign:
    report(f"the account's home shows {foreign}")
if os.getpid() <= 2 or os.getppid() != 2:
    report(f"the probe runs as process {os.getpid()} of parent {os.getppid()}, not a child of the sealed test")
foreign = [pid for pid in os.listdir("/proc") if pid.isdigit() and int(pid) not in (1, 2, os.getpid())]
if foreign:
    report(f"/proc shows the processes {foreign}")
"#;
}

#[cfg(test)]
mod network_tap_tests {
    use super::*;

    #[test]
    fn network_tap_uplink_creates_veth_with_ipv4_address_and_default_route() {
        seal_test!();
        // SAFETY: getuid/getgid have no preconditions.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let uid_map = format!("{uid} {uid} 1\n").into_bytes();
        let gid_map = format!("{gid} {gid} 1\n").into_bytes();
        let mut command = Command::new("/usr/bin/python3");
        command.args([
            "-I",
            "-B",
            "-c",
            r#"
import fcntl, socket, struct
routes = open('/proc/self/net/route').read().splitlines()[1:]
default = [line.split() for line in routes if line.split()[1] == '00000000']
assert len(default) == 1, default
iface, dest, gw = default[0][0], default[0][1], default[0][2]
assert iface == 'seal0', iface
assert dest == '00000000', dest
assert socket.inet_ntoa(struct.pack('<I', int(gw, 16))) == '203.0.113.254', gw
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
try:
    for name in ('seal0', 'seal0p'):
        flags = struct.unpack('H', fcntl.ioctl(sock.fileno(), 0x8913, struct.pack('16sH22x', name.encode(), 0))[16:18])[0]
        assert flags & 0x1, (name, hex(flags))  # IFF_UP
        assert flags & 0x40, (name, hex(flags))  # IFF_RUNNING
    addr = socket.inet_ntoa(fcntl.ioctl(sock.fileno(), 0x8915, struct.pack('256s', b'seal0'))[20:24])
    assert addr == '203.0.113.1', addr
finally:
    sock.close()
"#,
        ]);
        // SAFETY: only async-signal-safe syscalls on pre-allocated buffers.
        unsafe {
            command.pre_exec(move || {
                die_with_parent()?;
                check(libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET))?;
                write_process_file(c"/proc/self/setgroups", b"deny")?;
                write_process_file(c"/proc/self/uid_map", &uid_map)?;
                write_process_file(c"/proc/self/gid_map", &gid_map)?;
                bring_up_loopback()?;
                bring_up_network_tap_uplink()
            });
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "network_tap uplink check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
