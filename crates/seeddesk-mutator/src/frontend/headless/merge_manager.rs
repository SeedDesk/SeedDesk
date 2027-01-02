//! The real merge-manager daemon beside a hosted headless window.
//!
//! [`HeadlessMutator::open_hosted_beside_merge_manager`] gives a hosted window
//! the merge manager a session's window starts: the window's own adapter
//! asks the executable it was given for the manager's socket and owner, finds
//! none, starts the daemon (`seeddesk-merge-manager --repo <repository>`) and
//! subscribes to its feed, exactly as it does in a session. What the daemon
//! is:
//!
//! - the daemon package's fault executable, which
//!   `make job ID=build-rust-merge-manager-fault` publishes into
//!   `.artifacts/fault-target/release/`: the build that reads its clock from
//!   the harness, so the daemon runs on the session's mocked clock with the
//!   window, the guardian and every host;
//! - over the test's own temporary repository, whose Git common directory
//!   holds the daemon's state, socket, events and integration storage as a
//!   session's repository does;
//! - with no privileged part and no gate. A sealed test has no privileged
//!   controller, so a daemon under the harness's clock takes the one program
//!   `SEEDDESK_HARNESS_MERGE_MANAGER_GATE` names in place of both the
//!   controller's preflight and `make test-all`, and runs it outside the
//!   validation sandbox a sealed test cannot give it; and it asks whether an
//!   approved preview is still live of the program
//!   `SEEDDESK_HARNESS_MERGE_MANAGER_CONTROLLER` names, which is the broker
//!   stand-in the window's chat hosts activate their previews through
//!   (`hosted::write_broker_stand_in`). This harness names one
//!   that refuses, so what runs beside an ordinary window is the daemon's own
//!   lifecycle, its snapshot and event feed, and the archived workspace
//!   reclaim it shares with the window;
//!   [`HeadlessMutator::open_hosted_beside_a_landing_merge_manager`] names
//!   one that passes, so a proposal is integrated, validated and landed as
//!   in a session. A canonical landing keeps the complete runtime its gate
//!   handed over, so when the manager asks for one (`SEEDDESK_GATE_HAND_OVER`)
//!   this gate hands over placeholders of every executable a kept build
//!   holds: the landing moves the test's canonical branch as in a session,
//!   and staging the landed generation through the placeholder controller is
//!   refused, which leaves nothing for `Super+W` and changes nothing else.
//!   Its storage observation reports the ordinary admission floor to the
//!   same storage policy, independently of the sealed mount's capacity.
//!
//! The daemon's diagnostics go to its log beside the window's repository. It
//! is asked to shut down when the window's guardian goes, and like every
//! process the test started it cannot outlive the test's PID namespace.

use super::*;
use std::os::unix::fs::PermissionsExt;

pub(crate) struct HeadlessMergeManager {
    launcher: PathBuf,
    log: PathBuf,
    repository: PathBuf,
}

impl HeadlessMergeManager {
    /// The executable a window beside this manager is given: a launcher that
    /// runs the fault-injection daemon with the session's clock and HOME and
    /// no gate, passing on whatever the window asks of it.
    pub(crate) fn executable(&self) -> &Path {
        &self.launcher
    }

    /// Everything the daemon has written to its standard error, oldest first.
    pub(crate) fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// A bounded failure observation before the fixture's temporary files go.
    pub(crate) fn log_tail(&self) -> std::io::Result<String> {
        use std::io::{Read, Seek, SeekFrom};
        const LIMIT: u64 = 8 * 1024;
        let mut file = fs::File::open(&self.log)?;
        let start = file.metadata()?.len().saturating_sub(LIMIT);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(LIMIT).read_to_end(&mut bytes)?;
        Ok(format!(
            "{}{}",
            if start > 0 {
                "[earlier output omitted]\n"
            } else {
                ""
            },
            String::from_utf8_lossy(&bytes)
        ))
    }

