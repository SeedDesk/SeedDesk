#[path = "preflight/agents.rs"]
pub mod agents;
#[path = "preflight/host.rs"]
pub mod host;
#[path = "preflight/isolation.rs"]
pub mod isolation;
#[path = "preflight/packages.rs"]
pub mod packages;

use crate::preflight::agents::verify_mutator_software_contract;
use crate::preflight::host::{
    camera_policy_preflight, check_connected_drm_devices, check_x_server_contract,
    functional_executable_storage_probe, verify_account_settings_contract,
    verify_application_launch_contract, verify_coredump_contract, verify_file_opening_contract,
    verify_native_file_explorer_contract, verify_portal_capture_contract,
    verify_portal_file_chooser_contract, verify_recording_contract, BWRAP_PATH, COREDUMPCTL_PATH,
    FLOCK_PATH, JOURNALCTL_PATH, LOGINCTL_PATH, PASTA_PATH, XDG_DBUS_PROXY_PATH,
};
use crate::preflight::isolation::{verify_isolated_validation_mounts, ISOLATED_VALIDATION_ENV};
use crate::process::{command_exists, require_character_device, status};
use crate::session::host::{
    discover_host_desktop_session, persist_host_desktop_session, HostDesktopSession,
};
use crate::session::identity::current_session_identity;
use crate::trust::verify_stable_system_executable;
use anyhow::{bail, Result};
use clap::ValueEnum;
use seeddesk::host_repairs::repair;
use seeddesk::{SYSTEMCTL_PATH, SYSTEMD_RUN_PATH, VT_NUMBER};
use std::fs::OpenOptions;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

/// What the host is being checked for. `run` is the validated launch, whose
/// acceptance gate runs every test; `run-fast` installs without one, so the
/// test-only requirements (the virtual machines and their KVM device, the
/// debugger, the formatter and lints) are not its business; `test` is the
/// gate's own check of the host it runs on.
#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum PreflightMode {
    Test,
    Run,
    RunFast,
    RunRestart,
    RunFastRestart,
}

impl PreflightMode {
    fn launches(self) -> bool {
        !matches!(self, PreflightMode::Test)
    }

    fn runs_the_tests(self) -> bool {
        !matches!(self, PreflightMode::RunFast | PreflightMode::RunFastRestart)
    }

    fn restarts(self) -> bool {
        matches!(
            self,
            PreflightMode::RunRestart | PreflightMode::RunFastRestart
        )
    }
}

