use crate::contract::X_SERVER_VERSION;
use crate::process::{bounded_command_output, bounded_output, command_exists, status};
use crate::trust::{verify_stable_system_executable, verify_stable_system_regular_file};
use anyhow::{bail, Context, Result};
use seeddesk::host_repairs::repair;
use seeddesk::host_software::POLKIT_AGENT_HELPER as POLKIT_AGENT_HELPER_PATH;
use seeddesk::system_executables::{
    resolved_system_executable, SystemExecutable, SystemRegularFile, DOCUMENT_PORTAL, GVFS_DAEMON,
    GVFS_DBUS_MODULE, GVFS_FUSE, GVFS_GPHOTO2, GVFS_GPHOTO2_MONITOR, GVFS_MTP, GVFS_MTP_MONITOR,
    GVFS_REMOTE_VOLUME_MONITOR_MODULE, PERMISSION_STORE, POLKIT_PAM, RUNUSER_PATH, UDISKS_DAEMON,
};
use seeddesk::SYSTEMCTL_PATH;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use uuid::Uuid;

const SYSTEMD_COREDUMP_PATH: &str = "/usr/lib/systemd/systemd-coredump";
const SYSTEMD_COREDUMP_LEGACY_PATH: &str = "/lib/systemd/systemd-coredump";
/// Since systemd 262, on a kernel that can, the kernel sends a crash to this socket, where
/// `systemd-coredumpd.service` listens, instead of starting a program for it.
const SYSTEMD_COREDUMPD_PATTERN: &str = "@@/run/systemd/coredumpd/kernel";
const SYSTEMD_COREDUMPD_SERVICE: &str = "systemd-coredumpd.service";
const SYSTEMD_ANALYZE_PATH: &str = "/usr/bin/systemd-analyze";
const CORE_PATTERN_PATH: &str = "/proc/sys/kernel/core_pattern";
const CORE_PIPE_LIMIT_PATH: &str = "/proc/sys/kernel/core_pipe_limit";

/// UDisks2 and polkit keep all privileged storage and auth work (app uses the system bus and
/// polkit's setuid helper); archives run via 7-Zip inside the required Bubblewrap sandbox.
pub(crate) const UDISKS_SYSTEMD_UNIT_PATH: &str = "/usr/lib/systemd/system/udisks2.service";
const UDISKS_DBUS_SERVICE_PATH: &str =
    "/usr/share/dbus-1/system-services/org.freedesktop.UDisks2.service";
const UDISKS_DBUS_POLICY_PATH: &str = "/usr/share/dbus-1/system.d/org.freedesktop.UDisks2.conf";
const UDISKS_POLKIT_ACTIONS_PATH: &str =
    "/usr/share/polkit-1/actions/org.freedesktop.UDisks2.policy";
const POLKIT_DAEMON_PATH: &str = "/usr/lib/polkit-1/polkitd";
const POLKIT_CHECK_PATH: &str = "/usr/bin/pkcheck";
const POLKIT_SYSTEMD_UNIT_PATH: &str = "/usr/lib/systemd/system/polkit.service";
const POLKIT_DBUS_SERVICE_PATH: &str =
    "/usr/share/dbus-1/system-services/org.freedesktop.PolicyKit1.service";
const POLKIT_DBUS_POLICY_PATH: &str = "/usr/share/dbus-1/system.d/org.freedesktop.PolicyKit1.conf";
const DBUS_DAEMON_PATH: &str = "/usr/bin/dbus-daemon";
const DBUS_RUN_SESSION_PATH: &str = "/usr/bin/dbus-run-session";
const DF_PATH: &str = "/usr/bin/df";
const SEVEN_ZIP_PATH: &str = "/usr/bin/7z";
/// Ubuntu/Arch wrap /usr/lib/7zip/7z in /usr/bin/7z; Fedora uses /usr/bin/7z directly with
/// /usr/libexec/7zip.
const SEVEN_ZIP_ENGINE: SystemExecutable = SystemExecutable {
    candidates: &["/usr/lib/7zip/7z", SEVEN_ZIP_PATH],
};
const SEVEN_ZIP_PLUGIN: SystemRegularFile = SystemRegularFile {
    candidates: &["/usr/lib/7zip/7z.so", "/usr/libexec/7zip/7z.so"],
};
const UDISKS_SYSTEMD_UNIT: &str = "udisks2.service";
const POLKIT_SYSTEMD_UNIT: &str = "polkit.service";
/// The association launcher a regular file follows and the MIME lookup File
/// Explorer uses before choosing a compatible SeedDesk fallback. Both are
/// immutable system programs named directly by their launch contracts.
const XDG_OPEN_PATH: &str = "/usr/bin/xdg-open";
const XDG_MIME_PATH: &str = "/usr/bin/xdg-mime";
/// What the MIME lookup runs in SeedDesk's session to tell a file's type.
/// Without it the lookup answers nothing for every file.
const GIO_PATH: &str = "/usr/bin/gio";

/// Host authority for self-service account data and password policy.
/// Nothing here installs a SeedDesk root helper or a PolicyKit grant.
pub(crate) const ACCOUNT_PROFILE_FILES: &[&[&str]] = &[
    &["/usr/lib/systemd/system/accounts-daemon.service"],
    &["/usr/share/dbus-1/system-services/org.freedesktop.Accounts.service"],
    &["/usr/share/dbus-1/system.d/org.freedesktop.Accounts.conf"],
    &["/usr/share/polkit-1/actions/org.freedesktop.accounts.policy"],
];
pub(crate) fn verify_account_settings_contract_with(
    mut executable: impl FnMut(seeddesk::system_executables::SystemExecutable, &str) -> Result<()>,
    mut file: impl FnMut(seeddesk::system_executables::SystemRegularFile, &str) -> Result<()>,
) -> Result<()> {
    use seeddesk::system_executables::{SystemExecutable, SystemRegularFile};
    executable(
        SystemExecutable {
            candidates: &[
                "/usr/libexec/accounts-daemon",
                "/usr/lib/accounts-daemon",
                "/usr/lib/accountsservice/accounts-daemon",
            ],
        },
        "account-profiles",
    )?;
    executable(
        SystemExecutable {
            candidates: &["/usr/bin/passwd"],
        },
        "account-password",
    )?;
    for candidates in ACCOUNT_PROFILE_FILES {
        file(SystemRegularFile { candidates }, "account-profiles")?;
    }
    file(
        SystemRegularFile {
            candidates: &["/etc/pam.d/passwd", "/usr/lib/pam.d/passwd"],
        },
        "account-password",
    )?;
    Ok(())
}
pub(crate) fn verify_account_settings_contract() -> Result<()> {
    verify_account_settings_contract_with(
        |program, need| {
            program
                .resolve_with_context("required account settings executable", |path| {
                    format!(
                        "{} must be an immutable system artifact. Repair: {}",
                        path.display(),
                        repair(&[need], true)
                    )
                })
                .map(|_| ())
        },
        |file, need| {
            file.resolve_with_context("required account settings policy", |path| {
                format!(
                    "{} must be an immutable system artifact. Repair: {}",
                    path.display(),
                    repair(&[need], true)
                )
            })
            .map(|_| ())
        },
    )
}
const FFMPEG_PATH: &str = "/usr/bin/ffmpeg";
const PIPEWIRE_PATH: &str = "/usr/bin/pipewire";
const PW_DUMP_PATH: &str = "/usr/bin/pw-dump";
const WIREPLUMBER_PATH: &str = "/usr/bin/wireplumber";
/// SeedDesk serves FileChooser itself, while sandboxed apps receive granted files via the
/// freedesktop Documents portal and PermissionStore activated on their private session bus.
const DOCUMENT_PORTAL_SERVICE_PATH: &str =
    "/usr/share/dbus-1/services/org.freedesktop.portal.Documents.service";
