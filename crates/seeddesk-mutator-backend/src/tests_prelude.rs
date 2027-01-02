//! Shared test fixtures and builders for `seeddesk-mutator-backend` and
//! `seeddesk-mutator` unit tests. Compiled only under `#[cfg(any(test, feature = "test-support"))]`.

pub use crate::*;
pub use anyhow::{bail, ensure, Context, Result};
pub use seeddesk_core::build_identity::build_id;
pub use seeddesk_core::canonical_build::retain_canonical_build;
pub use seeddesk_core::desktop_protocol::{DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA};
pub use seeddesk_core::model::{Point as WidgetPoint, Rect as WidgetRect};
pub use seeddesk_core::repository_apps::{GateScope, PreviewScope};
pub use seeddesk_core::sandbox::{resolver_binding, resolver_binding_for};
pub use seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME;
pub use seeddesk_core::widget_inspection::{
    WidgetNode, WidgetRegion, WidgetSelection, WidgetSource, WidgetSourcePurpose,
};
pub use seeddesk_ui::text_edit::{Editor, LineSelection, TextPosition};
pub use seeddesk_workflow::gate_slots::{
    MAX_TEST_WORKER_CPU_TARGET_PERCENT, MIN_TEST_WORKER_CPU_TARGET_PERCENT,
};
pub use seeddesk_workflow::live_gate::GateJobCounts;
pub use seeddesk_workflow::merge_manager_protocol::{
    forbidden_proposal_input, ActivitySource, ActivityStream, ManagerEvent, ManagerEventKind,
    ManagerPhase, ManagerSnapshot, ProposalStatus, RepairBackend, RepairModel, RepairStatus,
    MERGE_MANAGER_PROTOCOL_VERSION,
};
pub use seeddesk_workflow::provider_usage::UsageSnapshot;
pub use serde_json::{json, Value};
pub use sha2::{Digest, Sha256};
pub use std::collections::{BTreeMap, BTreeSet, VecDeque};
pub use std::ffi::{CString, OsStr, OsString};
pub use std::fs::{self, File, OpenOptions};
pub use std::io::{self, BufRead, BufReader, Write};
pub use std::num::NonZeroU32;
pub use std::os::fd::{AsRawFd, FromRawFd};
pub use std::os::unix::ffi::OsStrExt;
pub use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
pub use std::os::unix::net::{UnixListener, UnixStream};
pub use std::os::unix::process::{CommandExt, ExitStatusExt};
pub use std::path::{Path, PathBuf};
pub use std::process::{Command, Stdio};
pub use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
pub use std::sync::{Arc, Barrier, Mutex, OnceLock};
pub use std::thread;
pub use std::time::{Duration, Instant, UNIX_EPOCH};
pub use tempfile::TempDir;

pub use crate::events::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};

const TEST_RESOURCE_PROFILE_FD_ENV: &str = "SEEDDESK_TEST_RESOURCE_PROFILE_FD";

/// Deadline (90s) for outcome assertions under heavy Git/Bubblewrap/reaping contention across the
/// test binary, not an exact timing threshold.
pub const TEST_LOADED_PROCESS_DEADLINE: Duration = Duration::from_secs(90);

/// Stretches nominal local-work waits by host load while keeping a finite hang-guard bound so
/// contended gates test their subject rather than queue delay.
/// Negative windows (settle periods where something must not happen) must keep their unstretched
/// duration instead.
#[cfg(test)]
pub fn test_deadline(nominal: Duration) -> Instant {
    seeddesk_test_seal::hang_guard::deadline(test_budget(nominal))
}

