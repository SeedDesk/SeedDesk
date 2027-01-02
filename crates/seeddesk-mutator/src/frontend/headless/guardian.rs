//! Out-of-process Mutator guardian harness: re-execs the test binary as `guardian_role`
//! (`supervise_frontends`) and `window_role` (inheriting the host capability fd) driven via
//! `RemoteWindow` so tests can SIGKILL guardians/windows and inspect process forests.
//! All processes share `SEEDDESK_HARNESS_CLOCK` (windows never advance it); restart backoff
//! (`wait_out_restart_delay`) and the 30s fast-crash doubling rule depend on test clock advances,
//! and dropping `GuardianProcess` kills the entire forest.

use super::hosted::{
    export_in_host_launcher, write_host_launcher, HANG_GUARD, HOSTED_BROKER_CONTROL_SOCKET,
};
use super::*;
use crate::guardian::{
    supervise_frontends, GuardianHostClient, GuardianHostRegistry, MUTATOR_GUARDIAN_EPOCH_ENV,
    MUTATOR_GUARDIAN_HOST_FD_ENV,
};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

const GUARDIAN_ROLE_TEST: &str = "frontend::headless::guardian::guardian_role";
const WINDOW_ROLE_TEST: &str = "frontend::headless::guardian::window_role";
const GUARDIAN_SPEC: &str = "SEEDDESK_HEADLESS_GUARDIAN";
const WINDOW_SPEC: &str = "SEEDDESK_HEADLESS_WINDOW";

#[derive(Serialize, Deserialize)]
struct GuardianSpec {
    repository: PathBuf,
    providers: [PathBuf; 4],
    host_launcher: PathBuf,
    window_spec: PathBuf,
}

#[derive(Clone, Serialize, Deserialize)]
struct WindowSpec {
    repository: PathBuf,
    providers: [PathBuf; 4],
    control: PathBuf,
}

fn providers(executables: &AgentExecutables) -> [PathBuf; 4] {
    [
        executables.codex.clone(),
        executables.claude.clone(),
        executables.gemini.clone(),
        executables.pi.clone(),
    ]
}

fn executables(providers: &[PathBuf; 4]) -> AgentExecutables {
    AgentExecutables {
        codex: providers[0].clone(),
        claude: providers[1].clone(),
        gemini: providers[2].clone(),
        pi: providers[3].clone(),
        rediscover: false,
    }
}

pub(crate) struct GuardedRepository {
    pub(crate) repository: PathBuf,
    pub(crate) home: PathBuf,
    executables: AgentExecutables,
    clock: &'static seeddesk_core::clock::harness::HarnessClock,
    guardians: usize,
    /// Where every chat host asks for windows, once the test stands a broker
    /// there.
    windows: Option<PathBuf>,
    temporary: TempDir,
}

impl GuardedRepository {
    /// A repository the test prepared, with the provider doubles of
    /// `installed` where SeedDesk looks for each provider's CLI.
    pub(crate) fn new(temporary: TempDir, repository: PathBuf, installed: &[Backend]) -> Self {
        seeddesk_test_seal::assert_sealed("a guardian in a process of its own");
        let clock = harness_clock(temporary.path());
        let home = temporary.path().join("home");
        let executables = ProviderDoubles::prepare(&home, installed);
        Self {
            repository,
            home,
            executables,
            clock,
            guardians: 0,
            windows: None,
            temporary,
        }
    }

    /// Stands a desktop's window control where every chat host started from
    /// now on asks for it.
    pub(crate) fn share_windows(&mut self) -> WindowBroker {
        let path = self.temporary.path().join("window-control.sock");
        let broker = WindowBroker::start(&path);
        self.windows = Some(path);
        broker
    }

    /// Starts a guardian over the repository, as opening the Mutator does:
    /// it starts its first window at once. [`GuardianProcess::window`] waits
    /// for that window to say it is up.
    pub(crate) fn start_guardian(&mut self) -> GuardianProcess {
        let log = self
            .temporary
            .path()
            .join(format!("guardian-{}", self.guardians + 1))
            .join("guardian.log");
        fs::create_dir_all(log.parent().expect("the log has a directory"))
            .expect("a directory for the guardian");
        let output = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .expect("open the guardian's log");
        let stdout = Stdio::from(output.try_clone().expect("the guardian's output"));
        let stderr = Stdio::from(output);
        self.start_guardian_with_output(stdout, stderr)
    }

    fn start_guardian_with_output(&mut self, stdout: Stdio, stderr: Stdio) -> GuardianProcess {
        self.guardians += 1;
        let directory = self
            .temporary
            .path()
            .join(format!("guardian-{}", self.guardians));
        fs::create_dir_all(&directory).expect("a directory for the guardian");
        let log = directory.join("guardian.log");
        let host_log = directory.join("chat-hosts.log");
        let host_launcher = directory.join("chat-host");
        write_host_launcher(&host_launcher, &self.home, &host_log, self.clock.path());
        if let Some(windows) = &self.windows {
            export_in_host_launcher(&host_launcher, HOSTED_BROKER_CONTROL_SOCKET, windows);
        }
        let control_path = directory.join("windows.sock");
        let control = UnixListener::bind(&control_path).expect("a control socket for its windows");
        control
            .set_nonblocking(true)
            .expect("accept windows without blocking");
        let window = WindowSpec {
            repository: self.repository.clone(),
            providers: providers(&self.executables),
            control: control_path,
        };
        let window_spec = directory.join("window.json");
        seeddesk_atomic_file::write(
            &window_spec,
            serde_json::to_vec(&window).expect("encode the window's spec"),
        )
        .expect("write the window's spec");
        let spec = GuardianSpec {
            repository: self.repository.clone(),
            providers: providers(&self.executables),
            host_launcher,
            window_spec,
        };
        let spec_path = directory.join("guardian.json");
        seeddesk_atomic_file::write(
            &spec_path,
            serde_json::to_vec(&spec).expect("encode the guardian's spec"),
        )
        .expect("write the guardian's spec");
        let mut command = Command::new(std::env::current_exe().expect("the test executable"));
        command
            .args([
                "--exact",
                GUARDIAN_ROLE_TEST,
                "--nocapture",
                "--test-threads=1",
            ])
            .env(GUARDIAN_SPEC, &spec_path)
            .env("HOME", &self.home)
            .env(
                seeddesk_core::clock::HARNESS_CLOCK_VARIABLE,
                self.clock.path(),
            )
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            // Its own group, so nothing aimed at the test's group reaches it.
            .process_group(0);
        if let Some(run_id) = crate::store::test_session() {
            command.env(seeddesk_core::diagnostics::RUN_ID_ENV, run_id);
        }
        let child = command.spawn().expect("start the guardian");
        GuardianProcess {
            pid: child.id(),
            child: Some(child),
            log,
            host_log,
            control,
        }
    }

