//! A headless Mutator window whose chats run on real chat hosts.
//!
//! [`HeadlessMutator::open_hosted`] keeps everything `open_in` gives a test —
//! the real window over a stub desk, the stores in a temporary repository —
//! and replaces the test answering for hosts with the real thing:
//!
//! - this test process is the chat's guardian. Its own registry serves each
//!   window's guardian channel on one guardian-lifetime thread
//!   (`serve_guardian_host_sessions`), exactly as the guardian process does,
//!   and the window's host and guardian operations run on the production
//!   workers that serve them in a session;
//! - [`HeadlessMutator::replace_hosted_window`] does what the guardian does
//!   when its window dies: the window goes without a word to anyone, and a
//!   new one starts under the same guardian, over the same hosts, and
//!   recovers from the stores alone;
//! - every chat host is a real `--seeddesk-mutator-chat-host` process: the
//!   guardian starts a small launcher that runs this test executable's
//!   [`chat_host_role`] entry, which is the production host loop
//!   (`run_mutator_chat_host`), as a child of this process;
//! - the Codex provider is the deterministic app-server double the VM layer
//!   installs (`tests/vm/fake_codex.py`), copied into a HOME of the test's
//!   own and run by the host's real adapter inside the real agent sandbox,
//!   with the double's immediate timing unless a test explicitly owns a
//!   turn's delivery boundaries through [`HostedChats::hold_codex_turn`];
//!   [`HeadlessMutator::open_hosted_with`] installs the Claude, Gemini and Pi
//!   doubles beside it (`fake_claude.py`, `fake_agy.py`, `fake_pi.py`), each
//!   writing what it was handed to a log of its own. The Pi double stands
//!   still where a test says so through [`HostedChats::hold_pi`];
//! - [`HeadlessMutator::restart_hosted`] does what a SeedDesk restart does to
//!   the Mutator: the window, the guardian and every host go, and a new
//!   window starts under a new guardian, in a session of another run
//!   identity, over the same repository;
//! - every chat host reads the window's mocked clock: its launcher names the
//!   clock file in `SEEDDESK_HARNESS_CLOCK`, so time stands still for the
//!   hosts exactly as for the window, and moves for all of them at once;
//! - every chat host takes a broker stand-in as SeedDesk's controller
//!   ([`write_broker_stand_in`]), so Try this version and Approve run their
//!   whole way, and the merge manager beside the window asks the same one.
//!
//! What stays a stub is the desk, and with it everything the window would
//! ask a compositor for. Every child the guardian started is killed with its
//! process group when the window is dropped.

use super::*;
use crate::guardian::{
    serve_guardian_host_sessions, GuardianHostClient, GuardianHostConnection, GuardianHostRegistry,
    GuardianHostServiceSession,
};
use std::io::{self, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

#[path = "streaming.rs"]
pub(crate) mod streaming;

pub(crate) use seeddesk_mutator_backend::hosted_hooks::{
    attach_window_broker_control_socket, detach_window_broker_control_socket,
    HOSTED_BROKER_CONTROL_SOCKET, HOSTED_CHAT_HOST, HOSTED_CONTROLLER, HOSTED_PORTAL_CLIENT,
    HOSTED_VM_BRIDGE, PORTAL_CLIENT_ROLE_TEST,
};

/// Read-only session queries are served over the actual wire, separately
/// from the controller double's activation and confirmation commands.
pub(crate) struct PreviewBroker {
    path: PathBuf,
    worker: Option<seeddesk_wait::Thread<()>>,
}

impl PreviewBroker {
    /// Attach the query endpoint before this fixture starts its first chat host.
    pub(crate) fn for_hosted(hosted: &HostedChats, version: u64) -> Self {
        assert!(seeddesk_test_seal::is_sealed());
        let broker = Self::start(&hosted.home, version);
        hosted.set_host_environment(HOSTED_BROKER_CONTROL_SOCKET, &broker.path);
        let attached = attach_window_broker_control_socket(broker.path.clone());
        assert!(attached, "a sealed window already has a broker fixture");
        broker
    }

    fn start(directory: &Path, version: u64) -> Self {
        use std::io::{Read, Write};
        let path = directory.join("preview-control.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let worker = seeddesk_wait::spawn(
            thread::Builder::new().name("preview-broker-fixture".to_owned()),
            move || {
                for connection in listener.incoming() {
                    let mut stream = connection.unwrap();
                    stream.set_read_timeout(Some(crate::host_pressure::dilated(crate::GENERATION_CONTROL_IO_TIMEOUT))).unwrap();
                    stream.set_write_timeout(Some(crate::host_pressure::dilated(crate::GENERATION_CONTROL_IO_TIMEOUT))).unwrap();
                    let mut bytes = Vec::new();
                    (&mut stream).take((crate::MAX_GENERATION_CONTROL_MESSAGE_BYTES + 1) as u64)
                        .read_to_end(&mut bytes).unwrap();
                    let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    if request["command"] == "fixture_stop" {
                        break;
                    }
                    let response = if request["version"].as_u64() != Some(version) {
                        serde_json::json!({"status":"rejected","version":version,"reason":"unsupported generation-control version"})
                    } else {
                        match request["command"].as_str() {
                            Some("broker_identity") => serde_json::json!({"status":"identity","version":version,"build_id":"hosted-preview-broker"}),
                            Some("user_applications") => serde_json::json!({"status":"user_applications","version":version,"applications":[]}),
                            command => panic!("the read-only fixture does not serve {command:?}"),
                        }
                    };
                    stream.write_all(&serde_json::to_vec(&response).unwrap()).unwrap();
                    stream.shutdown(std::net::Shutdown::Write).unwrap();
                }
            },
        ).unwrap();
        Self {
            path,
            worker: Some(worker),
        }
    }
}

impl Drop for PreviewBroker {
    fn drop(&mut self) {
        detach_window_broker_control_socket(&self.path);
        use std::io::Write;
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&self.path) {
            let _ = stream.write_all(b"{\"command\":\"fixture_stop\"}");
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        let joined = super::join_within(
            self.worker.take().unwrap(),
            "the read-only preview broker fixture",
            HANG_GUARD,
        );
        assert!(
            joined || std::thread::panicking(),
            "the preview broker fixture failed"
        );
    }
}

/// The broker stand-in's file name, beside every chat host's launcher.
pub(crate) const BROKER_STAND_IN: &str = "seeddeskctl";
const HOST_ROLE_TEST: &str = "frontend::headless::hosted::chat_host_role";
/// How long any one wait for a real host or provider may take on a quiet
/// machine before the test is declared hung, stretched by how contended the
/// machine is (`test_budget`). It decides no outcome.
pub(crate) const HANG_GUARD: Duration = Duration::from_secs(120);

// Provider fencing retries its process scan on the session clock. Use the
// same clock step for shutdown and a saved settings restart.
const PROVIDER_FENCING_STEP: Duration = Duration::from_millis(500);

/// The provider doubles and the two helpers they import.
const PROVIDER_DOUBLES: [&str; 6] = [
    "fake_codex.py",
    "fake_claude.py",
    "fake_agy.py",
    "fake_pi.py",
    "fake_provider_timing.py",
    "fake_mcp.py",
];

/// The endpoint the person configured in Pi, in Pi's own file. The double
/// offers exactly these models, and no address is ever asked.
const PI_MODELS: &str = r#"{
  "providers": {
    "seeddesk-local": {
      "baseUrl": "http://127.0.0.1:9/v1",
      "api": "openai-completions",
      "apiKey": "fake-pi-key",
      "models": [
        {"id": "seeddesk-local-model", "name": "SeedDesk Local Model"},
        {"id": "seeddesk-local-model-two", "name": "SeedDesk Local Model Two"}
      ]
    }
  }
}
"#;

/// The models the Codex double's Prepare-chat triggers ask for, as Claude,
/// Codex and Gemini: the first model the picker offers on each backend, so the
/// fixture follows whatever `src/agent_models.json` offers.
pub(crate) fn prepare_fixture_models() -> [AgentModel; 3] {
    [Backend::Claude, Backend::Codex, Backend::Gemini].map(AgentModel::first_offered)
}

/// VM provider doubles under a test HOME: placed where SeedDesk resolves CLIs, logging received
/// messages under each state directory where the agent sandbox allows writes.
pub(crate) struct ProviderDoubles;

impl ProviderDoubles {
    /// Where each provider's executable stands below `home`, installed or
    /// not: the paths a window with no configured path looks at.
    pub(crate) fn executables(home: &Path) -> AgentExecutables {
        AgentExecutables {
            codex: Self::executable(home, Backend::Codex),
            claude: Self::executable(home, Backend::Claude),
            gemini: Self::executable(home, Backend::Gemini),
            pi: Self::executable(home, Backend::Pi),
            rediscover: false,
        }
    }

    fn executable(home: &Path, backend: Backend) -> PathBuf {
        home.join(match backend {
            Backend::Codex => ".local/bin/codex",
            Backend::Claude => ".local/bin/claude",
            Backend::Gemini => ".local/bin/agy",
            Backend::Pi => ".local/bin/pi",
        })
    }