#[cfg(test)]
pub fn recv_within<T>(receiver: &seeddesk_wait::Receiver<T>, budget: Duration) -> T {
    let deadline = seeddesk_test_seal::hang_guard::deadline(budget);
    receiver
        .recv_within(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .expect("wait for a message")
        .expect("the channel's senders are gone")
        .expect("no message arrived in time")
}

pub fn test_budget(nominal: Duration) -> Duration {
    crate::host_pressure::dilated(nominal)
}

const TEST_REPOSITORY_SETUP_CAPACITY: usize = 8;

struct TestRepositorySetupCapacity {
    available: Mutex<usize>,
    changed: std::sync::Condvar,
}

struct TestRepositorySetupPermit {
    capacity: &'static TestRepositorySetupCapacity,
    requested: Instant,
    acquired: Instant,
    profile: Option<TestResourceProfile>,
}

struct TestResourceProfile {
    descriptor: i32,
    requested_unix_ns: u64,
    acquired_unix_ns: u64,
    requested_monotonic_ns: Option<u64>,
    acquired_monotonic_ns: Option<u64>,
}

fn monotonic_ns() -> Option<u64> {
    u64::try_from(seeddesk_core::clock::measurement_monotonic().as_nanos()).ok()
}

fn unix_ns() -> u64 {
    u64::try_from(
        seeddesk_core::clock::measurement_wall()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    )
    .unwrap_or(u64::MAX)
}

fn test_resource_profile_descriptor() -> Option<i32> {
    let descriptor = std::env::var_os(TEST_RESOURCE_PROFILE_FD_ENV)
        .and_then(|value| value.to_str().and_then(|text| text.parse::<i32>().ok()))
        .filter(|descriptor| *descriptor >= 3)?;
    // The internal runner supplies one nonblocking pipe. Refuse any other
    // descriptor rather than letting optional diagnostics delay a test,
    // and close it across every subprocess the test later launches.
    // SAFETY: both operations inspect or update flags on the parsed
    // descriptor and fail without dereferencing memory.
    let status_flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    let descriptor_flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
    if status_flags < 0
        || status_flags & libc::O_NONBLOCK == 0
        || descriptor_flags < 0
        || unsafe {
            libc::fcntl(
                descriptor,
                libc::F_SETFD,
                descriptor_flags | libc::FD_CLOEXEC,
            )
        } < 0
    {
        return None;
    }
    Some(descriptor)
}

fn write_test_resource_profile(descriptor: i32, record: &serde_json::Value) {
    let Ok(mut payload) = serde_json::to_vec(record) else {
        return;
    };
    payload.push(b'\n');
    if payload.len() > 4096 {
        return;
    }
    // One bounded nonblocking write stays atomic at PIPE_BUF or below.
    // A full or unavailable diagnostic pipe must never delay a test.
    // SAFETY: payload is live for its length and the descriptor is used
    // only as the opt-in runner declared it.
    unsafe {
        libc::write(
            descriptor,
            payload.as_ptr().cast::<libc::c_void>(),
            payload.len(),
        );
    }
}

impl Drop for TestRepositorySetupPermit {
    fn drop(&mut self) {
        let hold = seeddesk_core::clock::measured_since(self.acquired);
        let finished = self
            .profile
            .take()
            .map(|profile| (profile, unix_ns(), monotonic_ns()));
        let mut available = self
            .capacity
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *available += 1;
        self.capacity.changed.notify_one();
        drop(available);
        let queue = self.acquired.duration_since(self.requested);
        if std::env::var_os("SEEDDESK_MUTATOR_TEST_RESOURCE_DIAGNOSTICS").is_some() {
            eprintln!(
                "mutator_test_resource resource=repository_setup wait_us={} hold_us={}",
                queue.as_micros(),
                hold.as_micros(),
            );
        }
        let Some((profile, finished_unix_ns, finished_monotonic_ns)) = finished else {
            return;
        };
        let monotonic = match (
            profile.requested_monotonic_ns,
            profile.acquired_monotonic_ns,
            finished_monotonic_ns,
        ) {
            (Some(requested), Some(acquired), Some(finished)) => {
                (Some(requested), Some(acquired), Some(finished))
            }
            _ => (None, None, None),
        };
        write_test_resource_profile(
            profile.descriptor,
            &serde_json::json!({
                "schema": 1,
                "kind": "mutator_test_resource",
                "resource": "repository_setup",
                "capacity": TEST_REPOSITORY_SETUP_CAPACITY,
                "requested_unix_ns": profile.requested_unix_ns,
                "acquired_unix_ns": profile.acquired_unix_ns,
                "finished_unix_ns": finished_unix_ns,
                "requested_monotonic_ns": monotonic.0,
                "acquired_monotonic_ns": monotonic.1,
                "finished_monotonic_ns": monotonic.2,
                "queue_seconds": queue.as_secs_f64(),
                "hold_seconds": hold.as_secs_f64(),
                "content_free": true,
            }),
        );
    }
}

/// Bounds only fixture-setup child-process bursts while keeping test bodies parallel (no socket/fs
/// serialization).
/// Optional diagnostics emit only fixed resource class and numeric timing, never test names, paths,
/// or fixture contents.
fn test_repository_setup_permit() -> TestRepositorySetupPermit {
    static CAPACITY: OnceLock<TestRepositorySetupCapacity> = OnceLock::new();
    let requested = seeddesk_core::clock::measurement();
    let profile = test_resource_profile_descriptor()
        .map(|descriptor| (descriptor, unix_ns(), monotonic_ns()));
    let capacity = CAPACITY.get_or_init(|| TestRepositorySetupCapacity {
        available: Mutex::new(TEST_REPOSITORY_SETUP_CAPACITY),
        changed: std::sync::Condvar::new(),
    });
    let mut available = capacity
        .available
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while *available == 0 {
        available = capacity
            .changed
            .wait(available)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    *available -= 1;
    let acquired = seeddesk_core::clock::measurement();
    TestRepositorySetupPermit {
        capacity,
        requested,
        acquired,
        profile: profile.map(|(descriptor, requested_unix_ns, requested_monotonic_ns)| {
            TestResourceProfile {
                descriptor,
                requested_unix_ns,
                acquired_unix_ns: unix_ns(),
                requested_monotonic_ns,
                acquired_monotonic_ns: monotonic_ns(),
            }
        }),
    }
}

pub fn test_candidate(
    workspace: &ChatWorkspace,
    candidate_id: Option<String>,
    proposal_id: Option<String>,
) -> FrozenCandidate {
    let activation_token = candidate_id.as_ref().map(|_| "activation-token".to_owned());
    let revision_oid = test_git_stdout(&workspace.path, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    FrozenCandidate {
        repositories: Vec::new(),
        candidate_id,
        activation_build_id: activation_token.as_ref().map(|_| revision_oid.clone()),
        revision_oid,
        base_oid: workspace.base_oid.clone(),
        previewed: true,
        activation_token,
        approved: false,
        proposal_id,
    }
}

pub fn test_manager_snapshot(phase: ManagerPhase) -> ManagerSnapshot {
    use seeddesk_workflow::merge_manager_protocol::{CanonicalState, IntegrationState};

    ManagerSnapshot {
        protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
        manager_pid: 123,
        boot_id: "test-boot".to_owned(),
        repository_root: PathBuf::from("/repo"),
        state_directory: PathBuf::from("/state"),
        socket_path: PathBuf::from("/state/manager.sock"),
        phase,
        pause_requested: None,
        canonical: CanonicalState::default(),
        integration: IntegrationState {
            repositories: Vec::new(),
            reference: "refs/seeddesk/merge-manager/integration".to_owned(),
            scratch_worktree: PathBuf::from("/scratch"),
            oid: None,
            validated_oid: None,
            pending_publication_oid: None,
            prepared_candidate_id: None,
            expected_canonical_candidate_id: None,
            validation: None,
        },
        proposals: Vec::new(),
        repairs: Vec::new(),
        activity: None,
        oldest_event_id: None,
        newest_event_id: 0,
        next_reconcile_unix_ms: 1_000,
        flake_gate: None,
        dependency_approval: None,
    }
}

pub fn test_proposal(
    chat_id: &str,
    status: ProposalStatus,
) -> seeddesk_workflow::merge_manager_protocol::ProposalRecord {
    seeddesk_workflow::merge_manager_protocol::ProposalRecord {
        submitted_automatically: false,
        repositories: Vec::new(),
        proposal_id: "proposal-1".to_owned(),
        chat_id: chat_id.to_owned(),
        backend: RepairBackend::Claude.into(),
        model: RepairModel::ClaudeOpus,
        title: "test proposal".to_owned(),
        worktree: PathBuf::from("/worktrees/chat"),
        base_oid: "b".repeat(40),
        commit_oid: "c".repeat(40),
        hot_reloadable: true,
        documentation_only: false,
        approved_unreviewed: false,
        submitted_unix_ms: 1_000,
        approved_unix_ms: None,
        approval_candidate_id: None,
        approval_activation_token: None,
        person_approved_range: None,
        status,
    }
}

pub fn chat() -> ConversationCore {
    ConversationCore::new(ChatAgent::chosen(AgentModel::CodexSol))
}

pub fn typed(text: &str) -> Editor {
    Editor::with_text(text.to_owned())
}

pub fn type_into(history: &mut EditHistory, editor: &mut Editor, text: &str) {
    for character in text.chars() {
        assert!(history.try_insert(editor, character).unwrap());
    }
}

pub fn found(line: usize, start: usize, end: usize) -> FindMatch {
    FindMatch { line, start, end }
}

pub fn at(line: usize, byte: usize) -> TextPosition {
    TextPosition { line, byte }
}

pub fn run_git(repository: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Run Git in a test checkout (including linked worktrees) and return its
/// stdout. Compiled only for tests.
pub fn test_git_stdout(directory: &Path, arguments: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
        .with_context(|| format!("run git {arguments:?} in {}", directory.display()))?;
    ensure!(
        output.status.success(),
        "git {arguments:?} in {} failed with {}: {}",
        directory.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run Git in a test checkout (including linked worktrees) and return whether
/// it exited 0. Compiled only for tests.
pub fn test_git_status(directory: &Path, arguments: &[&str]) -> Result<bool> {
    let status = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("run git {arguments:?} in {}", directory.display()))?;
    Ok(status.success())
}

pub use seeddesk_agent_git::fixture::{
    set_fixed_time as agent_git_set_fixed_time, setup_git as agent_git_setup_git,
    write as agent_git_write, Fixture as AgentGitFixture,
};

/// Plants armed repositories (a staged nested repository with `core.fsmonitor`
/// and a clean filter, and a standalone repository with `core.fsmonitor` for
/// `.git` pointer replacement) and asserts that no marker script ever runs.
pub struct WorktreeMarkerGuard {
    _temporary: TempDir,
    pub root: PathBuf,
    markers: PathBuf,
    fsmonitor: PathBuf,
    filter: PathBuf,
}

impl WorktreeMarkerGuard {
    pub fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temporary.path()).unwrap();
        let markers = root.join("markers");
        fs::create_dir(&markers).unwrap();
        let fsmonitor = root.join("marker-fsmonitor");
        agent_git_write(
            &fsmonitor,
            format!(
                "#!/bin/sh\n: > '{}/fsmonitor-'\"$$\"\nexit 1\n",
                markers.display()
            )
            .as_bytes(),
        );
        fs::set_permissions(&fsmonitor, fs::Permissions::from_mode(0o755)).unwrap();
        let filter = root.join("marker-filter");
        agent_git_write(
            &filter,
            format!(
                "#!/bin/sh\n: > '{}/filter-'\"$$\"\nexec cat\n",
                markers.display()
            )
            .as_bytes(),
        );
        fs::set_permissions(&filter, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            _temporary: temporary,
            root,
            markers,
            fsmonitor,
            filter,
        }
    }

    /// Plant a nested repository with `core.fsmonitor` and a clean filter as a
    /// staged gitlink in `worktree`, matching `seeddesk_agent_git::fixture::Fixture`.
    pub fn plant_staged_nested_repo(&self, worktree: &Path) {
        let nested = worktree.join("nested");
        fs::create_dir_all(&nested).unwrap();
        agent_git_setup_git(&nested, &["init", "--quiet"]);
        agent_git_write(&nested.join("inner.txt"), b"inner\n");
        agent_git_write(&nested.join(".gitattributes"), b"* filter=marker\n");
        agent_git_setup_git(&nested, &["add", "inner.txt", ".gitattributes"]);
        agent_git_setup_git(&nested, &["commit", "--quiet", "-m", "inner"]);
        let inner = agent_git_setup_git(&nested, &["rev-parse", "HEAD"]);
        agent_git_setup_git(
            &nested,
            &["config", "core.fsmonitor", self.fsmonitor.to_str().unwrap()],
        );
        agent_git_setup_git(
            &nested,
            &[
                "config",
                "filter.marker.clean",
                self.filter.to_str().unwrap(),
            ],
        );
        agent_git_setup_git(&nested, &["config", "filter.marker.required", "true"]);
        agent_git_write(&nested.join("inner.txt"), b"INNER\n");
        let later = UNIX_EPOCH + Duration::from_secs(1_700_000_060);
        fs::File::open(nested.join("inner.txt"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        agent_git_write(
            &worktree.join(".gitmodules"),
            b"[submodule \"nested\"]\n\tpath = nested\n\turl = ./nested\n\tignore = none\n",
        );
        agent_git_setup_git(worktree, &["add", ".gitmodules"]);
        agent_git_setup_git(
            worktree,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{inner},nested"),
            ],
        );
    }

    /// Create a standalone repository armed with `core.fsmonitor` and return
    /// its `.git` directory.
    pub fn make_rogue_repo(&self, name: &str) -> PathBuf {
        let rogue = self.root.join(name);
        fs::create_dir_all(&rogue).unwrap();
        agent_git_setup_git(&rogue, &["init", "--quiet"]);
        agent_git_write(&rogue.join("rogue.txt"), b"rogue\n");
        agent_git_setup_git(&rogue, &["add", "rogue.txt"]);
        agent_git_setup_git(&rogue, &["commit", "--quiet", "-m", "rogue"]);
        agent_git_setup_git(
            &rogue,
            &["config", "core.fsmonitor", self.fsmonitor.to_str().unwrap()],
        );
        rogue.join(".git")
    }

    /// Rewrite `worktree/.git` to point to `rogue_git_dir`.
    pub fn replace_pointer(&self, worktree: &Path, rogue_git_dir: &Path) {
        agent_git_write(
            &worktree.join(".git"),
            format!("gitdir: {}\n", rogue_git_dir.display()).as_bytes(),
        );
    }

    pub fn assert_no_marker(&self, what: &str) {
        let ran: Vec<_> = fs::read_dir(&self.markers)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            ran.is_empty(),
            "{what} started a repository-named marker program: {ran:?}"
        );
    }
}

impl Default for WorktreeMarkerGuard {
    fn default() -> Self {
        Self::new()
    }
}

pub const SANDBOX_PROBE_TRUE_EXIT: i32 = 41;

pub const SANDBOX_PROBE_FALSE_EXIT: i32 = 42;

pub const SANDBOX_PROBE_RETRY_BUDGET: Duration = Duration::from_secs(10);

/// Uses distinct exit statuses for true/false probe results because bwrap launch failure and an
/// absent-path check both exit 1; prevents resource-pressure failures from falsely passing
/// sandbox-denial tests.
pub fn sandbox_probe_once(
    workspace: &ChatWorkspace,
    broker: &ChatBuildBroker,
    executable: &str,
    arguments: &[&str],
) -> Result<bool> {
    let mut probe_arguments = vec![
        "-c".to_owned(),
        format!(
            "\"$@\"; status=$?; if [ \"$status\" -eq 0 ]; then exit {SANDBOX_PROBE_TRUE_EXIT}; else exit {SANDBOX_PROBE_FALSE_EXIT}; fi"
        ),
        "seeddesk-sandbox-probe".to_owned(),
        executable.to_owned(),
    ];
    probe_arguments.extend(arguments.iter().map(|argument| (*argument).to_owned()));
    let output = workspace
        .sandboxed_agent_command(
            Path::new("/bin/sh"),
            &probe_arguments,
            99,
            AgentModel::CodexSol,
            broker.access(),
            None,
        )?
        .stdin(Stdio::null())
        .output()
        .context("run isolated sandbox probe")?;
    match output.status.code() {
        Some(SANDBOX_PROBE_TRUE_EXIT) => Ok(true),
        Some(SANDBOX_PROBE_FALSE_EXIT) => {
            // A false answer's own diagnostics tell a missing mount from a
            // present file that answered no; keep them for the final report.
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            let tail = &stderr[stderr.floor_char_boundary(stderr.len().saturating_sub(2048))..];
            SANDBOX_PROBE_FALSE_DETAIL
                .with(|detail| *detail.borrow_mut() = (!tail.is_empty()).then(|| tail.to_owned()));
            Ok(false)
        }
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!(
                "sandbox probe did not reach its command ({}{})",
                output.status,
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                }
            )
        }
    }
}

thread_local! {
    static SANDBOX_PROBE_FALSE_DETAIL: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Retries transient kernel namespace creation failures under parallel launches and lagging
/// positive mount observations in loaded nested sandboxes (when retry_false is set), failing with
/// the last diagnostic after the budget.
pub fn retry_sandbox_probe_with(
    now: impl Fn() -> Instant,
    retry_false: bool,
    mut attempt: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    let started = now();
    let mut attempts = 0_u32;
    loop {
        attempts = attempts.saturating_add(1);
        SANDBOX_PROBE_FALSE_DETAIL.with(|detail| detail.borrow_mut().take());
        let failure = match attempt() {
            Ok(false) if retry_false => {
                match SANDBOX_PROBE_FALSE_DETAIL.with(|detail| detail.borrow_mut().take()) {
                    Some(detail) => {
                        format!("the probe returned false; its command said: {detail}")
                    }
                    None => "the probe returned false".to_owned(),
                }
            }
            Ok(observed) => return Ok(observed),
            Err(error) => format!("{error:#}"),
        };
        let elapsed = now().saturating_duration_since(started);
        if elapsed >= SANDBOX_PROBE_RETRY_BUDGET {
            bail!(
                "sandbox probe did not settle after {attempts} attempts over {elapsed:?}: {failure}"
            );
        }
        let backoff = Duration::from_millis(
            25_u64.saturating_mul(1_u64 << attempts.saturating_sub(1).min(5)),
        );
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the kernel refusing a namespace while many sandboxes start
        // announces nothing a retry could wait for
        thread::sleep(backoff.min(SANDBOX_PROBE_RETRY_BUDGET - elapsed));
    }
}

#[cfg(test)]
pub fn retry_sandbox_probe(
    retry_false: bool,
    attempt: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    retry_sandbox_probe_with(seeddesk_test_seal::hang_guard::now, retry_false, attempt)
}

pub fn run_sandboxed_with_policy_clock(
    workspace: &ChatWorkspace,
    executable: &str,
    arguments: &[&str],
    retry_false: bool,
    now: impl Fn() -> Instant,
) -> bool {
    let broker = ChatBuildBroker::start(workspace, 99).unwrap();
    let observed = retry_sandbox_probe_with(now, retry_false, || {
        sandbox_probe_once(workspace, &broker, executable, arguments)
    });
    drop(broker);
    observed.unwrap_or_else(|error| panic!("sandbox probe failed: {error:#}"))
}

#[cfg(test)]
pub fn run_sandboxed_with_policy(
    workspace: &ChatWorkspace,
    executable: &str,
    arguments: &[&str],
    retry_false: bool,
) -> bool {
    run_sandboxed_with_policy_clock(
        workspace,
        executable,
        arguments,
        retry_false,
        seeddesk_test_seal::hang_guard::now,
    )
}

#[cfg(test)]
pub fn run_sandboxed(workspace: &ChatWorkspace, executable: &str, arguments: &[&str]) -> bool {
    run_sandboxed_with_policy(workspace, executable, arguments, false)
}

#[cfg(test)]
pub fn run_sandboxed_until_success(
    workspace: &ChatWorkspace,
    executable: &str,
    arguments: &[&str],
) -> bool {
    run_sandboxed_with_policy(workspace, executable, arguments, true)
}

pub fn run_test_broker_client(
    access: BuildBrokerAccess,
    barrier: Arc<Barrier>,
) -> (i32, Vec<u8>, Vec<u8>) {
    run_test_broker_client_for(access, barrier, BuildRequestKind::Acceptance)
}

pub fn run_test_broker_client_for(
    access: BuildBrokerAccess,
    barrier: Arc<Barrier>,
    kind: BuildRequestKind,
) -> (i32, Vec<u8>, Vec<u8>) {
    run_test_broker_request(access, barrier, &AuthenticatedBuildRequest::plain(kind))
}

pub fn run_test_broker_request(
    access: BuildBrokerAccess,
    barrier: Arc<Barrier>,
    requested: &AuthenticatedBuildRequest,
) -> (i32, Vec<u8>, Vec<u8>) {
    barrier.wait();
    let mut stream = UnixStream::connect(&access.socket_path).unwrap();
    stream
        .write_all(&build_broker_request_for(&access.credential, requested))
        .unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let raw_status = relay_build_frames(&mut stream, &mut stdout, &mut stderr).unwrap();
    (raw_status, stdout, stderr)
}

pub const SHORT_TEST_DIRECTORY_LETTERS: usize = 3;

pub const TEST_REPOSITORY_NAME: &str = "S";

pub fn short_test_directory() -> TempDir {
    tempfile::Builder::new()
        // Runtime trust walks this owned root too, before its HOME.
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix("")
        .rand_bytes(SHORT_TEST_DIRECTORY_LETTERS)
        .tempdir()
        .unwrap()
}

/// A test's own temporary directory whose path alone is longer than a Unix
/// socket address can hold, for a checkout in a deep folder.
pub fn long_test_directory() -> TempDir {
    let directory = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .prefix(&"a-deep-checkout-folder-".repeat(6))
        .tempdir()
        .unwrap();
    assert!(directory.path().as_os_str().len() > 120);
    directory
}

/// The checkout this test executable's sources lie in. Cargo names it at run
/// time; a guest's copy is not where the executable was compiled.
pub fn source_checkout() -> PathBuf {
    PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into()),
    )
    .join("../..")
}