const PERMISSION_STORE_SERVICE_PATH: &str =
    "/usr/share/dbus-1/services/org.freedesktop.impl.portal.PermissionStore.service";
pub(crate) const FLOCK_PATH: &str = "/usr/bin/flock";
pub(crate) const BWRAP_PATH: &str = "/usr/bin/bwrap";
pub(crate) const XDG_DBUS_PROXY_PATH: &str = "/usr/bin/xdg-dbus-proxy";
pub(crate) const PASTA_PATH: &str = "/usr/bin/pasta";
pub(crate) const LOGINCTL_PATH: &str = "/usr/bin/loginctl";
pub(crate) const JOURNALCTL_PATH: &str = "/usr/bin/journalctl";
pub(crate) const COREDUMPCTL_PATH: &str = "/usr/bin/coredumpctl";
/// Host `xkbcomp` and XKB data are deliberately shared because they are static data/converter
/// touching no client buffers, and the X server resolves `xkbcomp` only via its launcher's search
/// path.
const XKBCOMP_PATH: &str = "/usr/bin/xkbcomp";
const XKB_DATA_DIRECTORY: &str = "/usr/share/X11/xkb";
/// Where a Mesa installation keeps the DRI drivers an X server's GLX code
/// loads. Mirrored from the build recipe, which compiles the first of these
/// that exists into the server.
const DRI_DRIVER_DIRECTORIES: [&str; 3] = [
    "/usr/lib/x86_64-linux-gnu/dri",
    "/usr/lib64/dri",
    "/usr/lib/dri",
];
/// The commands that build the managed X server from its pinned sources, with
/// what installs each. Mirrored by the build recipe, and the two lists are
/// proved identical by the gate.
const X_SERVER_BUILD_COMMANDS: [(&str, &str); 10] = [
    ("meson", "x-server-build"),
    ("ninja", "x-server-build-executor"),
    ("cc", "native-build-tools"),
    ("ar", "binary-tools"),
    ("make", "build-driver"),
    ("tar", "source-archives"),
    ("xz", "source-compression"),
    ("curl", "source-downloads"),
    ("pkg-config", "native-library-discovery"),
    ("patch", "source-patches"),
];
/// Host pkg-config dev libraries for the X server build; everything else it links is compiled in
/// from pinned sources, keeping this list short.
const X_SERVER_BUILD_LIBRARIES: [(&str, &str); 14] = [
    ("pixman-1", "pixel-library"),
    ("libdrm", "drm-library"),
    ("wayland-client", "wayland-development"),
    ("wayland-protocols", "wayland-protocols"),
    ("gbm", "buffer-management"),
    ("egl", "egl-development"),
    ("gl", "gl-development"),
    ("x11", "x11-development"),
    ("xtrans", "x11-transport"),
    ("xau", "x11-authorization"),
    ("xdmcp", "x11-display-manager-control"),
    ("freetype2", "font-rasterizer"),
    ("zlib", "compression-library"),
    ("openssl", "tls-library"),
];

/// Builds X server from pinned sources because Ubuntu Noble lacks `linux-drm-syncobj-v1` (explicit
/// sync for X11 client completion); checks build deps upfront so missing host packages report clear
/// errors instead of Meson log failures.
pub(crate) fn check_x_server_contract(failures: &mut Vec<String>) {
    for (command, need) in X_SERVER_BUILD_COMMANDS {
        if !command_exists(command) {
            failures.push(format!(
                "missing command {command:?}; required to build the managed X server {X_SERVER_VERSION}. Repair: {repair}. Verify: command -v {command}", repair = repair(&[need], false)
            ));
        }
    }
    for (library, need) in X_SERVER_BUILD_LIBRARIES {
        if !status(Command::new("pkg-config").args(["--exists", library])) {
            failures.push(format!(
                "pkg-config cannot resolve {library}; the managed X server {X_SERVER_VERSION} links against it. Repair: {repair}. Verify: pkg-config --exists {library}", repair = repair(&[need], false)));
        }
    }
    if !DRI_DRIVER_DIRECTORIES
        .iter()
        .any(|directory| Path::new(directory).is_dir())
    {
        failures.push(format!(
            "no Mesa DRI driver directory exists, so the managed X server would be built against a driver path that loads nothing. Repair: {repair}. Verify: test -d {}",
            DRI_DRIVER_DIRECTORIES[0], repair = repair(&["graphics-drivers"], false)));
    }
    if !fs::metadata(XKBCOMP_PATH)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    {
        failures.push(format!(
            "the keymap compiler {XKBCOMP_PATH} is missing; every X server this desktop starts executes it to compile a keyboard layout. Repair: {repair}. Verify: test -x {XKBCOMP_PATH}", repair = repair(&["x-keymap-compiler"], false)));
    }
    if !Path::new(XKB_DATA_DIRECTORY).is_dir() {
        failures.push(format!(
            "the keyboard description data {XKB_DATA_DIRECTORY} is missing; an X server started without it has no layout to compile. Repair: {repair}. Verify: test -d {XKB_DATA_DIRECTORY}", repair = repair(&["keyboard-layouts"], false)));
    }
}