    fn install(
        directory: &Path,
        home: &Path,
        clock: &Path,
        repository: &Path,
        gate_passes: bool,
        dependency_judge: Option<&Path>,
    ) -> Self {
        let daemon = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.artifacts/fault-target/release/seeddesk-merge-manager");
        assert!(
            daemon.is_file(),
            "a window beside the merge manager runs the fault-injection build of the daemon, and \
             {} does not exist; build it with `make job ID=build-rust-merge-manager-fault`",
            daemon.display()
        );
        let refusal = directory.join("merge-manager-gate");
        let gate_counter = directory.join("merge-manager-gate-runs.log");
        let gate = if gate_passes {
            let runtime = directory.join("merge-manager-runtime");
            write_placeholder_runtime(&runtime);
            // The manager runs the gate in its integration worktree, whose
            // `target/release` a landing keeps.
            format!(
                "#!/bin/sh\n\
                 printf 'run\\n' >> {gate_counter} # atomic-write: exempt test gate counter read only after landing\n\
                 echo 'a headless merge manager passes every candidate'\n\
                 if [ \"${{{hand_over}:-}}\" = runtime ]; then\n\
                 \tmkdir -p target/release && cp -p {runtime}/* target/release/ || exit 1\n\
                 fi\n\
                 exit 0\n",
                gate_counter = quote(&gate_counter),
                hand_over = seeddesk_core::gate_history::GATE_HAND_OVER_ENV,
                runtime = quote(&runtime),
            )
        } else {
            "#!/bin/sh\necho 'a headless merge manager runs no gate' >&2\nexit 1\n".to_owned()
        };
        write_executable(&refusal, &gate);
        let launcher = directory.join("merge-manager");
        let log = directory.join("merge-manager.log");
        // The chat hosts' launcher, in the same directory, installed it.
        let controller = directory.join(super::hosted::BROKER_STAND_IN);
        let dependency_env = if let Some(judge) = dependency_judge {
            let approvals_dir = seeddesk_core::sandbox::dependency_approvals_path_in(home);
            fs::create_dir_all(&approvals_dir).expect("create test dependency approvals dir");
            fs::set_permissions(&approvals_dir, fs::Permissions::from_mode(0o700))
                .expect("chmod test dependency approvals dir");
            for file in [
                "young-release-approvals.csv",
                "unestablished-crate-approvals.csv",
            ] {
                let path = approvals_dir.join(file);
                if !path.exists() {
                    seeddesk_atomic_file::write(&path, "").expect("create empty test approval csv");
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                        .expect("chmod empty test approval csv");
                }
            }
            format!(
                "export SEEDDESK_HARNESS_MERGE_MANAGER_DEPENDENCY_APPROVALS_HOME={home}\n\
                 export SEEDDESK_HARNESS_MERGE_MANAGER_DEPENDENCY_JUDGE={judge}\n",
                home = quote(home),
                judge = quote(judge),
            )
        } else {
            String::new()
        };
        write_executable(
            &launcher,
            &format!(
                "#!/bin/sh\n\
                 export HOME={home}\n\
                 export {clock_variable}={clock}\n\
                 export SEEDDESK_HARNESS_MERGE_MANAGER_GATE={refusal}\n\
                 export SEEDDESK_HARNESS_MERGE_MANAGER_FREE_BYTES={free_bytes}\n\
                 export SEEDDESK_HARNESS_MERGE_MANAGER_CONTROLLER={controller}\n\
                 {dependency_env}\
                 exec {daemon} \"$@\" 2>>{log} # atomic-write: exempt a live log of the daemon's stderr\n",
                home = quote(home),
                clock_variable = seeddesk_core::clock::HARNESS_CLOCK_VARIABLE,
                clock = quote(clock),
                refusal = quote(&refusal),
                free_bytes = seeddesk_workflow::gate_checkpoint::HOST_BOOKKEEPING_BYTES,
                controller = quote(&controller),
                dependency_env = dependency_env,
                daemon = quote(&daemon),
                log = quote(&log),
            ),
        );
        Self {
            launcher,
            log,
            repository: repository.to_path_buf(),
        }
    }
}