    /// The native profile, replaced by each chat's private view in the agent
    /// sandbox. Test observations live outside it.
    fn state(home: &Path, backend: Backend) -> PathBuf {
        home.join(match backend {
            Backend::Codex => ".codex",
            Backend::Claude => ".claude",
            Backend::Gemini => ".gemini",
            Backend::Pi => ".pi",
        })
    }

    /// Where a Pi whose person lives in `home` reads its models.
    pub(crate) fn pi_models(home: &Path) -> PathBuf {
        Self::state(home, Backend::Pi).join("agent/models.json")
    }

    pub(crate) fn input_log(home: &Path, backend: Backend) -> PathBuf {
        Self::observations(home, backend).join("inputs")
    }

    /// Test observations are separate from the native conversations whose
    /// isolation the real agent sandbox must preserve.
    pub(crate) fn observations(home: &Path, backend: Backend) -> PathBuf {
        home.join(".seeddesk-provider-observations")
            .join(backend.diagnostic_name())
    }

    /// Populate double sources and provider state dirs in `home`, installing CLIs only for
    /// `installed` so tests can install the rest later via [`Self::install`].
    pub(crate) fn prepare(home: &Path, installed: &[Backend]) -> AgentExecutables {
        // These owned fixture ancestors also contain the account runtime.
        // A provider's ambient umask may permit group writes; the guardian
        // must still see private directories, as in a real protected install.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home.join(".local/share/seeddesk"))
            .expect("create private hosted runtime ancestors");
        let bin = home.join(".local/bin");
        fs::create_dir_all(&bin).expect("create the provider directory");
        for backend in Backend::ALL {
            fs::create_dir_all(Self::state(home, backend)).expect("create a provider's state");
            fs::create_dir_all(Self::observations(home, backend))
                .expect("create provider observations");
        }
        let doubles = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/vm");
        for double in PROVIDER_DOUBLES {
            fs::copy(doubles.join(double), bin.join(double))
                .unwrap_or_else(|error| panic!("copy the provider double {double}: {error}"));
        }
        for backend in installed {
            Self::install(home, *backend);
        }
        Self::write_executable(
            &Self::portal_client(home),
            &format!(
                "#!/bin/sh
exec 3>&1 >/dev/null
exec \"${HOSTED_PORTAL_CLIENT}\" --exact {PORTAL_CLIENT_ROLE_TEST} \
--nocapture --test-threads=1 -- \"$@\"\n"
            ),
        );
        Self::executables(home)
    }

    /// The portal client a hosted provider is handed in place of the copied
    /// client: [`portal_clients_through_test_role`].
    fn portal_client(home: &Path) -> PathBuf {
        home.join(".local/bin/seeddesk-portal-client")
    }

    pub(crate) fn install(home: &Path, backend: Backend) {
        let bin = home.join(".local/bin");
        let double = bin.join(match backend {
            Backend::Codex => "fake_codex.py",
            Backend::Claude => "fake_claude.py",
            Backend::Gemini => "fake_agy.py",
            Backend::Pi => "fake_pi.py",
        });
        if backend == Backend::Gemini {
            let app_data = Self::state(home, Backend::Gemini).join("antigravity-cli");
            fs::create_dir_all(&app_data).expect("create fake Gemini app data");
            let token = app_data.join(crate::GEMINI_TOKEN_FILE_NAME);
            if !token.exists() {
                seeddesk_atomic_file::write(
                    &token,
                    r#"{"auth_method":"consumer","id_token_email":"fake-gemini@example.invalid","token":{"access_token":"fake-access","refresh_token":"fake-refresh","token_type":"Bearer","expires_in":3600}}"#,
                )
                .expect("write fake Gemini OAuth token");
                fs::set_permissions(&token, fs::Permissions::from_mode(0o600))
                    .expect("protect fake Gemini OAuth token");
            }
        }
        if backend == Backend::Pi {
            // Chat hosts run with `home` as their person's, and the window,
            // which lists and checks Pi's models itself, with the test's own.
            seeddesk_test_seal::assert_sealed("Pi's configuration in the test's home");
            let own = crate::agent_home_directory().expect("the sealed home");
            for models in [home, own.as_path()].map(Self::pi_models) {
                if !models.exists() {
                    fs::create_dir_all(models.parent().expect("Pi's agent directory"))
                        .expect("create Pi's agent directory");
                    seeddesk_atomic_file::write(&models, PI_MODELS).expect("write Pi's models");
                }
            }
        }
        let prepare_models = prepare_fixture_models()
            .map(AgentModel::context_key)
            .join(" ");
        Self::write_executable(
            &Self::executable(home, backend),
            &format!(
                "#!/bin/sh
# SeedDesk provider double
export SEEDDESK_FAKE_INPUT_LOG={}
export SEEDDESK_FAKE_OBSERVATIONS={}
export SEEDDESK_FAKE_PREPARE_MODELS={}
exec /usr/bin/python3 -B {} \"$@\"\n",
                shell_quote(&Self::input_log(home, backend)),
                shell_quote(&Self::observations(home, backend)),
                shell_quote(Path::new(&prepare_models)),
                shell_quote(&double)
            ),
        );
    }

    /// Install a Claude CLI that is the right version and answers every
    /// status question as signed out, as a real one whose account is gone.
    pub(crate) fn install_signed_out_claude(home: &Path) {
        Self::install_scripted_claude(home, "2.1.294", false);
    }

    /// Install a signed-in Claude CLI of `release`, as one installed before
    /// the release the Mutator needs.
    pub(crate) fn install_claude_release(home: &Path, release: &str) {
        Self::install_scripted_claude(home, release, true);
    }

    fn install_scripted_claude(home: &Path, release: &str, signed_in: bool) {
        Self::write_executable(
            &Self::executable(home, Backend::Claude),
            &format!(
                "#!/bin/sh
case \"$*\" in
--version) echo '{release} (Claude Code)';;
'auth status') echo '{{\"loggedIn\":{signed_in}}}';;
*) exit 91;;
esac
"
            ),
        );
    }

    fn write_executable(path: &Path, script: &str) {
        // Replaced by a rename, as an installer does, so nothing that has the
        // old file open reads the new one half written.
        let staged = path.with_extension("installing");
        seeddesk_atomic_file::write(&staged, script).expect("write the provider executable");
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
            .expect("make the provider executable");
        fs::rename(&staged, path).expect("install the provider executable");
    }
}

/// The guardian half of a hosted headless window.
pub(crate) struct HostedChats {
    registry: Arc<Mutex<GuardianHostRegistry>>,
    guardian_epoch: String,
    /// Hands each window's channel to the service, which outlives them all.
    sessions: Option<mpsc::SyncSender<GuardianHostServiceSession>>,
    /// The current window's session: set once it has gone, and answered
    /// once the service has finished with it.
    frontend_gone: Arc<seeddesk_wait::Flag>,
    session_completed: Option<mpsc::Receiver<()>>,
    service: Option<seeddesk_wait::Thread<()>>,
    pub(crate) home: PathBuf,
    pub(crate) host_log: PathBuf,
    store: ChatStore,
    executables: AgentExecutables,
    /// The merge-manager daemon every window of this guardian starts and
    /// watches, when the test gave it one (`merge_manager.rs`).
    pub(crate) merge_manager: Option<super::merge_manager::HeadlessMergeManager>,
}

/// Set in the test process, and in every host its guardian starts: the
/// identity of the SeedDesk session the window runs in.
const RUN_ID_VARIABLE: &str = seeddesk_core::diagnostics::RUN_ID_ENV;

impl Drop for HostedChats {
    fn drop(&mut self) {
        self.frontend_gone.raise();
        drop(self.sessions.take());
        if let Some(service) = self.service.take() {
            super::join_within(service, "the headless guardian's host service", HANG_GUARD);
        }
        // Capture owned processes before hosts exit: a Bubblewrap child can escape its monitor's
        // process group while setting up its parent-death fence, so teardown must terminate pinned
        // children directly rather than wait on dead hosts.
        let forests = {
            let mut registry = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let forests = registry
                .hosts
                .values()
                .map(|host| capture_forest(host.descriptor.host_pid))
                .collect::<Vec<_>>();
            drop(std::mem::take(&mut registry.hosts));
            forests
        };
        for forest in &forests {
            terminate_captured_forest(forest);
            await_retired(
                forest,
                "a chat host this guardian ran, and everything it started",
            );
        }
    }
}

/// One process of a chat host's tree, captured by its birth so a later
/// process given the same PID is never taken for it, and held by a pidfd so
/// its exit is seen however soon it comes.
pub(crate) struct CapturedProcess {
    pub(crate) pid: u32,
    pub(crate) start_ticks: u64,
    pub(crate) descriptor: OwnedFd,
}

/// When `pid` was born, in clock ticks since boot, or `None` once it has
/// left the process table.
pub(crate) fn process_birth(pid: u32) -> Option<u64> {
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            return None;
        }
        Err(error) => panic!("read the owned process birth: {error}"),
    };
    Some(
        stat[stat.rfind(')').expect("a process stat name") + 1..]
            .split_whitespace()
            .nth(19)
            .expect("a process start field")
            .parse()
            .expect("numeric process start ticks"),
    )
}

