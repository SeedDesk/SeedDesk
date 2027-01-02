//! Account installation and passwordless restart of the registered broker.
use crate::artifacts::probe::{
    current_account_identity, generation_build_id, verify_generation_bundle_paths_with_probe,
    ArtifactProbeSandbox,
};
use anyhow::{anyhow, ensure, Context, Result};
use seeddesk::{
    locations::{self, RuntimeLocations},
    login_session,
    runtime_installation::{InstalledRuntime, PreparedInstallation},
    session_supervisor::{self, BrokerState},
};
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub(crate) struct PreparedAccountRuntime {
    pub(crate) layout: RuntimeLocations,
    installation: PreparedInstallation,
    candidate: String,
}

pub(crate) struct InstalledAccountRuntime {
    pub(crate) layout: RuntimeLocations,
    installation: InstalledRuntime,
    previous_candidate: Option<String>,
}

impl InstalledAccountRuntime {
    pub(crate) fn rollback(&mut self) -> Result<()> {
        self.layout.withdraw_activation()?;
        self.installation.rollback()?;
        let reference = self.layout.resolve(locations::CANONICAL_GENERATION_PATH);
        if let Some(previous) = &self.previous_candidate {
            crate::generation::canonical::update_canonical_generation_with_sync(
                &reference,
                previous,
                &crate::artifacts::filesystem::sync_directory,
            )?;
        } else {
            match std::fs::remove_file(&reference) {
                Ok(()) => crate::artifacts::filesystem::sync_directory(
                    reference.parent().context("generation reference parent")?,
                )?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

pub(crate) fn application_paths(
    artifact: &Path,
    files: impl IntoIterator<Item = PathBuf>,
) -> BTreeMap<String, PathBuf> {
    files
        .into_iter()
        .filter_map(|name| {
            let relative = name.strip_prefix("applications").ok()?;
            if relative.components().count() != 1 {
                return None;
            }
            Some((relative.to_str()?.to_owned(), artifact.join(name)))
        })
        .collect()
}

pub(crate) fn verify_account_build_ids(
    artifact: &Path,
    expected: &str,
    mut probe: impl FnMut(&Path, &str) -> Result<String>,
) -> Result<()> {
    for name in [
        "seeddesk",
        "seeddeskctl",
        "seeddesk-desktop",
        "seeddesk-renderer",
    ] {
        ensure!(
            probe(&artifact.join(name), name)? == expected,
            "the account runtime contains a different {name} build than requested {expected}"
        );
    }
    Ok(())
}

pub(crate) fn probe_login_contracts(
    probe: &impl crate::artifacts::probe::ArtifactProbe,
    controller: &Path,
) -> Option<Vec<u32>> {
    let answer = probe
        .output(
            controller,
            crate::session::account::LOGIN_CONTRACTS_ARGUMENT,
            "target login contracts",
            256,
        )
        .ok()?;
    let mut contracts = Vec::new();
    for raw in answer.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let version = trimmed.parse::<u32>().ok()?;
        if version == 0 {
            return None;
        }
        contracts.push(version);
    }
    seeddesk::saved_builds::normalize_spoken_login_contracts(&contracts).ok()
}

pub(crate) fn prepare_open_files(
    files: &BTreeMap<PathBuf, File>,
    expected: &str,
    saved_build_meta: Option<seeddesk::saved_builds::SavedBuildMetaInput>,
) -> Result<PreparedAccountRuntime> {
    let identity = current_account_identity()?;
    let layout = RuntimeLocations::for_account(identity.uid, &identity.home)?;
    seeddesk::desktop_protocol::validate_build_identity(expected)?;
    ensure!(
        expected != seeddesk::build_identity::UNIDENTIFIED_BUILD_ID,
        "account launch requires an identified build"
    );
    let names: Vec<_> = files.keys().cloned().collect();
    let installation = PreparedInstallation::prepare_open_files_with_saved_build_meta(
        layout.clone(),
        files,
        saved_build_meta,
        |artifact| {
            let probe = ArtifactProbeSandbox::new(identity.clone(), [identity.home.clone()])
                .with_visible_artifacts(artifact.to_path_buf());
            verify_account_build_ids(artifact, expected, |path, name| {
                generation_build_id(&probe, path, name)
            })?;
            let applications = application_paths(artifact, names.clone());
            verify_generation_bundle_paths_with_probe(
                &artifact.join("seeddesk-desktop"),
                &artifact.join("seeddesk-renderer"),
                &applications,
                Some(expected),
                &probe,
            )?;
            Ok(probe_login_contracts(&probe, &artifact.join("seeddeskctl")))
        },
    )?;
    let artifact = installation.artifacts();
    let catalog = layout.resolve(locations::GENERATION_CATALOG_DIRECTORY);
    let probe = ArtifactProbeSandbox::new(identity.clone(), [identity.home.clone()])
        .with_visible_artifacts(catalog.clone());
    let candidate = crate::generation::publication::publish_generation_to_with_probe(
        &catalog,
        &layout.resolve(locations::CANONICAL_GENERATION_PATH),
        &artifact.join("seeddesk-desktop"),
        &artifact.join("seeddesk-renderer"),
        &application_paths(&artifact, names),
        false,
        Some(expected),
        &probe,
        None,
        &crate::artifacts::filesystem::sync_directory,
    )?;
    Ok(PreparedAccountRuntime {
        layout,
        installation,
        candidate,
    })
}

/// Captures whether the predecessor held a valid activation before `PreparedInstallation::commit`
/// withdraws it, so a failed finish can republish it on rollback while still holding the exclusive
/// installation lock.
struct PredecessorActivation {
    was_active: bool,
}

impl PredecessorActivation {
    fn capture(layout: &RuntimeLocations) -> Self {
        Self {
            was_active: layout.verify_activation().is_ok(),
        }
    }

    fn republish_if_restored(
        self,
        installed: &InstalledAccountRuntime,
        republish: impl FnOnce(&RuntimeLocations) -> Result<()>,
    ) -> Result<()> {
        if self.was_active && installed.installation.previous.is_some() {
            republish(&installed.layout)?;
        }
        Ok(())
    }
}

impl PreparedAccountRuntime {
    pub(crate) fn user_runtime_hash(&self) -> &str {
        self.installation.user_runtime_hash()
    }

    pub(crate) fn commit(self) -> Result<InstalledAccountRuntime> {
        self.commit_with(
            |reference, candidate| {
                crate::generation::canonical::update_canonical_generation_with_sync(
                    reference,
                    candidate,
                    &crate::artifacts::filesystem::sync_directory,
                )
            },
            select_session_program,
            RuntimeLocations::publish_activation,
        )
    }

    fn commit_with(
        self,
        update_canonical: impl FnOnce(&Path, &str) -> Result<()>,
        select_session: impl FnOnce(&RuntimeLocations) -> Result<()>,
        republish_activation: impl FnOnce(&RuntimeLocations) -> Result<()>,
    ) -> Result<InstalledAccountRuntime> {
        let reference = self.layout.resolve(locations::CANONICAL_GENERATION_PATH);
        let previous_candidate = if reference.try_exists()? {
            Some(crate::generation::canonical::read_canonical_generation_ref(
                &reference,
            )?)
        } else {
            None
        };
        let predecessor_activation = PredecessorActivation::capture(&self.layout);
        let mut installed = InstalledAccountRuntime {
            installation: self.installation.commit()?,
            layout: self.layout,
            previous_candidate,
        };
        let finish = (|| {
            update_canonical(&reference, &self.candidate)?;
            select_session(&installed.layout)
        })();
        if let Err(error) = finish {
            installed
                .rollback()
                .context("restore account installation after commit failed")?;
            predecessor_activation
                .republish_if_restored(&installed, republish_activation)
                .context("republish predecessor activation after commit failed")?;
            return Err(error);
        }
        Ok(installed)
    }
}

pub(crate) fn select_session_program(layout: &RuntimeLocations) -> Result<()> {
    ensure!(
        layout.uid() == unsafe { libc::geteuid() },
        "only the account selects its session program"
    );
    crate::process::command(
        Command::new(crate::session::login::CONSOLE_LOGIN_ENTRY_PATH)
            .arg("--select")
            .arg(layout.resolve(locations::SESSION_PROGRAM_PATH)),
        "select the account runtime's session program",
    )
}

pub(crate) fn runtime_files(
    artifacts: Vec<(std::ffi::OsString, PathBuf)>,
) -> Result<BTreeMap<PathBuf, File>> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut files = BTreeMap::new();
    for (name, source) in artifacts {
        let Some(name) = name.to_str() else {
            anyhow::bail!("non-UTF-8 account runtime artifact");
        };
        let destination = match name {
            seeddesk_ui::text_layout::fonts::CJK_ASSET => {
                PathBuf::from(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY)
                    .join(seeddesk_ui::text_layout::fonts::CJK_INSTALLED)
            }
            seeddesk_ui::text_layout::fonts::LOCALE_CATALOGS_ASSET => {
                PathBuf::from(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY)
                    .join(seeddesk_ui::text_layout::fonts::LOCALE_CATALOGS_INSTALLED)
            }
            "seeddesk" | "seeddeskctl" | "seeddesk-desktop" | "seeddesk-renderer"
            | "sdscheduler" => PathBuf::from(name),
            "Xwayland" => PathBuf::from("xserver/Xwayland"),
            name => {
                let Some(artifact) = seeddesk::canonical_build::generation_application_name(name)
                else {
                    continue;
                };
                PathBuf::from("applications").join(artifact)
            }
        };
        let input = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&source)
            .with_context(|| {
                let description = if name == "Xwayland" { "X server" } else { name };
                format!("open {description} artifact {}", source.display())
            })?;
        ensure!(
            files.insert(destination, input).is_none(),
            "duplicate account runtime artifact"
        );
    }
    Ok(files)
}

fn classify_launch_acceptance(
    project_root: &Path,
    expected: &str,
    source_head_oid: Option<&str>,
    files: &BTreeMap<PathBuf, File>,
) -> seeddesk::saved_builds::Acceptance {
    use seeddesk::saved_builds::{hash_open_files, is_valid_hex40, is_valid_hex64, Acceptance};
    if expected.ends_with("-dirty") {
        return Acceptance::Dirty;
    }
    let is_commit_oid = |oid: &str| is_valid_hex40(oid) || is_valid_hex64(oid);
    let candidate_oid = source_head_oid
        .filter(|oid| is_commit_oid(oid))
        .or_else(|| is_commit_oid(expected).then_some(expected));
    let Some(candidate_oid) = candidate_oid else {
        return Acceptance::Unknown;
    };
    let verified = (|| -> Result<Acceptance> {
        let git_common = crate::restart::git_common_directory(project_root)?;
        let Some(proof) =
            seeddesk::canonical_build::CanonicalBuildProof::open(&git_common, candidate_oid)?
        else {
            return Ok(Acceptance::Ungated);
        };
        if !proof.acceptance().is_gated() || proof.runtime_head_oid() != expected {
            return Ok(Acceptance::Ungated);
        }
        let launch_hash = hash_open_files(files)?;
        let proof_files = runtime_files(proof.artifact_paths()?)?;
        let proof_hash = hash_open_files(&proof_files)?;
        Ok(if launch_hash == proof_hash {
            Acceptance::Gated
        } else {
            Acceptance::Ungated
        })
    })();
    match verified {
        Ok(acceptance) => acceptance,
        Err(error) => {
            eprintln!(
                "seeddesk: could not verify gated canonical build proof for saved-build metadata ({error:#}); recording acceptance as ungated"
            );
            Acceptance::Ungated
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn launch(
    compositor: &Path,
    controller: &Path,
    desktop: &Path,
    renderer: &Path,
    xwayland: &Path,
    applications: &[String],
    project_root: &Path,
    expected: &str,
    source_head_oid: Option<&str>,
    commit_subject: Option<&str>,
    login: &super::LaunchLogin,
) -> Result<()> {
    require_account_mode()?;
    ensure!(
        matches!(login, super::LaunchLogin::Console),
        "an account kept-login restart uses account-restart, never the root worker"
    );
    ensure!(
        verify_calling_login().is_err(),
        "use make run-fast inside the account session to restart its registered broker"
    );
    let identity = current_account_identity()?;
    crate::preflight::agents::verify_project_root(project_root, &identity)?;
    crate::preflight::agents::verify_mutator_software_contract(&identity)?;
    if let Err(error) = crate::preflight::verify_installed_unlock_policy(identity.uid) {
        eprintln!("SeedDesk's screen unlock policy needs attention: {error:#}. The account login continues. Run sudo make run-fast, or repair /etc/pam.d/seeddesk-unlock.");
    }
    crate::device_groups::verify(identity.uid, None)?;
    crate::session::login::require_console_login_package()?;
    let host = crate::session::host::discover_host_desktop_session(identity.uid)?;
    crate::session::host::verify_physical_state(&host)?;
    let mut paths = vec![
        (
            seeddesk_ui::text_layout::fonts::CJK_ASSET.into(),
            compositor
                .parent()
                .context("runtime artifact directory")?
                .join(seeddesk_ui::text_layout::fonts::CJK_ASSET),
        ),
        (
            seeddesk_ui::text_layout::fonts::LOCALE_CATALOGS_ASSET.into(),
            compositor
                .parent()
                .context("runtime artifact directory")?
                .join(seeddesk_ui::text_layout::fonts::LOCALE_CATALOGS_ASSET),
        ),
        ("seeddesk".into(), compositor.to_path_buf()),
        ("seeddeskctl".into(), controller.to_path_buf()),
        ("seeddesk-desktop".into(), desktop.to_path_buf()),
        ("seeddesk-renderer".into(), renderer.to_path_buf()),
        (
            "sdscheduler".into(),
            compositor
                .parent()
                .context("runtime artifact directory")?
                .join("sdscheduler"),
        ),
        ("Xwayland".into(), xwayland.to_path_buf()),
    ];
    for (id, path) in crate::generation::activation::parse_application_artifacts(applications)? {
        paths.push((format!("seeddesk-{id}").into(), path));
    }
    let opened_files = runtime_files(paths)?;
    let acceptance =
        classify_launch_acceptance(project_root, expected, source_head_oid, &opened_files);
    let subject = commit_subject
        .map(seeddesk::saved_builds::sanitize_commit_subject)
        .unwrap_or_else(|| {
            crate::restart::commit_subject(project_root, "HEAD").unwrap_or_default()
        });
    let saved_build_meta = seeddesk::saved_builds::SavedBuildMetaInput {
        build_id: expected.to_owned(),
        commit_subject: subject,
        acceptance,
        spoken_login_contracts: None,
    };
    let prepared = prepare_open_files(&opened_files, expected, Some(saved_build_meta))?;
    crate::session::host::verify_physical_state(&host)?;
    let unit = crate::session::login::console_login_unit(&identity.user)?;
    close_account_console(identity.uid, &unit)?;
    let mut installed = prepared.commit()?;
    let result = (|| {
        installed.layout.publish_activation()?;
        crate::session::login::open_account_console(&identity, &installed.layout)?;
        wait_for_build(&installed.layout, expected, None)
    })();
    if let Err(error) = result {
        close_account_console(identity.uid, &unit)
            .context("retire the failed account login before rollback")?;
        installed.rollback()?;
        // Account authority never falls back to a root broker. A first
        // installation has no predecessor; its repair stays an account action.
        if installed.layout.resolve(locations::BROKER_PATH).is_file() {
            installed.layout.publish_activation()?;
            select_session_program(&installed.layout)?;
            crate::session::login::open_account_console(&identity, &installed.layout)?;
        }
        return Err(error)
            .context("account launch failed; run make run-fast without sudo to repair it");
    }
    // Still holding InstalledAccountRuntime (install.lock Exclusive) after
    // verified host-matched canonical launch passed readiness: clear loaded-build pins
    // and split-brain notices atomically before releasing the lock.
    let _ = seeddesk::saved_builds::remove_loaded_build(&installed.layout);
    let _ = seeddesk::saved_builds::remove_suppress_ready_record(&installed.layout);
    let _ = seeddesk::root_work::publish_login_notice(&installed.layout, "");
    println!("Account SeedDesk runs requested build {expected}");
    Ok(())
}

fn close_account_console(uid: u32, unit: &str) -> Result<()> {
    crate::session::login::account_console_unit(
        uid,
        "stop",
        unit,
        "close the preceding account console login",
    )?;
    crate::session::cleanup::wait_for_target_vt_release()
        .context("wait for the closed account PAM login to release VT9")
}

pub(crate) fn restart_request(project: &Path, expected_head: &str) -> Result<()> {
    require_account_mode()?;
    let staged = crate::restart::stage_account_restart(project, expected_head)?;
    let controller = staged.path().join("seeddeskctl");
    let uid = unsafe { libc::geteuid() };
    let status = Command::new(seeddesk::SYSTEMD_RUN_PATH)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path=/run/user/{uid}/bus"),
        )
        .stdin(Stdio::null())
        .current_dir("/")
        .args([
            "--user",
            "--quiet",
            "--wait",
            "--collect",
            "--service-type=exec",
            "--unit=seeddesk-account-restart",
            "--property=SyslogIdentifier=seeddesk",
            "--property=KillMode=control-group",
            "--",
        ])
        .arg(controller)
        .arg("account-restart-worker")
        .arg("--project-root")
        .arg(project)
        .arg("--expected-head")
        .arg(expected_head)
        .status()?;
    ensure!(
        status.success(),
        "the account restart failed; see journalctl --user -u seeddesk-account-restart"
    );
    Ok(())
}

pub(crate) fn require_account_mode() -> Result<()> {
    let mode = locations::broker_mode::read()?;
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "account restart must run without sudo"
    );
    ensure!(
        mode == locations::broker_mode::LaunchMode::Account,
        "{}",
        locations::broker_mode::MISSING_RECORD_GUIDANCE
    );
    Ok(())
}

pub(crate) fn verify_calling_login() -> Result<()> {
    let uid = unsafe { libc::geteuid() };
    let layout = RuntimeLocations::for_uid(uid)?;
    let (registered_uid, login) = seeddesk::session_supervisor::login(layout.runtime_directory())?;
    ensure!(
        registered_uid == uid,
        "the adopted account login belongs to another account"
    );
    let placement = seeddesk::login_session::session_containing_process(std::process::id())
        .context("the caller is outside a login")?;
    ensure!(
        placement.id == login.id && placement.belongs_to(uid),
        "this command is outside the registered account broker login"
    );
    Ok(())
}

/// A SeedDesk login of this account, and whether its desktop can restart in place.
#[derive(Debug)]
pub(crate) struct SeedDeskLogin {
    pub(crate) id: String,
    pub(crate) ready: Result<()>,
}

/// Names the login by its supervisor, or by root's record of the login it prepared when that does
/// not answer. logind's desktop name cannot: a display manager may leave it empty.
fn registered_login(
    uid: u32,
    supervised: io::Result<(u32, String)>,
    desktop: impl FnOnce() -> io::Result<BrokerState>,
    recorded_scope: impl FnOnce() -> io::Result<PathBuf>,
) -> Option<SeedDeskLogin> {
    match supervised {
        Ok((owner, id)) => (owner == uid).then(|| SeedDeskLogin {
            id,
            ready: match desktop() {
                Ok(state) if state.ready && state.token != 0 => Ok(()),
                Ok(_) => Err(anyhow!("its desktop is not ready")),
                Err(error) => Err(error.into()),
            },
        }),
        Err(error) => {
            let scope = recorded_scope().ok()?;
            let group = scope.strip_prefix(login_session::CONTROL_GROUP_ROOT).ok()?;
            let login = login_session::session_containing_control_group(&format!(
                "0::/{}",
                group.display()
            ))?;
            login.belongs_to(uid).then(|| SeedDeskLogin {
                id: login.id,
                ready: Err(error.into()),
            })
        }
    }
}

/// The SeedDesk login of this account that the computer's screen shows, wherever the caller is.
pub(crate) fn login_on_screen() -> Result<Option<SeedDeskLogin>> {
    let uid = unsafe { libc::geteuid() };
    let layout = RuntimeLocations::for_uid(uid)?;
    let runtime = layout.runtime_directory();
    let Some(login) = registered_login(
        uid,
        session_supervisor::login(runtime).map(|(owner, login)| (owner, login.id)),
        || session_supervisor::broker_state(runtime),
        session_supervisor::recorded_login_scope,
    ) else {
        return Ok(None);
    };
    let on_screen = crate::session::host::session_is_on_screen(&login.id, uid)
        .context("tell whether SeedDesk is on this computer's screen")?;
    Ok(on_screen.then_some(login))
}

/// The login a restart is for: the caller's own, or the one on the screen for a caller outside it.
pub(crate) fn verify_restart_login() -> Result<()> {
    let Err(outside) = verify_calling_login() else {
        return Ok(());
    };
    login_on_screen()?.map_or(Err(outside), |login| login.ready)
}

pub(crate) fn restart_worker(project: &Path, expected_head: &str) -> Result<()> {
    let _staging = crate::restart::account_restart_staging()?;
    require_account_mode()?;
    let _canonical = crate::restart::account_operation_lock(project, expected_head)?;
    let status = seeddesk::root_work::read(project)?;
    ensure!(status.restart_blocked().is_none(), "{}", status.reason);
    let proof = crate::restart::account_build(project, expected_head)?;
    let expected = proof.runtime_head_oid().to_owned();
    let layout = RuntimeLocations::for_uid(unsafe { libc::geteuid() })?;
    layout.verify_activation()?;
    let old_build = crate::generation::protocol::broker_build_identity(&layout)?;
    let original = seeddesk::session_supervisor::broker_state(layout.runtime_directory())?;
    ensure!(
        original.ready && original.token != 0,
        "the registered account broker is not ready; nothing was restarted"
    );
    let saved_build_meta = seeddesk::saved_builds::SavedBuildMetaInput {
        build_id: expected.clone(),
        commit_subject: crate::restart::commit_subject(project, expected_head).unwrap_or_default(),
        acceptance: if proof.acceptance().is_gated() {
            seeddesk::saved_builds::Acceptance::Gated
        } else {
            seeddesk::saved_builds::Acceptance::Ungated
        },
        spoken_login_contracts: None,
    };
    let prepared = prepare_open_files(
        &runtime_files(proof.artifact_paths()?)?,
        &expected,
        Some(saved_build_meta),
    )?;
    // Reopen the source proof immediately before commit: a changed canonical
    // checkout never restarts under the request's old source identity.
    let _current = crate::restart::account_build(project, expected_head)?;
    ensure!(
        seeddesk::session_supervisor::broker_state(layout.runtime_directory())?.token
            == original.token,
        "the account broker changed during preparation"
    );
    let mut trial = super::restart_trial::Trial::open(layout.runtime_directory(), original.token)?;
    let mut installed = prepared.commit()?;
    let layout = installed.layout.clone();
    // Set before the request is sent: a request that errs may still have
    // stopped the registered broker.
    let mut restart_requested = false;
    let result = (|| {
        layout.publish_activation()?;
        restart_requested = true;
        let token = seeddesk::session_supervisor::restart_broker(layout.runtime_directory())?;
        wait_for_build_observing(&layout, &expected, Some(token), || trial.failure())
    })();
    if let Err(error) = result {
        let mut failures = Vec::new();
        let holder_waiting = trial.holder_waiting();
        let restored = account_rollback_steps(
            &mut failures,
            || layout.withdraw_activation(),
            || installed.rollback(),
            || layout.publish_activation(),
            || trial.restored(),
        );
        drop(trial);
        let failures = if failures.is_empty() {
            String::new()
        } else {
            format!("; {}", failures.join("; "))
        };
        if !restored {
            // Restarting now could only start a broker the unrestored
            // installation refuses, ending a session that still runs.
            return Err(error).context(format!(
                "the requested account build failed and the previous build could not be restored{failures}; {}",
                if restart_requested {
                    "repair the installation with make run-fast without sudo"
                } else {
                    "the running SeedDesk was not stopped; repair the installation with make run-fast without sudo before it next starts"
                }
            ));
        }
        let mut previous = None;
        if restart_after_rollback(
            restart_requested,
            holder_waiting,
            seeddesk::session_supervisor::broker_state(layout.runtime_directory())
                .is_ok_and(|state| state.ready),
        ) {
            previous =
                seeddesk::session_supervisor::restart_broker(layout.runtime_directory()).ok();
        }
        wait_for_build(&layout, &old_build, previous)
            .context("restore the previous account broker after a failed restart")?;
        return Err(error).context(if restart_requested {
            format!("the requested account broker failed; the previous build was restored locked{failures}")
        } else {
            format!("the requested account build was refused before SeedDesk was restarted; the previous build stays installed and running{failures}")
        });
    }
    // Still holding InstalledAccountRuntime (install.lock Exclusive) after
    // verified host-matched canonical restart passed readiness.
    let _ = seeddesk::saved_builds::remove_loaded_build(&layout);
    let _ = seeddesk::saved_builds::remove_suppress_ready_record(&layout);
    let _ = seeddesk::root_work::publish_login_notice(&layout, "");
    println!("Account SeedDesk is ready with requested build {expected}");
    Ok(())
}

/// Only a broker this attempt asked to restart may be restarted again, once
/// the previous build is restored. A refused installation leaves the running
/// broker alone, and a waiting holder's own relaunch takes the restored build.
pub(crate) fn restart_after_rollback(
    restart_requested: bool,
    holder_waiting: bool,
    ready: bool,
) -> bool {
    restart_requested && !holder_waiting && ready
}

fn account_rollback_steps(
    failures: &mut Vec<String>,
    withdraw: impl FnOnce() -> Result<()>,
    rollback: impl FnOnce() -> Result<()>,
    publish: impl FnOnce() -> Result<()>,
    release_holder: impl FnOnce() -> Result<()>,
) -> bool {
    let mut record = |operation: &str, result: Result<()>| {
        if let Err(error) = result {
            failures.push(format!("{operation}: {error:#}"));
        }
    };
    record("withdraw activation", withdraw());
    let restored = rollback();
    let restore_ok = restored.is_ok();
    record("restore installed build", restored);
    if !restore_ok {
        return false;
    }
    let published = publish();
    let publish_ok = published.is_ok();
    record("publish restored activation", published);
    if publish_ok {
        record("release restart trial", release_holder());
    }
    publish_ok
}

/// Restart only the registered broker after checking the committed executable.
/// The installer calls this after publication; guest owners use the same
/// production operation for an already installed build.
pub(crate) fn restart_installed(expected: &str, log_filter: Option<&str>) -> Result<()> {
    if let Some(filter) = log_filter {
        seeddesk::session_supervisor::validate_log_filter(filter)
            .context("invalid --log-filter directive")?;
    }
    require_account_mode()?;
    let identity = current_account_identity()?;
    let layout = RuntimeLocations::for_uid(identity.uid)?;
    layout.verify_activation()?;
    let probe = ArtifactProbeSandbox::new(identity.clone(), [identity.home.clone()])
        .with_visible_artifacts(layout.resolve(locations::ARTIFACT_DIRECTORY));
    ensure!(
        generation_build_id(
            &probe,
            &layout.resolve(locations::BROKER_PATH),
            "installed account broker"
        )? == expected,
        "the requested account build is not installed; nothing was restarted"
    );
    let token = seeddesk::session_supervisor::restart_broker_with_log_filter(
        layout.runtime_directory(),
        log_filter,
    )?;
    wait_for_build(&layout, expected, Some(token))
}

pub(crate) fn wait_for_build(
    layout: &RuntimeLocations,
    expected: &str,
    previous: Option<u64>,
) -> Result<()> {
    wait_for_build_observing(layout, expected, previous, || Ok(false))
}
const READY_DEADLINE: Duration = Duration::from_secs(60);
const READY_POLL: Duration = Duration::from_millis(20);
pub(crate) fn wait_for_build_observing(
    layout: &RuntimeLocations,
    expected: &str,
    previous: Option<u64>,
    trial_failed: impl FnMut() -> Result<bool>,
) -> Result<()> {
    const WATCH: seeddesk::clock::Watchdog =
        seeddesk::clock::Watchdog::named("controller.account_restart_ready");
    let deadline = WATCH.deadline(READY_DEADLINE);
    wait_for_registration(
        previous,
        trial_failed,
        || seeddesk::session_supervisor::broker_state(layout.runtime_directory()).is_ok(),
        || seeddesk::session_supervisor::broker_state(layout.runtime_directory()).ok(),
        || WATCH.expired(deadline),
        || {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt fixed spawner readiness has no client notification descriptor
            std::thread::sleep(READY_POLL);
        },
    )?;
    let build = crate::generation::protocol::broker_build_identity(layout)?;
    ensure!(
        build == expected,
        "registered account broker runs {build}, requested {expected}; restart did not succeed"
    );
    Ok(())
}

/// Until the login's supervisor answers, there is no broker to read: a
/// supervisor not reachable yet is a broker not ready yet, within the same
/// deadline.
fn wait_for_registration(
    previous: Option<u64>,
    mut trial_failed: impl FnMut() -> Result<bool>,
    mut adopted: impl FnMut() -> bool,
    mut broker_state: impl FnMut() -> Option<seeddesk::session_supervisor::BrokerState>,
    mut expired: impl FnMut() -> bool,
    mut pause: impl FnMut(),
) -> Result<()> {
    loop {
        ensure!(
            !trial_failed()?,
            "the requested account broker failed at startup"
        );
        if adopted() {
            if let Some(state) = broker_state() {
                if replacement_ready(state.ready, state.pid, state.token, previous) {
                    return Ok(());
                }
            }
        }
        ensure!(
            !expired(),
            "the requested account broker did not become ready"
        );
        pause();
    }
}

fn replacement_ready(ready: bool, pid: u32, token: u64, previous: Option<u64>) -> bool {
    ready && pid > 1 && token != 0 && previous != Some(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_x_server_error_names_the_artifact_and_path() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("absent-Xwayland");
        let error = runtime_files(vec![("Xwayland".into(), source.clone())]).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("X server artifact"));
        assert!(message.contains(&source.display().to_string()));
    }

    #[test]
    fn a_login_is_named_by_its_supervisor_or_by_roots_record_of_this_account() {
        let desktop = |ready| {
            move || {
                Ok(BrokerState {
                    token: 7,
                    ready,
                    ..BrokerState::default()
                })
            }
        };
        let silent = || Err(io::Error::other("no supervisor answers"));
        let unasked = || -> io::Result<PathBuf> { panic!("the supervisor named the login") };
        let scope = |uid: u32| {
            move || {
                Ok(PathBuf::from(format!(
                    "/sys/fs/cgroup/user.slice/user-{uid}.slice/session-c4.scope"
                )))
            }
        };

        let login = registered_login(1000, Ok((1000, "c2".into())), desktop(true), unasked);
        let login = login.unwrap();
        assert_eq!(login.id, "c2");
        login.ready.unwrap();
        let starting = registered_login(1000, Ok((1000, "c2".into())), desktop(false), unasked);
        assert!(starting.unwrap().ready.is_err());

        let recorded = registered_login(1000, silent(), desktop(true), scope(1000)).unwrap();
        assert_eq!(recorded.id, "c4");
        let reason = format!("{:#}", recorded.ready.unwrap_err());
        assert_eq!(reason, "no supervisor answers");

        // Another account's login, and no login at all.
        assert!(registered_login(1000, Ok((1001, "c2".into())), desktop(true), unasked).is_none());
        assert!(registered_login(1000, silent(), desktop(true), scope(1001)).is_none());
        let none = || Err(io::Error::from(io::ErrorKind::NotFound));
        assert!(registered_login(1000, silent(), desktop(true), none).is_none());
    }

    #[test]
    fn failed_withdrawal_cannot_skip_restoring_and_releasing_the_login() {
        let order = std::cell::RefCell::new(Vec::new());
        let mut failures = Vec::new();
        let restored = account_rollback_steps(
            &mut failures,
            || {
                order.borrow_mut().push("withdraw");
                anyhow::bail!("receipt I/O")
            },
            || {
                order.borrow_mut().push("restore");
                Ok(())
            },
            || {
                order.borrow_mut().push("publish");
                Ok(())
            },
            || {
                order.borrow_mut().push("release");
                Ok(())
            },
        );
        assert_eq!(
            *order.borrow(),
            ["withdraw", "restore", "publish", "release"]
        );
        assert_eq!(failures.len(), 1);
        assert!(restored, "a failed withdrawal still restores the build");
        assert!(!account_rollback_steps(
            &mut failures,
            || Ok(()),
            || anyhow::bail!("restore I/O"),
            || panic!("unrestored candidate was published"),
            || panic!("unrestored trial was accepted"),
        ));
        assert_eq!(failures.len(), 2);
        assert!(!account_rollback_steps(
            &mut failures,
            || Ok(()),
            || Ok(()),
            || anyhow::bail!("receipt I/O"),
            || panic!("unpublished trial was accepted"),
        ));
        assert_eq!(failures.len(), 3);
    }

    #[test]
    fn rollback_restarts_only_a_broker_the_attempt_asked_to_restart() {
        // A build refused before the restart request leaves the running,
        // ready broker alone: restarting it ended a working session once.
        assert!(!restart_after_rollback(false, false, true));
        assert!(restart_after_rollback(true, false, true));
        // A waiting holder relaunches itself; an unready broker recovers on
        // its own.
        assert!(!restart_after_rollback(true, true, true));
        assert!(!restart_after_rollback(true, false, false));
    }

    #[test]
    fn restart_requires_a_ready_replacement_registration() {
        assert!(!replacement_ready(false, 123, 2, Some(1)));
        assert!(!replacement_ready(true, 0, 2, Some(1)));
        assert!(!replacement_ready(true, 123, 0, Some(1)));
        assert!(!replacement_ready(true, 123, 1, Some(1)));
        assert!(replacement_ready(true, 123, 2, Some(1)));
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Request {
        Capabilities { adopted: bool },
        BrokerState,
    }

    fn broker(token: u64, ready: bool) -> seeddesk::session_supervisor::BrokerState {
        seeddesk::session_supervisor::BrokerState {
            token,
            pid: 4242,
            ready,
            restart_pid: 0,
            restart_nonce: 0,
        }
    }

    fn wait_against(
        previous: Option<u64>,
        adopted_at: Option<usize>,
        states: &[seeddesk::session_supervisor::BrokerState],
    ) -> (Result<()>, Vec<Request>, Duration) {
        let requests = std::cell::RefCell::new(Vec::new());
        let polls = std::cell::Cell::new(0);
        let reads = std::cell::Cell::new(0);
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let result = wait_for_registration(
            previous,
            || Ok(false),
            || {
                let adopted = adopted_at.is_some_and(|at| polls.get() >= at);
                requests
                    .borrow_mut()
                    .push(Request::Capabilities { adopted });
                adopted
            },
            || {
                requests.borrow_mut().push(Request::BrokerState);
                let state = states[reads.get().min(states.len() - 1)];
                reads.set(reads.get() + 1);
                Some(state)
            },
            || elapsed.get() >= READY_DEADLINE,
            || {
                polls.set(polls.get() + 1);
                elapsed.set(elapsed.get() + READY_POLL);
            },
        );
        (result, requests.into_inner(), elapsed.get())
    }

    #[test]
    fn a_late_adoption_sends_no_broker_state_request_before_it() {
        let adopted_at = 50;
        let (result, requests, elapsed) = wait_against(
            None,
            Some(adopted_at),
            &[broker(0, false), broker(7, false), broker(7, true)],
        );
        result.unwrap();
        let mut expected = vec![Request::Capabilities { adopted: false }; adopted_at];
        for _ in 0..3 {
            expected.extend([
                Request::Capabilities { adopted: true },
                Request::BrokerState,
            ]);
        }
        assert_eq!(requests, expected);
        assert_eq!(elapsed, READY_POLL * (adopted_at as u32 + 2));
    }

    #[test]
    fn an_adopted_session_reads_broker_state_on_every_poll_as_before() {
        // Restart inside an adopted login: the old registration is unready,
        // then ready under its old token, until the replacement is ready.
        let (result, requests, elapsed) = wait_against(
            Some(5),
            Some(0),
            &[
                broker(5, false),
                broker(5, true),
                broker(6, false),
                broker(6, true),
            ],
        );
        result.unwrap();
        assert_eq!(
            requests,
            [
                Request::Capabilities { adopted: true },
                Request::BrokerState
            ]
            .repeat(4)
        );
        assert_eq!(elapsed, READY_POLL * 3);
        let (result, requests, elapsed) = wait_against(None, Some(0), &[broker(3, true)]);
        result.unwrap();
        assert_eq!(
            requests,
            [
                Request::Capabilities { adopted: true },
                Request::BrokerState
            ]
        );
        assert_eq!(elapsed, Duration::ZERO);
    }

    #[test]
    fn the_deadline_still_refuses_when_adoption_never_comes() {
        assert_eq!(
            (READY_DEADLINE, READY_POLL),
            (Duration::from_secs(60), Duration::from_millis(20))
        );
        let (result, requests, elapsed) = wait_against(None, None, &[broker(9, true)]);
        let message = format!("{:#}", result.unwrap_err());
        assert!(message.contains("did not become ready"), "{message}");
        assert_eq!(elapsed, READY_DEADLINE);
        // One capability query at the start and after each 20 ms pause for
        // 60 s, and not one broker-state request.
        assert_eq!(requests.len(), 3001);
        assert!(requests
            .iter()
            .all(|request| *request == Request::Capabilities { adopted: false }));
    }

    #[test]
    fn missing_or_wrong_controller_refuses_before_runtime_exchange() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        let source = home.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let mut files = BTreeMap::new();
        for name in [
            "seeddesk",
            "seeddeskctl",
            "seeddesk-desktop",
            "seeddesk-renderer",
            "sdscheduler",
            "xserver/Xwayland",
        ] {
            let path = source.join(name.replace('/', "-"));
            seeddesk_atomic_file::write(&path, b"expected").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            files.insert(PathBuf::from(name), path);
        }
        let prepare = |files: &BTreeMap<PathBuf, PathBuf>| {
            PreparedInstallation::prepare(layout.clone(), files, |artifact| {
                verify_account_build_ids(artifact, "expected", |path, _| {
                    Ok(std::fs::read_to_string(path)?)
                })
            })
        };
        drop(prepare(&files).unwrap().commit().unwrap());
        let installed = layout.resolve(locations::TRUSTED_CONTROLLER_PATH);
        let inode = std::fs::metadata(&installed).unwrap().ino();
        let controller = files.remove(Path::new("seeddeskctl")).unwrap();
        let error = prepare(&files).err().unwrap();
        assert!(format!("{error:#}").contains("missing seeddeskctl"));
        seeddesk_atomic_file::write(&controller, b"another-build").unwrap();
        std::fs::set_permissions(&controller, std::fs::Permissions::from_mode(0o700)).unwrap();
        files.insert("seeddeskctl".into(), controller);
        let error = prepare(&files).err().unwrap();
        assert!(format!("{error:#}").contains("different seeddeskctl build"));
        assert_eq!(std::fs::metadata(&installed).unwrap().ino(), inode);
        assert_eq!(std::fs::read(&installed).unwrap(), b"expected");
    }

    #[test]
    fn account_runtime_preserves_flat_applications_and_xserver_paths() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("file");
        seeddesk_atomic_file::write(&source, b"fixture").unwrap();
        let files = runtime_files(
            [
                "seeddesk",
                "seeddeskctl",
                "seeddesk-desktop",
                "seeddesk-renderer",
                "sdscheduler",
                "Xwayland",
                "seeddesk-fixture-app",
                seeddesk_ui::text_layout::fonts::CJK_ASSET,
                seeddesk_ui::text_layout::fonts::LOCALE_CATALOGS_ASSET,
                "seeddesk_app_probe",
                "seeddesk-theme-check",
            ]
            .into_iter()
            .map(|name| (name.into(), source.clone()))
            .collect(),
        )
        .unwrap();
        assert_eq!(
            files.keys().cloned().collect::<Vec<_>>(),
            [
                "applications/fixture-app",
                "fonts/catalogs.json",
                "fonts/cjk.otf",
                "sdscheduler",
                "seeddesk",
                "seeddesk-desktop",
                "seeddesk-renderer",
                "seeddeskctl",
                "xserver/Xwayland"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(
            application_paths(Path::new("/checked"), files.into_keys()),
            BTreeMap::from([(
                "fixture-app".into(),
                PathBuf::from("/checked/applications/fixture-app")
            )])
        );
    }

    fn runtime_fixture_files(source: &Path, build: &[u8]) -> BTreeMap<PathBuf, PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(source).unwrap();
        let mut files = BTreeMap::new();
        for name in [
            "seeddesk",
            "seeddeskctl",
            "seeddesk-desktop",
            "seeddesk-renderer",
            "sdscheduler",
            "xserver/Xwayland",
        ] {
            let path = source.join(name.replace('/', "-"));
            seeddesk_atomic_file::write(&path, build).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            files.insert(PathBuf::from(name), path);
        }
        files
    }

    #[test]
    fn mixed_desktop_build_is_rejected_by_verify_account_build_ids_before_exchange() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        let mut files = runtime_fixture_files(&home.path().join("source"), b"expected");
        let probed = std::cell::RefCell::new(Vec::new());
        let installed = PreparedInstallation::prepare(layout.clone(), &files, |artifact| {
            verify_account_build_ids(artifact, "expected", |path, name| {
                probed.borrow_mut().push(name.to_owned());
                Ok(std::fs::read_to_string(path)?)
            })
        })
        .unwrap()
        .commit()
        .unwrap();
        assert_eq!(
            *probed.borrow(),
            [
                "seeddesk",
                "seeddeskctl",
                "seeddesk-desktop",
                "seeddesk-renderer"
            ]
        );
        drop(installed);
        let desktop_installed = layout.resolve(locations::DESKTOP_WORKER_PATH);
        let inode = std::fs::metadata(&desktop_installed).unwrap().ino();

        let desktop_source = files.get_mut(Path::new("seeddesk-desktop")).unwrap();
        seeddesk_atomic_file::write(&*desktop_source, b"other-desktop-build").unwrap();
        std::fs::set_permissions(&*desktop_source, std::fs::Permissions::from_mode(0o700)).unwrap();

        let error = PreparedInstallation::prepare(layout.clone(), &files, |artifact| {
            verify_account_build_ids(artifact, "expected", |path, _| {
                Ok(std::fs::read_to_string(path)?)
            })
        })
        .err()
        .unwrap();
        let message = format!("{error:#}");
        assert!(
            message.contains("different seeddesk-desktop build"),
            "{message}"
        );
        assert_eq!(std::fs::metadata(&desktop_installed).unwrap().ino(), inode);
        assert_eq!(std::fs::read(&desktop_installed).unwrap(), b"expected");
    }