fn copy_current_contract_fixture(repository: &Path) {
    static INPUTS: std::sync::OnceLock<Vec<(String, Vec<u8>)>> = std::sync::OnceLock::new();
    let inputs = INPUTS.get_or_init(|| {
        struct Source(PathBuf);
        impl seeddesk_contract_source::Source for Source {
            fn read(&self, path: &str) -> std::result::Result<Option<Vec<u8>>, String> {
                match fs::read(self.0.join(path)) {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error.to_string()),
                }
            }
        }
        let root = source_checkout();
        let identity = seeddesk_contract_source::derive(&Source(root.clone())).unwrap();
        assert_eq!(
            seeddesk_core::desktop_contract::ContractKey::from_digest(identity.key),
            seeddesk_desktop_contract::current()
        );
        identity
            .inputs
            .into_iter()
            .map(|path| {
                let bytes = fs::read(root.join(&path)).unwrap();
                (path, bytes)
            })
            .collect()
    });
    for (path, bytes) in inputs {
        let target = repository.join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(target, bytes).unwrap();
    }
}

pub fn turn_on_maintainer_mode(shared_state_directory: &Path) {
    seeddesk_atomic_file::write(
        shared_state_directory.join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME),
        serde_json::to_vec(&serde_json::json!({
            "schema": seeddesk_core::vm_slots::MUTATOR_SETTINGS_SCHEMA,
            "read_only_mounts": [],
            "maintainer_mode": true,
        }))
        .unwrap(),
    )
    .unwrap();
}

pub fn test_repository() -> (TempDir, PathBuf) {
    test_repository_in(short_test_directory())
}

/// [`test_repository`] in `temporary`: for a window whose every frame must
/// be the same in every run (the footage recorder's), a directory of a
/// fixed name in the recording's own, as the paths its chats show name it.
pub fn test_repository_in(temporary: TempDir) -> (TempDir, PathBuf) {
    let _setup_permit = test_repository_setup_permit();
    let repository = temporary.path().join(TEST_REPOSITORY_NAME);
    fs::create_dir_all(repository.join("src/bin")).unwrap();
    fs::create_dir_all(repository.join("crates/seeddesk-desktop/src")).unwrap();
    fs::create_dir_all(repository.join("crates/seeddesk-workflow/src/bin")).unwrap();
    fs::create_dir_all(repository.join("tests/vm")).unwrap();
    run_git(
        temporary.path(),
        &["init", "-q", "-b", "main", TEST_REPOSITORY_NAME],
    );
    run_git(&repository, &["config", "user.name", "Mutator Test"]);
    run_git(
        &repository,
        &["config", "user.email", "mutator@example.invalid"],
    );
    seeddesk_atomic_file::write(
        repository.join(".gitignore"),
        "/tests/vm/cache/\ntarget\n/apps/*/target/\n.artifacts\nignored-input\n.claude/settings.local.json\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        repository.join("crates/seeddesk-desktop/src/main.rs"),
        "fn main() {}\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        repository.join("src/desktop_protocol.rs"),
        format!(
            "pub const DESKTOP_API_VERSION: u32 = {DESKTOP_API_VERSION};\n\
             pub const DESKTOP_STATE_SCHEMA: u32 = {DESKTOP_STATE_SCHEMA};\n"
        ),
    )
    .unwrap();
    seeddesk_atomic_file::write(repository.join("src/compositor.rs"), "// stable broker\n")
        .unwrap();
    // Mirrors the real crate layout (broker->compositor, controller->handshake, daemon, shared
    // root/manifests) because the preview classifier traces what standing processes are built from.
    seeddesk_atomic_file::write(
        repository.join("src/bin/seeddesk.rs"),
        "fn main() { seeddesk::compositor::run() }\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        repository.join("src/bin/seeddeskctl.rs"),
        "fn main() { seeddesk::desktop_protocol::check() }\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        repository.join("src/bin/seeddesk-merge-manager.rs"),
        "fn main() {}\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(
        repository.join("src/lib.rs"),
        "pub mod compositor;\npub mod desktop_protocol;\npub mod notepad;\n",
    )
    .unwrap();
    // A module the crate declares and nothing standing reaches, so that
    // the fixture can tell "previewable" from "merely unlisted".
    seeddesk_atomic_file::write(repository.join("src/notepad.rs"), "// application\n").unwrap();
    seeddesk_atomic_file::write(
        repository.join("Cargo.toml"),
        "[package]\nname = \"seeddesk\"\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(repository.join("Cargo.lock"), "# lock\n").unwrap();
    seeddesk_atomic_file::write(repository.join("build.rs"), "fn main() {}\n").unwrap();
    copy_current_contract_fixture(&repository);
    run_git(&repository, &["add", "."]);
    run_git(&repository, &["commit", "-q", "-m", "initial"]);
    (temporary, repository)
}

/// Rewrites canonical history, replays each carried worktree onto the new commit, and prunes the
/// old commit so Git deletes it; returns (before_oid, after_oid).
pub fn rewrite_canonical_history(repository: &Path, carried: &[&Path]) -> (String, String) {
    let head = || {
        crate::checkout_git_stdout(
            repository,
            &["rev-parse", "HEAD"],
            "read the fixture's HEAD",
        )
        .unwrap()
        .trim()
        .to_owned()
    };
    let old = head();
    run_git(
        repository,
        &["commit", "-q", "--amend", "-m", "initial, rewritten"],
    );
    let new = head();
    assert_ne!(old, new, "the rewrite kept the commit id");
    for worktree in carried {
        run_git(worktree, &["rebase", "-q", "--onto", &new, &old]);
        run_git(worktree, &["update-ref", "-d", "ORIG_HEAD"]);
    }
    run_git(
        repository,
        &[
            "reflog",
            "expire",
            "--expire=now",
            "--expire-unreachable=now",
            "--all",
        ],
    );
    run_git(repository, &["gc", "-q", "--prune=now"]);
    let expression = format!("{old}^{{commit}}");
    let lookup = std::process::Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["rev-parse", "--verify", "--quiet", &expression])
        .output()
        .unwrap();
    assert!(
        !lookup.status.success(),
        "the rewritten-away commit {old} is still in the repository"
    );
    (old, new)
}