/// The system-side mechanics shared by registered application launches.
/// SeedTerm itself is a catalog artifact, while its private bus and the
/// broker's user transition remain host facilities.
pub(crate) fn verify_application_launch_contract() -> Result<()> {
    for (path, need) in [
        (DBUS_DAEMON_PATH, "private-session-bus"),
        (DBUS_RUN_SESSION_PATH, "private-session-bus"),
        (RUNUSER_PATH, "host-utilities"),
    ] {
        resolved_system_executable(path, "required application-launch executable")
            .with_context(|| {
                format!(
                    "{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&[need], true))
            })?;
    }
    Ok(())
}

/// Required before startup because the desktop declares `ffmpeg` in its application registry, and
/// the broker rejects a generation whole if any registered program is missing.
pub(crate) fn verify_recording_contract() -> Result<()> {
    let executable = Path::new(FFMPEG_PATH);
    verify_stable_system_executable(executable, "required screen-recording executable").with_context(
        || {
            format!(
                "{FFMPEG_PATH} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {FFMPEG_PATH}", repair = repair(&["screen-recording"], true))
        },
    )?;
    Ok(())
}

/// Approved capture uses a private PipeWire graph and WirePlumber link-policy helper; verify host
/// executables and policy before tearing down the standing session for a new generation.
pub(crate) fn verify_portal_capture_contract() -> Result<()> {
    for (path, need) in [
        (PIPEWIRE_PATH, "screen-sharing"),
        (PW_DUMP_PATH, "screen-sharing-graph"),
        (WIREPLUMBER_PATH, "media-session-manager"),
    ] {
        verify_stable_system_executable(
            Path::new(path),
            "required application-capture executable",
        )
        .with_context(|| {
            format!(
                "{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&[need], true))
        })?;
    }
    wireplumber_policy_with(|command, timeout, maximum| {
        bounded_command_output(
            command,
            "inspect installed WirePlumber version",
            timeout,
            maximum,
            maximum,
            None,
        )
    })?
    .verify_configuration()?;
    Ok(())
}

/// Camera is optional when host policy cannot confine a managed client. Report
/// the capability truthfully without preventing unrelated audio or desktop use.
pub(crate) fn camera_policy_preflight() -> Result<()> {
    verify_stable_system_executable(Path::new(WIREPLUMBER_PATH), "Camera media session manager")?;
    let mut command = Command::new(WIREPLUMBER_PATH);
    command.arg("--version").env_clear().env("LANG", "C.UTF-8");
    let output = bounded_command_output(
        &mut command,
        "inspect Camera host policy",
        Duration::from_secs(5),
        4096,
        4096,
        None,
    )?;
    if !output.status.success() {
        bail!("Camera's media session manager could not report its version");
    }
    seeddesk::host_software::camera_policy::verify_installation(std::str::from_utf8(
        &output.stdout,
    )?)?;
    Ok(())
}

/// Required for the advertised FileChooser portal: native apps can use host URIs directly, but
/// sandboxed apps need Documents portal and PermissionStore for selected files to work.
pub(crate) fn verify_portal_file_chooser_contract() -> Result<()> {
    for executable in [DOCUMENT_PORTAL, PERMISSION_STORE] {
        executable.resolve_with_context("required file-chooser document service", |path| {
            let path = path.display();
            format!(
                "{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&["document-portal"], true))
        })?;
    }
    for path in [DOCUMENT_PORTAL_SERVICE_PATH, PERMISSION_STORE_SERVICE_PATH] {
        verify_stable_system_regular_file(
            Path::new(path),
            "required file-chooser D-Bus activation file",
        )
        .with_context(|| {
            format!(
                "{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&["document-portal"], true))
        })?;
    }
    Ok(())
}

/// Requires `xdg-open`, `xdg-mime`, and the `gio` binary it invokes before startup so opening
/// clicked files never discovers missing host tools at click time.
pub(crate) fn verify_file_opening_contract() -> Result<()> {
    for (path, need) in [
        (XDG_OPEN_PATH, "desktop-opening"),
        (XDG_MIME_PATH, "desktop-opening"),
        (GIO_PATH, "file-type-detection"),
    ] {
        let executable = Path::new(path);
        verify_stable_system_executable(executable, "required file-opening executable")
            .with_context(|| {
                format!(
                    "{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&[need], true))
            })?;
    }
    Ok(())
}

/// UDisks2 performs and polkit authorizes storage mutations with no SeedDesk privileged helper;
/// verifies the full host package surface (polkit helper, service, policy, and PAM files) before
/// replacing the standing desktop.
pub(crate) fn verify_native_file_explorer_contract() -> Result<()> {
    verify_transfer_device_contract()?;
    UDISKS_DAEMON.resolve_with_context("required native File Explorer executable", |path| {
        let path = path.display();
        format!("{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&["removable-storage"], true))
    })?;
    for (path, need) in [
        (POLKIT_DAEMON_PATH, "privilege-authority"),
        (POLKIT_CHECK_PATH, "privilege-authority"),
        (DBUS_DAEMON_PATH, "private-session-bus"),
        (DF_PATH, "basic-commands"),
        (SEVEN_ZIP_PATH, "archive-tools"),
        ("/usr/bin/sshfs", "network-filesystem"),
        ("/usr/bin/fusermount3", "userspace-filesystem"),
    ] {
        verify_stable_system_executable(
            Path::new(path),
            "required native File Explorer executable",
        )
        .with_context(|| {
            format!(
                "{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&[need], true))
        })?;
    }

    for (path, need) in [
        (UDISKS_SYSTEMD_UNIT_PATH, "removable-storage"),
        (UDISKS_DBUS_SERVICE_PATH, "removable-storage"),
        (UDISKS_DBUS_POLICY_PATH, "removable-storage"),
        (UDISKS_POLKIT_ACTIONS_PATH, "removable-storage"),
        (POLKIT_SYSTEMD_UNIT_PATH, "privilege-authority"),
        (POLKIT_DBUS_SERVICE_PATH, "privilege-authority"),
        (POLKIT_DBUS_POLICY_PATH, "privilege-authority"),
    ] {
        verify_stable_system_regular_file(
            Path::new(path),
            "required native File Explorer package artifact",
        )
        .with_context(|| {
            format!(
                "{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&[need], true))
        })?;
    }

    SEVEN_ZIP_ENGINE.resolve_with_context("required native File Explorer executable", |path| {
        let path = path.display();
        format!("{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&["archive-tools"], true))
    })?;
    SEVEN_ZIP_PLUGIN.resolve_with_context("required native File Explorer package artifact", |path| {
        let path = path.display();
        format!("{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&["archive-tools"], true))
    })?;

    POLKIT_PAM.resolve_with_context("required native File Explorer PAM artifact", |path| {
        let path = path.display();
        format!("{path} must be an immutable system artifact. Repair: {repair}. Verify: namei -l {path}", repair = repair(&["privilege-authority"], true))
    })?;

    if !seeddesk::host_software::polkit_transports().available() {
        bail!(
            "the polkit authentication helper {POLKIT_AGENT_HELPER_PATH} is not root-owned, setuid, and executable by the desktop user, and no protected polkit agent socket is available. Repair: {repair}. Verify: stat -c '%u %a %n' {POLKIT_AGENT_HELPER_PATH}", repair = repair(&["privilege-authority"], true));
    }

    for (unit, need) in [
        (UDISKS_SYSTEMD_UNIT, "removable-storage"),
        (POLKIT_SYSTEMD_UNIT, "privilege-authority"),
    ] {
        let output = Command::new(SYSTEMCTL_PATH)
            .args(["show", "--property=LoadState", "--value", unit])
            .output()
            .with_context(|| format!("inspect required system service {unit}"))?;
        let state = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || state.trim() != "loaded" {
            bail!(
                "required system service {unit} has load state {:?}. Repair: {repair}. Verify: systemctl show --property=LoadState {unit}",
                state.trim(), repair = repair(&[need], true));
        }
    }
    Ok(())
}

/// Verifies distro-owned GVfs USB executables and device/access rules without altering them;
/// session-bus services activate privately, so only their files are checked (not host user-manager
/// state).
const TRANSFER_DEVICE_EXECUTABLES: &[(SystemExecutable, &str)] = &[
    (GVFS_DAEMON, "virtual-filesystem-daemon"),
    (GVFS_FUSE, "virtual-filesystem-fuse"),
    (GVFS_MTP, "virtual-filesystem-mtp"),
    (GVFS_MTP_MONITOR, "virtual-filesystem-mtp"),
    (GVFS_GPHOTO2, "virtual-filesystem-camera"),
    (GVFS_GPHOTO2_MONITOR, "virtual-filesystem-camera"),
    (
        SystemExecutable {
            candidates: &["/usr/lib/udev/mtp-probe"],
        },
        "mtp-device-probe",
    ),
];

const TRANSFER_DEVICE_FILES: &[(SystemRegularFile, &str)] = &[
    (GVFS_DBUS_MODULE, "virtual-filesystem-client"),
    (
        GVFS_REMOTE_VOLUME_MONITOR_MODULE,
        "virtual-filesystem-client",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/gvfs/libgvfscommon.so",
                "/usr/lib/gvfs/libgvfscommon.so",
                "/usr/lib64/gvfs/libgvfscommon.so",
            ],
        },
        "virtual-filesystem-libraries",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/gvfs/libgvfsdaemon.so",
                "/usr/lib/gvfs/libgvfsdaemon.so",
                "/usr/lib64/gvfs/libgvfsdaemon.so",
            ],
        },
        "virtual-filesystem-libraries",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libgio-2.0.so.0",
                "/usr/lib/libgio-2.0.so.0",
                "/usr/lib64/libgio-2.0.so.0",
            ],
        },
        "gio-runtime",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libgobject-2.0.so.0",
                "/usr/lib/libgobject-2.0.so.0",
                "/usr/lib64/libgobject-2.0.so.0",
            ],
        },
        "gio-runtime",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libglib-2.0.so.0",
                "/usr/lib/libglib-2.0.so.0",
                "/usr/lib64/libglib-2.0.so.0",
            ],
        },
        "gio-runtime",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libgudev-1.0.so.0",
                "/usr/lib/libgudev-1.0.so.0",
                "/usr/lib64/libgudev-1.0.so.0",
            ],
        },
        "usb-device-library",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libusb-1.0.so.0",
                "/usr/lib/libusb-1.0.so.0",
                "/usr/lib64/libusb-1.0.so.0",
            ],
        },
        "usb-library",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libmtp.so.9",
                "/usr/lib/libmtp.so.9",
                "/usr/lib64/libmtp.so.9",
            ],
        },
        "mtp-library",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libgphoto2.so.6",
                "/usr/lib/libgphoto2.so.6",
                "/usr/lib64/libgphoto2.so.6",
            ],
        },
        "camera-library",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libgphoto2_port.so.12",
                "/usr/lib/libgphoto2_port.so.12",
                "/usr/lib64/libgphoto2_port.so.12",
            ],
        },
        "camera-port-library",
    ),
    // Noble ships ABI 3; the pinned Arch recipe and Fedora 44 ship ABI 4.
    // Each location names only the soname its distribution's GVfs links.
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/x86_64-linux-gnu/libfuse3.so.3",
                "/usr/lib/libfuse3.so.4",
                "/usr/lib64/libfuse3.so.4",
            ],
        },
        "userspace-filesystem-library",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/share/dbus-1/services/org.gtk.vfs.Daemon.service"],
        },
        "virtual-filesystem-daemon",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/lib/systemd/user/gvfs-daemon.service"],
        },
        "virtual-filesystem-daemon",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/share/dbus-1/services/org.gtk.vfs.MTPVolumeMonitor.service"],
        },
        "virtual-filesystem-mtp",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/lib/systemd/user/gvfs-mtp-volume-monitor.service"],
        },
        "virtual-filesystem-mtp",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/share/gvfs/mounts/mtp.mount"],
        },
        "virtual-filesystem-mtp",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/share/gvfs/remote-volume-monitors/mtp.monitor"],
        },
        "virtual-filesystem-mtp",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/share/dbus-1/services/org.gtk.vfs.GPhoto2VolumeMonitor.service"],
        },
        "virtual-filesystem-camera",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/lib/systemd/user/gvfs-gphoto2-volume-monitor.service"],
        },
        "virtual-filesystem-camera",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/share/gvfs/mounts/gphoto2.mount"],
        },
        "virtual-filesystem-camera",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/share/gvfs/remote-volume-monitors/gphoto2.monitor"],
        },
        "virtual-filesystem-camera",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/lib/udev/rules.d/69-libmtp.rules"],
        },
        "mtp-device-rules",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/lib/udev/hwdb.d/69-libmtp.hwdb"],
        },
        "mtp-device-rules",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/udev/rules.d/60-libgphoto2-6t64.rules",
                "/usr/lib/udev/rules.d/40-gphoto.rules",
                "/usr/lib/udev/rules.d/40-libgphoto2.rules",
            ],
        },
        "camera-library",
    ),
    (
        SystemRegularFile {
            candidates: &[
                "/usr/lib/udev/hwdb.d/20-libgphoto2-6t64.hwdb",
                "/usr/lib/udev/hwdb.d/20-gphoto.hwdb",
                "/usr/lib/udev/hwdb.d/20-gphoto2.hwdb",
            ],
        },
        "camera-library",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/lib/udev/rules.d/70-uaccess.rules"],
        },
        "session-services",
    ),
    (
        SystemRegularFile {
            candidates: &["/usr/lib/udev/rules.d/73-seat-late.rules"],
        },
        "session-services",
    ),
];