pub(crate) fn preflight(mode: PreflightMode, _project_root: Option<&Path>) -> Result<()> {
    anyhow::ensure!(
        unsafe { libc::geteuid() } != 0,
        "Controller preflight runs as the desktop account; explicit sudo setup handles host work"
    );
    let mut failures = Vec::new();
    let development = mode.runs_the_tests();
    match packages::requirements_at(Path::new("/etc/os-release")).and_then(|declared| {
        // dnf reads SeedDesk's own cache below the account's, never its own.
        let cache = env::var_os("HOME").map(|home| Path::new(&home).join(".cache"));
        if let Some(notice) =
            packages::unvalidated_release(&declared, development, cache.as_deref())?
        {
            eprintln!("SeedDesk notice: {notice}");
        }
        let installed = packages::installed(&declared.packages, declared.backend)?;
        Ok(packages::finding(
            &packages::missing(&declared.packages, development, &installed),
            declared.backend,
            &declared.id,
        ))
    }) {
        Ok(Some(finding)) => failures.push(finding),
        Ok(None) => {}
        Err(error) => failures.push(format!("{error:#}")),
    }
    if mode.launches() {
        seeddesk::resource_control::warn_host_kernel_settings();
        match seeddesk::authentication::verify_launch_service() {
            Ok(true) if unsafe { libc::geteuid() } == 0 => println!("Launch will install or update SeedDesk's private unlock policy for {} at {} after its checks pass. To choose another policy, configure /etc/pam.d/seeddesk-unlock; see docs/agents/reference/UNLOCKING.md.", seeddesk::authentication::default_service_description()?, seeddesk::authentication::PRIVATE_PAM_SERVICE_PATH),
            Ok(true) => if let Err(error) = seeddesk::authentication::verify_service() { failures.push(format!("{error:#}. Repair the host unlock policy with sudo make run-fast.")); },
            Ok(false) => {},
            Err(error) => failures.push(format!("{error:#}")),
        }
    }

    let mut selected_host_session: Option<HostDesktopSession> = None;
    let isolated_validation = env::var_os(ISOLATED_VALIDATION_ENV).is_some();
    if isolated_validation
        && (env::var_os(ISOLATED_VALIDATION_ENV).as_deref() != Some(std::ffi::OsStr::new("1"))
            || !matches!(mode, PreflightMode::Test)
            || env::var_os("SEEDDESK_MUTATOR_WORKTREE").is_none())
    {
        failures.push(format!(
            "{ISOLATED_VALIDATION_ENV}=1 is accepted only for a declared Mutator/manager worktree test preflight"
        ));
    }
    let building = [
        (
            "cargo",
            format!(
                "{}. Then run rustup toolchain install stable as yourself",
                repair(&["rust-toolchain"], false)
            ),
            "cargo --version",
        ),
        ("git", repair(&["source-control"], false), "git --version"),
        (
            "pkg-config",
            repair(&["native-library-discovery"], false),
            "pkg-config --version",
        ),
        (
            "curl",
            repair(&["source-downloads"], false),
            "curl --version",
        ),
        (
            "python3",
            repair(&["script-runtime"], false),
            "python3 --version",
        ),
    ];
    let selector = std::cell::OnceCell::new();
    let rustup_selector_present = || {
        *selector.get_or_init(|| seeddesk_core::rust_toolchain_selector::protected_rustup().is_ok())
    };
    for (command, repair, verify) in building {
        if !build_command_available(command, command_exists, rustup_selector_present) {
            failures.push(format!(
                "missing command {command:?}; required to build SeedDesk. Repair: {repair}. Verify: {verify}"
            ));
        }
    }
    let testing = [
        (
            "rustfmt",
            format!(
                "{}. Then run rustup component add rustfmt as yourself",
                repair(&["rust-toolchain"], false)
            ),
            "rustfmt --version",
        ),
        (
            "clippy-driver",
            format!(
                "{}. Then run rustup component add clippy as yourself",
                repair(&["rust-toolchain"], false)
            ),
            "cargo clippy --version",
        ),
        (
            "qemu-system-x86_64",
            repair(&["acceptance-virtual-machine"], false),
            "qemu-system-x86_64 --version",
        ),
        (
            "qemu-img",
            repair(&["virtual-machine-disks"], false),
            "qemu-img --version",
        ),
        (
            "cloud-localds",
            repair(&["virtual-machine-provisioning"], false),
            "cloud-localds --help",
        ),
        (
            "genisoimage",
            repair(&["virtual-machine-seed-iso"], false),
            "genisoimage --version",
        ),
        ("ssh", repair(&["ssh-client"], false), "ssh -V"),
        (
            "ssh-keygen",
            repair(&["ssh-client"], false),
            "ssh-keygen -?",
        ),
        ("gdb", repair(&["test-backtraces"], false), "gdb --version"),
    ];
    for (command, repair, verify) in testing.into_iter().filter(|_| development) {
        if !build_command_available(command, command_exists, rustup_selector_present) {
            failures.push(format!(
                "missing command {command:?}; required by the complete acceptance gate. Repair: {repair}. Verify: {verify}"
            ));
        }
    }
    for (path, repair, verify) in [
        (
            FLOCK_PATH,
            repair(&["host-utilities"], false),
            "/usr/bin/flock --version",
        ),
        (
            BWRAP_PATH,
            repair(&["application-sandbox"], false),
            "/usr/bin/bwrap --version",
        ),
        (
            XDG_DBUS_PROXY_PATH,
            repair(&["application-bus-filter"], false),
            "/usr/bin/xdg-dbus-proxy --version",
        ),
        (
            PASTA_PATH,
            repair(&["application-network"], false),
            "/usr/bin/pasta --version",
        ),
        (
            JOURNALCTL_PATH,
            repair(&["session-services"], false),
            "/usr/bin/journalctl --version",
        ),
        (
            COREDUMPCTL_PATH,
            repair(&["crash-reports"], false),
            "/usr/bin/coredumpctl --version",
        ),
    ] {
        if !fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        {
            failures.push(format!(
                "required exact executable {path} is missing; needed by isolated workspace coordination. Repair: {repair}. Verify: {verify}"
            ));
        }
    }
    for library in [
        "libseat",
        "libinput",
        "libudev",
        "gbm",
        "egl",
        "xkbcommon",
        "icu-i18n",
    ] {
        if !status(Command::new("pkg-config").args(["--exists", library])) {
            failures.push(format!(
                "pkg-config cannot resolve {library}; required by the single native backend. Repair: {repair}. Verify: pkg-config --exists {library}", repair = repair(&["seat-library", "input-library", "device-library", "buffer-management", "egl-development", "keyboard-development", "locale-library"], false)));
        }
    }
    check_x_server_contract(&mut failures);
    if development {
        require_character_device(
            Path::new("/dev/kvm"),
            "KVM is mandatory for SeedDesk's VM acceptance layers; sudo make run-fast installs SeedDesk without them",
            "enable CPU virtualization in the firmware settings, load kvm and the vendor KVM module, and grant the invoking user access to /dev/kvm",
            "test -c /dev/kvm && test -r /dev/kvm && test -w /dev/kvm",
            &mut failures,
        );
        if fs::metadata("/dev/kvm").is_ok_and(|metadata| metadata.file_type().is_char_device())
            && OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/kvm")
                .is_err()
        {
            failures.push("the invoking user cannot open /dev/kvm for reading and writing; KVM is mandatory for SeedDesk's VM acceptance layers. Repair: add the invoking user to the kvm group and start a new login session. Verify: test -r /dev/kvm && test -w /dev/kvm".to_owned());
        }
    }

    if mode.launches() {
        if unsafe { libc::geteuid() } != 0 {
            if let Err(error) = crate::launch::account::require_account_mode() {
                failures.push(format!("{error:#}"));
            }
        } else if failures.is_empty() {
            // Bootstrap before the first unprivileged Bubblewrap probe or
            // acceptance run. Test preflight never writes host policy.
            let install = (|| -> Result<()> {
                let _lock = crate::locking::lock_launcher(
                    seeddesk::lock_diagnostics::CrossProcessLockPurpose::LauncherLaunch,
                )?;
                let mut installer =
                    crate::footprint::Installer::new(Path::new("/"), seeddesk::build_id())?;
                crate::user_namespaces::install(&mut installer)
            })();
            if let Err(error) = install {
                failures.push(format!(
                    "SeedDesk namespace support could not be installed: {error:#}"
                ));
            }
        }
        require_character_device(
            &PathBuf::from(format!("/dev/tty{VT_NUMBER}")),
            "the physical launch transaction requires SeedDesk's target virtual terminal",
            "run SeedDesk from a Linux virtual-console host with CONFIG_VT enabled and a populated /dev",
            &format!("test -c /dev/tty{VT_NUMBER}"),
            &mut failures,
        );
        for (path, need) in [
            (SYSTEMCTL_PATH, "session-services"),
            (SYSTEMD_RUN_PATH, "session-services"),
            (LOGINCTL_PATH, "session-services"),
            (JOURNALCTL_PATH, "session-services"),
            (COREDUMPCTL_PATH, "crash-reports"),
        ] {
            if let Err(error) = verify_stable_system_executable(
                Path::new(path),
                "required privileged runtime executable",
            ) {
                failures.push(format!(
                    "{error:#}. Repair: {repair}. Verify: namei -l {path}",
                    repair = repair(&[need], true)
                ));
            }
        }
        if !Path::new("/usr/lib/systemd/systemd-coredump").is_file() {
            failures.push(format!("systemd-coredump is not installed at /usr/lib/systemd/systemd-coredump. Repair: {repair}. Verify: test -x /usr/lib/systemd/systemd-coredump", repair = repair(&["crash-reports"], false)));
        }
        if let Err(error) = verify_application_launch_contract() {
            failures.push(format!("{error:#}"));
        }
        if let Err(error) = verify_file_opening_contract() {
            failures.push(format!("{error:#}"));
        }
        if let Err(error) = verify_native_file_explorer_contract() {
            failures.push(format!("{error:#}"));
        }
        if let Err(error) = verify_account_settings_contract() {
            failures.push(format!("{error:#}"));
        }
        if let Err(error) = verify_recording_contract() {
            failures.push(format!("{error:#}"));
        }
        if let Err(error) = verify_portal_capture_contract() {
            failures.push(format!("{error:#}"));
        }
        if let Err(error) = camera_policy_preflight() {
            eprintln!("SeedDesk: Camera is unavailable: {error:#}.");
        }
        if let Err(error) = verify_portal_file_chooser_contract() {
            failures.push(format!("{error:#}"));
        }
        let identity = crate::artifacts::probe::current_account_identity();
        match identity {
            Ok(identity) => {
                if let Err(error) = verify_unlock_policy(identity.uid) {
                    failures.push(format!("{error:#}"));
                }
                if mode.restarts() {
                    if let Err(error) = crate::launch::account::verify_restart_login() {
                        failures.push(format!("{error:#}"));
                    }
                } else {
                    match discover_host_desktop_session(identity.uid) {
                        Ok(session) => {
                            if let Err(error) =
                                crate::device_groups::verify(identity.uid, Some(session.leader))
                            {
                                failures.push(format!("{error:#}"));
                            }
                            require_character_device(
                            &PathBuf::from(format!("/dev/tty{}", session.vt)),
                            "the selected parallel graphical session must have a real virtual terminal",
                            "restore that local graphical session on a Linux virtual console",
                            &format!("test -c /dev/tty{}", session.vt),
                            &mut failures,
                        );
                            selected_host_session = Some(session);
                        }
                        Err(error) => failures.push(format!("{error:#}")),
                    }
                }
                if let Err(error) = verify_mutator_software_contract(&identity) {
                    failures.push(format!("{error:#}"));
                }
            }
            Err(error) => failures.push(format!("{error:#}")),
        }
        check_connected_drm_devices(&mut failures);
        if failures.is_empty() {
            functional_executable_storage_probe(&mut failures);
            verify_coredump_contract(&mut failures);
        }
    }

    if matches!(mode, PreflightMode::Test) {
        if isolated_validation {
            if let Err(error) = verify_isolated_validation_mounts() {
                failures.push(format!("{error:#}"));
            }
        }
        match env::var_os("HOME") {
            Some(home) => {
                let identity = current_session_identity(Path::new(&home));
                match identity.and_then(|identity| verify_mutator_software_contract(&identity)) {
                    Ok(()) => {}
                    Err(error) => failures.push(format!("{error:#}")),
                }
            }
            None => {
                failures.push("HOME is missing; the Mutator sandbox cannot be verified".to_owned())
            }
        }
    }

    if failures.is_empty() {
        if let Some(session) = selected_host_session {
            if unsafe { libc::geteuid() } == 0 {
                persist_host_desktop_session(&session)?;
            }
            println!(
                "Selected the active local graphical session on {} as SeedDesk's parallel graphical session",
                session.tty
            );
        }
        println!(
            "SeedDesk {:?} preflight passed",
            match mode {
                PreflightMode::Test => "test",
                PreflightMode::Run => "run",
                PreflightMode::RunFast => "run-fast",
                PreflightMode::RunRestart => "run-restart",
                PreflightMode::RunFastRestart => "run-fast-restart",
            }
        );
        Ok(())
    } else {
        bail!("preflight rejected this host:\n\n{}", failures.join("\n\n"))
    }
}