/// Deliberately separate from test_repository so fresh fixtures start without shared SeedDesk state
/// (asserted by unmanaged-repo, crash-init, and mount-attack tests).
/// Seeds the settings file directly rather than opening the production store to avoid two sandboxed
/// Git probes per caller.
pub fn enable_test_providers(repository: &Path) {
    let state = shared_seeddesk_state_directory(&repository.join(".git")).unwrap();
    let settings = state.join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
    seeddesk_atomic_file::write(
        &settings,
        serde_json::to_vec(&serde_json::json!({
            "schema": MUTATOR_SETTINGS_SCHEMA,
            "enabled_providers": Backend::ALL,
            "read_only_mounts": [],
        }))
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(settings, fs::Permissions::from_mode(0o600)).unwrap();
}

pub fn test_repository_with_providers() -> (TempDir, PathBuf) {
    let (temporary, repository) = test_repository();
    enable_test_providers(&repository);
    (temporary, repository)
}

pub fn write_test_release_outputs_at(artifact_directory: &Path) {
    fs::create_dir_all(artifact_directory).unwrap();
    for (name, contents) in [
        (
            seeddesk_ui::text_layout::fonts::CJK_ASSET,
            b"CJK font".as_slice(),
        ),
        (
            seeddesk_ui::text_layout::fonts::LOCALE_CATALOGS_ASSET,
            b"{}".as_slice(),
        ),
        ("Xwayland", b"xserver".as_slice()),
        ("sdscheduler", b"sdscheduler".as_slice()),
        ("seeddesk", b"compositor".as_slice()),
        ("seeddeskctl", b"controller".as_slice()),
        ("seeddesk-desktop", b"desktop".as_slice()),
        ("seeddesk-renderer", b"renderer".as_slice()),
        ("seeddesk-mutator", b"mutator".as_slice()),
        ("seeddesk-merge-manager", b"manager".as_slice()),
        ("seeddesk-app-catalog", b"catalog".as_slice()),
        ("seeddesk-recorder", b"recorder".as_slice()),
        ("seeddesk_vm_wayland_probe", b"wayland probe".as_slice()),
        ("seeddesk_vm_shutdown_probe", b"shutdown probe".as_slice()),
        ("seeddesk-app-future", b"future".as_slice()),
    ] {
        let path = artifact_directory.join(name);
        if !path.exists() {
            seeddesk_atomic_file::write(&path, contents).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
}

pub fn write_test_release_outputs(workspace: &ChatWorkspace) {
    write_test_release_outputs_at(&workspace.path.join("target/release"));
}

pub fn test_candidate_id_for_release_outputs(artifact_directory: &Path) -> String {
    let protected = ProtectedArtifactDirectory::new().unwrap();
    for (name, source) in release_output_paths(artifact_directory).unwrap() {
        protected.store(&name, &source).unwrap();
    }
    expected_candidate_id(&protected).unwrap()
}

pub fn write_test_protected_build(workspace: &ChatWorkspace, head_oid: &str) -> BuildReceipt {
    write_test_release_outputs(workspace);
    let receipt = BuildReceipt::gated(
        head_oid,
        chat_preview_scope(workspace)
            .expect("classify the test build's preview")
            .gate_selection()
            .expect("name the test build's preview")
            .into_gate_scope()
            .expect("a test build's preview is not documentation"),
    );
    let protected = ProtectedArtifactDirectory::create(workspace.build_proof_path.clone())
        .expect("create durable proof");
    for (name, path) in release_output_paths(&workspace.path.join("target/release")).unwrap() {
        protected.store(&name, &path).unwrap();
    }
    persist_protected_build(&protected, &receipt).unwrap();
    drop(protected);
    receipt
}

pub fn write_test_vm_lab_bundle(workspace: &ChatWorkspace, head_oid: &str) -> VmLabReceipt {
    write_test_vm_lab_bundle_with(workspace, head_oid, true)
}

/// A diagnostic bundle with the fault-instrumented twins a complete
/// runtime freezes, or without them, as one composed over the copied
/// canonical runtime is.
pub fn write_test_vm_lab_bundle_with(
    workspace: &ChatWorkspace,
    head_oid: &str,
    fault_twins: bool,
) -> VmLabReceipt {
    write_test_release_outputs(workspace);
    for name in vm_controller::REQUIRED_FAULT_ARTIFACTS {
        let path = workspace.path.join("target/release").join(name);
        if fault_twins {
            seeddesk_atomic_file::write(&path, format!("fault artifact {name}")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    let protected = ProtectedArtifactDirectory::create(workspace.vm_lab_path.clone())
        .expect("create diagnostic VM lab bundle");
    for (name, path) in release_output_paths(&workspace.path.join("target/release")).unwrap() {
        protected.store(&name, &path).unwrap();
    }
    let receipt = VmLabReceipt {
        head_oid: head_oid.to_owned(),
        accepted: false,
    };
    persist_vm_lab_bundle(&protected, &receipt).unwrap();
    drop(protected);
    receipt
}

pub fn chat_branch_directories(repository: &Path, branch: &str) -> (PathBuf, PathBuf) {
    let git_directory = repository.join(".git");
    let reference = git_directory.join("refs/heads").join(branch);
    let reflog = git_directory.join("logs/refs/heads").join(branch);
    (
        reference.parent().unwrap().to_owned(),
        reflog.parent().unwrap().to_owned(),
    )
}

pub fn commit_file(checkout: &Path, path: &str, contents: &str, message: &str) {
    seeddesk_atomic_file::write(checkout.join(path), contents).unwrap();
    run_git(checkout, &["add", path]);
    run_git(checkout, &["commit", "-q", "-m", message]);
}

pub fn canonical_described() -> String {
    MergeSource::Canonical.describe("main")
}

pub fn test_activity_stream(
    stream_id: &str,
    first_sequence: u64,
    texts: &[&str],
) -> ActivityStream {
    use seeddesk_workflow::merge_manager_protocol::ActivityLine;

    ActivityStream {
        stream_id: stream_id.to_owned(),
        source: ActivitySource::Validation {
            oid: "a".repeat(40),
            attempt: 2,
            stage: "validation gate".to_owned(),
        },
        output_path: PathBuf::from("/logs/validation.log"),
        started_unix_ms: 1_725_000_000_000,
        finished: false,
        lines: texts
            .iter()
            .enumerate()
            .map(|(offset, text)| ActivityLine {
                sequence: first_sequence + u64::try_from(offset).unwrap(),
                timestamp_unix_ms: 1_725_000_000_100 + u64::try_from(offset).unwrap() * 10,
                text: (*text).to_owned(),
            })
            .collect(),
    }
}

pub fn test_phase_change(event_id: u64, timestamp_unix_ms: u64, to: ManagerPhase) -> ManagerEvent {
    ManagerEvent {
        event_id,
        timestamp_unix_ms,
        kind: ManagerEventKind::PhaseChanged {
            from: Box::new(ManagerPhase::Idle),
            to: Box::new(to),
        },
    }
}

pub fn test_working_phase() -> ManagerPhase {
    ManagerPhase::Validating {
        oid: "a".repeat(40),
        attempt: 2,
        started_unix_ms: 1_725_000_000_000,
        output_path: PathBuf::from("/logs/validation.log"),
        failures_since_merge: 0,
    }
}

pub fn test_repairing_phase() -> ManagerPhase {
    ManagerPhase::RepairingInChat {
        repositories: Vec::new(),
        operation_id: "repair-1".to_owned(),
        operation: seeddesk_workflow::merge_manager_protocol::GitOperationKind::ValidationFailure,
        proposal_id: None,
        base_oid: "a".repeat(40),
        incoming_oid: None,
        validation_output_path: Some(PathBuf::from("/logs/validation.log")),
        model: RepairModel::ClaudeOpus,
        attempt: 2,
        instruction_id: Some("550e8400-e29b-41d4-a716-446655440000".to_owned()),
        notice: None,
        repair_chat: None,
    }
}

/// Lists non-zombie members of process_group via /proc/{pid}/stat instead of signal 0.
/// Killed descendants remain zombies answering signal 0 until the test supervisor reaps them, which
/// would stall group-empty waits on reaper scheduling.
pub fn live_process_group_members(process_group: i32) -> Vec<i32> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            // The command name can hold spaces and parentheses, so the
            // state, parent, and group follow the last closing one.
            let (_, after_command) = stat.rsplit_once(')')?;
            let mut fields = after_command.split_whitespace();
            let state = fields.next()?;
            let _parent = fields.next()?;
            let group = fields.next()?.parse::<i32>().ok()?;
            (group == process_group && !matches!(state, "Z" | "X")).then_some(pid)
        })
        .collect()
}

/// Whether a process this test does not own still runs. One that was
/// reparented and reaped, or is only waiting to be, is gone.
pub fn foreign_process_runs(pid: i32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((_, after_command)) = stat.rsplit_once(')') else {
        return false;
    };
    !matches!(
        after_command.split_whitespace().next(),
        None | Some("Z") | Some("X")
    )
}

#[cfg(test)]
pub fn wait_until_gone(pid: i32) -> bool {
    let deadline = test_deadline(Duration::from_secs(10));
    // A process that ended is gone however slowly it is reaped; its pidfd
    // says so the moment it ends.
    if let Ok(Some(process)) = seeddesk_wait::Process::pin(u32::try_from(pid).unwrap_or(0)) {
        let _ = process.wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline));
    }
    !foreign_process_runs(pid)
}

pub fn test_png_kind() -> ClipboardImageKind {
    ClipboardImageKind {
        mime_type: "image/png",
        extension: "png",
        signature: b"\x89PNG\r\n\x1a\n",
    }
}

pub fn durable_test_draft(text: &str, caret: usize, anchor: usize) -> DurableChatDraft {
    DurableChatDraft {
        personal_opening: false,
        provisional: None,
        editor: crate::DurableEditorDraft {
            text: text.to_owned(),
            caret,
            anchor,
            pictures: Vec::new(),
            stages: Vec::new(),
        },
        pending_submit: None,
    }
}

/// A 16x8 truecolor picture whose rows are unfiltered and whose data
/// zlib coded with a dynamic Huffman block, which is what every ordinary
/// application writes.
pub const SCREEN_PNG: &[u8] = b"\
    \x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\
    \x52\x00\x00\x00\x10\x00\x00\x00\x08\x08\x02\x00\x00\x00\x7f\
    \x14\xe8\xc0\x00\x00\x01\x56\x49\x44\x41\x54\x78\xda\x0d\xcf\
    \xe9\x8b\x4f\x51\x00\x87\xf1\x53\x37\xb7\x2e\xdf\x3a\xba\x39\
    \xba\xe3\xd4\x19\x27\x87\x9b\xc3\x6f\x50\x8c\x66\x28\x4b\x96\
    \xb2\x64\x29\x4c\x96\xb2\x64\x46\x61\xb2\x94\x21\x4b\x59\xb2\
    \x94\x25\x4b\x59\xb2\x94\x25\x4b\xa1\xf0\x82\x17\xbc\xf1\xc6\
    \xdf\xf4\xbc\x72\xff\x80\x4f\x4f\x8f\x31\x46\x53\x0a\xa6\x97\
    \xc4\x8a\xf9\x62\xa9\xd5\xea\x9a\xcd\x8e\x91\x86\x43\x9e\xf1\
    \xa0\x73\x91\x6b\x89\x7b\x2d\xcf\x32\xef\x7a\x32\x93\x0c\x53\
    \x0b\x7c\xc9\x9c\x8a\x45\xd2\x72\xcb\xfa\x9a\xed\x8e\x7d\x0d\
    \x47\xbc\x4e\x07\x2e\x45\x6e\x25\x1e\xb5\xbc\xca\xfa\xd4\xc3\
    \x4c\x36\xb8\x82\x99\x25\xf3\x2a\x0d\x8a\x55\x96\x4d\x35\xbb\
    \x1c\x07\x1b\x1d\xf7\x9c\x0d\x5c\x8d\xdc\x4d\x3c\x6d\xf5\x36\
    \xf3\xb5\x03\xd6\x30\xa3\x60\x76\xa9\x85\x15\xcb\xc4\x3a\xcb\
    \xb6\x9a\xbd\x4e\x63\x0d\xa7\x3c\x17\x03\x37\x23\x0f\x93\x5e\
    \xb6\x7c\xcc\xfc\xe8\xc0\x34\x43\x7f\xa1\x5c\xb2\xa4\x62\xa5\
    \xd8\x68\xd9\x59\xeb\x80\xe3\x58\xc3\x84\xe7\x4a\xe0\x4e\xd4\
    \x93\xc4\x9b\x96\x2f\x99\x5f\x1d\xe8\x33\x4a\x05\x0b\x4a\x86\
    \x2b\xd6\x8a\xad\x56\x7b\x6a\x46\x1d\x27\x1b\x2e\x78\x6e\x04\
    \x3d\x88\xbc\x48\x7c\x68\xf9\x9e\xf9\xd3\x4d\x07\xc3\xdc\x82\
    \xc5\x25\x2b\x2a\x36\x48\x3b\x2c\xfb\x6b\x8e\x3a\xce\x34\x5c\
    \xf6\xba\x1d\x78\x1c\x79\x9d\xf8\xdc\xf2\x33\xeb\x6f\x57\x98\
    \x65\x18\x28\x18\x2a\x59\x53\x69\x8b\xd8\x6d\x39\x5c\x73\xc2\
    \x71\xbe\xd1\x75\xcf\xfd\xc0\xf3\xc8\xfb\xc4\xb7\x56\xbf\x33\
    \xff\x7a\xfc\x07\x61\x3d\xa2\x15\xb1\xee\x6d\x27\x00\x00\x00\
    \x00\x49\x45\x4e\x44\xae\x42\x60\x82\
";

pub fn png_kind() -> &'static ClipboardImageKind {
    CLIPBOARD_IMAGE_KINDS
        .iter()
        .find(|kind| kind.mime_type == "image/png")
        .unwrap()
}