/// The chat host `host` and every process below it, the host first. One
/// that has already gone, or was reborn while it was captured, is left out.
pub(crate) fn capture_forest(host: u32) -> Vec<CapturedProcess> {
    std::iter::once(host)
        .chain(super::guardian::descendants_of(host))
        .filter_map(|pid| {
            let start_ticks = process_birth(pid)?;
            // SAFETY: pidfd_open creates a new descriptor; it signals nothing.
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
            if fd < 0 {
                assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
                return None;
            }
            // SAFETY: this is the freshly owned descriptor above.
            let descriptor = unsafe { OwnedFd::from_raw_fd(i32::try_from(fd).unwrap()) };
            (process_birth(pid) == Some(start_ticks)).then_some(CapturedProcess {
                pid,
                start_ticks,
                descriptor,
            })
        })
        .collect()
}

/// End only the exact processes captured while they belonged to this harness.
/// Their pidfds remain valid after reparenting and never signal a reused PID.
fn terminate_captured_forest(forest: &[CapturedProcess]) {
    for process in forest.iter().rev() {
        // SAFETY: the owned pidfd pins this process; no numeric PID is used.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                process.descriptor.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                eprintln!("terminate a captured harness process: {error}");
            }
        }
    }
}

#[test]
fn captured_teardown_ends_a_reparented_child_in_another_process_group() {
    seeddesk_test_seal::seal_test!();
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    // The child owns another session and waits for input the test keeps open.
    // Its readiness byte makes the capture independent of scheduling.
    let child = Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-c",
            "import os\nchild = os.fork()\nif child == 0:\n os.setsid()\n os.write(1, b'ready\\n')\n os.read(0, 1)\n os._exit(0)\nos.waitpid(child, 0)\n",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    struct Cleanup {
        child: std::process::Child,
        forest: Vec<CapturedProcess>,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            // Keep test cleanup independent of the operation under test.
            if self.forest.is_empty() {
                self.forest = capture_forest(self.child.id());
            }
            for process in &self.forest {
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        process.descriptor.as_raw_fd(),
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0,
                    );
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    let mut cleanup = Cleanup {
        forest: Vec::new(),
        child,
    };
    let stdout = cleanup.child.stdout.take().unwrap();
    let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
    seeddesk_wait::ready(&stdout, seeddesk_wait::Interest::Readable, &|| {
        seeddesk_test_seal::hang_guard::remaining(guard)
    })
    .unwrap();
    let mut ready = String::new();
    BufReader::new(stdout).read_line(&mut ready).unwrap();
    assert_eq!(ready, "ready\n");
    cleanup.forest = capture_forest(cleanup.child.id());
    assert_eq!(cleanup.forest.len(), 2);
    // Child::wait closes its stdin; retain the writer so the escaped child's
    // read cannot finish simply because its original parent was reaped.
    let _input = cleanup.child.stdin.take().unwrap();
    cleanup.child.kill().unwrap();
    cleanup.child.wait().unwrap();
    // Ending the original parent alone leaves this captured child alive.
    let mut escaped = libc::pollfd {
        fd: cleanup.forest[1].descriptor.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut escaped, 1, 0) }, 0);
    terminate_captured_forest(&cleanup.forest);
    await_retired(&cleanup.forest, "the captured escaped child");
}