    pub(crate) fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    pub(crate) fn clock(&self) -> &'static seeddesk_core::clock::harness::HarnessClock {
        self.clock
    }

    pub(crate) fn store(&self) -> ChatStore {
        ChatStore::open(&self.repository).expect("open the chat store")
    }

    pub(crate) fn provider_input_log_of(&self, backend: Backend) -> String {
        read_if_present(&ProviderDoubles::input_log(&self.home, backend))
    }

    pub(crate) fn provider_send_times_of(&self, backend: Backend) -> Vec<String> {
        let log = ProviderDoubles::input_log(&self.home, backend);
        read_if_present(&log.with_file_name("inputs-send-times"))
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn read_if_present(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => panic!("read {}: {error}", path.display()),
    }
}

/// Deduplicates `log` lines in first-seen order with a repetition count at the end.
/// Advancing the mocked clock causes usage polling to emit thousands of identical lines that would
/// otherwise push hang details out of bounded job logs.
fn condensed(log: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut repeated = 0_usize;
    let mut kept = String::new();
    for line in log.lines() {
        if seen.insert(line) {
            kept.push_str(line);
            kept.push('\n');
        } else {
            repeated += 1;
        }
    }
    if repeated > 0 {
        kept.push_str(&format!("({repeated} repeated lines left out)\n"));
    }
    kept
}

/// Collects and condenses logs from every guardian and chat host under `guardian_log`'s grandparent
/// (`guardian-<n>`).
/// Needed for hang reports because a step in a later window can hang on a host kept alive by an
/// earlier guardian.
fn session_logs(guardian_log: &Path) -> String {
    let Some(root) = guardian_log.parent().and_then(Path::parent) else {
        return condensed(&read_if_present(guardian_log));
    };
    session_logs_in(root)
}