pub fn picture(mark: char, path: &str, width: i32, height: i32) -> DraftPicture {
    DraftPicture {
        mark,
        widget: None,
        chat: None,
        wishlist: None,
        path: PathBuf::from(path),
        video: false,
        width,
        height,
        image: Thumbnail::new(1, 1, vec![0, 0, 0]),
    }
}

pub fn pointed_widget(label: &str) -> WidgetSelection {
    WidgetSelection {
        inspection: seeddesk_core::widget_inspection::WidgetInspection {
            application_id: "org.seeddesk.Mutator".to_owned(),
            build_id: "abc123".to_owned(),
            desktop_ancestors: 0,
            nodes: vec![WidgetNode {
                label: label.to_owned(),
                role: "button".to_owned(),
                interactive: true,
                sources: vec![WidgetSource {
                    build_id: "deadbeef".to_owned(),
                    file: "crates/seeddesk-mutator/src/main.rs".to_owned(),
                    line: 1,
                    column: 1,
                    purpose: WidgetSourcePurpose::Draw,
                }],
                region: WidgetRegion::logical(WidgetRect {
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 10,
                }),
            }],
        },
        window: None,
        selected: 0,
    }
}

pub fn attached_picture(root: &Path, leaf: &str) -> PathBuf {
    let directory = root
        .join(CHAT_ATTACHMENT_DIRECTORY_NAME)
        .join("0123456789abcdef0123456789abcdef");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join(leaf);
    let mut rgba = Vec::new();
    for y in 0..40u32 {
        for x in 0..80u32 {
            rgba.extend_from_slice(&[(x * 3) as u8, (y * 6) as u8, 90, 255]);
        }
    }
    seeddesk_atomic_file::write(
        &path,
        seeddesk_core::png::encode_rgba(80, 40, &rgba).unwrap(),
    )
    .unwrap();
    path
}

pub const SENT_AT: u64 = 1_785_679_930_500;

pub fn test_mcp_bridge() -> vm_bridge::McpBridgeDeclaration {
    vm_bridge::McpBridgeDeclaration::new(
        Path::new("/w/.git/b-client"),
        Path::new("/w/.git/v.sock"),
        "0123456789abcdef0123456789abcdef",
        Path::new("/w/.git/p.sock"),
        "abcdef0123456789abcdef0123456789",
        AgentModel::CodexSol,
        ToolRoles::default(),
    )
}

/// One `result` message, carrying the running dollar total the CLI reports
/// for the process it comes from.
pub fn claude_result(total_cost_usd: f64) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "total_cost_usd": total_cost_usd
    })
}

/// One Claude call's `usage` object, in the shape the CLI streams it: its
/// uncached input, its output so far, its cache reads, and its cache
/// writes kept for five minutes and for an hour.
pub fn claude_usage(
    input: u64,
    output: u64,
    cache_read: u64,
    five_minute_writes: u64,
    hour_writes: u64,
) -> Value {
    json!({
        "input_tokens": input,
        "output_tokens": output,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": five_minute_writes + hour_writes,
        "cache_creation": {
            "ephemeral_5m_input_tokens": five_minute_writes,
            "ephemeral_1h_input_tokens": hour_writes
        },
        "server_tool_use": {"web_search_requests": 0, "web_fetch_requests": 0},
        "service_tier": "standard",
        "inference_geo": "not_available",
        "speed": "standard"
    })
}

/// One `assistant` message of the Opus 5 call `message_id`, which the CLI
/// sends for every content block the call completes, each carrying the
/// call's whole usage as it stood then.
pub fn claude_call(message_id: &str, usage: Value) -> Value {
    json!({
        "type": "assistant",
        "message": {
            "id": message_id,
            "model": "claude-opus-5",
            "content": [{"type": "thinking", "thinking": "working"}],
            "usage": usage
        }
    })
}

/// The wall clock this window would draw for an instant, which is the
/// reader's own timezone and therefore not a constant.
pub fn clock_of(unix_ms: u64) -> String {
    local_broken_down_time(unix_ms)
        .as_ref()
        .map(civil_clock_label)
        .expect("the timezone database can name this instant")
}

pub fn queued(item: &str, text: &str) -> QueuedMessage {
    QueuedMessage {
        item: item.to_owned(),
        text: text.to_owned(),
    }
}

pub fn test_chat_store() -> (TempDir, ChatStore) {
    test_chat_store_in(short_test_directory())
}

pub fn test_chat_store_in(temporary: TempDir) -> (TempDir, ChatStore) {
    let shared_state_directory = temporary.path().join("seeddesk");
    fs::create_dir(&shared_state_directory).unwrap();
    let directory = shared_state_directory.join(CHAT_STORE_DIRECTORY_NAME);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let store = ChatStore {
        directory,
        shared_state_directory,
        stage_janitor: Arc::new(Mutex::new(ChatStageJanitorState::default())),
        chat_discovery: Arc::new(Mutex::new(ChatDiscoveryScanState::default())),
        sidecar_durability: Arc::new(Mutex::new(SidecarDurabilityState::default())),
        chat_changes: Arc::new(Mutex::new(ChatChangeNoticeState::default())),
        pending_chat_publications: Arc::new(Mutex::new(BTreeMap::new())),
    };
    (temporary, store)
}