/// Wait until `forest` exits, its host (first entry) is reaped, and every `/proc` birth leaves the
/// process table. Panics on `HANG_GUARD` timeout naming `what`, or only reports if already
/// unwinding.
pub(crate) fn await_retired(forest: &[CapturedProcess], what: &str) {
    let Some(host) = forest.first() else {
        return;
    };
    let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
    loop {
        let mut descriptors = forest
            .iter()
            .map(|pid| libc::pollfd {
                fd: pid.descriptor.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect::<Vec<_>>();
        // SAFETY: poll only writes into this live, correctly sized array.
        let exited = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                0,
            )
        };
        assert!(exited >= 0 || io::Error::last_os_error().kind() == io::ErrorKind::Interrupted);
        if descriptors
            .iter()
            .all(|descriptor| descriptor.revents & libc::POLLIN != 0)
        {
            // The first pidfd is the direct host child. Exit is distinct
            // from reaping: ECHILD is the production reaper's completion.
            let mut status = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
            let result = unsafe {
                libc::waitid(
                    libc::P_PIDFD,
                    host.descriptor.as_raw_fd() as libc::id_t,
                    &mut status,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            let reaped =
                result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
            assert!(
                reaped
                    || result == 0
                    || io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            );
            // The seal's PID1 reaps adopted descendants while this test lives.
            // Observe each original birth's removal too, not only zombie exit.
            if reaped
                && forest
                    .iter()
                    .all(|process| process_birth(process.pid) != Some(process.start_ticks))
            {
                return;
            }
        }
        if seeddesk_test_seal::hang_guard::passed(guard) {
            let report = format!(
                "{what} was still running once its budget had passed\n{}\n{}",
                retirement_report(forest),
                seeddesk_core::clock::harness::watchdog_report()
            );
            if thread::panicking() {
                eprintln!("{report}");
                return;
            }
            panic!("{report}");
        }
        // A process still running announces its exit on its pidfd; one that
        // exited and waits for its reaper announces nothing, so that is
        // looked at again.
        match descriptors
            .iter()
            .find(|descriptor| descriptor.revents & libc::POLLIN == 0)
        {
            Some(running) => {
                // SAFETY: the forest's pidfds stay open for this whole wait.
                let pidfd = unsafe { std::os::fd::BorrowedFd::borrow_raw(running.fd) };
                let _ = seeddesk_wait::ready(pidfd, seeddesk_wait::Interest::Readable, &|| {
                    seeddesk_test_seal::hang_guard::remaining(guard)
                });
            }
            None => thread::yield_now(),
        }
    }
}

/// What kept `forest` from retiring: whether its host was reaped, only
/// exited or never exited, and a line for every captured process whose birth
/// is still in the process table, so a hang names the process that held it.
fn retirement_report(forest: &[CapturedProcess]) -> String {
    let mut lines = Vec::new();
    if let Some(host) = forest.first() {
        // SAFETY: waitid only writes into this zeroed siginfo, and WNOWAIT
        // leaves the host for its own reaper.
        let mut status = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let result = unsafe {
            libc::waitid(
                libc::P_PIDFD,
                host.descriptor.as_raw_fd() as libc::id_t,
                &mut status,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        let reaped =
            result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
        // SAFETY: a successful waitid filled the siginfo it was given.
        let exited = result == 0 && unsafe { status.si_pid() } != 0;
        lines.push(format!(
            "the host, pid {}, {}",
            host.pid,
            if reaped {
                "was reaped"
            } else if exited {
                "exited and was never reaped"
            } else {
                "never exited"
            }
        ));
    }
    let before = lines.len();
    for process in forest {
        if process_birth(process.pid) != Some(process.start_ticks) {
            continue;
        }
        let read = |leaf: &str| {
            fs::read_to_string(format!("/proc/{}/{leaf}", process.pid)).unwrap_or_default()
        };
        lines.push(describe_retiring_process(
            process.pid,
            &read("stat"),
            &read("wchan"),
        ));
    }
    if lines.len() == before {
        lines.push("every process it captured has left the process table".to_owned());
    }
    lines.join("\n")
}

/// One line saying what process `pid` was doing, from its `/proc` `stat` and
/// `wchan`: its name, state, parent, process group, session and the kernel
/// function it waits in.
pub(crate) fn describe_retiring_process(pid: u32, stat: &str, wchan: &str) -> String {
    let (name, fields) = match (stat.find('('), stat.rfind(')')) {
        (Some(open), Some(close)) if open < close => (
            &stat[open + 1..close],
            stat[close + 1..].split_whitespace().collect::<Vec<_>>(),
        ),
        _ => ("?", Vec::new()),
    };
    let field = |index: usize| fields.get(index).copied().unwrap_or("?");
    let waiting = match wchan.trim() {
        "" | "0" => "nothing",
        waiting => waiting,
    };
    format!(
        "pid {pid} ({name}) state {} parent {} group {} session {} waiting in {waiting}",
        field(0),
        field(1),
        field(2),
        field(3),
    )
}

impl HostedChats {
    /// Serve a new window's guardian channel, as the guardian does for each
    /// window it starts, and hand back the window's end of it.
    fn connect_window(&mut self) -> Arc<GuardianHostClient> {
        let (guardian_end, window_end) = UnixStream::pair().expect("a guardian channel");
        let frontend_gone = Arc::new(seeddesk_wait::Flag::new().unwrap());
        let (completed, completion) = mpsc::sync_channel(1);
        self.sessions
            .as_ref()
            .expect("the guardian is serving")
            .send(GuardianHostServiceSession {
                stream: guardian_end,
                frontend_gone: Arc::clone(&frontend_gone),
                completed,
            })
            .expect("hand the window to the guardian's host service");
        self.frontend_gone = frontend_gone;
        self.session_completed = Some(completion);
        let reader = BufReader::new(window_end.try_clone().expect("a guardian reader"));
        Arc::new(GuardianHostClient {
            connection: Mutex::new(GuardianHostConnection {
                writer: window_end,
                reader,
            }),
            guardian_epoch: self.guardian_epoch.clone(),
            recovery_identity: None,
            recovery_problem: None,
            guardian_process: None,
        })
    }

    /// What the guardian does once its window has exited: cancel whatever
    /// that window still had in flight and wait until the service is free.
    fn window_gone(&mut self) {
        self.frontend_gone.raise();
        if let Some(completion) = self.session_completed.take() {
            completion
                .recv_timeout(crate::tests_prelude::test_budget(HANG_GUARD))
                .unwrap_or_else(|error| {
                    panic!(
                        "the guardian's host service let the gone window go: {error:?}\n{}",
                        seeddesk_core::clock::harness::watchdog_report()
                    )
                });
        }
    }

    pub(crate) fn provider_inputs(&self) -> Vec<String> {
        self.provider_inputs_of(Backend::Codex)
    }

    pub(crate) fn provider_inputs_of(&self, backend: Backend) -> Vec<String> {
        self.provider_input_log_of(backend)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub(crate) fn provider_input_log(&self) -> String {
        self.provider_input_log_of(Backend::Codex)
    }

    pub(crate) fn provider_input_log_of(&self, backend: Backend) -> String {
        match fs::read_to_string(ProviderDoubles::input_log(&self.home, backend)) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("read the provider's input log: {error}"),
        }
    }

    /// The send time each message `backend` was handed carried, oldest
    /// first, as the double wrote it down beside the message.
    pub(crate) fn provider_send_times_of(&self, backend: Backend) -> Vec<String> {
        let log = ProviderDoubles::input_log(&self.home, backend);
        let times = log.with_file_name("inputs-send-times");
        match fs::read_to_string(times) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("read the provider's send-time log: {error}"),
        }
    }

    pub(crate) fn host_pid(&self, identity: &str) -> Option<u32> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hosts
            .get(identity)
            .map(|host| host.descriptor.host_pid)
    }

    /// Override only the child hosts' environment, before any host starts.
    /// A broken runtime path can be injected without changing the threaded
    /// guardian's process environment.
    pub(crate) fn set_host_environment(&self, variable: &str, value: &Path) {
        assert!(variable
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte == b'_'));
        let registry = self.registry.lock().unwrap();
        assert!(
            registry.hosts.is_empty(),
            "set host state before starting hosts"
        );
        export_in_host_launcher(&registry.executable, variable, value);
    }

    pub(crate) fn host_diagnostics(&self) -> String {
        fs::read_to_string(&self.host_log).unwrap_or_default()
    }

    /// Return host logs plus thread wait channels for this process and every host to diagnose hung
    /// event loops; tests read `host_diagnostics` directly for pure host output.
    pub(crate) fn hang_diagnostics(&self, worktrees: &[PathBuf]) -> String {
        let mut report = self.host_diagnostics();
        if let Some(manager) = &self.merge_manager {
            report.push_str("\nthe end of the owned merge-manager daemon log:\n");
            match manager.log_tail() {
                Ok(tail) => report.push_str(&tail),
                Err(error) => report.push_str(&format!("unavailable: {error}\n")),
            }
        }
        // Gate logs (beside the chat store) and focused command logs (in each chat worktree) live
        // only in the test repository and end with how the sandbox exited.
        let focused = worktrees.iter().flat_map(|worktree| {
            fs::read_dir(worktree.join(crate::gate::DIAGNOSTIC_LOG_DIRECTORY))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
        });
        for log in crate::retained_gate_log_paths(&self.store.shared_state_directory)
            .into_iter()
            .chain(focused)
        {
            let text = fs::read_to_string(&log).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            report.push_str(&format!(
                "\nthe end of {}:\n",
                log.file_name().unwrap_or_default().to_string_lossy()
            ));
            for line in &lines[lines.len().saturating_sub(40)..] {
                report.push_str(&format!("  {line}\n"));
            }
        }
        // The guardian holds its registry while it answers a window, and a
        // hang may be that answer: the report must not wait for it too.
        let hosts = match self.registry.try_lock() {
            Ok(registry) => registry
                .hosts
                .values()
                .map(|host| host.descriptor.host_pid)
                .collect::<Vec<_>>(),
            Err(_) => {
                report.push_str(
                    "\nthe guardian was holding its host registry, so every child of this \
                     process is listed instead\n",
                );
                children_of(std::process::id())
            }
        };
        report.push_str("\nwhat each thread was waiting in:\n");
        for (what, pid) in std::iter::once(("this test process".to_owned(), std::process::id()))
            .chain(
                hosts
                    .into_iter()
                    .map(|pid| (format!("chat host {pid}"), pid)),
            )
        {
            report.push_str(&format!("{what}:\n"));
            for line in thread_waits(pid) {
                report.push_str(&format!("  {line}\n"));
            }
        }
        report
    }
}

/// A place in a Pi run where the double stands still until the test releases
/// it, reading and answering commands meanwhile. It is a FIFO the double reads,
/// so neither side waits by looking at a clock. Dropping it lets the run go on.
pub(crate) struct PiHold {
    boundary: String,
    path: PathBuf,
    /// Open once the double stands at the boundary.
    standing: Option<fs::File>,
}

impl HostedChats {
    /// Makes the next Pi run that comes to `boundary` stand there: `stream`,
    /// `tool-1`, `retry-1` or `compaction` (`fake_pi.py` names them all). Armed
    /// before the message is sent.
    pub(crate) fn hold_pi(&self, boundary: &str) -> PiHold {
        let holds =
            ProviderDoubles::observations(&self.home, Backend::Pi).join("seeddesk-pi-holds");
        fs::create_dir_all(&holds).expect("create the Pi double's holds");
        let path = holds.join(boundary);
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .expect("a hold's path holds no NUL");
        // SAFETY: the name is a valid C string for the whole call.
        let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
        assert_eq!(made, 0, "arm {boundary}: {}", io::Error::last_os_error());
        PiHold {
            boundary: boundary.to_owned(),
            path,
            standing: None,
        }
    }
}

impl PiHold {
    /// Runs the window until the double stands at this boundary in the chat
    /// `identity`.
    pub(crate) fn wait(&mut self, window: &mut HeadlessMutator, identity: &str) {
        let what = format!("Pi to stand at {}", self.boundary);
        window.await_submission(identity, &what, |_| self.stands());
    }

    /// Whether the double has opened its end. Opening this one without
    /// waiting succeeds only then.
    fn stands(&mut self) -> bool {
        if self.standing.is_none() {
            self.standing = match fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.path)
            {
                Ok(fifo) => Some(fifo),
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => None,
                Err(error) => panic!("open the Pi double's hold: {error}"),
            };
        }
        self.standing.is_some()
    }

    /// Lets the run go on. Later runs pass this boundary without standing.
    pub(crate) fn release(self) {
        assert!(
            self.standing.is_some(),
            "Pi never stood at {}",
            self.boundary
        );
    }
}

impl Drop for PiHold {
    fn drop(&mut self) {
        // The name goes first, so no later run can come to stand here. Closing
        // the open end is what the standing one waits for.
        let _ = fs::remove_file(&self.path);
    }
}

fn children_of(pid: u32) -> Vec<u32> {
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|process| {
            let child = process.file_name().to_str()?.parse::<u32>().ok()?;
            let stat = fs::read_to_string(process.path().join("stat")).ok()?;
            let parent = stat[stat.rfind(')')? + 1..]
                .split_whitespace()
                .nth(1)?
                .parse::<u32>()
                .ok()?;
            (parent == pid).then_some(child)
        })
        .collect()
}

fn thread_waits(pid: u32) -> Vec<String> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return vec!["gone".to_owned()];
    };
    let threads = tasks
        .flatten()
        .filter_map(|task| {
            let tid = task.file_name().to_str()?.parse::<u32>().ok()?;
            let read = |leaf: &str| {
                fs::read_to_string(task.path().join(leaf))
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            };
            let stat = read("stat");
            let state = stat
                .rfind(')')
                .and_then(|close| stat[close + 1..].split_whitespace().next())
                .unwrap_or("?")
                .to_owned();
            Some((tid, read("comm"), state, read("wchan")))
        })
        .collect::<Vec<_>>();
    summarize_threads(&threads)
}

/// Group threads by `(name, state, wchan)` with counts and sample TIDs, sorted rarest-first so the
/// stalled thread surfaces ahead of idle thread pools.
pub(crate) fn summarize_threads(threads: &[(u32, String, String, String)]) -> Vec<String> {
    let mut groups: BTreeMap<(String, String, String), Vec<u32>> = BTreeMap::new();
    for (tid, name, state, wchan) in threads {
        let wchan = match wchan.as_str() {
            "" | "0" => "nothing".to_owned(),
            wchan => wchan.to_owned(),
        };
        groups
            .entry((name.clone(), state.clone(), wchan))
            .or_default()
            .push(*tid);
    }
    let mut lines = groups
        .into_iter()
        .map(|((name, state, wchan), mut tids)| {
            tids.sort_unstable();
            let shown = tids
                .iter()
                .take(4)
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let more = if tids.len() > 4 { ",…" } else { "" };
            (
                tids.len(),
                format!(
                    "{} × {name} state {state} waiting in {wchan} (threads {shown}{more})",
                    tids.len()
                ),
            )
        })
        .collect::<Vec<_>>();
    lines.sort_by_key(|(count, _)| *count);
    lines.into_iter().map(|(_, line)| line).collect()
}