fn verify_transfer_device_contract() -> Result<()> {
    verify_transfer_device_contract_with(
        |artifact, need| {
            artifact
                .resolve_with_context("required phone/camera executable", |path| {
                    transfer_device_repair(path, need)
                })
                .map(|_| ())
        },
        |artifact, need| {
            artifact
                .resolve_with_context("required phone/camera package artifact", |path| {
                    transfer_device_repair(path, need)
                })
                .map(|_| ())
        },
    )
}

fn transfer_device_repair(path: &Path, need: &str) -> String {
    format!(
        "{} must be an immutable system artifact. Repair: {}. Verify: namei -l {}",
        path.display(),
        repair(&[need], true),
        path.display()
    )
}

fn verify_transfer_device_contract_with(
    mut executable: impl FnMut(SystemExecutable, &str) -> Result<()>,
    mut file: impl FnMut(SystemRegularFile, &str) -> Result<()>,
) -> Result<()> {
    for &(artifact, need) in TRANSFER_DEVICE_EXECUTABLES {
        executable(artifact, need)?;
    }
    for &(artifact, need) in TRANSFER_DEVICE_FILES {
        file(artifact, need)?;
    }
    Ok(())
}

pub(crate) fn check_connected_drm_devices(failures: &mut Vec<String>) {
    let mut cards = BTreeSet::new();
    if let Ok(entries) = fs::read_dir("/sys/class/drm") {
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if fs::read_to_string(entry.path().join("status"))
                .is_ok_and(|status| status.trim() == "connected")
            {
                if let Some(card) = name
                    .split('-')
                    .next()
                    .filter(|value| value.starts_with("card"))
                {
                    cards.insert(card.to_owned());
                }
            }
        }
    }
    failures.extend(validate_connected_drm_cards(&cards, |device| {
        fs::metadata(device).is_ok_and(|metadata| metadata.file_type().is_char_device())
    }));
}