pub fn independently_reopened_chat_store(store: &ChatStore) -> ChatStore {
    ChatStore {
        directory: store.directory.clone(),
        shared_state_directory: store.shared_state_directory.clone(),
        stage_janitor: Arc::new(Mutex::new(ChatStageJanitorState::default())),
        chat_discovery: Arc::new(Mutex::new(ChatDiscoveryScanState::default())),
        sidecar_durability: Arc::new(Mutex::new(SidecarDurabilityState::default())),
        chat_changes: Arc::new(Mutex::new(ChatChangeNoticeState::default())),
        pending_chat_publications: Arc::new(Mutex::new(BTreeMap::new())),
    }
}

pub fn test_host_descriptor(
    identity: &str,
    ipc_socket_name: &str,
    host_pid: u32,
) -> GuardianHostedChatDescriptor {
    GuardianHostedChatDescriptor {
        identity: identity.to_owned(),
        guardian_epoch: "11111111-2222-4333-8444-555555555555".to_owned(),
        host_nonce: "0123456789abcdef0123456789abcdef".to_owned(),
        ipc_socket_name: ipc_socket_name.to_owned(),
        host_pid,
    }
}

pub fn test_created_record_for_agent(
    uuid: &str,
    created_unix_ms: u64,
    agent: ChatAgent,
) -> TranscriptRecord {
    TranscriptRecord::Created {
        schema: CHAT_LOG_SCHEMA,
        uuid: uuid.to_owned(),
        chat: 1,
        agent: Some(agent),
        backend: None,
        model: None,
        branch: format!("mutator/{uuid}/chat-1"),
        worktree: PathBuf::from("/worktrees/chat-1"),
        base_branch: "main".to_owned(),
        base_oid: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        workspace_deferred: false,
        worktrees_on_demand: false,
        created_unix_ms,
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    }
}

pub fn test_created_record(uuid: &str, created_unix_ms: u64) -> TranscriptRecord {
    test_created_record_for_agent(
        uuid,
        created_unix_ms,
        ChatAgent::chosen(AgentModel::CodexSol),
    )
}

pub fn test_hosted_mixed_chat(chat_id: u64) -> (TempDir, HostedChat, ConversationCore) {
    let (temporary, repository) = test_repository_with_providers();
    let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let recorder = store
        .create_recorder(&TranscriptRecord::Created {
            schema: CHAT_LOG_SCHEMA,
            uuid: workspace.identity.clone(),
            chat: chat_id,
            agent: Some(ChatAgent::Mixed),
            backend: None,
            model: None,
            branch: workspace.branch.clone(),
            worktree: workspace.path.clone(),
            base_branch: workspace.base_branch.clone(),
            base_oid: workspace.base_oid.clone(),
            workspace_deferred: false,
            worktrees_on_demand: false,
            created_unix_ms: 1,
            repair: None,
            duplicated_from: None,
            duplicated_messages: None,
            duplicate_request_id: None,
        })
        .unwrap();
    let claim = store
        .claim_chat_ownership(
            &workspace.identity,
            CrossProcessLockPurpose::ChatOwnershipHost,
        )
        .unwrap()
        .expect("claim hosted test chat");
    let session = ChatSession::open(
        chat_id,
        ChatAgent::Mixed,
        workspace,
        ChatOwnership {
            store,
            _claim: claim,
        },
    )
    .unwrap();
    let mut chat = ConversationCore::new(ChatAgent::Mixed);
    chat.recorder = Some(recorder);
    (temporary, HostedChat::new(session), chat)
}

pub fn test_hosted_single_chat(chat_id: u64) -> (TempDir, HostedChat, ConversationCore) {
    test_hosted_single_chat_for(chat_id, AgentModel::ClaudeOpus)
}

pub fn test_hosted_single_chat_for(
    chat_id: u64,
    model: AgentModel,
) -> (TempDir, HostedChat, ConversationCore) {
    test_hosted_single_chat_with_workspace(chat_id, model, |repository| {
        ChatWorkspace::create(repository, chat_id)
    })
}

pub fn test_hosted_single_chat_in_workspace(
    chat_id: u64,
) -> (TempDir, HostedChat, ConversationCore) {
    test_hosted_single_chat_with_workspace(chat_id, AgentModel::ClaudeOpus, |repository| {
        let head = existing_commit(repository, "HEAD")?.context("fixture has a commit")?;
        let base_branch = checkout_git_stdout(
            repository,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            "read the fixture's base branch",
        )?
        .trim()
        .to_owned();
        let workspace = ChatWorkspace::create_workspace_with_identity(
            repository,
            chat_id,
            &uuid::Uuid::new_v4().simple().to_string(),
            &base_branch,
            &head,
            None,
        )?;
        workspace.open_worktree_at(&head, &base_branch, &head)
    })
}

fn test_hosted_single_chat_with_workspace(
    chat_id: u64,
    model: AgentModel,
    workspace: impl FnOnce(&Path) -> anyhow::Result<ChatWorkspace>,
) -> (TempDir, HostedChat, ConversationCore) {
    let (temporary, repository) = test_repository_with_providers();
    let workspace = workspace(&repository).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let agent = ChatAgent::chosen(model);
    for record in workspace.created_worktree_records().unwrap() {
        store
            .write_chat_worktree(&workspace.identity, &record)
            .unwrap();
    }
    let recorder = store
        .create_recorder(&TranscriptRecord::Created {
            schema: CHAT_LOG_SCHEMA,
            uuid: workspace.identity.clone(),
            chat: chat_id,
            agent: Some(agent),
            backend: None,
            model: None,
            branch: workspace.branch.clone(),
            worktree: workspace.directory.clone(),
            base_branch: workspace.base_branch.clone(),
            base_oid: workspace.base_oid.clone(),
            workspace_deferred: false,
            worktrees_on_demand: workspace.layout == crate::WorkspaceLayout::Workspace,
            created_unix_ms: 1,
            repair: None,
            duplicated_from: None,
            duplicated_messages: None,
            duplicate_request_id: None,
        })
        .unwrap();
    let claim = store
        .claim_chat_ownership(
            &workspace.identity,
            CrossProcessLockPurpose::ChatOwnershipHost,
        )
        .unwrap()
        .expect("claim hosted single-agent test chat");
    let session = ChatSession::open(
        chat_id,
        agent,
        workspace,
        ChatOwnership {
            store,
            _claim: claim,
        },
    )
    .unwrap();
    let mut chat = ConversationCore::new(agent);
    chat.recorder = Some(recorder);
    (temporary, HostedChat::new(session), chat)
}

pub fn test_chat_host_runtime(
    host: HostedChat,
    chat: impl Into<ConversationCore>,
    epoch: &str,
    nonce: &str,
    ipc_name: &str,
) -> ChatHostRuntime {
    let store = host.session.ownership.store.clone();
    let identity = host.session.workspace.identity.clone();
    let ipc = ChatHostIpcServer::start(
        &store,
        ipc_name,
        epoch,
        nonce,
        Arc::clone(host.session.build_broker.vm_gateway()),
    )
    .unwrap();
    let owner = GuardianHostedChatDescriptor {
        identity: identity.clone(),
        guardian_epoch: epoch.to_owned(),
        host_nonce: nonce.to_owned(),
        ipc_socket_name: ipc_name.to_owned(),
        host_pid: std::process::id(),
    };
    store.write_owner_host(&identity, &owner, true).unwrap();
    store.ensure_sidecars_durable().unwrap();
    let global_slot = claim_global_chat_host_slot(&store).unwrap();
    let (workspace_observation_sender, workspace_observation_receiver) = mpsc::sync_channel(1);
    let (automatic_sync_sender, automatic_sync_receiver) = mpsc::sync_channel(1);
    let (preview_probe_sender, preview_probe_receiver) = mpsc::channel();
    let (vm_event_sender, vm_events) = mpsc::channel();
    let (vm_lifecycle_sender, vm_lifecycle_requests) = mpsc::sync_channel(2);
    let vm_state_directory =
        vm_controller::vm_state_directory(&host.session.workspace.private_state_directory).unwrap();
    let usage_store = UsageStore::open(&host.session.workspace.canonical_root).unwrap();
    let quarantine_snapshot = crate::quarantine::QuarantineSnapshotCache::open(
        &store,
        &host.session.workspace.canonical_root,
        &identity,
    );
    ChatHostRuntime {
        published_projection: None,
        last_tick_started: seeddesk_core::clock::behaviour(),
        // Not ticked yet, at a fixed time: a test's deadlines are fixed
        // too (already past, or never reached), and its first tick reads
        // the time the product reads.
        last_tick_wall_unix_ms: 0,
        hunt_authority_veto: false,
        _global_slot: global_slot,
        _process_presence: None,
        host,
        core: chat.into(),
        executables: AgentExecutables {
            codex: PathBuf::from("/bin/false"),
            claude: PathBuf::from("/bin/false"),
            gemini: PathBuf::from("/bin/false"),
            pi: PathBuf::from("/bin/false"),
            rediscover: false,
        },
        usage_store,
        trusted_controller: PathBuf::from("/bin/false"),
        guardian_epoch: epoch.to_owned(),
        resuming_stored_chat: true,
        merge_only_host: false,
        scripted_first_turn: None,
        scripted_reconciliation: Default::default(),
        fleet_observation: None,
        quarantine_snapshot,
        #[cfg(test)]
        fleet_models_completion: None,
        revision: 41,
        wire_receipts: ChatHostWireReceipts::default(),
        owner,
        ipc,
        handover_preparation: None,
        retarget_preparation: None,
        shutdown_requested_at: None,
        shutdown_finalized: false,
        owner_release_retry: OwnerReleaseRetry::default(),
        provider_recovery_retry: HostProviderRecoveryRetry::default(),
        restart_notice_retry: HostProviderRecoveryRetry::default(),
        checkout_watch: Default::default(),
        keep_going: Default::default(),
        provider_queue_recovery_needed: false,
        transcript_durability_frozen: false,
        transcript_recovery_retry: HostTranscriptRecoveryRetry::default(),
        workspace_observation_sender,
        workspace_observation_receiver,
        workspace_observation_pending: None,
        next_workspace_observation_serial: 1,
        done_landing_checked: false,
        refresh_before_dispatch: false,
        background_quiescence: None,
        automatic_sync_sender,
        automatic_sync_receiver,
        automatic_sync_pending: None,
        automatic_sync_requested: false,
        merge_accepted_revision: None,
        merge_indicator_observed: false,
        merge_indicator: None,
        next_usage_limit_check: seeddesk_core::clock::behaviour(),
        usage_resume_diagnostic: None,
        next_automatic_sync_attempt: seeddesk_core::clock::behaviour(),
        next_workspace_refresh: seeddesk_core::clock::behaviour() + Duration::from_secs(60),
        asset_repository_list: AssetRepositoryListFollow::new(),
        preview_probe_sender,
        preview_probe_receiver,
        preview_probe_pending: None,
        next_preview_liveness_check: seeddesk_core::clock::behaviour() + Duration::from_secs(60),
        pending_diagnostic: None,
        denied_diagnostic_turn: None,
        pending_soak: None,
        flake_gate: None,
        flake_gate_polled: seeddesk_core::clock::behaviour(),
        flake_gate_notice: None,
        flake_replan: Default::default(),
        provider_account: None,
        pending_prepared_chat: None,
        suspension: Default::default(),
        question_routing: Default::default(),
        pending_parent_messages: Vec::new(),
        offered_parent_messages: Vec::new(),
        question_routing_problem: None,
        wakes: Default::default(),
        question_rest: Default::default(),
        next_children_poll: seeddesk_core::clock::behaviour(),
        children_retry: false,
        child_integration: Default::default(),
        child_index: Default::default(),
        observation_inputs: crate::host::runtime::ObservationInputs::unwatched(),
        prepared_chat_problem: None,
        diagnostic_problem: None,
        restart_notice: None,
        vm: vm_lease::VmLeaseManager::new(),
        vm_worker: None,
        vm_event_sender,
        vm_events,
        vm_lifecycle_sender,
        vm_lifecycle_requests,
        vm_boot_after_stop: None,
        vm_artifact_guard: None,
        vm_state_directory,
        vm_archive_dirty: true,
        vm_published_revision: None,
    }
}