/// List every process in this PID namespace holding `path` open (name, state, parent, wchan), since
/// an unfreed lock may be held outside the expected process tree.
pub(crate) fn holders_of(path: &Path) -> String {
    let Ok(target) = fs::canonicalize(path) else {
        return format!("{} could not be resolved", path.display());
    };
    let mut lines = Vec::new();
    for process in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let holds = fs::read_dir(process.path().join("fd"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|link| link == target));
        if holds {
            let read =
                |leaf: &str| fs::read_to_string(process.path().join(leaf)).unwrap_or_default();
            lines.push(describe_retiring_process(
                pid,
                &read("stat"),
                &read("wchan"),
            ));
        }
    }
    if lines.is_empty() {
        format!("no process holds {} open", path.display())
    } else {
        format!("held open by:\n{}", lines.join("\n"))
    }
}

impl HeadlessMutator {
    /// A window over a repository the test prepared, whose chats run on real
    /// hosts and the Codex provider double. See the module documentation.
    pub(crate) fn open_hosted(temporary: TempDir, repository: PathBuf) -> Self {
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
        let hosted = HostedChats::start(temporary.path(), &home, &repository, executables);
        Self::open_hosted_window(temporary, repository, hosted)
    }

    /// A hosted window whose providers are the doubles of `installed`, each
    /// where SeedDesk looks for that provider's CLI; the others are where
    /// their CLI would be, not installed.
    pub(crate) fn open_hosted_with(
        temporary: TempDir,
        repository: PathBuf,
        installed: &[Backend],
    ) -> Self {
        let home = temporary.path().join("home");
        let executables = ProviderDoubles::prepare(&home, installed);
        let hosted = HostedChats::start(temporary.path(), &home, &repository, executables);
        Self::open_hosted_window(temporary, repository, hosted)
    }

    /// Open a second window with its own guardian over the same repository and provider HOME,
    /// sharing only the repository stores and the hosts registered there.
    pub(crate) fn open_second_hosted_window(&self) -> Self {
        let own = self.hosted();
        let temporary = tempfile::Builder::new()
            .prefix("second-window-")
            .tempdir_in(self.temporary_path())
            .expect("a directory for the second window");
        let repository = self.mutator.project_root.clone();
        let hosted = HostedChats::start(
            temporary.path(),
            &own.home,
            &repository,
            own.executables.clone(),
        );
        Self::open_hosted_window(temporary, repository, hosted)
    }

    /// Simulate a SeedDesk restart as session `run_id`: abruptly kills this window, its guardian,
    /// and all hosts/providers, then starts new ones over the same stores and HOME to recover
    /// durable state.
    pub(crate) fn restart_hosted(self, run_id: &str) -> Self {
        self.restart_hosted_after(run_id, |_| {})
    }

    /// [`Self::restart_hosted`], with `between` done to the chat store while
    /// no session runs: what a chat's durable record holds when the window
    /// that comes back first reads it, such as the limit its last turn hit.
    pub(crate) fn restart_hosted_after(
        mut self,
        run_id: &str,
        between: impl FnOnce(&ChatStore),
    ) -> Self {
        let hosted = self.hosted.take().expect("a hosted headless window");
        let temporary = self.temporary.take().expect("the window's repository");
        let repository = self.mutator.project_root.clone();
        let executables = hosted.executables.clone();
        let home = hosted.home.clone();
        drop(self);
        drop(hosted);
        between(&ChatStore::open(&repository).expect("open the test chat store"));
        set_session(run_id);
        let hosted = HostedChats::start(temporary.path(), &home, &repository, executables);
        Self::open_hosted_window(temporary, repository, hosted)
    }
}

/// Set the test's SeedDesk session ID (initially withheld by the test seal) via
/// `crate::store::name_test_session` instead of mutating process env under running threads; hosts
/// receive it in their launcher env.
pub(crate) fn set_session(run_id: &str) {
    crate::store::name_test_session(run_id);
}

impl HostedChats {
    pub(super) fn start(
        directory: &Path,
        home: &Path,
        repository: &Path,
        executables: AgentExecutables,
    ) -> Self {
        let home = home.to_path_buf();
        let host_log = directory.join("chat-hosts.log");
        let launcher = directory.join("chat-host");
        let clock = super::harness_clock(directory);
        write_host_launcher(&launcher, &home, &host_log, clock.path());
        let guardian_epoch = uuid::Uuid::new_v4().hyphenated().to_string();
        let store = ChatStore::open(repository).expect("open the test chat store");
        let registry = Arc::new(Mutex::new(GuardianHostRegistry {
            executable: launcher,
            guardian_pid: std::process::id(),
            guardian_epoch: guardian_epoch.clone(),
            project_root: repository.to_path_buf(),
            store: store.clone(),
            executables: executables.clone(),
            hosts: BTreeMap::new(),
            crashed_hosts: BTreeMap::new(),
            reap_cursor: 0,
            retirement_cursor: 0,
            receipts: BTreeMap::new(),
            receipt_order: VecDeque::new(),
            recovery_ownership: None,
        }));
        let (sessions, received) = mpsc::sync_channel(1);
        let service = {
            let registry = Arc::clone(&registry);
            // Hosts are started with PR_SET_PDEATHSIG from this thread, so
            // they live exactly as long as this guardian, whichever window
            // asked for them.
            seeddesk_wait::spawn(
                thread::Builder::new().name("headless-guardian".to_owned()),
                move || serve_guardian_host_sessions(received, registry),
            )
            .expect("serve the headless guardian")
        };
        HostedChats {
            registry,
            guardian_epoch,
            sessions: Some(sessions),
            frontend_gone: Arc::new(seeddesk_wait::Flag::new().unwrap()),
            session_completed: None,
            service: Some(service),
            home,
            host_log,
            store,
            executables,
            merge_manager: None,
        }
    }
}

impl HeadlessMutator {
    pub(super) fn open_hosted_window(
        temporary: TempDir,
        repository: PathBuf,
        mut hosted: HostedChats,
    ) -> Self {
        let guardian = hosted.connect_window();
        let mut headless = Self::assemble_window(
            Some(temporary),
            repository,
            Some(Arc::clone(&guardian)),
            hosted.executables.clone(),
            hosted
                .merge_manager
                .as_ref()
                .map(super::merge_manager::HeadlessMergeManager::executable),
        );
        headless.serve_operations(guardian, hosted.store.clone());
        headless.hosted = Some(hosted);
        headless
    }

    /// Hands the window's host and guardian operations to the production
    /// workers that serve them in a session, against real hosts and the
    /// guardian behind `guardian`.
    pub(super) fn serve_operations(&mut self, guardian: Arc<GuardianHostClient>, store: ChatStore) {
        let host_requests = self.host_requests.take().expect("fresh host operations");
        super::spawn_frontend_host_operation_pump(
            self.mutator.chat_store.clone(),
            host_requests,
            self.host_results.clone(),
        )
        .expect("serve the window's host operations");
        let guardian_operations = self
            ._guardian_operations
            .take()
            .expect("fresh guardian operations");
        super::chat_catalog::spawn_frontend_guardian_operation_pump(
            guardian,
            store,
            guardian_operations.requests,
            guardian_operations.results,
        )
        .expect("serve the window's guardian operations");
    }

    /// Crash-replace this window without saving on exit, starting a new window under the same
    /// guardian, live hosts, repository, and stores to recover durable state.
    pub(crate) fn replace_hosted_window(mut self) -> Self {
        // Wait for the active chat's async draft checkpoint write to become durable before dropping
        // the window, since crash-dropping skips close-time flushes.
        if let Some(open) = self
            .mutator
            .active_chat
            .map(|index| self.mutator.chats[index].identity().to_owned())
        {
            self.run_until("the open chat to be checkpointed", |headless| {
                !headless.mutator.draft_checkpoint_pending
                    && headless.mutator.draft_checkpoint.active_chat.as_deref()
                        == Some(open.as_str())
            });
        }
        let mut hosted = self.hosted.take().expect("a hosted headless window");
        let temporary = self.temporary.take().expect("the window's repository");
        let repository = self.mutator.project_root.clone();
        drop(self);
        hosted.window_gone();
        Self::open_hosted_window(temporary, repository, hosted)
    }

    pub(crate) fn hosted(&self) -> &HostedChats {
        self.hosted.as_ref().expect("a hosted headless window")
    }