pub(crate) fn validate_connected_drm_cards(
    cards: &BTreeSet<String>,
    is_character_device: impl Fn(&Path) -> bool,
) -> Vec<String> {
    if cards.is_empty() {
        return vec!["no connected DRM/KMS output was discovered. Repair: connect a monitor and load its kernel DRM driver. Verify: inspect /sys/class/drm/card*-*/status".to_owned()];
    }
    cards
        .iter()
        .filter_map(|card| {
            let device = PathBuf::from(format!("/dev/dri/{card}"));
            (!is_character_device(&device)).then(|| {
                format!(
                    "connected DRM node {} is absent or not a character device. Repair: load the required DRM driver and restore udev device nodes. Verify: test -c {}",
                    device.display(),
                    device.display()
                )
            })
        })
        .collect()
}

fn is_zero_size(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    let numeric_len = trimmed
        .bytes()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
        .count();
    let (number, suffix) = trimmed.split_at(numeric_len);
    let has_digit = number.bytes().any(|byte| byte.is_ascii_digit());
    let valid_number = has_digit && number.bytes().filter(|byte| *byte == b'.').count() <= 1;
    let valid_suffix = matches!(
        suffix.trim(),
        "" | "B"
            | "K"
            | "M"
            | "G"
            | "T"
            | "P"
            | "E"
            | "KiB"
            | "MiB"
            | "GiB"
            | "TiB"
            | "PiB"
            | "EiB"
            | "KB"
            | "MB"
            | "GB"
            | "TB"
            | "PB"
            | "EB"
    );
    valid_number && valid_suffix && number.bytes().all(|byte| byte == b'0' || byte == b'.')
}

/// How the kernel hands a crash to systemd-coredump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoredumpMode {
    Pipe,
    Socket,
}

impl CoredumpMode {
    /// The unit that takes the crash over.
    fn unit(self) -> &'static str {
        match self {
            Self::Pipe => "systemd-coredump.socket",
            Self::Socket => SYSTEMD_COREDUMPD_SERVICE,
        }
    }

    /// The sub-states in which that unit takes crashes, the usual one first.
    fn ready_states(self) -> &'static [&'static str] {
        match self {
            Self::Pipe => &["listening", "running"],
            Self::Socket => &["running"],
        }
    }
}

fn validate_core_pattern(
    pattern: &str,
    repair_hint: impl FnOnce() -> String,
) -> Result<CoredumpMode> {
    let trimmed = pattern.trim();
    if trimmed == SYSTEMD_COREDUMPD_PATTERN {
        return Ok(CoredumpMode::Socket);
    }
    let Some(rest) = trimmed.strip_prefix('|') else {
        bail!(
            "kernel.core_pattern is {trimmed:?}, not a systemd-coredump handler. Repair: {repair} and configure core_pattern for systemd-coredump. Verify: cat {CORE_PATTERN_PATH}",
            repair = repair_hint()
        );
    };
    let handler = rest.split_whitespace().next().unwrap_or("");
    if !matches!(
        handler,
        SYSTEMD_COREDUMP_PATH | SYSTEMD_COREDUMP_LEGACY_PATH
    ) {
        bail!(
            "kernel.core_pattern pipes to {handler:?}, not {SYSTEMD_COREDUMP_PATH} or {SYSTEMD_COREDUMPD_PATTERN}. Repair: {repair} and configure core_pattern for systemd-coredump. Verify: cat {CORE_PATTERN_PATH}",
            repair = repair_hint()
        );
    }
    Ok(CoredumpMode::Pipe)
}

fn validate_core_pipe_limit(value: &str, repair_hint: impl FnOnce() -> String) -> Result<()> {
    let trimmed = value.trim();
    if trimmed
        .parse::<u64>()
        .ok()
        .filter(|limit| *limit > 0)
        .is_none()
    {
        bail!(
            "kernel.core_pipe_limit is {trimmed:?}; systemd-coredump needs a positive limit so crashing processes stay inspectable. Repair: {repair} and apply systemd-coredump's sysctl configuration. Verify: cat {CORE_PIPE_LIMIT_PATH}",
            repair = repair_hint()
        );
    }
    Ok(())
}

fn validate_coredump_unit(
    mode: CoredumpMode,
    output: &std::process::Output,
    repair_hint: impl FnOnce() -> String,
) -> Result<()> {
    let unit = mode.unit();
    if !output.status.success() {
        bail!(
            "could not inspect {unit} ({}). Repair: {repair} and start {unit}. Verify: systemctl status {unit}",
            output.status,
            repair = repair_hint()
        );
    }
    let stdout =
        std::str::from_utf8(&output.stdout).with_context(|| format!("read {unit} state"))?;
    let mut load = None;
    let mut active = None;
    let mut sub = None;
    for line in stdout.lines() {
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "LoadState" => load = Some(value.trim()),
                "ActiveState" => active = Some(value.trim()),
                "SubState" => sub = Some(value.trim()),
                _ => {}
            }
        }
    }
    if load != Some("loaded")
        || active != Some("active")
        || sub.is_none_or(|sub| !mode.ready_states().contains(&sub))
    {
        bail!(
            "{unit} is not active and {} (LoadState={}, ActiveState={}, SubState={}). Repair: {repair} and run sudo systemctl start {unit}. Verify: systemctl status {unit}",
            mode.ready_states()[0],
            load.unwrap_or("unknown"),
            active.unwrap_or("unknown"),
            sub.unwrap_or("unknown"),
            repair = repair_hint()
        );
    }
    Ok(())
}

fn validate_coredump_config(config: &str, repair_hint: impl FnOnce() -> String) -> Result<()> {
    let mut in_coredump = false;
    let mut storage = "external".to_owned();
    let mut process_size_max: Option<String> = None;
    let mut external_size_max: Option<String> = None;
    let mut journal_size_max: Option<String> = None;
    for raw in config.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_coredump = line == "[Coredump]";
            continue;
        }
        if !in_coredump {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Storage" => {
                storage = if value.is_empty() {
                    "external".to_owned()
                } else {
                    value.to_ascii_lowercase()
                };
            }
            "ProcessSizeMax" => {
                process_size_max = (!value.is_empty()).then(|| value.to_owned());
            }
            "ExternalSizeMax" => {
                external_size_max = (!value.is_empty()).then(|| value.to_owned());
            }
            "JournalSizeMax" => {
                journal_size_max = (!value.is_empty()).then(|| value.to_owned());
            }
            _ => {}
        }
    }
    if storage == "none" {
        bail!(
            "systemd-coredump storage is disabled (Storage=none). Repair: {repair} and enable Storage=external or Storage=journal in coredump.conf. Verify: systemd-analyze cat-config systemd/coredump.conf",
            repair = repair_hint()
        );
    }
    if !matches!(storage.as_str(), "external" | "journal" | "both") {
        bail!(
            "systemd-coredump has an unrecognised Storage={storage:?} setting. Repair: configure Storage=external or Storage=journal in coredump.conf. Verify: systemd-analyze cat-config systemd/coredump.conf"
        );
    }
    if process_size_max.as_deref().is_some_and(is_zero_size) {
        bail!(
            "systemd-coredump processing is disabled (ProcessSizeMax=0). Repair: set a positive ProcessSizeMax in coredump.conf. Verify: systemd-analyze cat-config systemd/coredump.conf"
        );
    }
    let external_disabled = external_size_max.as_deref().is_some_and(is_zero_size);
    let journal_disabled = journal_size_max.as_deref().is_some_and(is_zero_size);
    if (storage == "external" && external_disabled)
        || (storage == "journal" && journal_disabled)
        || (storage == "both" && external_disabled && journal_disabled)
    {
        bail!(
            "systemd-coredump storage size limit is disabled for Storage={storage}. Repair: set a positive ExternalSizeMax/JournalSizeMax in coredump.conf. Verify: systemd-analyze cat-config systemd/coredump.conf"
        );
    }
    Ok(())
}