    #[test]
    fn failed_restore_never_publishes_broken_candidate_or_releases_holder() {
        let mut failures = Vec::new();
        let steps = std::cell::RefCell::new(Vec::new());
        let restored = account_rollback_steps(
            &mut failures,
            || {
                steps.borrow_mut().push("withdraw");
                Ok(())
            },
            || {
                steps.borrow_mut().push("restore");
                anyhow::bail!("exchange failed")
            },
            || {
                steps.borrow_mut().push("publish");
                panic!("broken candidate must not be published when restore failed")
            },
            || {
                steps.borrow_mut().push("release");
                panic!("restart trial must not be released when restore failed")
            },
        );
        assert!(!restored);
        assert_eq!(*steps.borrow(), ["withdraw", "restore"]);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("restore installed build"));
    }

    fn installation_lock_is_held(layout: &RuntimeLocations) -> bool {
        use seeddesk::lock_diagnostics::{
            CrossProcessLockPurpose, HeldFlock, LockAttempt, LockMode,
        };
        let lock_path = layout
            .private_root()
            .join(locations::ACCOUNT_INSTALLATION_LOCK_NAME);
        let file = File::open(&lock_path).unwrap();
        match HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::LauncherLaunch,
        )
        .unwrap()
        {
            Ok(_lock) => false,
            Err((_, LockAttempt::Contended)) => true,
            Err((_, other)) => panic!("unexpected installation lock attempt: {other:?}"),
        }
    }

    #[test]
    fn failed_commit_finish_republishes_predecessor_activation_while_holding_lock() {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        let old_candidate = "a".repeat(64);
        let new_candidate = "b".repeat(64);

        let old_files = runtime_fixture_files(&home.path().join("old"), b"predecessor");
        let old_prepared = PreparedAccountRuntime {
            layout: layout.clone(),
            installation: PreparedInstallation::prepare(layout.clone(), &old_files, |_| Ok(()))
                .unwrap(),
            candidate: old_candidate.clone(),
        };
        let old_installed = old_prepared
            .commit_with(
                |reference, candidate| {
                    crate::generation::canonical::update_canonical_generation_with_sync(
                        reference,
                        candidate,
                        &crate::artifacts::filesystem::sync_directory,
                    )
                },
                |_| Ok(()),
                RuntimeLocations::publish_activation,
            )
            .unwrap();
        old_installed.layout.publish_activation().unwrap();
        drop(old_installed);
        layout.verify_activation().unwrap();

        // A candidate commit whose finish step fails must roll back artifacts
        // and canonical ref and republish predecessor activation under the lock.
        let new_files = runtime_fixture_files(&home.path().join("new"), b"candidate");
        let new_prepared = PreparedAccountRuntime {
            layout: layout.clone(),
            installation: PreparedInstallation::prepare(layout.clone(), &new_files, |_| Ok(()))
                .unwrap(),
            candidate: new_candidate.clone(),
        };
        let republished_under_lock = std::cell::Cell::new(false);
        let error = new_prepared
            .commit_with(
                |reference, candidate| {
                    crate::generation::canonical::update_canonical_generation_with_sync(
                        reference,
                        candidate,
                        &crate::artifacts::filesystem::sync_directory,
                    )
                },
                |_| anyhow::bail!("select session program failed"),
                |layout| {
                    assert!(
                        installation_lock_is_held(layout),
                        "installation lock must stay held while republishing predecessor activation"
                    );
                    republished_under_lock.set(true);
                    layout.publish_activation()
                },
            )
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("select session program failed"));
        assert!(republished_under_lock.get());
        assert!(!installation_lock_is_held(&layout));
        layout.verify_activation().unwrap();
        assert_eq!(
            std::fs::read(layout.resolve(locations::BROKER_PATH)).unwrap(),
            b"predecessor"
        );
        assert_eq!(
            crate::generation::canonical::read_canonical_generation_ref(
                &layout.resolve(locations::CANONICAL_GENERATION_PATH)
            )
            .unwrap(),
            old_candidate
        );

        // If republishing predecessor activation itself fails, commit returns
        // that failure rather than silently reporting a restored runtime.
        let new_prepared = PreparedAccountRuntime {
            layout: layout.clone(),
            installation: PreparedInstallation::prepare(layout.clone(), &new_files, |_| Ok(()))
                .unwrap(),
            candidate: new_candidate.clone(),
        };
        let error = new_prepared
            .commit_with(
                |_, _| anyhow::bail!("canonical ref I/O"),
                |_| panic!("select_session should not run after canonical failure"),
                |_| anyhow::bail!("activation receipt write failed"),
            )
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("republish predecessor activation"));
        assert!(layout.verify_activation().is_err());

        // An unactivated predecessor is not newly activated on rollback.
        let new_prepared = PreparedAccountRuntime {
            layout: layout.clone(),
            installation: PreparedInstallation::prepare(layout.clone(), &new_files, |_| Ok(()))
                .unwrap(),
            candidate: new_candidate.clone(),
        };
        let error = new_prepared
            .commit_with(
                |_, _| anyhow::bail!("canonical ref I/O"),
                |_| Ok(()),
                |_| panic!("unactivated predecessor must not be published on rollback"),
            )
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("canonical ref I/O"));
        assert!(layout.verify_activation().is_err());

        // If rollback itself fails, predecessor activation is never published.
        layout.publish_activation().unwrap();
        let new_prepared = PreparedAccountRuntime {
            layout: layout.clone(),
            installation: PreparedInstallation::prepare(layout.clone(), &new_files, |_| Ok(()))
                .unwrap(),
            candidate: new_candidate,
        };
        let error = new_prepared
            .commit_with(
                |_, _| Ok(()),
                |layout| {
                    // Replace the artifact directory so InstalledRuntime::rollback
                    // rejects the changed inode and fails.
                    let artifact = layout.resolve(locations::ARTIFACT_DIRECTORY);
                    let moved = layout.private_root().join("moved-aside");
                    std::fs::rename(&artifact, &moved).unwrap();
                    std::fs::create_dir(&artifact).unwrap();
                    anyhow::bail!("select failed after tamper")
                },
                |_| panic!("failed rollback must not publish activation"),
            )
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("restore account installation after commit failed"));
    }

    #[test]
    fn failed_first_install_commit_finish_does_not_republish_activation() {
        let home = tempfile::tempdir().unwrap();
        let layout = RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
        let files = runtime_fixture_files(&home.path().join("first"), b"first-build");
        let prepared = PreparedAccountRuntime {
            layout: layout.clone(),
            installation: PreparedInstallation::prepare(layout.clone(), &files, |_| Ok(()))
                .unwrap(),
            candidate: "c".repeat(64),
        };
        let error = prepared
            .commit_with(
                |_, _| Ok(()),
                |_| anyhow::bail!("select failed on first install"),
                |_| panic!("first install has no predecessor activation to republish"),
            )
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("select failed on first install"));
        assert!(!layout.resolve(locations::ARTIFACT_DIRECTORY).exists());
        assert!(layout.verify_activation().is_err());
    }
}
