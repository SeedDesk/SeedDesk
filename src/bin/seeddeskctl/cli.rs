use crate::background::run_background;
use crate::diagnostics::show_logs;
use crate::generation::activation::{
    activate_app_builds, activate_apps, activate_bundle, activate_scoped_apps, capture_performance,
    confirm_active, confirm_bundled_applications, observe_desktop, replace_bundled_applications,
    ui_inventory, update_user_applications, user_applications,
};
use crate::generation::canonical::{canonical_bundle, promote_bundle};
use crate::generation::publication::{publish_preview, stage};
use crate::launch::{account::launch, LaunchLogin};
use crate::preflight::host::JOURNALCTL_PATH;
use crate::preflight::{preflight, PreflightMode};
use crate::trust::{require_operational_executables, require_trusted_operational_controller};
use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use seeddesk::desktop_protocol::TRUSTED_CONTROLLER_PATH;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
#[derive(Parser)]
#[command(
    version,
    about = "Strict launcher and diagnostic controller for SeedDesk"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Subcommand)]
pub(crate) enum Commands {
    /// Print the embedded SeedDesk license, third-party guide, and notices.
    Licenses,
    /// Print the compiled installation footprint as versioned JSON; writes nothing.
    InstallationFootprint,
    Preflight {
        mode: PreflightMode,
        #[arg(long)]
        project_root: Option<PathBuf>,
    },
    /// Select a console launch or a restart of the SeedDesk login, the caller's own or the one on
    /// the screen.
    LaunchContext {
        #[arg(long)]
        project_root: PathBuf,
        /// The person chose to restart a desktop this command was not started in.
        #[arg(long)]
        restart_desktop: bool,
    },
    /// Ask a detached user service to install and restart the requested account build.
    RestartAccountBroker {
        #[arg(long)]
        expected_build_id: String,
        /// Optional ephemeral RUST_LOG Targets directive for this restart only.
        #[arg(long)]
        log_filter: Option<String>,
    },
    AccountRestart {
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        expected_head: String,
    },
    /// Fixed account worker; no privileged authority or caller-selected process.
    AccountRestartWorker {
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        expected_head: String,
    },
    Launch {
        #[arg(long)]
        compositor: PathBuf,
        #[arg(long)]
        controller: PathBuf,
        #[arg(long)]
        desktop: PathBuf,
        #[arg(long)]
        renderer: PathBuf,
        /// The X server this repository built from its pinned upstream
        /// sources. Required: a session without it hosts no X11 application
        /// at all, and there is deliberately no machine-supplied one to fall
        /// back to.
        #[arg(long)]
        xwayland: PathBuf,
        #[arg(long = "application", value_name = "ID=PATH")]
        applications: Vec<String>,
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        expected_build_id: String,
        #[arg(long)]
        source_head_oid: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        commit_subject: Option<String>,
    },
    Stage {
        #[arg(long)]
        desktop: PathBuf,
        #[arg(long)]
        renderer: PathBuf,
        #[arg(long = "application", value_name = "ID=PATH")]
        applications: Vec<String>,
    },
    PublishPreview {
        #[arg(long)]
        desktop: PathBuf,
        #[arg(long)]
        renderer: PathBuf,
        #[arg(long = "application", value_name = "ID=PATH")]
        applications: Vec<String>,
        #[arg(long)]
        expected_build_id: String,
    },
    ActivateBundle {
        #[arg(long)]
        candidate_id: String,
    },
    ActivateApps {
        #[arg(long)]
        preview_id: String,
        #[arg(long)]
        expected_build_id: String,
        #[arg(long)]
        catalog: PathBuf,
        #[arg(long = "application", value_name = "ID=PATH")]
        applications: Vec<String>,
        #[arg(long = "removed", value_name = "ID")]
        removed: Vec<String>,
    },
    /// Activate an app preview whose changed applications come from several
    /// builds, in one change of the running session's active registry.
    ///
    /// Each `--catalog` names one build and the catalog describing exactly
    /// its changed applications; each application's executable must answer
    /// the build of the catalog that lists it. `--expected-build-id` is the
    /// identity the preview as a whole is activated and confirmed under.
    ActivateAppBuilds {
        #[arg(long)]
        preview_id: String,
        #[arg(long)]
        expected_build_id: String,
        #[arg(long = "catalog", value_name = "BUILD=PATH", required = true)]
        catalogs: Vec<String>,
        #[arg(long = "application", value_name = "ID=PATH")]
        applications: Vec<String>,
        #[arg(long = "removed", value_name = "ID")]
        removed: Vec<String>,
    },
    /// Preview configured repository apps over their own persistent installation.
    ActivateScopedApps {
        #[arg(long)]
        preview_id: String,
        #[arg(long)]
        expected_build_id: String,
        #[arg(long = "catalog", value_name = "BUILD=PATH", required = true)]
        catalogs: Vec<String>,
        #[arg(long = "application", value_name = "ID=PATH")]
        applications: Vec<String>,
        #[arg(long = "removed", value_name = "ID")]
        removed: Vec<String>,
        #[arg(long = "expected-user-app", value_name = "ID=JSON", required = true)]
        expected_user_applications: Vec<String>,
        #[arg(long, requires_all = ["expected_active_build", "expected_active_token"])]
        expected_active_candidate: Option<String>,
        #[arg(long, requires_all = ["expected_active_candidate", "expected_active_token"])]
        expected_active_build: Option<String>,
        #[arg(long, requires_all = ["expected_active_candidate", "expected_active_build"])]
        expected_active_token: Option<String>,
    },
    /// Atomically replace the executable bytes of standing bundled
    /// applications in the running session's active registry.
    ReplaceBundledApplications {
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        expected_build_id: String,
        #[arg(long = "application", value_name = "ID=PATH", required = true)]
        applications: Vec<String>,
    },
    /// Confirm that one exact bundled application replacement is still the one
    /// behind the running session's active registry.
    ConfirmBundledApplications {
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        expected_build_id: String,
        #[arg(long = "application", value_name = "ID", required = true)]
        applications: Vec<String>,
        #[arg(long)]
        activation_token: String,
    },
    ConfirmActive {
        #[arg(long)]
        candidate_id: String,
        #[arg(long)]
        activation_token: String,
    },
    /// Install, replace and remove applications of the running session's
    /// persistent user application layer in one change.
    ///
    /// `--catalog` is a repository catalog document holding exactly the
    /// applications `--application` installs or replaces; every one of their
    /// executables must answer the catalog's build identity. `--removed` takes
    /// an installed application out of the layer. The change reaches the
    /// running desktop at once and every later session; running applications
    /// keep their processes. Prints the layer as the change left it.
    UpdateUserApplications {
        #[arg(long)]
        catalog: Option<PathBuf>,
        #[arg(long = "application", value_name = "ID=PATH")]
        applications: Vec<String>,
        #[arg(long = "removed", value_name = "ID")]
        removed: Vec<String>,
    },
    /// Print the running session's persistent user application layer.
    UserApplications,
    /// Read the broker's bounded canonical window and launch inventory.
    ObserveDesktop,
    /// Read the running broker's build identity through its verified endpoint.
    BrokerIdentity,
    /// Read the running broker's exact desktop compatibility identity.
    DesktopContract,
    /// Inspect one existing window-control session without changing its grant.
    InspectWindowSession {
        session: String,
    },
    /// Read one bounded provider-backed semantic snapshot of visible UI.
    UiInventory,
    /// Record the performance snapshot faster for a bounded window, then
    /// return to the session's ordinary cadence by itself.
    ///
    /// A 60-second sample cannot localise a stutter that lasted a fraction of
    /// a second. Run this while the desktop is doing whatever feels wrong, and
    /// read the resulting seconds in
    /// `/var/lib/seeddesk/performance/history.jsonl`.
    CapturePerformance {
        /// Seconds between snapshots while the window stands.
        #[arg(long, default_value_t = 1)]
        interval_seconds: u64,
        /// How long the window stands before the ordinary cadence resumes.
        #[arg(long, default_value_t = 60)]
        seconds: u64,
    },
    CanonicalBundle,
    PromoteBundle {
        #[arg(long)]
        candidate_id: String,
        #[arg(long)]
        expected_canonical_id: String,
    },
    /// Remove this account's runtime; root uninstall delegates after dropping credentials.
    UninstallAccount(crate::uninstall::Options),
    Logs,
    /// Say whether root switched on the test clock that test machines run
    /// with, and which of SeedDesk's limits it holds. While it is on,
    /// SeedDesk will not end a login or desktop that hangs.
    TestClock,
    /// Persist the running ready account installation as a saved build.
    #[command(hide = true)]
    RecordReadyBuild {
        #[arg(long)]
        expected_artifact_nonce: String,
        #[arg(long, allow_hyphen_values = true)]
        root_state_id: String,
    },
    /// Enter the broker-owned background group, then replace
    /// this process with the requested program.
    #[command(hide = true, trailing_var_arg = true)]
    RunBackground {
        #[arg(required = true, allow_hyphen_values = true)]
        command: Vec<OsString>,
    },
    #[command(external_subcommand)]
    Unsupported(Vec<OsString>),
}
pub(crate) fn execute() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::InstallationFootprint => {
            serde_json::to_writer(
                io::stdout().lock(),
                &crate::footprint::installation_footprint(),
            )?;
            println!();
            Ok(())
        }
        Commands::Licenses => {
            let mut output = io::stdout().lock();
            output.write_all(include_bytes!("../../../LICENSE"))?;
            output.write_all(b"\n")?;
            output.write_all(include_bytes!("../../../THIRD_PARTY.md"))?;
            output.write_all(b"\n")?;
            output.write_all(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/third-party/NOTICES.txt"
            )))?;
            Ok(())
        }
        Commands::Preflight { mode, project_root } => preflight(mode, project_root.as_deref()),
        Commands::LaunchContext {
            project_root,
            restart_desktop,
        } => crate::restart::launch_context(&project_root, restart_desktop),
        Commands::RestartAccountBroker {
            expected_build_id,
            log_filter,
        } => crate::launch::account::restart_installed(&expected_build_id, log_filter.as_deref()),
        Commands::AccountRestart {
            project_root,
            expected_head,
        } => crate::launch::account::restart_request(&project_root, &expected_head),
        Commands::AccountRestartWorker {
            project_root,
            expected_head,
        } => crate::launch::account::restart_worker(&project_root, &expected_head),
        Commands::Launch {
            compositor,
            controller,
            desktop,
            renderer,
            xwayland,
            applications,
            project_root,
            expected_build_id,
            source_head_oid,
            commit_subject,
        } => launch(
            &compositor,
            &controller,
            &desktop,
            &renderer,
            &xwayland,
            &applications,
            &project_root,
            &expected_build_id,
            source_head_oid.as_deref(),
            commit_subject.as_deref(),
            &LaunchLogin::Console,
        ),
        Commands::Stage {
            desktop,
            renderer,
            applications,
        } => stage(&desktop, &renderer, &applications),
        Commands::PublishPreview {
            desktop,
            renderer,
            applications,
            expected_build_id,
        } => publish_preview(&desktop, &renderer, &applications, &expected_build_id),
        Commands::ActivateBundle { candidate_id } => activate_bundle(&candidate_id),
        Commands::ActivateApps {
            preview_id,
            expected_build_id,
            catalog,
            applications,
            removed,
        } => activate_apps(
            &preview_id,
            &expected_build_id,
            &catalog,
            &applications,
            &removed,
        ),
        Commands::ActivateAppBuilds {
            preview_id,
            expected_build_id,
            catalogs,
            applications,
            removed,
        } => activate_app_builds(
            &preview_id,
            &expected_build_id,
            &catalogs,
            &applications,
            &removed,
        ),
        Commands::ActivateScopedApps {
            preview_id,
            expected_build_id,
            catalogs,
            applications,
            removed,
            expected_user_applications,
            expected_active_candidate,
            expected_active_build,
            expected_active_token,
        } => activate_scoped_apps(
            &preview_id,
            &expected_build_id,
            &catalogs,
            &applications,
            &removed,
            &expected_user_applications,
            expected_active_candidate.as_deref(),
            expected_active_build.as_deref(),
            expected_active_token.as_deref(),
        ),
        Commands::ReplaceBundledApplications {
            request_id,
            expected_build_id,
            applications,
        } => replace_bundled_applications(&request_id, &expected_build_id, &applications),
        Commands::ConfirmBundledApplications {
            request_id,
            expected_build_id,
            applications,
            activation_token,
        } => confirm_bundled_applications(
            &request_id,
            &expected_build_id,
            &applications,
            &activation_token,
        ),
        Commands::ConfirmActive {
            candidate_id,
            activation_token,
        } => confirm_active(&candidate_id, &activation_token),
        Commands::UpdateUserApplications {
            catalog,
            applications,
            removed,
        } => update_user_applications(catalog.as_deref(), &applications, &removed),
        Commands::UserApplications => user_applications(),
        Commands::ObserveDesktop => observe_desktop(),
        Commands::DesktopContract => crate::generation::protocol::desktop_contract(),
        Commands::BrokerIdentity => crate::generation::protocol::broker_identity(),
        Commands::InspectWindowSession { session } => {
            crate::generation::protocol::inspect_window_session(&session)
        }
        Commands::UiInventory => ui_inventory(),
        Commands::CapturePerformance {
            interval_seconds,
            seconds,
        } => capture_performance(interval_seconds, seconds),
        Commands::CanonicalBundle => canonical_bundle(),
        Commands::PromoteBundle {
            candidate_id,
            expected_canonical_id,
        } => promote_bundle(&candidate_id, &expected_canonical_id),
        Commands::UninstallAccount(options) => crate::uninstall::account::run(&options),
        Commands::Logs => {
            require_trusted_operational_controller("logs")?;
            require_operational_executables("logs", &[JOURNALCTL_PATH])?;
            show_logs()
        }
        Commands::TestClock => {
            println!("{}", test_clock_line());
            Ok(())
        }
        Commands::RecordReadyBuild {
            expected_artifact_nonce,
            root_state_id,
        } => crate::saved_build_commands::record_ready_build(
            &expected_artifact_nonce,
            &root_state_id,
        ),
        Commands::RunBackground { command } => {
            require_trusted_operational_controller("run-background")?;
            run_background(command)
        }
        Commands::Unsupported(arguments) => {
            let requested = arguments
                .first()
                .map_or_else(|| "requested".into(), |argument| argument.to_string_lossy());
            require_trusted_operational_controller(&requested)?;
            bail!(
                "the installed controller does not support operation {requested:?}. Repair: run sudo make run-fast once from the canonical SeedDesk checkout to install the current permanent operational interface. Verify: {TRUSTED_CONTROLLER_PATH} --help"
            )
        }
    }
}