fn validate_coredumpctl_query(
    output: &std::process::Output,
    repair_hint: impl FnOnce() -> String,
) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(1)
        && stderr.contains("No coredumps found")
        && !stderr.contains("Permission denied")
        && !stderr.contains("Failed")
    {
        return Ok(());
    }
    bail!(
        "coredumpctl could not query the host crash journal ({}): {}. Repair: {repair} and verify journal access for this account. Verify: coredumpctl --no-pager list -n 1",
        output.status,
        stderr.trim(),
        repair = repair_hint()
    );
}

fn verify_coredump_contract_with(
    verify_handler: impl FnOnce() -> Result<()>,
    read_file: impl Fn(&str) -> Result<String>,
    mut run: impl FnMut(&mut Command, Duration, usize) -> Result<std::process::Output>,
    repair_hint: impl Fn(bool) -> String,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Err(error) = verify_handler() {
        errors.push(format!(
            "{error:#}. Repair: {repair}. Verify: namei -l {SYSTEMD_COREDUMP_PATH}",
            repair = repair_hint(true)
        ));
    }
    let mut mode = CoredumpMode::Pipe;
    match read_file(CORE_PATTERN_PATH) {
        Ok(pattern) => match validate_core_pattern(&pattern, || repair_hint(false)) {
            Ok(found) => mode = found,
            Err(error) => errors.push(format!("{error:#}")),
        },
        Err(error) => errors.push(format!(
            "cannot read {CORE_PATTERN_PATH}: {error:#}. Repair: restore /proc/sys/kernel visibility and configure systemd-coredump. Verify: cat {CORE_PATTERN_PATH}"
        )),
    }
    match read_file(CORE_PIPE_LIMIT_PATH) {
        Ok(limit) => {
            if let Err(error) = validate_core_pipe_limit(&limit, || repair_hint(false)) {
                errors.push(format!("{error:#}"));
            }
        }
        Err(error) => errors.push(format!(
            "cannot read {CORE_PIPE_LIMIT_PATH}: {error:#}. Repair: restore /proc/sys/kernel visibility and apply systemd-coredump's sysctl configuration. Verify: cat {CORE_PIPE_LIMIT_PATH}"
        )),
    }
    let mut unit_cmd = Command::new(SYSTEMCTL_PATH);
    unit_cmd
        .args([
            "show",
            mode.unit(),
            "--no-pager",
            "--property=LoadState",
            "--property=ActiveState",
            "--property=SubState",
        ])
        .env_clear()
        .env("LANG", "C.UTF-8");
    match run(&mut unit_cmd, Duration::from_secs(5), 4096)
        .and_then(|output| validate_coredump_unit(mode, &output, || repair_hint(false)))
    {
        Ok(()) => {}
        Err(error) => errors.push(format!("{error:#}")),
    }
    let mut config_cmd = Command::new(SYSTEMD_ANALYZE_PATH);
    config_cmd
        .args(["cat-config", "systemd/coredump.conf"])
        .env_clear()
        .env("LANG", "C.UTF-8");
    match run(&mut config_cmd, Duration::from_secs(5), 65536).and_then(|output| {
        if !output.status.success() {
            bail!(
                "systemd-analyze could not read systemd/coredump.conf ({}). Repair: restore systemd configuration readability. Verify: systemd-analyze cat-config systemd/coredump.conf",
                output.status
            );
        }
        validate_coredump_config(
            std::str::from_utf8(&output.stdout).context("read systemd/coredump.conf")?,
            || repair_hint(false),
        )
    }) {
        Ok(()) => {}
        Err(error) => errors.push(format!("{error:#}")),
    }
    let mut query_cmd = Command::new(COREDUMPCTL_PATH);
    query_cmd
        .args(["--no-pager", "list", "-n", "1"])
        .env_clear()
        .env("LC_ALL", "C")
        .env("LANG", "C.UTF-8");
    match run(&mut query_cmd, Duration::from_secs(5), 16384)
        .and_then(|output| validate_coredumpctl_query(&output, || repair_hint(false)))
    {
        Ok(()) => {}
        Err(error) => errors.push(format!("{error:#}")),
    }
    errors
}

/// Verifies that systemd-coredump is installed, wired into `core_pattern`
/// (as the program it pipes to or as the socket it sends to), listening for
/// crashes there, enabled in `coredump.conf`, and queryable through
/// `coredumpctl`, without aborting a process or leaving a core file on the host.
pub(crate) fn verify_coredump_contract(failures: &mut Vec<String>) {
    failures.extend(verify_coredump_contract_with(
        || {
            verify_stable_system_executable(
                Path::new(SYSTEMD_COREDUMP_PATH),
                "required crash-recording executable",
            )
        },
        |path| fs::read_to_string(path).with_context(|| format!("read {path}")),
        |command, timeout, maximum| {
            bounded_output(
                command,
                "inspect systemd-coredump host contract",
                timeout,
                maximum,
                maximum,
                None,
            )
        },
        |reinstall| repair(&["crash-reports"], reinstall),
    ));
}

pub(crate) fn functional_executable_storage_probe(failures: &mut Vec<String>) {
    let root_probe = PathBuf::from(format!(
        "{}{}",
        seeddesk::locations::EXEC_PROBE_PREFIX,
        Uuid::new_v4()
    ));
    let account_root = if unsafe { libc::geteuid() } != 0 {
        match seeddesk::locations::RuntimeLocations::for_uid(unsafe { libc::geteuid() }).and_then(
            |layout| {
                seeddesk::runtime_installation::prepare_storage(&layout)
                    .map(|_| layout.private_root().to_path_buf())
            },
        ) {
            Ok(path) => Some(path),
            Err(error) => {
                failures.push(format!("account runtime storage is unavailable: {error:#}. Repair its NSS home, then run make run-fast without sudo"));
                return;
            }
        }
    } else {
        None
    };
    let probe = account_root
        .as_ref()
        .map(|root| root.join(format!("exec-probe-{}", Uuid::new_v4())))
        .unwrap_or(root_probe);
    let result = (|| -> Result<()> {
        seeddesk_atomic_file::write(&probe, b"#!/bin/sh\nexit 0\n")
            .context("write executable-storage probe")?;
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o700))
            .context("make executable-storage probe executable")?;
        let status = Command::new(&probe)
            .status()
            .context("execute probe from the selected runtime storage")?;
        if !status.success() {
            bail!("executable-storage probe returned {status}");
        }
        Ok(())
    })();
    let cleanup = fs::remove_file(&probe);
    if let Err(error) = result {
        failures.push(format!(
            "{} cannot host SeedDesk's launch artifacts: {error:#}. Repair: make the selected runtime filesystem writable by its owner and executable (without noexec). Verify: copy and execute a file there", probe.parent().unwrap_or(Path::new("/var/lib")).display()
        ));
    } else if let Err(error) = cleanup {
        failures.push(format!(
            "the executable-storage probe passed but its exact file could not be removed: {error}. Repair: remove {} and restore permissions for the runtime owner. Verify: test ! -e {}",
            probe.display(),
            probe.display()
        ));
    }
}