    /// Run one window turn: drain prior lane jobs/replies (`lanes.rs`) so disk changes hit watches
    /// before answers, and poll disk/draft/file/store/drop (plus workspace/manager if configured).
    /// Leaves `poll_chat_storage`, `poll_vm_screen`, `poll_video_thumbnails`, probe, and restart
    /// polls for the test to call.
    pub(crate) fn turn(&mut self) {
        self.answer_handed_over();
        self.event_loop
            .dispatch(Duration::from_millis(10), &mut self.mutator)
            .expect("dispatch the window's events");
        self.mutator.poll_filesystem();
        self.mutator.poll_review_pr();
        self.mutator.repeat_held_key();
        if self
            .mutator
            .readiness
            .waits_next
            .is_some_and(|deadline| seeddesk_core::clock::behaviour() >= deadline)
        {
            self.mutator.models_changed();
        }
        self.mutator.poll_frontend_host_operations();
        self.mutator.poll_shared_chats();
        self.mutator.reconcile_changed_chat_models();
        self.mutator.settle_attention();
        self.mutator.poll_pastes();
        self.mutator.advance_question_presentation();
        self.mutator.reconcile_question_panel();
        self.mutator.poll_file_drops();
        self.mutator.poll_frontend_drafts();
        // Poll session-level state: provider setup, sandboxed CLI usage (published by one elected
        // window for all), and restart notices/limited chats for whichever window returns first.
        self.mutator.poll_provider_setup();
        self.mutator.poll_usage();
        self.mutator.poll_restart_notices();
        self.mutator.poll_usage_limited_chats();
        // Only watch lifecycle, feed, and archive-reclaim snapshots when a real merge manager is
        // configured; otherwise tests inject manager updates directly.
        if self.mutator.merge_manager.executable.is_some() {
            self.mutator.reconcile_window_question();
            self.mutator.poll_workspaces_and_manager();
        }
        self.mutator.poll_changed_files_operations();
        if self
            .mutator
            .frames
            .should_draw(!self.mutator.first_configure)
        {
            self.mutator.refresh_hover_marks();
            self.mutator.draw().expect("draw the window");
        }
        let problems = self.desk.problems();
        assert!(
            problems.is_empty(),
            "the test desk could not account for what the window asked of it: {problems:#?}"
        );
    }

    fn failure_baseline(&self) -> BTreeMap<String, Option<(String, Instant)>> {
        self.mutator
            .chats
            .iter()
            .map(|entry| {
                (
                    entry.identity().to_owned(),
                    entry.shared.reported_failure.clone(),
                )
            })
            .collect()
    }

    fn assert_no_new_failure(
        &self,
        what: &str,
        baseline: &BTreeMap<String, Option<(String, Instant)>>,
    ) {
        for entry in &self.mutator.chats {
            if let Some(failure) = &entry.shared.reported_failure {
                assert!(
                    baseline.get(entry.identity()).and_then(Option::as_ref) == Some(failure),
                    "the hosted window cannot finish waiting for {what}: chat {} reported: {}\n{}what the hosts wrote:\n{}",
                    entry.identity(),
                    failure.0,
                    self.window_account(),
                    self.hosted
                        .as_ref()
                        .map(HostedChats::host_diagnostics)
                        .unwrap_or_default(),
                );
            }
        }
    }

    /// Run window turns under `HANG_GUARD` until `done` holds; keeps the session clock frozen so no
    /// product timer or watchdog fires (call `advance` first if waiting on a timer).
    pub(crate) fn run_until(&mut self, what: &str, done: impl FnMut(&mut Self) -> bool) {
        self.run_until_within(what, HANG_GUARD, done);
    }

    /// Wait for complete provider shutdown, including output-pipe cleanup.
    /// Cleanup retries are throttled on the session clock, so freezing that
    /// clock can strand a writer missed by the first process scan.
    pub(crate) fn run_until_shutdown(&mut self, what: &str, done: impl FnMut(&mut Self) -> bool) {
        self.run_until_time_passes(what, PROVIDER_FENCING_STEP, done);
    }

    pub(crate) fn convert_to_mixed(&mut self, index: usize) {
        self.mutator.convert_chat_to_mixed(index);
        self.await_mixed_conversion(index, "the chat to become a mixed chat");
    }

    /// Wait for mixed-chat conversion while advancing the session clock (`PROVIDER_FENCING_STEP`),
    /// because busy hosts hold conversion and window retries are clock-driven; aborts on refusal
    /// notice.
    pub(crate) fn await_mixed_conversion(&mut self, index: usize, what: &str) {
        self.run_until_time_passes(what, PROVIDER_FENCING_STEP, |window| {
            let entry = &window.mutator.chats[index];
            (entry.chat.agent.is_mixed() || window.mutator.notice.is_some())
                && !entry
                    .shared
                    .pending_host_operations
                    .contains_key(&crate::frontend::FrontendHostOperationKind::ToMixed)
        });
        assert_eq!(self.mutator.notice, None, "{what}");
        assert!(self.mutator.chats[index].chat.agent.is_mixed(), "{what}");
    }

    /// Observe the host after its answer was saved, including the post-turn
    /// file checks. Transcript and account observations arrive independently;
    /// an older idle account beside a new answer does not settle the turn.
    pub(crate) fn settle_answered_host(&mut self, identity: &str, step: Duration) {
        let index = self
            .mutator
            .chats
            .index_of(identity)
            .expect("the answered chat");
        self.run_until("the preceding host snapshot", |window| {
            !window.mutator.chats[index].shared.pending_host_snapshot
        });
        let shared = &mut self.mutator.chats[index].shared;
        reread_whole_host_account(shared);
        shared.probe_requested = true;
        self.mutator.probe_shared_chat_at(index);
        self.run_until_time_passes("the answered turn's host to settle", step, |window| {
            let entry = &window.mutator.chats[index];
            entry.shared.host_revision != 0
                && matches!(
                    &entry.shared.liveness,
                    SharedLiveness::Live {
                        status,
                        submission_fenced: false,
                        ..
                    } if status == "ready"
                )
                && !entry.agent_is_running()
        });
    }