/// A password-free policy check in the exact credential context of unlocking.
/// The ordinary bounded child supervisor owns its deadline and process group.
/// Programs rustup provides through proxies named like them. Fedora's rustup
/// package installs no proxies: its protected multi-call selector runs them
/// through `rustup run` (`scripts/cargo.sh`), so its presence stands for them.
const RUSTUP_PROXIED_COMMANDS: &[&str] = &["cargo", "rustfmt", "clippy-driver"];

pub(super) fn build_command_available(
    command: &str,
    exists: impl Fn(&str) -> bool,
    rustup_selector_present: impl Fn() -> bool,
) -> bool {
    exists(command) || (RUSTUP_PROXIED_COMMANDS.contains(&command) && rustup_selector_present())
}

pub(crate) fn verify_unlock_policy(uid: u32) -> Result<()> {
    let planned_default = seeddesk::authentication::verify_launch_service()?;
    verify_unlock_policy_mode(uid, planned_default)
}

pub(crate) fn verify_installed_unlock_policy(uid: u32) -> Result<()> {
    seeddesk::authentication::verify_service()?;
    verify_unlock_policy_mode(uid, false)
}

fn verify_unlock_policy_mode(uid: u32, planned_default: bool) -> Result<()> {
    let identity = crate::artifacts::probe::current_account_identity()?;
    anyhow::ensure!(
        identity.uid == uid && uid != 0,
        "unlock policy probes run only as their account"
    );
    let mode = if planned_default {
        "private-default-update"
    } else {
        "installed"
    };
    let output = crate::process::bounded_command_output(
        Command::new("/proc/self/exe")
            .args([
                seeddesk::authentication::CHECK_ARGUMENT,
                &uid.to_string(),
                mode,
            ])
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("LANG", "C.UTF-8"),
        "unlock policy check as the session user",
        std::time::Duration::from_secs(120),
        4096,
        16384,
        Some(&identity),
    )?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Screen unlocking is unavailable for the session user: {}",
            if detail.trim().is_empty() {
                "the policy check could not finish; inspect the session account and PAM policy; see docs/agents/reference/UNLOCKING.md"
            } else {
                detail.trim()
            }
        );
    }
    Ok(())
}