/// The test clock's state in this machine, as one line for a person.
fn test_clock_line() -> String {
    seeddesk::clock::held::state().describe()
}

#[cfg(test)]
mod launch_cli_tests {
    use super::*;

    #[test]
    fn retired_switch_option_is_refused() {
        let ordinary = [
            "seeddeskctl",
            "launch",
            "--compositor",
            "/broker",
            "--controller",
            "/controller",
            "--desktop",
            "/desktop",
            "--renderer",
            "/renderer",
            "--xwayland",
            "/xwayland",
            "--project-root",
            "/checkout",
            "--expected-build-id",
            "build",
        ];
        let parsed = Cli::try_parse_from(ordinary).unwrap();
        assert!(matches!(parsed.command, Commands::Launch { .. }));
        assert!(
            Cli::try_parse_from(ordinary.into_iter().chain(["--switch-to-account-v1"])).is_err()
        );
    }

    #[test]
    fn test_clock_says_whether_root_switched_it_on() {
        let parsed = Cli::try_parse_from(["seeddeskctl", "test-clock"]).unwrap();
        assert!(matches!(parsed.command, Commands::TestClock));
        assert!(Cli::try_parse_from(["seeddeskctl", "test-clock", "on"]).is_err());
        // No machine that runs these tests carries the kernel word.
        assert_eq!(
            test_clock_line(),
            seeddesk::clock::held::State::NotAllowed.describe()
        );
        assert!(test_clock_line().starts_with("Test clock off"));
    }