    /// Run turns advancing the session clock by `step` per unsuccessful turn, for outcomes driven
    /// by product timers (guardian reaping, recovery retries) rather than host replies alone.
    pub(crate) fn run_until_time_passes(
        &mut self,
        what: &str,
        step: Duration,
        mut done: impl FnMut(&mut Self) -> bool,
    ) {
        let baseline = self.failure_baseline();
        let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
        loop {
            self.turn();
            if done(self) {
                return;
            }
            self.assert_no_new_failure(what, &baseline);
            self.advance(step);
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the hosted window hung waiting for {what} while time passed; the window stood at:\n{}\nits hosts said:\n{}\n{}",
                self.window_account(),
                self.hang_diagnostics(),
                seeddesk_core::clock::harness::watchdog_report()
            );
        }
    }

    /// Like `run_until`, with a tighter `nominal` budget (stretched by `test_budget`) for already
    /// in-flight actions (e.g. SIGKILL exit) so a missing outcome fails fast instead of waiting out
    /// `HANG_GUARD`.
    pub(crate) fn run_until_within(
        &mut self,
        what: &str,
        nominal: Duration,
        mut done: impl FnMut(&mut Self) -> bool,
    ) {
        let baseline = self.failure_baseline();
        let guard = crate::tests_prelude::test_deadline(nominal);
        loop {
            self.turn();
            if done(self) {
                return;
            }
            self.assert_no_new_failure(what, &baseline);
            if self.hosted.is_some() {
                if let Some((identity, remaining)) = self.stranded_submission_retry() {
                    panic!(
                        "the hosted window cannot finish waiting for {what} while time stands still: chat {identity} has a pending submission retry scheduled in {remaining:?} on an unfenced live host (use await_submission instead of run_until)\n{}its hosts said:\n{}\n{}",
                        self.window_account(),
                        self.hang_diagnostics(),
                        seeddesk_core::clock::harness::watchdog_report()
                    );
                }
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the hosted window hung waiting for {what}; the window stood at:\n{}\nits hosts said:\n{}\n{}",
                self.window_account(),
                self.hang_diagnostics(),
                seeddesk_core::clock::harness::watchdog_report()
            );
        }
    }

    /// Detect an unsent durable submission on a live, unfenced host blocked only by a retry
    /// deadline ahead of the frozen session clock, which would otherwise hang `run_until`.
    pub(crate) fn stranded_submission_retry(&self) -> Option<(String, Duration)> {
        let now = seeddesk_core::clock::behaviour();
        for entry in &self.mutator.chats {
            let shared = &entry.shared;
            if shared.pending_submission.is_none()
                || shared.pending_submission_in_flight
                || shared.stop_after_start
                || shared
                    .pending_host_operations
                    .contains_key(&crate::frontend::FrontendHostOperationKind::Stop)
            {
                continue;
            }
            if !matches!(
                shared.liveness,
                SharedLiveness::Live {
                    submission_fenced: false,
                    ..
                }
            ) {
                continue;
            }
            if let Some(next) = shared.pending_submission_retry.next_attempt {
                if next > now {
                    return Some((entry.identity().to_owned(), next.duration_since(now)));
                }
            }
        }
        None
    }

    /// Wait for a fresh host snapshot before advancing to an observed submission retry deadline
    /// (since busy replies gate on both); drives settings restarts while keeping clock frozen
    /// during post-turn workspace work.
    pub(crate) fn await_submission(
        &mut self,
        identity: &str,
        what: &str,
        mut done: impl FnMut(&mut Self) -> bool,
    ) {
        let mut original = None;
        self.run_until_answered(identity, what, |headless| {
            if done(headless) {
                return true;
            }
            let shared = &headless
                .mutator
                .chats
                .iter()
                .find(|chat| chat.identity() == identity)
                .expect("the original chat remains open")
                .shared;
            if let Some(pending) = &shared.pending_submission {
                assert_eq!(
                    &*original.get_or_insert_with(|| pending.clone()),
                    pending,
                    "waiting must retain the original submission"
                );
                if !shared.pending_submission_in_flight
                    && matches!(
                        shared.liveness,
                        SharedLiveness::Live {
                            submission_fenced: false,
                            ..
                        }
                    )
                {
                    if let Some(next) = shared.pending_submission_retry.next_attempt {
                        let now = seeddesk_core::clock::behaviour();
                        if next > now {
                            headless.advance(next.duration_since(now));
                        }
                    }
                }
            }
            false
        });
    }

    /// Wait for `identity` to answer, aborting on a 2nd provider failure without intervening speech
    /// (subsequent replacements wait on the frozen clock and would hang `HANG_GUARD`, e.g. repeated
    /// sandbox setup death).
    /// Advances clock by `PROVIDER_FENCING_STEP` only while a settings restart is pending.
    pub(crate) fn run_until_answered(
        &mut self,
        identity: &str,
        what: &str,
        mut done: impl FnMut(&mut Self) -> bool,
    ) {
        let recorded = |headless: &Self| {
            crate::open_chat_log(&headless.mutator.chat_store.log_path(identity))
                .ok()
                .flatten()
                .map(|log| log.messages)
                .unwrap_or_default()
        };
        let before = recorded(self).len();
        self.run_until(what, |headless| {
            if done(headless) {
                return true;
            }
            let messages = recorded(headless);
            let failures = messages
                .get(before..)
                .unwrap_or_default()
                .iter()
                .rev()
                .take_while(|message| message.speaker != crate::Speaker::Agent)
                .filter(|message| {
                    message.speaker == crate::Speaker::System && message.text.starts_with("Error: ")
                })
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>();
            assert!(
                failures.len() < 2,
                "the hosted window cannot finish waiting for {what}: chat {identity}'s provider failed again after its replacement, and no replacement comes while time stands still: {failures:?}; the window stood at:\n{}\nits hosts said:\n{}\n{}",
                headless.window_account(),
                headless.hang_diagnostics(),
                seeddesk_core::clock::harness::watchdog_report()
            );
            if headless.mutator.chats.iter().any(|entry| {
                entry.identity() == identity && entry.chat.subagent_limit_pending
            }) {
                headless.advance(PROVIDER_FENCING_STEP);
            }
            false
        });
    }

    pub(crate) fn hang_diagnostics(&self) -> String {
        let manager = self
            .mutator
            .merge_manager_model
            .snapshot
            .as_deref()
            .map(|snapshot| {
                serde_json::json!({
                    "phase": snapshot.phase,
                    "integration": snapshot.integration,
                    "proposals": snapshot.proposals.iter().take(8).collect::<Vec<_>>(),
                    "newest_event_id": snapshot.newest_event_id,
                })
            });
        let manager = serde_json::to_string(&manager).expect("the owned manager snapshot is JSON");
        let manager = &manager[..manager.floor_char_boundary(8192.min(manager.len()))];
        let worktrees: Vec<PathBuf> = self
            .mutator
            .chats
            .iter()
            .map(|entry| entry.shared.worktree.clone())
            .collect();
        let hosts = self
            .hosted
            .as_ref()
            .map(|hosted| hosted.hang_diagnostics(&worktrees))
            .unwrap_or_default();
        format!("the owned merge-manager observation (up to eight proposals, 8 KiB):\n{manager}\n{hosts}")
    }

    fn window_account(&self) -> String {
        let mutator = &self.mutator;
        let mut account = format!(
            "notice={:?} vm_decision={} question_panels={:?}\n",
            mutator.notice,
            !mutator.vm_control_decisions.is_empty(),
            mutator
                .question_panels
                .iter()
                .map(super::super::questions::QuestionPanel::account)
                .collect::<Vec<_>>(),
        );
        account.push_str(&format!(
            "drafts: checkpoint_pending={} ownership_ready={} next_retry={:?} now={:?}\n",
            mutator.draft_checkpoint_pending,
            mutator.draft_ownership_ready,
            mutator.next_draft_retry,
            seeddesk_core::clock::behaviour(),
        ));
        let manager = &mutator.merge_manager_model;
        account.push_str(&format!(
            "archive cleanup: manager_online={} snapshot={} watermark={:?} last_event={:?} stale={} authority={} hold={:?} pending={:?} retry={:?} remaining={:?} failures={:?}\n",
            manager.online,
            manager.snapshot.is_some(),
            manager.snapshot_event_watermark,
            manager.last_event_id,
            manager.snapshot_is_stale(),
            manager.workspace_cleanup_snapshot().is_some(),
            mutator.workspace_cleanup_snapshot_hold,
            mutator.pending_workspace_cleanups,
            mutator.readiness.cleanup_retry,
            mutator.readiness.cleanup_remaining,
            mutator.workspace_cleanup_failures,
        ));
        for entry in &mutator.chats {
            let shared = &entry.shared;
            let unanswered = shared
                .pending_host_operations
                .iter()
                .map(|(kind, pending)| {
                    format!(
                        "{kind:?}(in_flight={}, delivered={})",
                        pending.in_flight, pending.delivery_may_have_happened
                    )
                })
                .collect::<Vec<_>>();
            let tail = entry
                .chat
                .messages
                .iter()
                .rev()
                .take(3)
                .map(|message| format!("{:?}: {}", message.speaker, message.text))
                .collect::<Vec<_>>();
            // Dump the durable log tail record-by-record, since most waits read it and the window's
            // view is built from it.
            let recorded = fs::read_to_string(mutator.chat_store.log_path(entry.identity()))
                .map(|log| {
                    let mut records = log
                        .lines()
                        .rev()
                        .filter(|line| !line.trim().is_empty())
                        .take(8)
                        .map(|line| {
                            serde_json::from_str::<serde_json::Value>(line).map_or_else(
                                |_| "unreadable".to_owned(),
                                |record| {
                                    let text = record["text"].as_str().unwrap_or_default();
                                    format!(
                                        "{}{}{}",
                                        record["kind"].as_str().unwrap_or("?"),
                                        if text.is_empty() { "" } else { ": " },
                                        text.chars().take(60).collect::<String>()
                                    )
                                },
                            )
                        })
                        .collect::<Vec<_>>();
                    records.reverse();
                    records
                })
                .unwrap_or_default();
            account.push_str(&format!(
                "chat {} host={:?} running={} snapshot_pending={} unanswered={unanswered:?} vm={:?} questions={:?} last={tail:?} recorded={recorded:?}\n",
                entry.identity(),
                shared.host.as_ref().map(|host| host.host_pid),
                entry.agent_is_running(),
                shared.pending_host_snapshot,
                shared.vm.as_ref().map(|vm| &vm.phase),
                shared
                    .questions
                    .iter()
                    .map(|card| &card.state)
                    .collect::<Vec<_>>(),
            ));
            account.push_str(&format!(
                "  archive: archived={} unstored={} deleting={} workspace_present={} settled_cleanup={}\n",
                entry.chat.archived,
                entry.chat.archive_unstored,
                entry.chat.deleting,
                shared.workspace_present,
                shared.settled_workspace_cleanup.is_some(),
            ));
            account.push_str(&format!(
                "  submission: liveness={:?} restart_pending={} pending={:?} in_flight={} retry={:?} checkpoint_matches={}\n",
                shared.liveness,
                entry.chat.subagent_limit_pending,
                shared.pending_submission,
                shared.pending_submission_in_flight,
                shared.pending_submission_retry,
                mutator.draft_checkpoint.chats.get(entry.identity())
                    .and_then(|draft| draft.pending_submit.as_ref())
                    == shared.pending_submission.as_ref(),
            ));
            let hold = mutator.question_plan.holds.get(entry.identity());
            account.push_str(&format!(
                "  merge: ordinary={:?} shift={:?} ready={} dirty={} parked={} head={} workspace={:?} detail={:?} wait={:?}\n",
                shared.candidate_action, shared.unreviewed_candidate_action,
                shared.build_ready, shared.workspace_dirty, shared.provider_parked,
                shared.workspace_head_oid, shared.workspace_status,
                shared.blocked_try_reason, shared.landing_wait,
            ));
            account.push_str(&format!(
                "  routing: routes_questions={:?} received={:?} offered_notices={:?} updates={:?} cards={:?}\n",
                shared.routes_questions.as_ref().map(|(_, routes)| *routes),
                shared.received_parent_messages,
                hold.map(|hold| {
                    hold.person_notices
                        .iter()
                        .map(|notice| notice.key.as_str())
                        .collect::<Vec<_>>()
                }),
                hold.map(|hold| &hold.updates),
                shared
                    .questions
                    .iter()
                    .map(|card| {
                        (
                            card.key.as_str(),
                            &card.state,
                            card.routing.holder.as_deref(),
                            &card.routing.person_notice_chats,
                        )
                    })
                    .collect::<Vec<_>>(),
            ));
        }
        account
    }
}