pub fn test_host_request(request_id: &str, command: HostCommand) -> HostCommandRequest {
    HostCommandRequest {
        personal_takeover: None,
        request_id: request_id.to_owned(),
        // Never reached: whether a fixture outlives a deadline on the
        // machine's clock is load's, which decides no test. Explicit expiry
        // tests set their own deadline, one already past.
        deadline_unix_ms: u64::MAX,
        durable_item: None,
        command,
    }
}

pub fn test_chat_host_wire_request(
    request_id: &str,
    guardian_epoch: &str,
    host_nonce: &str,
    command: ChatHostWireCommand,
) -> ChatHostWireRequest {
    // Uses u64::MAX so slow Git work on a loaded gate cannot flake outcome tests; the connection
    // still bounds reply waits via its duplicate limit, and expiry tests set an already-past
    // deadline.
    ChatHostWireRequest {
        personal_takeover: None,
        version: CHAT_HOST_PROTOCOL_VERSION,
        guardian_epoch: guardian_epoch.to_owned(),
        host_nonce: host_nonce.to_owned(),
        request_id: request_id.to_owned(),
        deadline_unix_ms: u64::MAX,
        command,
    }
}

pub fn install_test_prepared_chat_request(
    runtime: &mut ChatHostRuntime,
    request_id: &str,
    requested_agent: ChatAgent,
    opening: &str,
    requester_paused: bool,
    wait_deadline_unix_ms: Option<u64>,
    reply: SyncSender<PrepareChatPortalDecision>,
) -> DurablePreparedChatRequest {
    install_test_prepared_chat_request_with_fleet(
        runtime,
        request_id,
        requested_agent,
        PreparedFleet::default(),
        opening,
        requester_paused,
        wait_deadline_unix_ms,
        reply,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn install_test_prepared_chat_request_with_fleet(
    runtime: &mut ChatHostRuntime,
    request_id: &str,
    requested_agent: ChatAgent,
    requested_fleet: PreparedFleet,
    opening: &str,
    requester_paused: bool,
    wait_deadline_unix_ms: Option<u64>,
    reply: SyncSender<PrepareChatPortalDecision>,
) -> DurablePreparedChatRequest {
    install_test_prepared_chat_request_with_launches(
        runtime,
        request_id,
        vec![PreparedChatLaunch {
            agent: requested_agent,
            fleet: requested_fleet,
            opening: opening.to_owned(),
        }],
        requester_paused,
        wait_deadline_unix_ms,
        reply,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn install_test_prepared_chat_request_with_launches(
    runtime: &mut ChatHostRuntime,
    request_id: &str,
    launches: Vec<PreparedChatLaunch>,
    requester_paused: bool,
    wait_deadline_unix_ms: Option<u64>,
    reply: SyncSender<PrepareChatPortalDecision>,
) -> DurablePreparedChatRequest {
    validate_prepared_chat_launches(&launches).unwrap();
    let (first, additional_launches) = launches.split_first().unwrap();
    let source_model = match runtime.core.agent {
        ChatAgent::Single { model } => model,
        ChatAgent::Mixed => AgentModel::ClaudeOpus,
    };
    let requested_unix_ms = now_unix_ms().saturating_sub(1_000);
    let wait_deadline_unix_ms =
        wait_deadline_unix_ms.unwrap_or_else(|| requested_unix_ms.saturating_add(120_000));
    let source_chat = runtime.host.session.workspace.identity.clone();
    let source_session = AgentSession {
        schema: CHAT_SIDECAR_SCHEMA,
        backend: source_model.recorded_backend(),
        id: match source_model.recorded_backend() {
            RecordedBackend::Claude => claude_session_id(&source_chat).unwrap(),
            RecordedBackend::Codex => "01931ab7-7a90-7ee0-8000-000000000001".to_owned(),
            RecordedBackend::RetiredCursor => "01931ab7-7a90-7ee0-8000-000000000002".to_owned(),
            RecordedBackend::Gemini => "01931ab7-7a90-7ee0-8000-000000000005".to_owned(),
            RecordedBackend::Pi => "01931ab7-7a90-7ee0-8000-000000000006".to_owned(),
        },
    };
    let mut consent = prepared_chat_consent_projection_for_launches(
        request_id.to_owned(),
        first.agent,
        first.fleet.clone(),
        &first.opening,
        additional_launches,
        wait_deadline_unix_ms,
    );
    consent.requester_paused = requester_paused;
    let durable = DurablePreparedChatRequest {
        schema: PREPARE_CHAT_TRANSACTION_SCHEMA,
        request_id: request_id.to_owned(),
        source_chat: source_chat.clone(),
        source_agent: runtime.core.agent,
        source_model,
        source_session,
        source_turn_epoch: 7,
        source_delivery_item: None,
        requested_unix_ms,
        wait_deadline_unix_ms,
        requested_agent: first.agent,
        requested_fleet: first.fleet.clone(),
        opening: first.opening.clone(),
        additional_launches: additional_launches.to_vec(),
        branch_from: None,
        consent,
        state: DurablePreparedChatState::Awaiting { requester_paused },
    };
    let store = &runtime.host.session.ownership.store;
    store
        .write_prepared_chat_request(&source_chat, &durable)
        .unwrap();
    store.ensure_sidecars_durable().unwrap();
    runtime.pending_prepared_chat = Some(PendingPreparedChatConsent {
        durable: durable.clone(),
        reply: Some(reply),
        delivered: Arc::new(AtomicBool::new(false)),
        live_outcome_sent_at: None,
    });
    durable
}

#[allow(clippy::too_many_arguments)]
pub fn install_test_diagnostic_request(
    runtime: &mut ChatHostRuntime,
    request_id: &str,
    reason: &str,
    content: &str,
    requester_paused: bool,
    wait_deadline_unix_ms: Option<u64>,
    reply: SyncSender<DiagnosticPortalDecision>,
) -> DurableDiagnosticRequest {
    let source_model = runtime
        .host
        .session
        .runner
        .as_ref()
        .map(|runner| runner.identity.model)
        .unwrap_or_else(|| match runtime.core.agent {
            ChatAgent::Single { model } => model,
            ChatAgent::Mixed => AgentModel::ClaudeOpus,
        });
    let source_session = runtime
        .host
        .session
        .runner
        .as_ref()
        .and_then(|runner| runner.client.session())
        .unwrap_or_else(|| AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: source_model.recorded_backend(),
            id: match source_model.recorded_backend() {
                RecordedBackend::Claude => {
                    claude_session_id(&runtime.host.session.workspace.identity)
                        .expect("test chat has a Claude session identity")
                }
                RecordedBackend::Codex => "01931ab7-7a90-7ee0-8000-000000000003".to_owned(),
                RecordedBackend::RetiredCursor => "01931ab7-7a90-7ee0-8000-000000000004".to_owned(),
                RecordedBackend::Gemini => "01931ab7-7a90-7ee0-8000-000000000006".to_owned(),
                RecordedBackend::Pi => "01931ab7-7a90-7ee0-8000-000000000007".to_owned(),
            },
        });
    let source_turn_epoch = runtime
        .host
        .session
        .runner
        .as_ref()
        .map_or(7, |runner| runner.turn_epoch);
    let snapshot = freeze_diagnostic_snapshot(
        "systemd journal".to_owned(),
        "the exact requested SeedDesk journal window".to_owned(),
        content.as_bytes().to_vec(),
        DIAGNOSTIC_RAW_MAX_BYTES,
    )
    .unwrap();
    let requested_unix_ms = snapshot.captured_unix_ms;
    let wait_deadline_unix_ms = wait_deadline_unix_ms.unwrap_or_else(|| {
        requested_unix_ms.saturating_add(DIAGNOSTIC_PROVIDER_WAIT_LIFETIME.as_millis() as u64)
    });
    let mut consent = diagnostic_consent_projection(
        request_id.to_owned(),
        reason.to_owned(),
        &snapshot,
        source_model.recorded_backend(),
        source_model,
        source_turn_epoch,
    );
    consent.requester_paused = requester_paused;
    let durable = DurableDiagnosticRequest {
        schema: DIAGNOSTIC_TRANSACTION_SCHEMA,
        request_id: request_id.to_owned(),
        source_chat: runtime.host.session.workspace.identity.clone(),
        source_agent: runtime.core.agent,
        source_model,
        source_session,
        source_turn_epoch,
        source_delivery_item: None,
        requested_unix_ms,
        wait_deadline_unix_ms,
        reason: reason.to_owned(),
        snapshot: snapshot.clone(),
        consent: consent.clone(),
        state: DurableDiagnosticState::Awaiting { requester_paused },
    };
    let store = &runtime.host.session.ownership.store;
    store
        .write_diagnostic_request(&durable.source_chat, &durable)
        .unwrap();
    store.ensure_sidecars_durable().unwrap();
    runtime.pending_diagnostic = Some(PendingDiagnosticConsent {
        wire: consent,
        snapshot: Arc::new(snapshot),
        reply: Some(reply),
        user_attachment: false,
        durable: Some(durable.clone()),
        delivered: Arc::new(AtomicBool::new(false)),
        live_outcome_sent_at: None,
    });
    durable
}

/// A stub guest: one thread that answers whatever the gateway forwards,
/// and the record of every request it was given. That record is what
/// proves a window watching a VM can only ever ask to look at it.
pub fn published_test_vm_gateway(
    reply: vm_bridge::VmPortalReply,
) -> (
    Arc<vm_controller::VmGateway>,
    Arc<Mutex<Vec<vm_bridge::VmToolRequest>>>,
    thread::JoinHandle<()>,
) {
    let gateway = Arc::new(vm_controller::VmGateway::new());
    let (jobs, incoming) = mpsc::sync_channel(4);
    gateway.publish(
        Some((
            vm_lease::VmAuthority {
                epoch: 1,
                incarnation: 1,
            },
            jobs,
        )),
        None,
        None,
        json!({"phase": "ready"}),
    );
    let asked = Arc::new(Mutex::new(Vec::new()));
    let worker_asked = Arc::clone(&asked);
    let worker = thread::spawn(move || {
        while let Ok(job) = incoming.recv() {
            worker_asked.lock().unwrap().push(job.request.clone());
            let _ = job.reply.try_send(reply.clone());
        }
    });
    (gateway, asked, worker)
}

pub fn test_snapshot_response(text: String) -> ChatHostWireResponse {
    ChatHostWireResponse {
        version: CHAT_HOST_PROTOCOL_VERSION,
        request_id: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned()),
        guardian_epoch: "11111111-2222-4333-8444-555555555555".to_owned(),
        revision: 1,
        ok: true,
        retryable: false,
        error: None,
        payload: Some(ChatHostWirePayload::Snapshot {
            snapshot: ChatHostSnapshotWire {
                root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges::default(),
                workspace_app_heads: Vec::new(),
                window_control: None,
                window_badge_answered: None,
                questions: Vec::new(),
                held_questions: Vec::new(),
                child_messages: Vec::new(),
                received_parent_messages: Vec::new(),
                identity: "0123456789abcdef0123456789abcdef".to_owned(),
                host_pid: 1,
                process_roles: Vec::new(),
                revision: 1,
                status: "streaming".to_owned(),
                background_tasks: 0,
                submission_fenced: false,
                live_subordinate_agents: 0,
                background_task_details: Vec::new(),
                background_tasks_quiet_since_unix_ms: None,
                background_tasks_overdue: false,
                prompt_suggestion: None,
                last_turn_error: None,
                completed_turns: 0,
                transcript_messages_total: 1,
                retained_transcript_base: 0,
                retained_messages: vec![ChatHostMessageWire {
                    speaker: "agent".to_owned(),
                    text,
                    item_id: None,
                    model: None,
                    at_unix_ms: None,
                }],
                voice: None,
                spend: ChatSpend::default(),
                spend_availability: None,
                workspace_head_oid: String::new(),
                workspace_dirty: false,
                build_ready: false,
                build_in_progress: false,
                provider_parked: false,
                landing_wait: None,
                restart_wait: None,
                release_check_wait: None,
                build_elapsed_millis: None,
                build_attempt_id: None,
                build_scope: None,
                build_authoritative: false,
                build_failures: None,
                build_diagnostic: None,
                candidate_action: None,
                unreviewed_candidate_action: None,
                blocked_try_reason: None,
                preview_build_required: false,
                kept_submission: None,
                preview_active: false,
                preview_revision_oid: None,
                workspace_status: "no changes yet".to_owned(),
                durable_pending_messages: 0,
                durable_pending_bytes: 0,
                queued_messages: Vec::new(),
                turn_epoch: 0,
                pending_diagnostic: None,
                pending_soak: None,
                pending_prepared_chat: None,
                flake_gate: None,
                vm: None,
                provider_account: None,
                quarantine: None,
                pi_models: None,
            },
        }),
    }
}

pub fn test_frozen_diagnostic_snapshot(digest: &str) -> FrozenDiagnosticSnapshot {
    FrozenDiagnosticSnapshot {
        source: "systemd journal".to_owned(),
        scope: "the last 120 seconds of SeedDesk journal, up to 4096 bytes".to_owned(),
        content: "mutator_chat_created chat=1\n".to_owned(),
        digest: digest.to_owned(),
        bytes: 28,
        lines: 1,
        truncated: false,
        risks: DiagnosticRiskSummary::default(),
        captured_unix_ms: 1_700_000_000_000,
    }
}

pub fn test_agent_session(backend: Backend, id: &str) -> AgentSession {
    AgentSession {
        schema: CHAT_SIDECAR_SCHEMA,
        backend: backend.recorded(),
        id: id.to_owned(),
    }
}

#[cfg(test)]
pub fn fake_activating_controller(directory: &Path) -> (PathBuf, PathBuf) {
    let path = directory.join("fake-seeddeskctl");
    let runs = directory.join("controller-runs");
    fs::create_dir_all(&runs).unwrap();
    seeddesk_test_seal::descriptors::write_executable(
        &path,
        format!(
            "#!/bin/sh\n\
             mktemp {runs}/run.XXXXXX >/dev/null\n\
             preview=\n\
             build=\n\
             while [ $# -gt 0 ]; do\n\
             case \"$1\" in\n\
             --preview-id|--candidate-id) preview=$2; shift ;;\n\
             --expected-build-id) build=$2; shift ;;\n\
             esac\n\
             shift\n\
             done\n\
             printf '{{\"status\":\"activated\",\"version\":{version},\"candidate_id\":\"%s\",\"build_id\":\"%s\",\"activation_token\":\"550e8400-e29b-41d4-a716-446655440000\"}}\\n' \"$preview\" \"$build\"\n",
            runs = runs.display(),
            version = GENERATION_CONTROL_VERSION,
        )
        .as_bytes(),
    )
    .unwrap();
    (path, runs)
}

#[cfg(test)]
pub fn controller_runs(runs: &Path) -> usize {
    fs::read_dir(runs).unwrap().count()
}

pub fn fake_codex_app_server_with(
    directory: &Path,
    limits: &str,
    write_executable: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
) -> PathBuf {
    let path = directory.join("fake-codex");
    let received = directory.join("received");
    write_executable(
        &path,
        format!(
            "#!/bin/sh\n\
             [ \"$1\" = app-server ] || exit 2\n\
             while IFS= read -r line; do\n\
             printf '%s\\n' \"$line\" >> {received} # atomic-write: exempt appended before each answer, read after the double is reaped\n\
             case \"$line\" in\n\
             *'\"initialize\"'*) printf '%s\\n' '{{\"id\":1,\"result\":{{}}}}' ;;\n\
             *'account/rateLimits/read'*) printf '%s\\n' '{limits}' ;;\n\
             esac\n\
             done\n",
            received = received.display(),
        )
        .as_bytes(),
    )
    .unwrap();
    path
}

#[cfg(test)]
pub fn fake_codex_app_server(directory: &Path, limits: &str) -> PathBuf {
    fake_codex_app_server_with(
        directory,
        limits,
        seeddesk_test_seal::descriptors::write_executable,
    )
}

/// The exact answer shape the pinned Codex app-server returns, with one
/// bucket for the plan and one for a separately metered model.
pub fn codex_rate_limits_result() -> Value {
    json!({
        "rateLimits": {
            "limitId": "codex",
            "limitName": null,
            "primary": {"usedPercent": 90, "windowDurationMins": 10080, "resetsAt": 1_786_320_000_u64},
            "secondary": null,
            "planType": "pro"
        },
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "limitName": null,
                "primary": {"usedPercent": 90, "windowDurationMins": 10080, "resetsAt": 1_786_320_000_u64},
                "secondary": {"usedPercent": 20, "windowDurationMins": 300, "resetsAt": 1_785_900_000_u64}
            },
            "codex_bengalfox": {
                "limitId": "codex_bengalfox",
                "limitName": "GPT-5.3-Codex-Spark",
                "primary": {"usedPercent": 10, "windowDurationMins": 10080, "resetsAt": 1_786_500_000_u64},
                "secondary": null
            }
        },
        "rateLimitResetCredits": {"availableCount": 1, "credits": []}
    })
}

/// An account whose five-hour included allowance is spent, as Codex
/// reports it: ordinary usage disallowed and the plan's own bucket, in
/// both views, at its ordinary rate limit with `credits`.
pub fn codex_included_spent_result(credits: Value) -> Value {
    let bucket = json!({
        "limitId": "codex",
        "limitName": null,
        "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1_785_900_000_u64},
        "secondary": {"usedPercent": 50, "windowDurationMins": 10080, "resetsAt": 1_786_320_000_u64},
        "credits": credits,
        "spendControlReached": false,
        "rateLimitReachedType": "rate_limit_reached",
        "planType": "plus"
    });
    json!({
        "ordinaryUsageAllowed": false,
        "rateLimits": bucket.clone(),
        "rateLimitsByLimitId": {"codex": bucket}
    })
}