/// One fixed bound for the root preflight probe, matching the desktop probe.
fn wireplumber_policy_with(
    run: impl FnOnce(&mut Command, Duration, usize) -> Result<std::process::Output>,
) -> Result<seeddesk::host_software::WirePlumberPolicy> {
    let mut command = Command::new(WIREPLUMBER_PATH);
    command.arg("--version").env_clear().env("LANG", "C.UTF-8");
    let version = run(&mut command, Duration::from_secs(5), 4096)?;
    if !version.status.success() {
        bail!("WirePlumber could not report its installed version");
    }
    seeddesk::host_software::WirePlumberPolicy::from_version_output(
        std::str::from_utf8(&version.stdout).context("read installed WirePlumber version")?,
    )
}

#[cfg(test)]
mod wireplumber_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn the_root_version_probe_has_the_desktop_time_and_output_bounds() {
        let policy = wireplumber_policy_with(|command, timeout, maximum| {
            assert_eq!(command.get_program(), WIREPLUMBER_PATH);
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["--version"]);
            assert_eq!(timeout, Duration::from_secs(5));
            assert_eq!(maximum, 4096);
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: b"Compiled with libwireplumber 0.4.17\n".to_vec(),
                stderr: Vec::new(),
            })
        })
        .unwrap();
        assert_eq!(policy, seeddesk::host_software::WirePlumberPolicy::Legacy);
        assert!(wireplumber_policy_with(|_, _, _| anyhow::bail!("probe timed out")).is_err());
    }
}

#[cfg(test)]
mod transfer_device_tests {
    use super::*;