/// The executable the guardian starts for a host: this test binary's
/// [`chat_host_role`], with the provider double's environment and the broker
/// stand-in beside it as its controller.
pub(super) fn write_host_launcher(launcher: &Path, home: &Path, log: &Path, clock: &Path) {
    let test_binary = std::env::current_exe().expect("the test executable");
    let controller = launcher.with_file_name(BROKER_STAND_IN);
    write_broker_stand_in(&controller);
    let script = format!(
        "#!/bin/sh\n\
         export HOME={home}\n\
         export {HOSTED_CHAT_HOST}=1\n\
         export {HOSTED_CONTROLLER}={controller}\n\
         export {clock_variable}={clock}\n\
         export SEEDDESK_FAKE_INPUT_LOG={inputs}\n\
         export SEEDDESK_FAKE_PROVIDER_TIMING=unit-immediate-v1\n\
         export SEEDDESK_FAKE_ACTIVITY_MARKER={marker}\n\
         {session}\
         {restart_build}\
         exec {binary} --exact {HOST_ROLE_TEST} --nocapture --test-threads=1 >>{log} 2>&1 # atomic-write: exempt a live log of the host's captured output\n",
        home = shell_quote(home),
        controller = shell_quote(&controller),
        clock_variable = seeddesk_core::clock::HARNESS_CLOCK_VARIABLE,
        clock = shell_quote(clock),
        inputs = shell_quote(&ProviderDoubles::input_log(home, Backend::Codex)),
        marker = shell_quote(&ProviderDoubles::observations(home, Backend::Codex).join("provider-activity")),
        // The session a host belongs to is the one its guardian was started
        // in, which is the test's at the moment the guardian starts.
        session = crate::store::test_session().map_or_else(String::new, |run_id| format!(
            "export {RUN_ID_VARIABLE}={}\n",
            shell_quote(Path::new(&run_id))
        )),
        // Hosted restart tests supply the same executable build identity and
        // performance record a real session carries, in this fixture alone.
        restart_build = fs::read_to_string(launcher.with_file_name("host-build-id")).ok()
            .map(|build| format!("export SEEDDESK_BUILD_ID={}\nexport SEEDDESK_PERFORMANCE={}\n",
                shell_quote(Path::new(build.trim())),
                shell_quote(&launcher.with_file_name("performance"))))
            .unwrap_or_default(),
        binary = shell_quote(&test_binary),
        log = shell_quote(log),
    );
    // Replaced by a rename: a restart writes the launcher again, and a shell
    // still reading the old one must keep the file it opened.
    let staged = launcher.with_extension("staged");
    seeddesk_atomic_file::write(&staged, script).expect("write the chat-host launcher");
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
        .expect("make the chat-host launcher executable");
    fs::rename(&staged, launcher).expect("install the chat-host launcher");
}

pub(super) fn export_in_host_launcher(launcher: &Path, variable: &str, value: &Path) {
    let script = fs::read_to_string(launcher).unwrap();
    let script = script.replacen(
        "#!/bin/sh\n",
        &format!("#!/bin/sh\nexport {variable}={}\n", shell_quote(value)),
        1,
    );
    let staged = launcher.with_extension("environment");
    seeddesk_atomic_file::write(&staged, script).unwrap();
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(staged, launcher).unwrap();
}

/// Write the `seeddeskctl` stand-in (used because sealed tests lack the installed controller,
/// matching `merge_manager.rs`).
/// Implements `activate-apps`, `activate-app-builds`, `activate-scoped-apps` (`--help`) with
/// monotonic counter tokens and `confirm-active`, refusing everything else.
pub(crate) fn write_broker_stand_in(path: &Path) {
    let state = path.with_extension("state");
    fs::create_dir_all(&state).expect("create the broker stand-in's state");
    let script = format!(
        r#"#!/bin/sh
set -eu
state={state}
command=${{1:-}}
[ $# -gt 0 ] && shift
if [ "$command" = activate-app-builds ] && [ "${{1:-}}" = --help ]; then
    echo 'Activate an app preview of several builds'
    exit 0
fi
if [ "$command" = activate-scoped-apps ] && [ "${{1:-}}" = --help ]; then
    echo '--expected-user-app --expected-active-candidate --expected-active-build --expected-active-token'
    exit 0
fi
candidate=
build=
token=
while [ $# -gt 0 ]; do
    case "$1" in
    --preview-id|--candidate-id) candidate=$2; shift ;;
    --expected-build-id) build=$2; shift ;;
    --activation-token) token=$2; shift ;;
    esac
    shift
done
case "$command" in
activate-apps|activate-app-builds|activate-scoped-apps)
    count=$(/bin/cat "$state/activations" 2>/dev/null || echo 0)
    count=$((count + 1))
    printf '%s
' "$count" > "$state/activations.new" && mv -- "$state/activations.new" "$state/activations"
    token=$(printf '00000000-0000-4000-8000-%012d' "$count")
    printf '%s %s %s
' "$candidate" "$build" "$token" > "$state/active.new" && mv -- "$state/active.new" "$state/active"
    printf '{{"status":"activated","version":{version},"candidate_id":"%s","build_id":"%s","activation_token":"%s"}}
' "$candidate" "$build" "$token"
    ;;
confirm-active)
    if read -r active_candidate active_build active_token < "$state/active"         && [ "$active_candidate" = "$candidate" ] && [ "$active_token" = "$token" ]; then
        printf '{{"status":"confirmed","version":{version},"candidate_id":"%s","build_id":"%s","activation_token":"%s"}}
' "$candidate" "$active_build" "$token"
    else
        printf '{{"status":"rejected","version":{version},"reason":"another preview or reload replaced this one"}}
'
    fi
    ;;
*)
    echo "the broker stand-in does not do $command" >&2
    exit 2
    ;;
esac
"#,
        state = shell_quote(&state),
        version = crate::GENERATION_CONTROL_VERSION,
    );
    let staged = path.with_extension("staged");
    seeddesk_atomic_file::write(&staged, script).expect("write the broker stand-in");
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
        .expect("make the broker stand-in executable");
    fs::rename(&staged, path).expect("install the broker stand-in");
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// The SeedDesk tool bridge of a hosted chat's provider. An ordinary test
/// run finds nothing to do here.
#[test]
fn vm_bridge_role() {
    if std::env::var_os(HOSTED_VM_BRIDGE).is_none() {
        return;
    }
    // SAFETY: descriptor 3 is the protocol stream `bridge_through_test_role`
    // kept aside; making it standard output before anything of the bridge's
    // is written leaves every descriptor owned exactly once.
    unsafe {
        assert!(libc::dup2(3, 1) == 1, "take the bridge's stream back");
        libc::close(3);
    }
    let code = match crate::vm_bridge::run_vm_bridge_from_env() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("SeedDesk Mutator VM bridge failed: {error:#}");
            1
        }
    };
    let _ = io::Write::flush(&mut io::stdout());
    // The harness's closing report must not reach the provider's stream.
    std::process::exit(code);
}

/// A hosted provider's portal/build client: the product's own client, on the arguments
/// the provider gave after `--`. An ordinary test run finds nothing to do here.
#[test]
fn portal_client_role() {
    if std::env::var_os(HOSTED_PORTAL_CLIENT).is_none() {
        return;
    }
    // SAFETY: descriptor 3 is the provider's standard output, which the
    // script kept aside; making it standard output before anything of the
    // client's is written leaves every descriptor owned exactly once.
    unsafe {
        assert!(libc::dup2(3, 1) == 1, "take the client's output back");
        libc::close(3);
    }
    let arguments = std::env::args()
        .skip_while(|argument| argument != "--")
        .skip(1)
        .collect::<Vec<_>>();
    let code = match arguments.split_first() {
        Some((mode, [line])) if mode == crate::FOCUSED_COMMAND_BROKER_CLIENT_ARGUMENT => {
            match crate::FocusedCommand::parse(line)
                .ok_or_else(|| anyhow::anyhow!("invalid hosted focused command"))
                .and_then(crate::run_focused_command_broker_client_from_env)
            {
                Ok(status) => crate::exit_with_raw_status(status),
                Err(error) => {
                    eprintln!("SeedDesk Mutator focused command client failed: {error:#}");
                    1
                }
            }
        }
        Some((mode, arguments)) if mode == crate::PREPARE_CHAT_CLIENT_ARGUMENT => {
            match crate::run_prepare_chat_client(arguments) {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("SeedDesk Mutator prepare-chat client failed: {error:#}");
                    1
                }
            }
        }
        Some((mode, arguments)) if mode == crate::DIAGNOSTIC_PORTAL_CLIENT_ARGUMENT => {
            match crate::run_diagnostic_portal_client_from_env(arguments) {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("SeedDesk Mutator diagnostic client failed: {error:#}");
                    1
                }
            }
        }
        _ => {
            eprintln!("the hosted portal client was started without its mode: {arguments:?}");
            2
        }
    };
    let _ = io::Write::flush(&mut io::stdout());
    // The harness's closing report must not reach the provider.
    std::process::exit(code);
}

/// The chat-host role of a hosted headless window. Run by the guardian's
/// launcher; an ordinary test run finds nothing to do here.
#[test]
fn chat_host_role() {
    if std::env::var_os(HOSTED_CHAT_HOST).is_none() {
        return;
    }
    let _flush_on_exit = crate::DiagnosticExitFlush::new();
    crate::host::runtime::run_mutator_chat_host().expect("run the chat host");
}