    #[test]
    fn root_maintenance_subcommands_are_not_handled_by_account_controller() {
        for operation in ["stop", "cleanup", "uninstall", "crash-report"] {
            let parsed = Cli::try_parse_from(["seeddeskctl", operation]).unwrap();
            assert!(
                matches!(parsed.command, Commands::Unsupported(ref args) if args == &[OsString::from(operation)]),
                "expected {operation} to route to Unsupported"
            );
        }
        assert!(Cli::try_parse_from(["seeddeskctl", "uninstall-account", "--dry-run"]).is_ok());
        assert!(
            Cli::try_parse_from(["seeddeskctl", "uninstall-account", "--disable", "--purge"])
                .is_err()
        );
    }

    #[test]
    fn restart_account_broker_accepts_optional_log_filter() {
        let plain = Cli::try_parse_from([
            "seeddeskctl",
            "restart-account-broker",
            "--expected-build-id",
            "build-1",
        ])
        .unwrap();
        assert!(matches!(
            plain.command,
            Commands::RestartAccountBroker {
                ref expected_build_id,
                log_filter: None,
            } if expected_build_id == "build-1"
        ));

        let filtered = Cli::try_parse_from([
            "seeddeskctl",
            "restart-account-broker",
            "--expected-build-id",
            "build-1",
            "--log-filter",
            "seeddesk=debug,warn",
        ])
        .unwrap();
        assert!(matches!(
            filtered.command,
            Commands::RestartAccountBroker {
                ref expected_build_id,
                log_filter: Some(ref filter),
            } if expected_build_id == "build-1" && filter == "seeddesk=debug,warn"
        ));
    }
}