    #[test]
    fn every_declared_phone_camera_artifact_is_required() {
        let mut executables = Vec::new();
        let mut files = Vec::new();
        verify_transfer_device_contract_with(
            |artifact, need| {
                executables.push((artifact.candidates, need.to_owned()));
                Ok(())
            },
            |artifact, need| {
                files.push((artifact.candidates, need.to_owned()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(executables.len(), TRANSFER_DEVICE_EXECUTABLES.len());
        assert_eq!(files.len(), TRANSFER_DEVICE_FILES.len());
        for profile in seeddesk::host_profiles::all_profiles(include_str!(
            "../../../../config/host-requirements.json"
        ))
        .unwrap()
        {
            for (_, need) in executables.iter().chain(&files) {
                let names = profile.names_for_needs(&[need.as_str()]).unwrap();
                assert!(
                    !names.is_empty(),
                    "{} has no provider for {need}",
                    profile.id
                );
            }
        }
    }

    /// The transfer-device libraries a stock Fedora Workstation 44 guest
    /// installs, as Fedora 44 packages them: all in /usr/lib64, with
    /// no /usr/lib or multiarch copies, and libfuse3 at ABI 4.
    const FEDORA_44_LIBRARIES: &[&str] = &[
        "/usr/lib64/gvfs/libgvfscommon.so",
        "/usr/lib64/gvfs/libgvfsdaemon.so",
        "/usr/lib64/libgio-2.0.so.0",
        "/usr/lib64/libgobject-2.0.so.0",
        "/usr/lib64/libglib-2.0.so.0",
        "/usr/lib64/libgudev-1.0.so.0",
        "/usr/lib64/libusb-1.0.so.0",
        "/usr/lib64/libmtp.so.9",
        "/usr/lib64/libgphoto2.so.6",
        "/usr/lib64/libgphoto2_port.so.12",
        "/usr/lib64/libfuse3.so.4",
    ];

    fn selected_in(layout: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        TRANSFER_DEVICE_FILES
            .iter()
            .filter_map(|(artifact, _)| {
                seeddesk::system_executables::first_verified_path(artifact.candidates, |path| {
                    Ok(layout.contains(path).then(|| path.to_owned()))
                })
                .ok()
            })
            .collect()
    }

    #[test]
    fn every_recorded_fedora_library_is_selected_exactly_once() {
        let layout: BTreeSet<PathBuf> = FEDORA_44_LIBRARIES.iter().map(PathBuf::from).collect();
        assert_eq!(selected_in(&layout), layout);
        let selections = TRANSFER_DEVICE_FILES
            .iter()
            .filter(|(artifact, _)| {
                artifact
                    .candidates
                    .iter()
                    .any(|path| layout.contains(Path::new(path)))
            })
            .count();
        assert_eq!(selections, FEDORA_44_LIBRARIES.len());
    }

    #[test]
    fn arch_keeps_its_usr_lib_selection_through_its_lib64_alias() {
        // Arch's /usr/lib64 is a link to lib, so each of its libraries is
        // reachable under both names; the earlier /usr/lib name still wins.
        let arch: Vec<&str> = FEDORA_44_LIBRARIES
            .iter()
            .map(|path| path.strip_prefix("/usr/lib64/").unwrap())
            .collect();
        let layout: BTreeSet<PathBuf> = arch
            .iter()
            .flat_map(|name| [format!("/usr/lib/{name}"), format!("/usr/lib64/{name}")])
            .map(PathBuf::from)
            .collect();
        let expected: BTreeSet<PathBuf> = arch
            .iter()
            .map(|name| PathBuf::from(format!("/usr/lib/{name}")))
            .collect();
        assert_eq!(selected_in(&layout), expected);
    }

    #[test]
    fn a_refused_backend_or_module_stops_without_another_transport() {
        let result = verify_transfer_device_contract_with(
            |_, need| {
                if need == "virtual-filesystem-mtp" {
                    bail!("MTP backend is unavailable");
                }
                Ok(())
            },
            |_, _| panic!("files must not be probed after the backend refusal"),
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "MTP backend is unavailable"
        );
        let mut reached = Vec::new();
        let result = verify_transfer_device_contract_with(
            |_, _| Ok(()),
            |_, need| {
                reached.push(need.to_owned());
                bail!("GIO module is untrusted");
            },
        );
        assert_eq!(result.unwrap_err().to_string(), "GIO module is untrusted");
        assert_eq!(reached, ["virtual-filesystem-client"]);
    }
}

#[cfg(test)]
mod coredump_contract_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn test_repair_hint(reinstall: bool) -> String {
        if reinstall {
            "reinstall systemd-coredump".to_owned()
        } else {
            "install systemd-coredump".to_owned()
        }
    }

    fn status(code: i32) -> std::process::ExitStatus {
        std::process::ExitStatus::from_raw(code << 8)
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
        std::process::Output {
            status: status(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn healthy_run(
        socket_out: &str,
        config_out: &str,
        query_out: std::process::Output,
    ) -> impl FnMut(&mut Command, Duration, usize) -> Result<std::process::Output> {
        let socket_out = socket_out.to_owned();
        let config_out = config_out.to_owned();
        move |command, timeout, _maximum| {
            assert_eq!(timeout, Duration::from_secs(5));
            let program = command.get_program().to_string_lossy();
            match program.as_ref() {
                SYSTEMCTL_PATH => Ok(output(0, &socket_out, "")),
                SYSTEMD_ANALYZE_PATH => Ok(output(0, &config_out, "")),
                COREDUMPCTL_PATH => Ok(query_out.clone()),
                other => panic!("unexpected probe command: {other}"),
            }
        }
    }

    #[test]
    fn healthy_coredump_contract_passes_without_aborting_a_child() {
        for pattern in [
            "|/usr/lib/systemd/systemd-coredump %P %u %g %s %t 9223372036854775808 %h %d\n",
            "|/usr/lib/systemd/systemd-coredump %P %u %g %s %t %c %h %d %F\n",
            "|/lib/systemd/systemd-coredump %P %u %g %s %t %c %h\n",
        ] {
            for query in [
                output(0, "TIME PID UID GID SIG COREFILE EXE\n", ""),
                output(1, "", "No coredumps found.\n"),
            ] {
                let errors = verify_coredump_contract_with(
                    || Ok(()),
                    |path| match path {
                        CORE_PATTERN_PATH => Ok(pattern.to_owned()),
                        CORE_PIPE_LIMIT_PATH => Ok("16\n".to_owned()),
                        other => panic!("unexpected file read: {other}"),
                    },
                    healthy_run(
                        "LoadState=loaded\nActiveState=active\nSubState=listening\n",
                        "[Coredump]\n#Storage=external\n#ProcessSizeMax=32G\n",
                        query,
                    ),
                    test_repair_hint,
                );
                assert!(errors.is_empty(), "{pattern:?}: {errors:?}");
            }
        }
    }

    /// The errors of a host with `pattern` on which only `unit` is loaded, in `sub`.
    fn errors_with_unit(pattern: &str, unit: &str, sub: &str) -> Vec<String> {
        let state = format!("LoadState=loaded\nActiveState=active\nSubState={sub}\n");
        let mut others = healthy_run(
            "",
            "[Coredump]\n#Storage=external\n",
            output(1, "", "No coredumps found.\n"),
        );
        verify_coredump_contract_with(
            || Ok(()),
            |path| match path {
                CORE_PATTERN_PATH => Ok(format!("{pattern}\n")),
                CORE_PIPE_LIMIT_PATH => Ok("16\n".to_owned()),
                other => panic!("unexpected file read: {other}"),
            },
            |command, timeout, maximum| {
                if command.get_program() != SYSTEMCTL_PATH {
                    return others(command, timeout, maximum);
                }
                Ok(if command.get_args().any(|argument| argument == unit) {
                    output(0, &state, "")
                } else {
                    output(
                        0,
                        "LoadState=not-found\nActiveState=inactive\nSubState=dead\n",
                        "",
                    )
                })
            },
            test_repair_hint,
        )
    }

    #[test]
    fn each_coredump_pattern_needs_its_own_unit_in_its_own_state() {
        let pipe = "|/usr/lib/systemd/systemd-coredump %P %u %g %s %t %c %h %d %F %I";
        let (socket, service) = ("systemd-coredump.socket", "systemd-coredumpd.service");
        for (pattern, unit, sub) in [
            (pipe, socket, "listening"),
            (SYSTEMD_COREDUMPD_PATTERN, service, "running"),
        ] {
            let errors = errors_with_unit(pattern, unit, sub);
            assert!(errors.is_empty(), "{pattern}: {errors:?}");
        }
        for (pattern, needed, unit, sub) in [
            (pipe, socket, service, "running"),
            (pipe, socket, socket, "dead"),
            (SYSTEMD_COREDUMPD_PATTERN, service, socket, "listening"),
            (SYSTEMD_COREDUMPD_PATTERN, service, service, "listening"),
        ] {
            let errors = errors_with_unit(pattern, unit, sub);
            assert_eq!(errors.len(), 1, "{pattern}, {unit} {sub}: {errors:?}");
            assert!(errors[0].starts_with(needed), "{errors:?}");
        }
        for foreign in [
            "@@/run/systemd/foreign/kernel",
            "@/run/systemd/coredumpd/kernel",
        ] {
            assert!(validate_core_pattern(foreign, || test_repair_hint(false)).is_err());
        }
    }

    #[test]
    fn coredump_contract_rejects_misconfigured_pattern_limit_socket_config_and_query() {
        let errors = verify_coredump_contract_with(
            || bail!("missing systemd-coredump"),
            |path| match path {
                CORE_PATTERN_PATH => Ok("|/usr/share/apport/apport -p%p\n".to_owned()),
                CORE_PIPE_LIMIT_PATH => Ok("0\n".to_owned()),
                other => panic!("unexpected file read: {other}"),
            },
            healthy_run(
                "LoadState=masked\nActiveState=inactive\nSubState=dead\n",
                "[Coredump]\nStorage=none\n",
                output(1, "", "Failed to open journal: Permission denied\n"),
            ),
            test_repair_hint,
        );
        assert_eq!(errors.len(), 6, "{errors:?}");
        assert!(errors[0].contains("missing systemd-coredump"));
        assert!(errors[1].contains("core_pattern"));
        assert!(errors[2].contains("core_pipe_limit"));
        assert!(errors[3].contains("systemd-coredump.socket"));
        assert!(errors[4].contains("Storage=none"));
        assert!(errors[5].contains("coredumpctl"));
    }

    #[test]
    fn coredump_config_respects_drop_in_overrides_and_zero_size_limits() {
        let hint = || test_repair_hint(false);
        assert!(validate_coredump_config(
            "[Coredump]\nStorage=none\n# /etc/systemd/coredump.conf.d/10-enable.conf\n[Coredump]\nStorage=external\n",
            hint,
        )
        .is_ok());
        assert!(
            validate_coredump_config("[Coredump]\nStorage=journal\nExternalSizeMax=0\n", hint,)
                .is_ok()
        );
        assert!(validate_coredump_config(
            "[Coredump]\nStorage=external\nExternalSizeMax=0B\n",
            hint,
        )
        .is_err());
        assert!(validate_coredump_config("[Coredump]\nProcessSizeMax=0\n", hint).is_err());
        assert!(
            validate_coredump_config("[Coredump]\nStorage=journal\nJournalSizeMax=0M\n", hint,)
                .is_err()
        );
        assert!(validate_coredump_config(
            "[Coredump]\nStorage=both\nExternalSizeMax=0\nJournalSizeMax=0\n",
            hint,
        )
        .is_err());
        assert!(validate_coredump_config(
            "[Coredump]\nStorage=both\nExternalSizeMax=0\nJournalSizeMax=64M\n",
            hint,
        )
        .is_ok());
        assert!(validate_coredump_config("[Coredump]\nStorage=none\nStorage=\n", hint).is_ok());
    }

    #[test]
    fn bounded_output_preserves_empty_coredumpctl_exit_status() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 'No coredumps found.\\n' >&2; exit 1"]);
        let result = bounded_output(
            &mut command,
            "inspect systemd-coredump host contract",
            Duration::from_secs(5),
            4096,
            4096,
            None,
        )
        .unwrap();
        assert!(validate_coredumpctl_query(&result, || test_repair_hint(false)).is_ok());
    }
}