fn session_logs_in(root: &Path) -> String {
    let mut guardians = fs::read_dir(root)
        .map(|entries| {
            entries
                .filter_map(|entry| {
                    let name = entry.ok()?.file_name();
                    let number = name
                        .to_str()?
                        .strip_prefix("guardian-")?
                        .parse::<u32>()
                        .ok()?;
                    Some((number, root.join(name)))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    guardians.sort();
    let mut report = String::new();
    for (_, directory) in guardians {
        for name in ["guardian.log", "chat-hosts.log"] {
            let path = directory.join(name);
            if path.exists() {
                report.push_str(&format!(
                    "{}:\n{}",
                    path.display(),
                    condensed(&read_if_present(&path))
                ));
            }
        }
    }
    report
}

pub(crate) struct GuardianProcess {
    pub(crate) pid: u32,
    child: Option<Child>,
    log: PathBuf,
    host_log: PathBuf,
    control: UnixListener,
}

impl GuardianProcess {
    /// Waits for the next window this guardian starts — its first, or the
    /// one that replaces a window that died — and takes hold of it.
    pub(crate) fn window(&mut self) -> RemoteWindow {
        let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
        // A window connecting, or the guardian ending: whichever comes first.
        let exit = self
            .child
            .as_ref()
            .and_then(|child| seeddesk_wait::Process::of_child(child).ok());
        loop {
            match self.control.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_nonblocking(false)
                        .expect("drive the window blocking");
                    return RemoteWindow::connect(stream, self.log.clone());
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("accept the guardian's window: {error}"),
            }
            assert!(
                self.runs(),
                "the guardian exited while the test waited for its window:\n{}",
                self.log()
            );
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the guardian started no window:\n{}\n{}the guardian started no window",
                session_logs(&self.log),
                seeddesk_core::clock::harness::watchdog_report()
            );
            let mut events = vec![(
                std::os::fd::AsFd::as_fd(&self.control),
                seeddesk_wait::Interest::Readable,
            )];
            if let Some(exit) = &exit {
                events.push((
                    std::os::fd::AsFd::as_fd(exit),
                    seeddesk_wait::Interest::Readable,
                ));
            }
            seeddesk_wait::first_ready(&events, &|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            })
            .expect("wait for the guardian's window");
        }
    }

    /// Whether a window has connected that the test has not taken yet.
    pub(crate) fn window_waiting(&self) -> bool {
        // Peeking would take the connection; a second listener cannot see
        // the backlog. What a window does before it connects is to exist as
        // the guardian's child, which is what this reads.
        children_of(self.pid).into_iter().any(|child| {
            fs::read(format!("/proc/{child}/environ"))
                .is_ok_and(|environ| String::from_utf8_lossy(&environ).contains(WINDOW_SPEC))
        })
    }

    /// Whether the guardian process is still running (a zombie is not).
    pub(crate) fn runs(&self) -> bool {
        process_runs(self.pid)
    }

    /// What the guardian and its windows have written, oldest first.
    pub(crate) fn log(&self) -> String {
        read_if_present(&self.log)
    }

    pub(crate) fn host_log(&self) -> String {
        read_if_present(&self.host_log)
    }

    pub(crate) fn log_lines(&self, fragment: &str) -> Vec<String> {
        self.log()
            .lines()
            .filter(|line| line.contains(fragment))
            .map(str::to_owned)
            .collect()
    }

    pub(crate) fn await_log(&self, what: &str, done: impl FnMut(&str) -> bool) -> String {
        self.await_file(&self.log, what, done)
    }

    pub(crate) fn await_host_log(&self, what: &str, done: impl FnMut(&str) -> bool) -> String {
        self.await_file(&self.host_log, what, done)
    }

    fn await_file(&self, file: &Path, what: &str, mut done: impl FnMut(&str) -> bool) -> String {
        let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
        // The log is appended to, which its directory announces.
        let written = seeddesk_wait::Changes::of(file.parent().expect("the log has a directory"))
            .expect("watch the log");
        let mut log = read_if_present(file);
        if written
            .wait_until(&|| seeddesk_test_seal::hang_guard::remaining(guard), || {
                log = read_if_present(file);
                done(&log)
            })
            .expect("watch the log")
        {
            return log;
        }
        // The step is named again last: the logs above it can be long.
        panic!(
            "{} never said {what}:\n{}\n{}{} never said {what}",
            file.display(),
            session_logs(&self.log),
            seeddesk_core::clock::harness::watchdog_report(),
            file.display(),
        );
    }

    pub(crate) fn forest(&self) -> Vec<u32> {
        descendants_of(self.pid)
    }

    /// SIGKILLs the guardian alone, as `kill -9` does, and reaps it. Nothing
    /// is said to anything below it: what the kernel does for the process
    /// forest is what the product arranged.
    pub(crate) fn kill(&mut self) {
        // SAFETY: a signal to this test's own child, which it has not reaped.
        assert_eq!(unsafe { libc::kill(self.pid as i32, libc::SIGKILL) }, 0);
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
    }
}

impl Drop for GuardianProcess {
    fn drop(&mut self) {
        let forest = self.forest();
        if let Some(mut child) = self.child.take() {
            // SAFETY: a signal to this test's own unreaped child.
            unsafe { libc::kill(self.pid as i32, libc::SIGKILL) };
            let _ = child.wait();
        }
        // The product takes the forest down with its guardian; a test that
        // failed may have left it standing, and nothing it started may
        // outlive the test.
        for pid in forest {
            // SAFETY: a signal to a process of this test's own PID namespace
            // that the guardian above started.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
    }
}

#[derive(Default)]
struct BrokerState {
    status: seeddesk_core::window_access::WindowSessionStatus,
}

/// Mock desktop window-control broker speaking the broker wire protocol for `GuardedRepository`
/// chat hosts (one pickable window, one session, badge presses).
/// Intentionally omits real window content/capture, which is covered by headless session tests.
pub(crate) struct WindowBroker {
    path: PathBuf,
    state: Arc<Mutex<BrokerState>>,
    requests: crate::events::mpsc::Receiver<(
        seeddesk_core::window_access::WindowSessionCommand,
        seeddesk_core::window_access::WindowSessionStatus,
    )>,
    worker: Option<seeddesk_wait::Thread<()>>,
}

impl WindowBroker {
    fn start(path: &Path) -> Self {
        use std::io::Read;
        let listener = UnixListener::bind(path).expect("bind the window control");
        let state = Arc::new(Mutex::new(BrokerState::default()));
        let shared = Arc::clone(&state);
        let (asked, requests) = crate::events::mpsc::channel();
        let worker = seeddesk_wait::spawn(
            thread::Builder::new().name("window-control-fixture".to_owned()),
            move || {
                for connection in listener.incoming() {
                    let mut stream = connection.expect("a window-control connection");
                    let mut bytes = Vec::new();
                    stream
                        .read_to_end(&mut bytes)
                        .expect("read the window-control request");
                    let request: serde_json::Value =
                        serde_json::from_slice(&bytes).expect("decode the request");
                    match request["command"].as_str() {
                        Some("fixture_stop") => break,
                        Some("window_session") => {}
                        // The hosts' other questions find no such broker.
                        _ => continue,
                    }
                    let command: seeddesk_core::window_access::WindowSessionCommand =
                        serde_json::from_value(request["request"].clone())
                            .expect("decode the window command");
                    let status = {
                        let mut state = shared.lock().unwrap();
                        state.status.session =
                            request["session"].as_str().expect("a session").to_owned();
                        state.apply(&command);
                        state.status.clone()
                    };
                    let reply = serde_json::json!({
                        "version": crate::GENERATION_CONTROL_VERSION,
                        "status": "window_session",
                        "reply": {"state": status, "image_png_base64": null, "captured": null},
                    });
                    // A host that ended meanwhile reads no answer.
                    let _ = stream.write_all(&serde_json::to_vec(&reply).unwrap());
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                    let _ = asked.send((command, status));
                }
            },
        )
        .expect("serve the window control");
        Self {
            path: path.to_owned(),
            state,
            requests,
            worker: Some(worker),
        }
    }

    pub(crate) fn press_badge(&self) {
        self.state.lock().unwrap().status.badge_presses += 1;
    }

    pub(crate) fn close_shared_window(&self) {
        self.state.lock().unwrap().end();
    }

    /// Advances session time until a polling host observes and stores the current state: waits for
    /// two matching status requests because the second starts only after the first is saved.
    /// Applies while no window stays open, as a poll yields to a window's own requests.
    pub(crate) fn await_polled(&self, repository: &GuardedRepository) {
        while self.requests.try_recv().is_ok() {}
        let expected = {
            let status = &self.state.lock().unwrap().status;
            (status.phase.clone(), status.epoch, status.badge_presses)
        };
        for _ in 0..2 {
            repository.advance(Duration::from_millis(500));
            loop {
                let (command, answered) = self
                    .requests
                    .recv_timeout(crate::tests_prelude::test_budget(HANG_GUARD))
                    .unwrap_or_else(|error| {
                        let logs = self.path.parent().map(session_logs_in).unwrap_or_default();
                        panic!(
                            "a kept chat host asks how its window session stands: {error:?}\n\
                             the guardians, their windows and chat hosts said:\n{logs}\n\
                             {}a kept chat host asks how its window session stands: {error:?}",
                            seeddesk_core::clock::harness::watchdog_report()
                        )
                    });
                if command == seeddesk_core::window_access::WindowSessionCommand::Inspect
                    && (answered.phase, answered.epoch, answered.badge_presses) == expected
                {
                    break;
                }
            }
        }
    }
}

impl BrokerState {
    fn window() -> seeddesk_core::window_access::WindowInfo {
        seeddesk_core::window_access::WindowInfo {
            window: 7,
            title: "Sketch".to_owned(),
            geometry: seeddesk_core::window_access::WindowGeometry {
                epoch: 1,
                origin_x: 0,
                origin_y: 0,
                width: 400,
                height: 300,
                scale_percent: 100,
            },
            hidden: false,
            input_ready: false,
            input: Default::default(),
        }
    }

    fn end(&mut self) {
        self.status = seeddesk_core::window_access::WindowSessionStatus {
            session: self.status.session.clone(),
            epoch: self.status.epoch + 1,
            phase: "off".to_owned(),
            ..Default::default()
        };
    }

    fn apply(&mut self, command: &seeddesk_core::window_access::WindowSessionCommand) {
        use seeddesk_core::window_access::{WindowOperation, WindowSessionCommand};
        match command {
            WindowSessionCommand::Pick => {
                self.status.phase = "confirmation".to_owned();
                self.status.pending = Some(Self::window());
            }
            WindowSessionCommand::Confirm { label, tint, .. } => {
                self.status.phase = "active".to_owned();
                self.status.epoch += 1;
                self.status.windows = self.status.pending.take().into_iter().collect();
                self.status.label.clone_from(label);
                self.status.tint = *tint;
            }
            WindowSessionCommand::Label { label, tint } => {
                self.status.label.clone_from(label);
                self.status.tint = *tint;
            }
            WindowSessionCommand::Operate {
                request: WindowOperation::Release,
            } => self.end(),
            WindowSessionCommand::Inspect
            | WindowSessionCommand::Dismiss { .. }
            | WindowSessionCommand::Resume
            | WindowSessionCommand::Operate { .. } => {}
        }
    }
}

impl Drop for WindowBroker {
    fn drop(&mut self) {
        if let Ok(mut stream) = UnixStream::connect(&self.path) {
            let _ = stream.write_all(b"{\"command\":\"fixture_stop\"}");
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        super::join_within(
            self.worker.take().expect("the fixture's worker"),
            "the window-control fixture",
            HANG_GUARD,
        );
    }
}

/// Whether `pid` is a running process: alive and not a zombie.
pub(crate) fn process_runs(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rfind(')')
            .and_then(|end| stat[end + 1..].split_whitespace().next())
            .is_some_and(|state| state != "Z" && state != "X")
    })
}

pub(crate) fn children_of(pid: u32) -> Vec<u32> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .filter_map(Result::ok)
        .map(|task| fs::read_to_string(task.path().join("children")).unwrap_or_default())
        .flat_map(|children| {
            children
                .split_whitespace()
                .filter_map(|child| child.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(crate) fn descendants_of(pid: u32) -> Vec<u32> {
    let mut found = Vec::new();
    let mut frontier = vec![pid];
    while let Some(parent) = frontier.pop() {
        for child in children_of(parent) {
            found.push(child);
            frontier.push(child);
        }
    }
    found
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum WindowStep {
    /// Presses New chat and the picker's `model`, and replies with the chat
    /// it created, left unstarted with its field focused.
    NewChat {
        model: AgentModel,
    },
    Select {
        identity: String,
    },
    Type {
        text: String,
    },
    Enter,
    RunUntil {
        until: WindowCondition,
    },
    /// Runs one turn and says whether `until` holds: for an outcome a product
    /// timer brings about, which the test waits for while it moves the clock.
    Turn {
        until: WindowCondition,
    },
    TakeOver,
    Allow,
    Rename {
        name: String,
    },
    Status,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum WindowCondition {
    Listed {
        identities: Vec<String>,
    },
    /// The chat's durable log holds exactly `users` messages of the user's,
    /// its newest exchanged message ([`newest_exchanged`]) is `answer` from
    /// its agent, and the agent's turn has ended.
    Answered {
        identity: String,
        users: usize,
        answer: String,
    },
    DraftCheckpointed {
        identity: String,
        text: String,
    },
    Open {
        identity: String,
        draft: String,
    },
    AllowOffered,
    /// The chat controls a window whose badge says the chat's own title.
    Controls {
        identity: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum WindowReply {
    Chat { identity: String },
    Done,
    Holds(bool),
    Status(WindowStatus),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct WindowStatus {
    pub(crate) active: Option<String>,
    pub(crate) listed: Vec<String>,
    pub(crate) draft: String,
    pub(crate) notice: Option<String>,
}

/// The first line a window writes on its control connection.
#[derive(Serialize, Deserialize)]
struct WindowHello {
    pid: u32,
}

pub(crate) struct RemoteWindow {
    pub(crate) pid: u32,
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    guardian_log: PathBuf,
}

impl RemoteWindow {
    fn connect(stream: UnixStream, guardian_log: PathBuf) -> Self {
        stream
            .set_read_timeout(Some(crate::tests_prelude::test_budget(HANG_GUARD * 2)))
            .expect("bound the window's replies");
        let mut reader = BufReader::new(stream.try_clone().expect("a reader of the window"));
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("read the window's greeting");
        let hello: WindowHello = serde_json::from_str(&line).unwrap_or_else(|error| {
            panic!(
                "the window greeted with {line:?}: {error}\n{}",
                read_if_present(&guardian_log)
            )
        });
        Self {
            pid: hello.pid,
            writer: stream,
            reader,
            guardian_log,
        }
    }

    pub(crate) fn step(&mut self, step: WindowStep) -> WindowReply {
        let mut request = serde_json::to_vec(&step).expect("encode the step");
        request.push(b'\n');
        self.writer
            .write_all(&request)
            .unwrap_or_else(|error| self.failed(&format!("take {step:?}: {error}")));
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => self.failed(&format!("the window went away during {step:?}")),
            Ok(_) => serde_json::from_str(&line)
                .unwrap_or_else(|error| self.failed(&format!("its reply {line:?}: {error}"))),
            Err(error) => self.failed(&format!("the window never answered {step:?}: {error}")),
        }
    }

    fn failed(&self, what: &str) -> ! {
        // The step is named again last: the logs above it can be long.
        panic!(
            "{what}\nthe guardians, their windows and chat hosts said:\n{}\n{}{what}",
            session_logs(&self.guardian_log),
            seeddesk_core::clock::harness::watchdog_report()
        )
    }

    pub(crate) fn new_chat(&mut self, model: AgentModel) -> String {
        match self.step(WindowStep::NewChat { model }) {
            WindowReply::Chat { identity } => identity,
            reply => self.failed(&format!("New chat answered {reply:?}")),
        }
    }

    pub(crate) fn select(&mut self, identity: &str) {
        self.done(WindowStep::Select {
            identity: identity.to_owned(),
        });
    }

    pub(crate) fn type_text(&mut self, text: &str) {
        self.done(WindowStep::Type {
            text: text.to_owned(),
        });
    }

    pub(crate) fn enter(&mut self) {
        self.done(WindowStep::Enter);
    }

    pub(crate) fn take_over(&mut self, repository: &GuardedRepository) {
        self.done(WindowStep::TakeOver);
        self.run_until_time_passes(
            repository,
            "Allow to be offered",
            Duration::from_millis(500),
            || WindowCondition::AllowOffered,
        );
        self.done(WindowStep::Allow);
    }

    pub(crate) fn rename(&mut self, name: &str) {
        self.done(WindowStep::Rename {
            name: name.to_owned(),
        });
    }

    pub(crate) fn run_until(&mut self, until: WindowCondition) {
        self.done(WindowStep::RunUntil { until });
    }

    pub(crate) fn run_until_time_passes(
        &mut self,
        repository: &GuardedRepository,
        what: &str,
        step: Duration,
        until: impl Fn() -> WindowCondition,
    ) {
        let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
        loop {
            match self.step(WindowStep::Turn { until: until() }) {
                WindowReply::Holds(true) => return,
                WindowReply::Holds(false) => {}
                reply => self.failed(&format!("a turn answered {reply:?}")),
            }
            repository.advance(step);
            if seeddesk_test_seal::hang_guard::passed(guard) {
                self.failed(&format!(
                    "the window hung waiting for {what} while time passed"
                ));
            }
        }
    }

    pub(crate) fn pass_time_until(
        &mut self,
        repository: &GuardedRepository,
        what: &str,
        step: Duration,
        mut done: impl FnMut() -> bool,
    ) {
        let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
        while !done() {
            let reply = self.step(WindowStep::Turn {
                until: WindowCondition::Listed {
                    identities: Vec::new(),
                },
            });
            assert!(matches!(reply, WindowReply::Holds(_)), "{reply:?}");
            repository.advance(step);
            if seeddesk_test_seal::hang_guard::passed(guard) {
                self.failed(&format!("{what} never came while time passed"));
            }
        }
    }

    pub(crate) fn status(&mut self) -> WindowStatus {
        match self.step(WindowStep::Status) {
            WindowReply::Status(status) => status,
            reply => self.failed(&format!("Status answered {reply:?}")),
        }
    }

    fn done(&mut self, step: WindowStep) {
        match self.step(step) {
            WindowReply::Done => {}
            reply => self.failed(&format!("a step answered {reply:?}")),
        }
    }

    /// SIGKILLs the window's process, as `kill -9` does; its guardian reaps
    /// it.
    pub(crate) fn kill(self) {
        // SAFETY: a signal to a process of this test's own PID namespace,
        // which its guardian has not reaped while this connection is open.
        assert_eq!(unsafe { libc::kill(self.pid as i32, libc::SIGKILL) }, 0);
    }
}

/// The guardian of a [`GuardedRepository`]. Run by the test through
/// [`GuardedRepository::start_guardian`]; an ordinary test run finds nothing
/// to do here.
#[test]
fn guardian_role() {
    let Some(spec) = std::env::var_os(GUARDIAN_SPEC) else {
        return;
    };
    let _flush_on_exit = crate::DiagnosticExitFlush::new();
    let spec: GuardianSpec = serde_json::from_slice(&fs::read(spec).expect("read the spec"))
        .expect("decode the guardian's spec");
    let store = ChatStore::open(&spec.repository).expect("open the chat store");
    let registry = GuardianHostRegistry {
        executable: spec.host_launcher,
        guardian_pid: std::process::id(),
        guardian_epoch: uuid::Uuid::new_v4().hyphenated().to_string(),
        project_root: spec.repository,
        store,
        executables: executables(&spec.providers),
        hosts: BTreeMap::new(),
        crashed_hosts: BTreeMap::new(),
        reap_cursor: 0,
        retirement_cursor: 0,
        receipts: BTreeMap::new(),
        receipt_order: VecDeque::new(),
        recovery_ownership: None,
    };
    let test_binary = std::env::current_exe().expect("the test executable");
    let window_spec = spec.window_spec;
    supervise_frontends(
        registry,
        || {
            let mut command = Command::new(&test_binary);
            command
                .args([
                    "--exact",
                    WINDOW_ROLE_TEST,
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(WINDOW_SPEC, &window_spec);
            command
        },
        None,
    )
    .expect("supervise the windows");
}

/// A window of a [`GuardedRepository`]'s guardian. Started by that guardian;
/// an ordinary test run finds nothing to do here.
#[test]
fn window_role() {
    let Some(spec) = std::env::var_os(WINDOW_SPEC) else {
        return;
    };
    let _flush_on_exit = crate::DiagnosticExitFlush::new();
    let spec: WindowSpec = serde_json::from_slice(&fs::read(spec).expect("read the spec"))
        .expect("decode the window's spec");
    // What a session's frontend takes out of its environment before it has
    // a second thread; this one only reads it, and a window's own programs
    // never see it because the descriptor is made close-on-exec.
    let guardian = Arc::new(
        GuardianHostClient::from_capability(
            std::env::var(MUTATOR_GUARDIAN_HOST_FD_ENV).ok(),
            std::env::var(MUTATOR_GUARDIAN_EPOCH_ENV).ok(),
        )
        .expect("take the guardian's host capability"),
    );
    let mut window = HeadlessMutator::assemble_window(
        None,
        spec.repository.clone(),
        Some(Arc::clone(&guardian)),
        executables(&spec.providers),
        None,
    );
    let store = ChatStore::open(&spec.repository).expect("open the chat store");
    window.serve_operations(guardian, store);
    let control = UnixStream::connect(&spec.control).expect("reach the test");
    let mut writer = control.try_clone().expect("a writer to the test");
    let mut hello = serde_json::to_vec(&WindowHello {
        pid: std::process::id(),
    })
    .expect("encode the greeting");
    hello.push(b'\n');
    writer.write_all(&hello).expect("greet the test");
    for line in BufReader::new(control).lines() {
        let Ok(line) = line else {
            break;
        };
        let step: WindowStep = serde_json::from_str(&line).expect("decode the step");
        let reply = window.carry_out(step);
        let mut encoded = serde_json::to_vec(&reply).expect("encode the reply");
        encoded.push(b'\n');
        if writer.write_all(&encoded).is_err() {
            break;
        }
    }
    // The test let go of the window, which closes like any window whose
    // person closed it.
}

impl HeadlessMutator {
    fn carry_out(&mut self, step: WindowStep) -> WindowReply {
        match step {
            WindowStep::NewChat { model } => {
                let before = self
                    .mutator
                    .chats
                    .iter()
                    .map(|entry| entry.identity().to_owned())
                    .collect::<BTreeSet<_>>();
                self.focus();
                self.click_area(crate::new_chat_button_area(self.mutator.sidebar_width));
                self.settle_filesystem();
                assert!(self.mutator.picker.is_some(), "New chat offered no picker");
                let choice = self
                    .mutator
                    .picker_layout()
                    .options
                    .into_iter()
                    .find(|(choice, _)| *choice == PickerChoice::Single(model))
                    .unwrap_or_else(|| panic!("the picker offers no {model:?}"))
                    .1;
                self.click_area(choice);
                self.run_until("the new chat to be created", |window| {
                    window.mutator.active_chat.is_some_and(|index| {
                        !before.contains(window.mutator.chats[index].identity())
                    }) && window.mutator.workers.filesystem.is_idle()
                });
                let index = self.mutator.active_chat.expect("the new chat is open");
                self.focus();
                WindowReply::Chat {
                    identity: self.mutator.chats[index].identity().to_owned(),
                }
            }
            WindowStep::Select { identity } => {
                self.run_until("the chat to be listed", |window| {
                    window.chat_index(&identity).is_some()
                });
                let index = self.chat_index(&identity).expect("the chat is listed");
                let row = self
                    .mutator
                    .visible_chats()
                    .iter()
                    .position(|&listed| listed == index)
                    .expect("the chat's row is shown");
                self.click((
                    f64::from(self.mutator.sidebar_width / 2),
                    f64::from(
                        crate::chat_list_row_top(
                            row,
                            self.mutator.sidebar_first_visible,
                            self.mutator.settings.maintainer_mode,
                        ) + crate::chat_row_height() / 2,
                    ),
                ));
                self.run_until("the chat to open", |window| {
                    window.mutator.active_chat == window.chat_index(&identity)
                });
                self.focus();
                WindowReply::Done
            }
            WindowStep::Type { text } => {
                self.focus();
                self.type_text(&text);
                WindowReply::Done
            }
            WindowStep::Enter => {
                self.focus();
                self.press_key(Keysym::Return, None);
                self.settle_filesystem();
                WindowReply::Done
            }
            WindowStep::RunUntil { until } => {
                self.run_until(&format!("{until:?}"), |window| window.holds(&until));
                WindowReply::Done
            }
            WindowStep::Turn { until } => {
                self.turn();
                WindowReply::Holds(self.holds(&until))
            }
            WindowStep::TakeOver => {
                let action_present = self.mutator.active_candidate_control_is_visible();
                self.click_area(crate::header_takeover_area(
                    self.mutator.sidebar_width,
                    self.mutator.width,
                    action_present,
                    false,
                ));
                WindowReply::Done
            }
            WindowStep::Allow => {
                let allow = crate::takeover_buttons(
                    self.mutator.width,
                    self.mutator.height,
                    self.mutator
                        .active_entry()
                        .and_then(|entry| entry.shared.window_control.as_ref())
                        .expect("the open chat picked a window"),
                )
                .into_iter()
                .find(|(action, _)| *action == TakeoverAction::Allow)
                .expect("the panel offers Allow")
                .1;
                self.click_area(allow);
                WindowReply::Done
            }
            WindowStep::Rename { name } => {
                self.focus();
                self.mutator.begin_chat_rename();
                self.type_text(&name);
                self.press_key(Keysym::Return, None);
                self.settle_filesystem();
                WindowReply::Done
            }
            WindowStep::Status => {
                let active = self
                    .mutator
                    .active_chat
                    .map(|index| self.mutator.chats[index].identity().to_owned());
                WindowReply::Status(WindowStatus {
                    draft: self
                        .mutator
                        .active_chat
                        .map(|index| self.mutator.chats[index].chat.input.text().to_owned())
                        .unwrap_or_default(),
                    active,
                    listed: self
                        .mutator
                        .chats
                        .iter()
                        .map(|entry| entry.identity().to_owned())
                        .collect(),
                    notice: self.mutator.notice.as_deref().map(str::to_owned),
                })
            }
        }
    }

    fn chat_index(&self, identity: &str) -> Option<usize> {
        self.mutator
            .chats
            .iter()
            .position(|entry| entry.identity() == identity)
    }

    pub(crate) fn holds(&self, condition: &WindowCondition) -> bool {
        match condition {
            WindowCondition::Listed { identities } => identities
                .iter()
                .all(|identity| self.chat_index(identity).is_some()),
            WindowCondition::Answered {
                identity,
                users,
                answer,
            } => {
                let Some(index) = self.chat_index(identity) else {
                    return false;
                };
                let messages = open_chat_log(&self.mutator.chat_store.log_path(identity))
                    .ok()
                    .flatten()
                    .map(|log| log.messages)
                    .unwrap_or_default();
                messages
                    .iter()
                    .filter(|message| message.speaker == Speaker::User)
                    .count()
                    == *users
                    && newest_exchanged(&messages).is_some_and(|message| {
                        message.speaker == Speaker::Agent && message.text == *answer
                    })
                    && !self.mutator.chats[index].agent_is_running()
            }
            WindowCondition::DraftCheckpointed { identity, text } => {
                !self.mutator.draft_checkpoint_pending
                    && self
                        .mutator
                        .draft_checkpoint
                        .chats
                        .get(identity)
                        .is_some_and(|checkpointed| checkpointed.text == *text)
            }
            WindowCondition::AllowOffered => {
                self.mutator.window_control_identity().is_some()
                    && self.mutator.window_control_is_presented()
            }
            WindowCondition::Controls { identity } => {
                self.chat_index(identity).is_some_and(|index| {
                    let entry = &self.mutator.chats[index];
                    let title = seeddesk_core::window_access::badge_label(&entry.chat.title());
                    entry
                        .shared
                        .window_control
                        .as_ref()
                        .is_some_and(|status| status.holds_a_grant() && status.label == title)
                })
            }
            WindowCondition::Open { identity, draft } => {
                self.mutator.active_chat.is_some_and(|index| {
                    self.mutator.chats[index].identity() == identity
                        && self.mutator.chats[index].chat.input.text() == draft
                })
            }
        }
    }
}

mod tests {
    use super::*;

    #[test]
    fn a_hang_report_keeps_each_line_once_and_reads_every_guardian_and_its_hosts() {
        assert_eq!(
            condensed("usage\nquota\nusage\nhost retired\nusage\nquota\n"),
            "usage\nquota\nhost retired\n(3 repeated lines left out)\n"
        );
        assert_eq!(condensed("one\ntwo\n"), "one\ntwo\n");

        let temporary = tempfile::tempdir().unwrap();
        for (number, guardian, hosts) in [(10, "tenth", None), (2, "second", Some("host"))] {
            let directory = temporary.path().join(format!("guardian-{number}"));
            fs::create_dir(&directory).unwrap();
            seeddesk_atomic_file::write(directory.join("guardian.log"), guardian.as_bytes())
                .unwrap();
            if let Some(hosts) = hosts {
                seeddesk_atomic_file::write(directory.join("chat-hosts.log"), hosts.as_bytes())
                    .unwrap();
            }
        }
        fs::create_dir(temporary.path().join("unrelated")).unwrap();
        let root = temporary.path().display();
        assert_eq!(
            session_logs(&temporary.path().join("guardian-10/guardian.log")),
            format!(
                "{root}/guardian-2/guardian.log:\nsecond\n{root}/guardian-2/chat-hosts.log:\nhost\n\
                 {root}/guardian-10/guardian.log:\ntenth\n"
            ),
            "every guardian in the order they started, each with its hosts' log"
        );
    }

    /// Guards against `guardian_role` dropping `mutator_guardian_quiescent` and hanging waiters
    /// forever if stderr is backed up when `supervise_frontends` returns: it must flush diagnostics
    /// before exiting, like `main`.
    #[test]
    fn guardian_role_flushes_quiescent_diagnostic_before_exiting_under_full_stderr_pipe() {
        use std::io::Read;
        use std::os::fd::{AsFd, AsRawFd, FromRawFd};
        use std::sync::atomic::{AtomicBool, Ordering};

        seeddesk_test_seal::seal_test!();
        let (temporary, repository) = crate::tests_prelude::test_repository_with_providers();
        let mut repository = GuardedRepository::new(temporary, repository, &[]);

        let mut pipe_fds = [-1_i32; 2];
        // SAFETY: `pipe_fds` points to two writable file descriptor slots.
        assert_eq!(
            unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0,
            "create the guardian stderr pipe"
        );
        // SAFETY: `pipe2` returned two newly owned descriptors.
        let mut pipe_read = unsafe { fs::File::from_raw_fd(pipe_fds[0]) };
        let pipe_write = unsafe { fs::File::from_raw_fd(pipe_fds[1]) };
        let mut filler = pipe_write.try_clone().expect("dup pipe write end");

        let set_nonblocking = |file: &fs::File, nonblocking: bool| {
            let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
            assert!(flags >= 0, "read descriptor flags");
            let updated = if nonblocking {
                flags | libc::O_NONBLOCK
            } else {
                flags & !libc::O_NONBLOCK
            };
            assert_eq!(
                unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, updated) },
                0,
                "update O_NONBLOCK"
            );
        };
        set_nonblocking(&pipe_read, true);

        let mut guardian =
            repository.start_guardian_with_output(Stdio::null(), Stdio::from(pipe_write));
        let guardian_pid = guardian.pid;
        let window = guardian.window();
        let window_pid = window.pid;

        let guard = crate::tests_prelude::test_deadline(HANG_GUARD);
        let mut startup = String::new();
        let mut chunk = [0_u8; 4096];
        while !(startup.contains(&format!(
            "mutator_frontend_started guardian_pid={guardian_pid}"
        )) && startup.contains("mutator_window_configure"))
        {
            assert!(
                seeddesk_wait::ready(
                    pipe_read.as_fd(),
                    seeddesk_wait::Interest::Readable,
                    &|| seeddesk_test_seal::hang_guard::remaining(guard),
                )
                .expect("wait for startup diagnostics"),
                "timed out waiting for guardian startup diagnostics: {startup}"
            );
            loop {
                match pipe_read.read(&mut chunk) {
                    Ok(0) => panic!("guardian closed stderr before startup finished: {startup}"),
                    Ok(read) => startup.push_str(&String::from_utf8_lossy(&chunk[..read])),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("read guardian stderr: {error}"),
                }
            }
        }

        // Fill the kernel pipe buffer so the guardian blocks on exit diagnostics, then restore
        // blocking mode on the shared open file description (so stderr blocks instead of failing
        // with EAGAIN).
        // Drop our write end afterwards so the reader sees EOF as soon as the guardian exits.
        set_nonblocking(&filler, true);
        let padding = [b' '; 4096];
        loop {
            match filler.write(&padding) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("fill guardian stderr pipe: {error}"),
            }
        }
        set_nonblocking(&filler, false);
        drop(filler);

        let window_process = seeddesk_wait::Process::pin(window_pid).expect("pin window process");
        let guardian_process = seeddesk_wait::Process::of_child(
            guardian.child.as_ref().expect("guardian child handle"),
        )
        .expect("pin guardian process");

        // Close the window so the guardian finishes `supervise_frontends` and
        // queues `mutator_guardian_quiescent` while stderr is full.
        drop(window);
        if let Some(window_process) = window_process {
            assert!(
                seeddesk_wait::ready(
                    window_process.as_fd(),
                    seeddesk_wait::Interest::Readable,
                    &|| seeddesk_test_seal::hang_guard::remaining(guard),
                )
                .expect("wait for window exit"),
                "window did not exit after its control socket closed"
            );
        }

        // Wait until either the guardian proves it is waiting on
        // `DIAGNOSTIC_DRAIN` or exits prematurely without flushing.
        let exit_wake = Arc::new(seeddesk_wait::Wake::new().expect("wake on guardian exit"));
        let guardian_exited = Arc::new(AtomicBool::new(false));
        let watcher_wake = Arc::clone(&exit_wake);
        let watcher_exited = Arc::clone(&guardian_exited);
        let watcher = thread::spawn(move || {
            let _ = seeddesk_wait::ready(
                guardian_process.as_fd(),
                seeddesk_wait::Interest::Readable,
                &|| seeddesk_test_seal::hang_guard::remaining(guard),
            );
            watcher_exited.store(true, Ordering::Release);
            let _ = watcher_wake.wake();
        });
        struct UntilExitOrGuard {
            exited: Arc<AtomicBool>,
            wake: Arc<seeddesk_wait::Wake>,
            guard: std::time::Instant,
        }
        impl seeddesk_wait::Bound for UntilExitOrGuard {
            fn remaining(&self) -> Option<Duration> {
                if self.exited.load(Ordering::Acquire) {
                    None
                } else {
                    seeddesk_test_seal::hang_guard::remaining(self.guard)
                }
            }
            fn moved(&self) -> Option<&seeddesk_wait::Wake> {
                Some(&self.wake)
            }
        }
        let waited_for_flush = repository.clock().still_waiting(
            crate::DIAGNOSTIC_DRAIN,
            &UntilExitOrGuard {
                exited: Arc::clone(&guardian_exited),
                wake: exit_wake,
                guard,
            },
        );

        let mut drained = String::new();
        loop {
            match pipe_read.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => drained.push_str(&String::from_utf8_lossy(&chunk[..read])),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        seeddesk_wait::ready(
                            pipe_read.as_fd(),
                            seeddesk_wait::Interest::Readable,
                            &|| seeddesk_test_seal::hang_guard::remaining(guard),
                        )
                        .expect("wait for drained stderr"),
                        "timed out draining guardian stderr after closing its window"
                    );
                }
                Err(error) => panic!("drain guardian stderr: {error}"),
            }
        }
        let status = guardian
            .child
            .take()
            .expect("guardian child handle")
            .wait()
            .expect("reap guardian");
        watcher.join().expect("guardian exit watcher finishes");

        let trailing = drained.trim_start_matches(' ');
        assert!(
            waited_for_flush,
            "guardian_role exited while its stderr pipe was full instead of flushing diagnostics; trailing stderr:\n{trailing}"
        );
        assert!(status.success(), "guardian_role exited with {status}");
        assert!(
            trailing.contains(&format!(
                "mutator_guardian_quiescent guardian_pid={guardian_pid}"
            )),
            "guardian_role exited without flushing mutator_guardian_quiescent:\n{trailing}"
        );
    }
}