impl Drop for HeadlessMergeManager {
    fn drop(&mut self) {
        // Best effort: a daemon that does not take the request still ends
        // with the test's PID namespace.
        let _ = std::process::Command::new(&self.launcher)
            .arg("--repo")
            .arg(&self.repository)
            .arg("shutdown")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Placeholders of every executable a kept canonical build holds, in
/// `directory`. Each refuses as a controller refuses a bundle it will not
/// stage, which is all a landing ever runs of them.
fn write_placeholder_runtime(directory: &Path) {
    fs::create_dir_all(directory).expect("make the placeholder runtime's directory");
    let placeholder = format!(
        "#!/bin/sh\necho 'a headless merge manager hands over placeholders, which nothing runs' >&2\nexit {}\n",
        seeddesk_core::desktop_protocol::CONTROLLER_BUNDLE_REJECTION_EXIT_CODE
    );
    for name in seeddesk_core::canonical_build::REQUIRED_CANONICAL_BUILD_OUTPUTS {
        write_executable(&directory.join(name), &placeholder);
    }
}

fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn write_executable(path: &Path, script: &str) {
    let staged = path.with_extension("staged");
    seeddesk_atomic_file::write(&staged, script).expect("write a merge-manager launcher");
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
        .expect("make a merge-manager launcher executable");
    fs::rename(&staged, path).expect("install a merge-manager launcher");
}

impl HeadlessMutator {
    /// A hosted window over a repository the test prepared, with the Codex
    /// provider double, which starts and watches the real merge-manager
    /// daemon: see the module documentation.
    pub(crate) fn open_hosted_beside_merge_manager(
        temporary: TempDir,
        repository: PathBuf,
    ) -> Self {
        Self::open_hosted_beside_a_merge_manager(temporary, repository, false, None)
    }

    /// [`Self::open_hosted_beside_merge_manager`], whose daemon's gate passes
    /// every candidate, so what a chat proposes is integrated, validated and
    /// landed.
    pub(crate) fn open_hosted_beside_a_landing_merge_manager(
        temporary: TempDir,
        repository: PathBuf,
    ) -> Self {
        Self::open_hosted_beside_a_merge_manager(temporary, repository, true, None)
    }

    /// [`Self::open_hosted_beside_a_landing_merge_manager`] with empty external
    /// dependency approval CSVs under the test home and a deterministic
    /// dependency judge executable.
    pub(crate) fn open_hosted_beside_a_landing_merge_manager_with_dependency_judge(
        temporary: TempDir,
        repository: PathBuf,
        judge_script: &Path,
    ) -> Self {
        Self::open_hosted_beside_a_merge_manager(temporary, repository, true, Some(judge_script))
    }

    fn open_hosted_beside_a_merge_manager(
        temporary: TempDir,
        repository: PathBuf,
        gate_passes: bool,
        dependency_judge: Option<&Path>,
    ) -> Self {
        let home = temporary.path().join("home");
        let codex = ProviderDoubles::prepare(&home, &[Backend::Codex]).codex;
        let absent = temporary.path().join("no-providers");
        let executables = AgentExecutables {
            codex,
            claude: absent.join("claude"),
            gemini: absent.join("agy"),
            pi: absent.join("pi"),
            rediscover: false,
        };
        let mut hosted =
            hosted::HostedChats::start(temporary.path(), &home, &repository, executables);
        let clock = harness_clock(temporary.path()).path().to_path_buf();
        hosted.merge_manager = Some(HeadlessMergeManager::install(
            temporary.path(),
            &home,
            &clock,
            &repository,
            gate_passes,
            dependency_judge,
        ));
        Self::open_hosted_window(temporary, repository, hosted)
    }

    pub(crate) fn merge_manager_daemon(&self) -> &HeadlessMergeManager {
        self.hosted()
            .merge_manager
            .as_ref()
            .expect("a window beside the merge manager")
    }
}

impl HeadlessMutator {
    /// The middle of the chat's row in the sidebar, and the hover control at
    /// its right edge, for a test outside the frontend.
    pub(crate) fn chat_row_areas(&self, identity: &str) -> ((f64, f64), crate::Area) {
        let index = self
            .mutator
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
            .expect("the chat is listed");
        let row = self
            .mutator
            .visible_chats()
            .iter()
            .position(|&listed| listed == index)
            .expect("the chat's row is shown");
        let top = crate::chat_list_row_top(
            row,
            self.mutator.sidebar_first_visible,
            self.mutator.settings.maintainer_mode,
        );
        (
            (
                f64::from(self.mutator.sidebar_width / 2),
                f64::from(top + crate::chat_row_height() / 2),
            ),
            crate::chat_row_button_band(self.mutator.sidebar_width, top),
        )
    }

    pub(crate) fn filesystem_idle(&self) -> bool {
        self.mutator.workers.filesystem.is_idle()
    }

    /// Put the chat `identity` into auto merge mode from its row's menu, as a
    /// person does, so the window merges each commit its gate accepts.
    pub(crate) fn switch_auto_merge_on(&mut self, identity: &str) {
        let (row, _) = self.chat_row_areas(identity);
        self.focus();
        self.draw();
        self.secondary_click(row);
        self.settle_filesystem();
        let menu = self
            .mutator
            .chat_menu
            .clone()
            .expect("a secondary press on a chat row opens its menu");
        let (_, area) = crate::chat_menu_layout(&menu, self.mutator.width, self.mutator.height)
            .items
            .into_iter()
            .find(|(item, _)| *item == crate::ChatMenuItem::AutoMerge(true))
            .expect("the chat-row menu offers auto merge mode");
        self.click_area(area);
        self.settle_filesystem();
        let index = self
            .mutator
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
            .expect("the chat is listed");
        assert!(self.mutator.chats[index].chat.auto_merge);
    }
}
