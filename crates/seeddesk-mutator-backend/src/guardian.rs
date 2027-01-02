use crate::bounded_chat_control_text;
use crate::chat_host_round_trip;
use crate::child_exit_observed_without_reaping;
use crate::compact_socket_token;
use crate::diagnostic_line;
use crate::events::mpsc::{self, Receiver, SyncSender};
use crate::hash_host_command_part;
use crate::host_pressure;
use crate::is_chat_identity;
use crate::now_unix_ms;
use crate::open_chat_log;
use crate::poll_terminated_child_reaper;
use crate::publish_chat_to_agent_view;
use crate::read_bounded_agent_line;
use crate::release_failed_chat_host_start;
use crate::required_directory;
use crate::restore_failed_chat_host_recovery;
use crate::retire_frontend_draft;
use crate::sanitize_prepared_message;
use crate::terminate_process_tree;
use crate::unix_peer_credentials;
use crate::valid_activation_token;
use crate::valid_private_socket_leaf;
use crate::validate_prepare_chat_opening;
use crate::vm_controller;
use crate::AgentExecutables;
use crate::AgentStartupGuard;
use crate::Backend;
use crate::ChatAgent;
use crate::ChatHostBootstrap;
use crate::ChatHostSnapshotWire;
use crate::ChatHostWireCommand;
use crate::ChatHostWirePayload;
use crate::ChatStore;
use crate::ChatWorkspace;
use crate::PreparedMessagesRead;
use crate::TranscriptRecord;
use crate::TranscriptRecorder;
use crate::CHAT_CONTROL_IO_TIMEOUT;
use crate::CHAT_HOST_ADMISSION_RETRY;
use crate::CHAT_HOST_BOOTSTRAP_VERSION;
use crate::CHAT_HOST_NONCE_BYTES;
use crate::CHAT_LOG_SCHEMA;
use crate::DESKTOP_STARTUP_ID_ENVIRONMENT;
use crate::MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES;
use crate::MAX_CHAT_HOST_BOOTSTRAP_BYTES;
use crate::MAX_HOST_COMMAND_RECEIPTS;
use crate::REPOSITORY_COMMAND_LINE_CLIENT_NAME;
use crate::XDG_ACTIVATION_TOKEN_ENVIRONMENT;
use crate::{FirstTurn, ScriptedTurnProgram, ScriptedTurnRecord};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::desktop_observation::ObservedProcess;
use seeddesk_core::lock_diagnostics::{
    publish_lock_context, read_lock_context_at, CrossProcessLockPurpose, HeldFlock, LockAttempt,
    LockMode, LockProvenance,
};
use seeddesk_core::spawner::{ChildValue, Slot};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, OpenOptions},
    io::{self, BufReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, RawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

pub const MAX_AUXILIARY_EVENTS_PER_LOOP: usize = 32;
pub const MAX_GUARDIAN_RECOVERIES_PER_LOOP: usize = 1;
pub const MUTATOR_FRONTEND_ARGUMENT: &str = "--seeddesk-mutator-frontend";
pub const MUTATOR_CHAT_HOST_ARGUMENT: &str = "--seeddesk-mutator-chat-host";
/// Recreating an archived worktree, validating it, and resuming a provider can exceed ordinary 2s
/// control timeouts.
pub const CHAT_HOST_BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(300);
const CHAT_HOST_BOOTSTRAP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.chat_host_bootstrap");
const GUARDIAN_HOST_RESPONSE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.guardian_host_response");
const GUARDIAN_HOST_REQUEST: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.guardian_host_request");
const GUARDIAN_HOST_WINDOW_READ: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.guardian_host_window_read");

/// Reaps crash-leftover VMs whose chat has no live host, using the chat's exclusion `flock` instead
/// of stale `active` owner records, archive flags, or missing transcripts; `PDEATHSIG` handles
/// ordinary host death, and recordless failure directories stay until the archive reaper excludes
/// pending integration/repair dependencies.
pub fn reap_orphan_vm_runs(store: &ChatStore) -> Result<usize> {
    let common = store
        .shared_state_directory
        .parent()
        .context("chat state has no Git directory")?;
    let mut reaped = 0_usize;
    for root in seeddesk_workflow::worktree_storage::artifacts::recorded_payload_roots(common)? {
        // Still end guests below an untrusted base to free VM slots, but retain records/scratch
        // until the base is private again.
        let base_refused = match crate::workspace::require_trusted_payload_root(common, &root) {
            Ok(()) => false,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_vm_orphan_sweep_storage_refused root={} reason={}\n",
                    root.display(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                true
            }
        };
        let state_directory = root.join("vm");
        for (identity, record, path) in vm_controller::recorded_vm_runs(&state_directory)? {
            // Keep the actual claims alive through signal, wait and cleanup.
            // Archive flags and missing owner/PID records confer no authority.
            let Some(_quiescence) = store.claim_chat_quiescence(&identity)? else {
                continue;
            };
            let Some(lifecycle) = store
                .claim_workspace_lifecycle(&identity, CrossProcessLockPurpose::WorkspaceRemoval)?
            else {
                continue;
            };
            let reaped_vm = if base_refused {
                vm_controller::end_orphan_vm(&record, &path).map(|ended| (ended, false))
            } else {
                vm_controller::reap_orphan_vm(&record, &path).map(|ended| (ended, true))
            };
            // An archive change pressed while this held the chat waits as a
            // request, which every holder applies before it lets go.
            if let Err(error) = store.settle_chat_archive_requests(&identity, &lifecycle) {
                let _ = diagnostic_line(format!(
                    "mutator_archive_request_settle_failed chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
            match reaped_vm {
                Ok((ended, false)) => {
                    let _ = diagnostic_line(format!(
                        "mutator_vm_orphan_ended_files_kept chat={identity} epoch={} slot={} ended={ended}\n",
                        record.epoch, record.slot
                    ));
                }
                Ok((ended, true)) => {
                    reaped = reaped.saturating_add(1);
                    let _ = diagnostic_line(format!(
                        "mutator_vm_orphan_reaped chat={identity} epoch={} slot={} ended={ended}\n",
                        record.epoch, record.slot
                    ));
                }
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_vm_orphan_reap_failed chat={identity} error={error:#}\n"
                    ));
                }
            }
        }
        // Recordless directories are retained diagnostics, not signal
        // authority. Discover them here; the shared archive inventory retires
        // them only after the manager also excludes pending proposals/repairs.
        for identity in vm_controller::recordless_vm_directories(&state_directory)? {
            let _ = diagnostic_line(format!("mutator_vm_diagnostics_retained chat={identity}\n"));
        }
    }
    Ok(reaped)
}

/// Runs the orphan VM sweep on a background thread so guest teardown never blocks window startup,
/// and reuses an in-flight `running` sweep across frontend replacements so the same waits are not
/// repeated.
pub fn start_orphan_vm_sweep(
    store: &ChatStore,
    running: Option<thread::JoinHandle<()>>,
) -> Option<thread::JoinHandle<()>> {
    start_orphan_vm_sweep_observed(store, running, || {})
}

fn start_orphan_vm_sweep_observed(
    store: &ChatStore,
    running: Option<thread::JoinHandle<()>>,
    before_sweep: impl FnOnce() + Send + 'static,
) -> Option<thread::JoinHandle<()>> {
    if let Some(sweep) = running {
        if !sweep.is_finished() {
            return Some(sweep);
        }
    }
    let store = store.clone();
    thread::Builder::new()
        .name("mutator-vm-orphan-sweep".to_owned())
        .spawn(move || {
            before_sweep();
            if let Err(error) = reap_orphan_vm_runs(&store) {
                let _ =
                    diagnostic_line(format!("mutator_vm_orphan_sweep_failed error={error:#}\n"));
            }
        })
        .map_err(|error| {
            // A machine with no thread to spare has no frontend to start
            // either. Say what was skipped and leave the records for the next
            // guardian, rather than putting the wait back in front of a window.
            let _ = diagnostic_line(format!(
                "mutator_vm_orphan_sweep_start_failed reason={}\n",
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
        })
        .ok()
}

pub const MUTATOR_GUARDIAN_HOST_FD_ENV: &str = "SEEDDESK_MUTATOR_GUARDIAN_HOST_FD";
pub const MUTATOR_GUARDIAN_EPOCH_ENV: &str = "SEEDDESK_MUTATOR_GUARDIAN_EPOCH";
const MUTATOR_RECOVERY_ID_ENV: &str = "SEEDDESK_MUTATOR_RECOVERY_ID";
const MUTATOR_RECOVERY_PROBLEM_ENV: &str = "SEEDDESK_MUTATOR_RECOVERY_PROBLEM";
pub const GUARDIAN_HOST_PROTOCOL_VERSION: u32 = 2;
pub const MAX_GUARDIAN_HOST_FRAME_BYTES: usize = 64 * 1024;
const CHAT_HOST_CAPACITY_FULL: &str = "Waiting for chat capacity";
pub const CHAT_HOST_SLOT_PREFIX: &str = ".host-slot-";

pub fn mutator_frontend_restart_delay(consecutive_failures: u32) -> Duration {
    let exponent = consecutive_failures.saturating_sub(1).min(6);
    Duration::from_millis(100_u64.saturating_mul(1_u64 << exponent)).min(Duration::from_secs(5))
}

/// Capability handle to the guardian's chat-host registry, inherited across `exec` with no
/// filesystem path or env bearer secret; marked close-on-exec immediately so agents and build
/// children cannot keep a dead frontend generation alive.
pub struct GuardianHostClient {
    pub connection: Mutex<GuardianHostConnection>,
    pub guardian_epoch: String,
    pub recovery_identity: Option<String>,
    pub recovery_problem: Option<String>,
    /// Kernel peer identity captured from the inherited capability. It is
    /// process-local measurement input and is never written to chat state.
    pub guardian_process: Option<ObservedProcess>,
}

pub struct GuardianHostConnection {
    pub writer: UnixStream,
    pub reader: BufReader<UnixStream>,
}

pub const GUARDIAN_NO_LIVE_HOST: &str = "this guardian has no live host for that chat";
pub const GUARDIAN_UNOBSERVED_HOST_EXIT: &str =
    "this guardian did not observe that exact chat host crash";

/// Why one of the window's requests to its guardian came to nothing, in the
/// few classes a reader of the safe diagnostic feed can act on. The
/// guardian's own words stay in the full diagnostic line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardianRequestFailure {
    /// This window was already in the middle of another exchange with its
    /// guardian, so the request was never sent.
    Busy,
    TimedOut,
    Unreachable,
    /// The guardian answered that it holds no host for the chat and saw none
    /// exit, so it has nothing to attach to and nothing it may restart.
    HostMissing,
    /// A saved message cannot start a host until repository capacity is free.
    Capacity,
    Refused,
    /// The guardian answered, but the chat's durable owner record names a
    /// different host than the one it returned.
    OwnerRecord,
}

impl GuardianRequestFailure {
    pub fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::TimedOut => "timed_out",
            Self::Unreachable => "unreachable",
            Self::HostMissing => "host_missing",
            Self::Capacity => "capacity",
            Self::Refused => "refused",
            Self::OwnerRecord => "owner_record",
        }
    }

    /// Classifies `error` by typed cause (an attached `GuardianRequestError` or broken-exchange
    /// I/O/decoding errors) rather than its message text; returns `None` if neither is present.
    pub fn of(error: &anyhow::Error) -> Option<Self> {
        if let Some(marked) = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<GuardianRequestError>())
        {
            return Some(marked.failure);
        }
        error.chain().find_map(|cause| {
            if let Some(io) = cause.downcast_ref::<io::Error>() {
                return Some(
                    if matches!(
                        io.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) {
                        Self::TimedOut
                    } else {
                        Self::Unreachable
                    },
                );
            }
            cause
                .downcast_ref::<serde_json::Error>()
                .map(|_| Self::Unreachable)
        })
    }
}

/// A guardian request failure whose class is known where it arose. It reads
/// exactly as the plain message it replaces, so marking a failure changes no
/// text anybody is shown.
#[derive(Debug)]
pub struct GuardianRequestError {
    pub failure: GuardianRequestFailure,
    message: String,
}

impl GuardianRequestError {
    pub fn new(failure: GuardianRequestFailure, message: impl Into<String>) -> Self {
        Self {
            failure,
            message: message.into(),
        }
    }

    pub fn refusal(message: &str) -> Self {
        let failure = if message.contains(GUARDIAN_NO_LIVE_HOST)
            || message.contains(GUARDIAN_UNOBSERVED_HOST_EXIT)
        {
            GuardianRequestFailure::HostMissing
        } else if message.contains(CHAT_HOST_CAPACITY_FULL) {
            GuardianRequestFailure::Capacity
        } else {
            GuardianRequestFailure::Refused
        };
        Self::new(failure, message)
    }
}

impl std::fmt::Display for GuardianRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GuardianRequestError {}

/// The guardian-host capability and epoch the guardian hands its frontend,
/// as [`take_guardian_host_environment`] took them out of the environment.
static FRONTEND_RECOVERY_ID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
static FRONTEND_RECOVERY_PROBLEM: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
static GUARDIAN_HOST_ENVIRONMENT: std::sync::OnceLock<(Option<String>, Option<String>)> =
    std::sync::OnceLock::new();

/// Must run in main before spawning threads; env mutation is otherwise unsound and prevents child
/// inheritance.
pub fn take_guardian_host_environment() {
    let descriptor = std::env::var(MUTATOR_GUARDIAN_HOST_FD_ENV).ok();
    std::env::remove_var(MUTATOR_GUARDIAN_HOST_FD_ENV);
    let epoch = std::env::var(MUTATOR_GUARDIAN_EPOCH_ENV).ok();
    std::env::remove_var(MUTATOR_GUARDIAN_EPOCH_ENV);
    let recovery = std::env::var(MUTATOR_RECOVERY_ID_ENV).ok();
    std::env::remove_var(MUTATOR_RECOVERY_ID_ENV);
    let _ = FRONTEND_RECOVERY_ID.set(recovery);
    let problem = std::env::var(MUTATOR_RECOVERY_PROBLEM_ENV).ok();
    std::env::remove_var(MUTATOR_RECOVERY_PROBLEM_ENV);
    let _ = FRONTEND_RECOVERY_PROBLEM.set(problem);
    let _ = GUARDIAN_HOST_ENVIRONMENT.set((descriptor, epoch));
}

impl GuardianHostClient {
    pub fn from_environment() -> Result<Self> {
        let (descriptor, guardian_epoch) =
            GUARDIAN_HOST_ENVIRONMENT.get().cloned().unwrap_or_default();
        let mut client = Self::from_capability(descriptor, guardian_epoch)?;
        if let Some(identity) = FRONTEND_RECOVERY_ID.get().and_then(|id| id.as_ref()) {
            ensure!(
                uuid::Uuid::try_parse(identity)
                    .is_ok_and(|id| id.hyphenated().to_string() == *identity),
                "invalid frontend recovery identity"
            );
            client.recovery_identity = Some(identity.clone());
        }
        client.recovery_problem = FRONTEND_RECOVERY_PROBLEM.get().cloned().flatten();
        Ok(client)
    }

    /// Connects via the guardian-handed descriptor and epoch from `take_guardian_host_environment`,
    /// or reads them from the process environment without modifying it in a headless test frontend.
    pub fn from_capability(
        descriptor: Option<String>,
        guardian_epoch: Option<String>,
    ) -> Result<Self> {
        let descriptor =
            descriptor.context("Mutator frontend is missing its guardian-host capability")?;
        let descriptor = descriptor
            .parse::<RawFd>()
            .context("Mutator guardian-host capability is not a descriptor")?;
        ensure!(
            descriptor == Slot::MUTATOR_GUARDIAN_HOST.number(),
            "Mutator guardian-host capability is not at its descriptor slot"
        );
        let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
        if flags < 0 {
            return Err(io::Error::last_os_error())
                .context("inspect Mutator guardian-host descriptor");
        }
        if unsafe { libc::fcntl(descriptor, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error())
                .context("contain Mutator guardian-host descriptor");
        }
        let stream = unsafe { UnixStream::from_raw_fd(descriptor) };
        let credentials = unix_peer_credentials(&stream)
            .context("authenticate Mutator guardian-host capability")?;
        ensure!(
            credentials.uid == unsafe { libc::geteuid() },
            "Mutator guardian-host capability belongs to another Unix user"
        );
        ensure!(
            credentials.pid == unsafe { libc::getppid() },
            "Mutator guardian-host capability does not lead to this frontend's parent"
        );
        let guardian_epoch =
            guardian_epoch.context("Mutator frontend is missing its guardian epoch")?;
        ensure!(
            uuid::Uuid::try_parse(&guardian_epoch)
                .is_ok_and(|uuid| uuid.hyphenated().to_string() == guardian_epoch),
            "Mutator guardian epoch is not a canonical UUID"
        );
        let reader = BufReader::new(
            stream
                .try_clone()
                .context("duplicate persistent guardian-host response capability")?,
        );
        Ok(Self {
            connection: Mutex::new(GuardianHostConnection {
                writer: stream,
                reader,
            }),
            guardian_epoch,
            recovery_identity: None,
            recovery_problem: None,
            guardian_process: u32::try_from(credentials.pid).ok().and_then(|pid| {
                crate::vm_controller::process_start_ticks(pid)
                    .map(|start_ticks| ObservedProcess { pid, start_ticks })
            }),
        })
    }

    fn request(&self, command: GuardianHostWireCommand) -> Result<GuardianHostedChatDescriptor> {
        let timeout = host_pressure::dilated(guardian_host_request_timeout(&command));
        self.request_with_timeout(command, timeout)
    }

    pub fn frontend_draft_identity(&self) -> &str {
        self.recovery_identity
            .as_deref()
            .unwrap_or(&self.guardian_epoch)
    }

    pub fn request_with_timeout(
        &self,
        command: GuardianHostWireCommand,
        timeout: Duration,
    ) -> Result<GuardianHostedChatDescriptor> {
        self.request_response_with_timeout(command, timeout)?
            .host
            .context("successful guardian response contains no host descriptor")
    }

    pub fn claim_frontend_recovery(&self) -> Result<()> {
        self.request_response_with_timeout(
            GuardianHostWireCommand::ClaimFrontendRecovery {
                identity: self.frontend_draft_identity().to_owned(),
            },
            host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT),
        )?;
        Ok(())
    }

    fn request_response_with_timeout(
        &self,
        command: GuardianHostWireCommand,
        timeout: Duration,
    ) -> Result<GuardianHostWireResponse> {
        // try_lock fails fast instead of blocking behind another chat's startup while keeping one
        // BufReader across late responses.
        let mut connection = match self.connection.try_lock() {
            Ok(connection) => connection,
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(GuardianRequestError::new(
                    GuardianRequestFailure::Busy,
                    "another guardian lifecycle operation is in progress; retry this chat",
                )
                .into())
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                bail!("guardian-host capability lock was poisoned")
            }
        };
        let request_id = uuid::Uuid::new_v4().hyphenated().to_string();
        let request = GuardianHostWireRequest {
            version: GUARDIAN_HOST_PROTOCOL_VERSION,
            guardian_epoch: self.guardian_epoch.clone(),
            request_id: request_id.clone(),
            deadline_unix_ms: crate::host::wire::REQUEST_LIFETIME
                .wall_unix_millis()
                .saturating_add(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)),
            command,
        };
        // The socket's write timeout only ends one wait early: whether the
        // guardian took the request in time is decided on the watchdog.
        let mut writer = seeddesk_core::unix_socket::Watched::new(
            &connection.writer,
            GUARDIAN_HOST_REQUEST,
            None,
            Some(host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT)),
        )
        .context("bound guardian-host request")?;
        serde_json::to_writer(&mut writer, &request).context("encode guardian-host request")?;
        writer
            .write_all(b"\n")
            .context("write guardian-host request")?;
        let deadline = GUARDIAN_HOST_RESPONSE.deadline(timeout);
        let mut bytes = Vec::new();
        for _ in 0..MAX_AUXILIARY_EVENTS_PER_LOOP {
            // The read timeout only ends one wait early; the deadline is
            // decided on the watchdog. A wait that ended part way through a
            // frame keeps what it read, and the next one reads on from there.
            bytes.clear();
            let read = loop {
                let remaining = deadline
                    .checked_duration_since(GUARDIAN_HOST_RESPONSE.now())
                    .ok_or_else(|| {
                        GuardianRequestError::new(
                            GuardianRequestFailure::TimedOut,
                            "guardian-host response deadline elapsed",
                        )
                    })?;
                connection
                    .reader
                    .get_mut()
                    .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))
                    .context("bound guardian-host response")?;
                let mut rest = Vec::new();
                let read = read_bounded_agent_line(
                    &mut connection.reader,
                    &mut rest,
                    MAX_GUARDIAN_HOST_FRAME_BYTES.saturating_sub(bytes.len()),
                );
                bytes.extend_from_slice(&rest);
                match read {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) && !GUARDIAN_HOST_RESPONSE.expired(deadline) => {}
                    Ok(0) if !bytes.is_empty() => {
                        break Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "guardian-host response ended without a newline",
                        ))
                    }
                    read => break read,
                }
            };
            read.context("read guardian-host response")?;
            ensure!(!bytes.is_empty(), "guardian-host response is missing");
            let response: GuardianHostWireResponse =
                serde_json::from_slice(&bytes).context("decode guardian-host response")?;
            ensure!(
                response.version == GUARDIAN_HOST_PROTOCOL_VERSION
                    && response.guardian_epoch == self.guardian_epoch,
                "guardian-host response belongs to another protocol or guardian epoch"
            );
            let response_id = response
                .request_id
                .as_deref()
                .context("guardian-host response omitted its request ID")?;
            ensure!(
                uuid::Uuid::try_parse(response_id)
                    .is_ok_and(|uuid| uuid.hyphenated().to_string() == response_id),
                "guardian-host response carries a non-canonical request ID"
            );
            if response_id != request_id {
                // Discard stale responses from prior timed-out requests without resetting the
                // current deadline.
                continue;
            }
            if !response.ok {
                return Err(GuardianRequestError::refusal(
                    response
                        .error
                        .as_deref()
                        .unwrap_or("guardian refused the chat-host request"),
                )
                .into());
            }
            return Ok(response);
        }
        bail!("guardian-host response stream exceeded its stale-frame bound")
    }

    pub fn spawn_existing(
        &self,
        identity: &str,
        provider_deferred: bool,
    ) -> Result<GuardianHostedChatDescriptor> {
        self.request(GuardianHostWireCommand::SpawnExisting {
            identity: identity.to_owned(),
            resuming_stored_chat: true,
            provider_deferred,
        })
    }

    pub fn spawn_new(&self, identity: &str) -> Result<GuardianHostedChatDescriptor> {
        self.request(GuardianHostWireCommand::SpawnExisting {
            identity: identity.to_owned(),
            resuming_stored_chat: false,
            provider_deferred: false,
        })
    }

    pub fn locate(&self, identity: &str) -> Result<GuardianHostedChatDescriptor> {
        self.request(GuardianHostWireCommand::Locate {
            identity: identity.to_owned(),
        })
    }

    pub fn recover_existing(
        &self,
        identity: &str,
        previous_socket: &str,
    ) -> Result<GuardianHostedChatDescriptor> {
        self.request(GuardianHostWireCommand::RecoverExisting {
            identity: identity.to_owned(),
            previous_socket: previous_socket.to_owned(),
        })
    }
}

pub fn guardian_host_request_timeout(command: &GuardianHostWireCommand) -> Duration {
    match command {
        GuardianHostWireCommand::SpawnExisting { .. }
        | GuardianHostWireCommand::RecoverExisting { .. } => CHAT_HOST_BOOTSTRAP_TIMEOUT,
        GuardianHostWireCommand::Locate { .. } => CHAT_CONTROL_IO_TIMEOUT,
        GuardianHostWireCommand::ClaimFrontendRecovery { .. } => CHAT_CONTROL_IO_TIMEOUT,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardianHostWireRequest {
    pub version: u32,
    pub guardian_epoch: String,
    pub request_id: String,
    pub deadline_unix_ms: u64,
    pub command: GuardianHostWireCommand,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum GuardianHostWireCommand {
    ClaimFrontendRecovery {
        identity: String,
    },
    SpawnExisting {
        identity: String,
        resuming_stored_chat: bool,
        /// Hosts the chat (owning its worktree and transcript) without starting a provider; used
        /// for repository-only work so a model is started only if something actually needs one.
        provider_deferred: bool,
    },
    Locate {
        identity: String,
    },
    RecoverExisting {
        identity: String,
        previous_socket: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardianHostedChatDescriptor {
    pub identity: String,
    pub guardian_epoch: String,
    pub host_nonce: String,
    pub ipc_socket_name: String,
    pub host_pid: u32,
}

pub fn validate_host_descriptor(
    descriptor: GuardianHostedChatDescriptor,
    expected_identity: &str,
) -> Result<GuardianHostedChatDescriptor> {
    ensure!(
        descriptor.identity == expected_identity,
        "chat-host descriptor identity does not match its owner record"
    );
    ensure!(
        uuid::Uuid::try_parse(&descriptor.guardian_epoch)
            .is_ok_and(|epoch| { epoch.hyphenated().to_string() == descriptor.guardian_epoch }),
        "chat-host descriptor guardian epoch is not a canonical UUID"
    );
    ensure!(
        descriptor.host_nonce.len() == CHAT_HOST_NONCE_BYTES
            && descriptor
                .host_nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "chat-host descriptor nonce is not a bounded lowercase capability"
    );
    ensure!(
        valid_private_socket_leaf(&descriptor.ipc_socket_name, "i-"),
        "chat-host descriptor names invalid IPC socket {:?}",
        descriptor.ipc_socket_name
    );
    ensure!(
        descriptor.host_pid > 0,
        "chat-host descriptor names process zero"
    );
    Ok(descriptor)
}

/// Socket names are unique per child incarnation, so removing them after reaping cannot unlink a
/// newer host's socket.
pub fn remove_dead_chat_host_endpoints(
    store: &ChatStore,
    descriptor: &GuardianHostedChatDescriptor,
) -> Result<()> {
    ensure!(
        valid_private_socket_leaf(&descriptor.ipc_socket_name, "i-"),
        "refusing to remove invalid dead chat-host IPC socket leaf {:?}",
        descriptor.ipc_socket_name
    );
    let path = store.directory.join(&descriptor.ipc_socket_name);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("remove dead chat-host IPC endpoint {}", path.display())),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardianHostWireResponse {
    pub version: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub request_id: Option<String>,
    pub guardian_epoch: String,
    pub ok: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub host: Option<GuardianHostedChatDescriptor>,
}

#[cfg(any(test, feature = "test-support"))]
pub fn create_dormant_prepared_chat(
    project_root: &Path,
    store: &ChatStore,
    chat_id: u64,
    agent: ChatAgent,
    opening: String,
    origin: Option<PreparedChatOrigin>,
) -> Result<String> {
    let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(project_root)?;
    let identity = uuid::Uuid::new_v4().simple().to_string();
    create_dormant_prepared_chat_idempotent(
        project_root,
        store,
        chat_id,
        agent,
        opening,
        &identity,
        &base_oid,
        &base_branch,
        origin,
    )
}

/// Where a dormant prepared chat came from, recorded beside its log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreparedChatOrigin<'a> {
    /// The chat whose agent asked for it, approved on the trusted card. The
    /// sidebar threads the two rows together by this.
    Chat(&'a str),
    CommandLine,
    /// A failed SeedDesk-built application process whose broker capsule is
    /// named by this incident. The chat remains dormant like every other
    /// prepared chat; no crash ever starts a provider.
    ApplicationCrash(&'a str),
    /// An appearance the desktop's automatic recovery abandoned, by the
    /// incident its theme and desktop build are known by. Dormant like an
    /// application crash's investigation.
    AppearanceCrash(&'a str),
    /// A build of an Asset Repository's apps that failed, by the incident
    /// the repository, its commit, the SeedDesk commit and the failed apps
    /// are known by. Dormant like an application crash's investigation.
    AppBuildFailure(&'a str),
}

/// Records the optional sidebar-threading origin; failures only log a diagnostic and never abort
/// chat creation or recognition. Writing before publication and again on replay prevents a crash
/// between them from losing the thread.
pub fn note_chat_descent(store: &ChatStore, identity: &str, origin: Option<PreparedChatOrigin>) {
    match origin {
        None => {}
        Some(PreparedChatOrigin::Chat(parent)) => {
            if store.read_chat_spawned_by(identity).is_some() {
                return;
            }
            if let Err(error) = store
                .write_chat_spawned_by(identity, parent)
                .and_then(|()| store.ensure_sidecars_durable())
            {
                let _ = diagnostic_line(format!(
                    "mutator_chat_descent_unstored chat={identity} parent={parent} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        Some(PreparedChatOrigin::CommandLine) => {
            if store.read_chat_command_line_origin(identity) {
                return;
            }
            if let Err(error) = store
                .write_chat_command_line_origin(identity)
                .and_then(|()| store.ensure_sidecars_durable())
            {
                let _ = diagnostic_line(format!(
                    "mutator_chat_descent_unstored chat={identity} parent=command-line reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        Some(PreparedChatOrigin::ApplicationCrash(incident_id)) => {
            if store.read_chat_application_crash_origin(identity).is_some() {
                return;
            }
            if let Err(error) = store
                .write_chat_application_crash_origin(identity, incident_id)
                .and_then(|()| store.ensure_sidecars_durable())
            {
                let _ = diagnostic_line(format!(
                    "mutator_chat_descent_unstored chat={identity} parent=application-crash reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        Some(PreparedChatOrigin::AppearanceCrash(incident_id)) => {
            if store.read_chat_appearance_crash_origin(identity).is_some() {
                return;
            }
            if let Err(error) = store
                .write_chat_appearance_crash_origin(identity, incident_id)
                .and_then(|()| store.ensure_sidecars_durable())
            {
                let _ = diagnostic_line(format!(
                    "mutator_chat_descent_unstored chat={identity} parent=appearance-crash reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
        Some(PreparedChatOrigin::AppBuildFailure(incident_id)) => {
            if store.read_chat_app_build_failure_origin(identity).is_some() {
                return;
            }
            if let Err(error) = store
                .write_chat_app_build_failure_origin(identity, incident_id)
                .and_then(|()| store.ensure_sidecars_durable())
            {
                let _ = diagnostic_line(format!(
                    "mutator_chat_descent_unstored chat={identity} parent=app-build-failure reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }
}

/// Durably records a scripted first turn at `base_oid`; unlike a descent marker, failure aborts
/// preparation so a program opening is never handed to a model.
fn record_scripted_first_turn(
    store: &ChatStore,
    identity: &str,
    base_oid: &str,
    first_turn: Option<&FirstTurn>,
) -> Result<()> {
    let Some(first_turn) = first_turn else {
        return Ok(());
    };
    if store
        .read_chat_scripted_turn(identity)
        .is_ok_and(|existing| existing.is_some())
    {
        return Ok(());
    }
    store
        .write_chat_scripted_turn(
            identity,
            &ScriptedTurnRecord::for_first_turn(first_turn, base_oid)?,
        )
        .context("record this chat's scripted first turn")
}

/// What a prepared chat's workspace holds when its first host starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreparedWorktree {
    OnDemand,
    /// The chat's SeedDesk worktree, opened at the chat's base before any
    /// provider or program starts: a chat prepared with work to do in it.
    AtStart,
    /// These worktrees, each opened at its own start before any provider
    /// starts: a chat prepared on another chat's work, standing on that
    /// chat's commits while it is measured from the base the records name.
    Started(Vec<crate::ChatWorktreeRecord>),
}

/// Durably records initial worktrees (SeedDesk at `base_oid` or started worktrees) to open before
/// anything runs; preserves existing records for idempotent replay and fails preparation on store
/// error.
fn record_worktree_at_start(
    store: &ChatStore,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    worktree: &PreparedWorktree,
) -> Result<()> {
    let records = match worktree {
        PreparedWorktree::OnDemand => return Ok(()),
        PreparedWorktree::AtStart => vec![crate::ChatWorktreeRecord {
            repository: crate::SEEDDESK_REPOSITORY_NAME.to_owned(),
            start_oid: base_oid.to_owned(),
            base_branch: base_branch.to_owned(),
            base_oid: base_oid.to_owned(),
            opened: false,
        }],
        PreparedWorktree::Started(records) => records.clone(),
    };
    let recorded = store
        .read_chat_worktrees(identity)
        .context("read which worktrees this chat starts with")?;
    for record in records {
        if recorded.repository(&record.repository).is_some() {
            continue;
        }
        store
            .write_chat_worktree(identity, &record)
            .context("record the worktree this chat starts with")?;
    }
    Ok(())
}

/// Durably records opening every configured asset-repo worktree (each at its clone's current
/// branch, alongside SeedDesk at `base_oid`) when
/// `ScriptedTurnProgram::works_in_every_asset_repository` applies; idempotent on replay, fails
/// preparation on error.
fn record_app_worktrees_at_start(
    store: &ChatStore,
    identity: &str,
    scripted_turn: Option<ScriptedTurnProgram>,
) -> Result<()> {
    if !scripted_turn.is_some_and(ScriptedTurnProgram::works_in_every_asset_repository) {
        return Ok(());
    }
    let recorded = store
        .read_chat_worktrees(identity)
        .context("read which worktrees this chat starts with")?;
    for record in crate::configured_app_worktree_requests() {
        if recorded.repository(&record.repository).is_some() {
            continue;
        }
        store
            .write_chat_worktree(identity, &record)
            .context("record an asset repository worktree this chat starts with")?;
    }
    Ok(())
}

/// Commit one dormant chat whose first turn is its model, which is every
/// chat but the few a program answers. It starts without a worktree.
#[allow(clippy::too_many_arguments)]
pub fn create_dormant_prepared_chat_idempotent(
    project_root: &Path,
    store: &ChatStore,
    chat_id: u64,
    agent: ChatAgent,
    opening: String,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    origin: Option<PreparedChatOrigin>,
) -> Result<String> {
    create_dormant_prepared_chat_inner(
        project_root,
        store,
        chat_id,
        agent,
        opening,
        identity,
        base_oid,
        base_branch,
        origin,
        None,
        PreparedWorktree::OnDemand,
    )
}

/// The same preparation for a chat prepared with work in SeedDesk — a crash
/// investigation, a flake repair — whose first host opens its worktree at
/// `base_oid` before the agent starts.
#[allow(clippy::too_many_arguments)]
pub fn create_dormant_prepared_chat_with_work(
    project_root: &Path,
    store: &ChatStore,
    chat_id: u64,
    agent: ChatAgent,
    opening: String,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    origin: Option<PreparedChatOrigin>,
) -> Result<String> {
    create_dormant_prepared_chat_inner(
        project_root,
        store,
        chat_id,
        agent,
        opening,
        identity,
        base_oid,
        base_branch,
        origin,
        None,
        PreparedWorktree::AtStart,
    )
}

/// The same preparation for a chat prepared on another chat's work, whose
/// first host opens each of `starts` at its own start before the agent
/// starts: measured from `base_oid` on `base_branch`, standing on the work.
#[allow(clippy::too_many_arguments)]
pub fn create_dormant_prepared_chat_on_work(
    project_root: &Path,
    store: &ChatStore,
    chat_id: u64,
    agent: ChatAgent,
    opening: String,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    origin: Option<PreparedChatOrigin>,
    starts: Vec<crate::ChatWorktreeRecord>,
) -> Result<String> {
    create_dormant_prepared_chat_inner(
        project_root,
        store,
        chat_id,
        agent,
        opening,
        identity,
        base_oid,
        base_branch,
        origin,
        None,
        PreparedWorktree::Started(starts),
    )
}

/// The same preparation, with `scripted_turn` recorded durably beside the
/// opening when this chat's first turn is a program rather than a model. A
/// program changes the worktree, so such a chat opens it at the start.
#[allow(clippy::too_many_arguments)]
pub fn create_dormant_prepared_chat_with_first_turn(
    project_root: &Path,
    store: &ChatStore,
    chat_id: u64,
    agent: ChatAgent,
    opening: String,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    origin: Option<PreparedChatOrigin>,
    scripted_turn: Option<FirstTurn>,
) -> Result<String> {
    let worktree = if scripted_turn.is_some() {
        PreparedWorktree::AtStart
    } else {
        PreparedWorktree::OnDemand
    };
    create_dormant_prepared_chat_inner(
        project_root,
        store,
        chat_id,
        agent,
        opening,
        identity,
        base_oid,
        base_branch,
        origin,
        scripted_turn,
        worktree,
    )
}

pub struct PublishedPreparedTarget {
    pub prepared: Vec<String>,
    worktrees_on_demand: bool,
}

/// Recover publication intents and authenticate the entire retained target
/// before a caller decides whether an opening still needs publication.
pub fn recover_prepared_chat_target(
    project_root: &Path,
    store: &ChatStore,
    chat_id: u64,
    agent: ChatAgent,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
) -> Result<Option<PublishedPreparedTarget>> {
    validate_chat_identity(identity)?;
    store.recover_chat_publication_intents()?;
    let log_path = store.log_path(identity);
    let existing = match fs::symlink_metadata(&log_path) {
        Ok(_) => open_chat_log(&log_path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect prepared chat log {}", log_path.display()))
        }
    };
    let Some(existing) = existing else {
        return Ok(None);
    };
    {
        let storage = existing
            .header
            .worktree
            .parent()
            .context("the published prepared chat has no worktree storage directory")?;
        let workspace = ChatWorkspace::plan_at_with_identity_in_storage(
            project_root,
            chat_id,
            base_oid,
            base_branch,
            identity,
            storage,
        )?;
        ensure!(
            existing.header.uuid == identity
                && existing.header.chat == chat_id
                && existing.header.agent == agent
                && existing.header.base_oid == base_oid
                && existing.header.base_branch == base_branch
                && existing.header.branch == workspace.branch
                && existing.header.worktree == workspace.path,
            "the deterministic prepared-chat identity is already published for another chat"
        );
        let prepared = match store.read_chat_prepared_state(identity) {
            PreparedMessagesRead::Loaded(prepared) => prepared,
            PreparedMessagesRead::Deferred => {
                bail!("the published prepared chat's opening cannot be read safely")
            }
        };
        ensure!(
            prepared.len() <= 1,
            "the published prepared chat carries multiple openings"
        );
        if let Some(opening) = prepared.first() {
            ensure!(
                !opening.is_empty() && *opening == sanitize_prepared_message(opening),
                "the published prepared chat's opening is not sanitized"
            );
        }
        Ok(Some(PublishedPreparedTarget {
            prepared,
            worktrees_on_demand: existing.header.worktrees_on_demand,
        }))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn confirm_existing_prepared_chat(
    store: &ChatStore,
    target: &PublishedPreparedTarget,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    origin: Option<PreparedChatOrigin>,
    scripted_turn: Option<&FirstTurn>,
    worktree: PreparedWorktree,
) -> Result<String> {
    note_chat_descent(store, identity, origin);
    record_scripted_first_turn(store, identity, base_oid, scripted_turn)?;
    if target.worktrees_on_demand {
        record_worktree_at_start(store, identity, base_oid, base_branch, &worktree)?;
        record_app_worktrees_at_start(store, identity, scripted_turn.map(|turn| turn.program))?;
    }
    store.ensure_chat_publications_durable()?;
    show_prepared_chat_to_agents(store, identity);
    Ok(identity.to_owned())
}

#[allow(clippy::too_many_arguments)]
fn create_dormant_prepared_chat_inner(
    project_root: &Path,
    store: &ChatStore,
    chat_id: u64,
    agent: ChatAgent,
    opening: String,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    origin: Option<PreparedChatOrigin>,
    scripted_turn: Option<FirstTurn>,
    worktree: PreparedWorktree,
) -> Result<String> {
    let opening = sanitize_prepared_message(&opening);
    validate_prepare_chat_opening(&opening)?;
    if let Some(existing) = recover_prepared_chat_target(
        project_root,
        store,
        chat_id,
        agent,
        identity,
        base_oid,
        base_branch,
    )? {
        // Ordinary callers still prove equality with their immutable opening.
        ensure!(
            existing.prepared.is_empty() || existing.prepared == [opening.clone()],
            "the published prepared chat carries a different opening"
        );
        return confirm_existing_prepared_chat(
            store,
            &existing,
            identity,
            base_oid,
            base_branch,
            origin,
            scripted_turn.as_ref(),
            worktree,
        );
    }
    let (workspace, placement_lock) = ChatWorkspace::plan_at_with_identity_reserved(
        project_root,
        chat_id,
        base_oid,
        base_branch,
        identity,
        store,
    )?;
    let identity = workspace.identity.clone();
    let recorder = store
        .create_reserved_chat_recorder(&TranscriptRecord::Created {
            schema: CHAT_LOG_SCHEMA,
            uuid: identity.clone(),
            chat: chat_id,
            agent: Some(agent),
            backend: None,
            model: None,
            branch: workspace.branch.clone(),
            worktree: workspace.path.clone(),
            base_branch: workspace.base_branch.clone(),
            base_oid: workspace.base_oid.clone(),
            workspace_deferred: true,
            worktrees_on_demand: true,
            created_unix_ms: now_unix_ms(),
            repair: None,
            duplicated_from: None,
            duplicated_messages: None,
            duplicate_request_id: None,
        })
        .context("record the deferred prepared chat")?;
    drop(placement_lock);
    store
        .write_chat_prepared(&identity, std::slice::from_ref(&opening))
        .context("store the deferred chat's prepared opening")?;
    note_chat_descent(store, &identity, origin);
    record_scripted_first_turn(store, &identity, base_oid, scripted_turn.as_ref())?;
    record_worktree_at_start(store, &identity, base_oid, base_branch, &worktree)?;
    record_app_worktrees_at_start(
        store,
        &identity,
        scripted_turn.as_ref().map(|turn| turn.program),
    )?;
    store
        .ensure_sidecars_durable()
        .context("make the prepared opening durable")?;
    // Verify staged records before publication, since another window can open or spend the chat
    // immediately once visible.
    let loaded = open_chat_log(&recorder.path)?
        .context("the prepared chat's staged transcript is missing")?;
    ensure!(
        loaded.header.uuid == identity && loaded.agent == agent,
        "the prepared chat's durable identity changed during creation"
    );
    ensure!(
        matches!(
            store.read_chat_prepared_state(&identity),
            PreparedMessagesRead::Loaded(ref prepared) if prepared == &[opening]
        ),
        "the prepared chat's durable opening did not read back intact"
    );
    let recorder = store.publish_staged_recorder(&identity, recorder)?;
    finish_prepared_chat_publication(store, recorder)?;
    // Publishes an immediate change notice because external preparers (warning press, CLI, crash)
    // aren't windows; without it, discovery waits several seconds on the paced sliced catalog
    // traversal even though the chat is already durable.
    store.publish_chat_change(&identity);
    show_prepared_chat_to_agents(store, &identity);
    let _ = diagnostic_line(format!(
        "mutator_chat_prepared_externally chat={identity} model={} worktree=deferred path={}\n",
        agent.diagnostic_model(),
        workspace.path.display()
    ));
    Ok(identity)
}

/// Links the prepared chat into the agent store view so the requesting agent sees it immediately;
/// non-fatal on failure since the next agent launch links it anyway.
fn show_prepared_chat_to_agents(store: &ChatStore, identity: &str) {
    if let Err(error) = publish_chat_to_agent_view(&store.shared_state_directory, identity) {
        let _ = diagnostic_line(format!(
            "mutator_prepared_chat_view_link_failed chat={identity} reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    }
}

pub fn finish_prepared_chat_publication(
    store: &ChatStore,
    recorder: TranscriptRecorder,
) -> Result<()> {
    finish_prepared_chat_publication_observed(store, recorder, || {})
}

pub fn finish_prepared_chat_publication_observed(
    store: &ChatStore,
    recorder: TranscriptRecorder,
    before_fence: impl FnOnce(),
) -> Result<()> {
    // Hold the staged inode lock across the directory fence so a peer janitor cannot reclaim a
    // pending .ready entry mid-publication.
    before_fence();
    store
        .ensure_chat_publications_durable()
        .context("make the prepared chat discoverable and durable")?;
    drop(recorder);
    Ok(())
}

pub struct GuardianHostedChild {
    pub child: Option<Child>,
    pub descriptor: GuardianHostedChatDescriptor,
}

/// The extended attribute on a chat's control group, marking that its host,
/// provider and everything they start belong to an agent chat.
const CHAT_GROUP_MARK: &str = "user.seeddesk.provenance";
const AGENT_CHAT: &[u8] = b"agent-chat";

/// The folder of the control group this process runs in, from
/// `/proc/self/cgroup`'s unified line; never the hierarchy's own root.
fn own_control_group(cgroup: &str, root: &Path) -> Option<PathBuf> {
    let group = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let relative = group.trim_start_matches('/');
    if relative.is_empty()
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "..")
    {
        return None;
    }
    Some(root.join(relative))
}

/// Where one chat's host runs: `chat-<identity>` inside the guardian's own
/// group, which is Mutator's launch group on the desktop.
fn chat_group_path(identity: &str) -> Option<PathBuf> {
    static OWN: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let own = OWN.get_or_init(|| {
        own_control_group(
            &fs::read_to_string("/proc/self/cgroup").ok()?,
            Path::new("/sys/fs/cgroup"),
        )
    });
    if !is_chat_identity(identity) {
        return None;
    }
    own.as_ref().map(|own| own.join(format!("chat-{identity}")))
}

/// Creates and xattr-marks the chat's cgroup so the host can join it between fork and exec; returns
/// `None` on failure so the host safely runs unmarked in Mutator's own group (showing too little
/// rather than misattributing).
fn chat_group_members(identity: &str) -> Option<fs::File> {
    chat_group_members_at(&chat_group_path(identity)?, |group| {
        OpenOptions::new()
            .write(true)
            .open(group.join("cgroup.procs"))
            .ok()
    })
}

fn chat_group_members_at(
    group: &Path,
    open: impl FnOnce(&Path) -> Option<fs::File>,
) -> Option<fs::File> {
    let made = match fs::create_dir(group) {
        Ok(()) => {
            // Mark the cgroup before opening its member list so no process enters it unmarked.
            if set_attribute(group, CHAT_GROUP_MARK, AGENT_CHAT).is_err() {
                let _ = fs::remove_dir(group);
                return None;
            }
            true
        }
        // An earlier host of this chat made it, and work it detached may
        // still run there: this chat's, so it is taken back as it is. A
        // folder of that name nobody marked is never taken for one.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if attribute(group, CHAT_GROUP_MARK).as_deref() != Some(AGENT_CHAT) {
                return None;
            }
            false
        }
        Err(_) => return None,
    };
    let members = open(group);
    if members.is_none() && made {
        let _ = fs::remove_dir(group);
    }
    members
}

/// Removes a chat's group once nothing is left in it; one still in use stays.
fn remove_chat_group(identity: &str) {
    if let Some(group) = chat_group_path(identity) {
        let _ = fs::remove_dir(group);
    }
}

fn set_attribute(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let name = std::ffi::CString::new(name)?;
    // SAFETY: NUL-terminated strings, and a value buffer of the length passed.
    let result = unsafe {
        libc::lsetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            libc::XATTR_CREATE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn attribute(path: &Path, name: &str) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let name = std::ffi::CString::new(name).ok()?;
    let mut value = [0_u8; 64];
    // SAFETY: NUL-terminated strings, and a buffer of the length passed.
    let length = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    usize::try_from(length)
        .ok()
        .map(|length| value[..length].to_vec())
}

#[cfg(test)]
#[path = "guardian_chat_group_tests.rs"]
mod chat_group_tests;

impl Drop for GuardianHostedChild {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            terminate_process_tree(child);
        }
    }
}

pub struct GuardianHostRegistry {
    pub recovery_ownership: Option<GuardianRecoveryOwnership>,
    pub executable: PathBuf,
    pub guardian_pid: u32,
    pub guardian_epoch: String,
    pub project_root: PathBuf,
    pub store: ChatStore,
    pub executables: AgentExecutables,
    pub hosts: BTreeMap<String, GuardianHostedChild>,
    /// Only identities whose prior per-chat socket matches may restart, preventing guardian-PID
    /// reuse from adopting stale sidecars.
    pub crashed_hosts: BTreeMap<String, String>,
    pub reap_cursor: usize,
    pub retirement_cursor: usize,
    pub receipts: BTreeMap<String, ([u8; 32], GuardianHostWireResponse)>,
    pub receipt_order: VecDeque<String>,
}

pub struct GuardianRecoveryOwnership {
    pub identity: String,
    pub lease: Option<seeddesk_core::lock_diagnostics::HeldFlock>,
    pub problem: Option<String>,
}

impl GuardianRecoveryOwnership {
    pub fn claim(&mut self, store: &ChatStore, identity: &str) -> Result<()> {
        ensure!(
            identity == self.identity,
            "These drafts belong to another window."
        );
        if self.lease.is_none() {
            // A lease-less window must never adopt a record that appeared
            // under its initially unused identity while it could not claim it.
            let acquired = crate::try_claim_frontend_recovery(store, identity)?
                .context("These drafts belong to another open window.")?;
            for path in [
                crate::frontend_draft_path(store, identity)?,
                crate::frontend_draft_v2_path(store, identity)?,
                crate::frontend_draft_v3_path(store, identity)?,
                store
                    .directory
                    .join(format!(".wishlist-comment-drafts-v1-{identity}.json")),
            ] {
                match fs::symlink_metadata(path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                    Ok(_) => bail!("These drafts already belong to another saved window."),
                }
            }
            self.lease = Some(acquired.lease);
            self.problem = None;
        }
        Ok(())
    }
}

impl GuardianHostRegistry {
    fn records(command: &GuardianHostWireCommand) -> bool {
        !matches!(command, GuardianHostWireCommand::Locate { .. })
    }

    fn new(executable: PathBuf, guardian_pid: u32, guardian_epoch: String) -> Result<Self> {
        let project_root = required_directory("SEEDDESK_PROJECT_ROOT")?;
        Ok(Self {
            executable,
            guardian_pid,
            guardian_epoch,
            store: ChatStore::open(&project_root)?,
            project_root,
            executables: AgentExecutables {
                codex: crate::agents::configured_provider_path(Backend::Codex)?,
                claude: crate::agents::configured_provider_path(Backend::Claude)?,
                gemini: crate::agents::configured_provider_path(Backend::Gemini)?,
                pi: crate::agents::configured_provider_path(Backend::Pi)?,
                rediscover: true,
            },
            hosts: BTreeMap::new(),
            crashed_hosts: BTreeMap::new(),
            reap_cursor: 0,
            retirement_cursor: 0,
            receipts: BTreeMap::new(),
            receipt_order: VecDeque::new(),
            recovery_ownership: None,
        })
    }

    fn reap_identity(&mut self, identity: &str) -> bool {
        let exited = self
            .hosts
            .get(identity)
            .and_then(|host| host.child.as_ref())
            .is_some_and(|child| child_exit_observed_without_reaping(child).unwrap_or(false));
        if !exited {
            return false;
        }
        // Keep the dead group leader unreaped until kill(-pid) signals all descendants, preventing
        // PID reuse and leaked children.
        if let Some(mut host) = self.hosts.remove(identity) {
            let ipc_socket = host.descriptor.ipc_socket_name.clone();
            if self
                .store
                .active_owner_matches(identity, &ipc_socket)
                .unwrap_or(false)
            {
                self.crashed_hosts.insert(identity.to_owned(), ipc_socket);
            } else {
                self.crashed_hosts.remove(identity);
            }
            if let Some(child) = host.child.as_mut() {
                terminate_process_tree(child);
            }
            host.child = None;
            // Gone with the host unless work the chat detached still runs
            // in it; the next host of this chat takes it back.
            remove_chat_group(identity);
            if let Err(error) = remove_dead_chat_host_endpoints(&self.store, &host.descriptor) {
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_endpoint_cleanup_failed chat={identity} error={error:#}\n"
                ));
            }
        }
        self.receipts.retain(|_, (_, response)| {
            response
                .host
                .as_ref()
                .is_none_or(|host| host.identity != identity)
        });
        self.receipt_order
            .retain(|request_id| self.receipts.contains_key(request_id));
        let _ = diagnostic_line(format!(
            "mutator_chat_host_exited chat={identity} guardian_pid={}\n",
            self.guardian_pid
        ));
        self.store.publish_chat_change(identity);
        true
    }

    pub fn reap(&mut self) {
        let identities = self.hosts.keys().cloned().collect::<Vec<_>>();
        for identity in identities {
            self.reap_identity(&identity);
        }
        self.reap_cursor = self.reap_cursor.min(self.hosts.len().saturating_sub(1));
    }

    pub fn retire_detached_hosts(&mut self, limit: usize) -> bool {
        let mut retry = false;
        self.reap();
        let all = self
            .hosts
            .values()
            .map(|host| host.descriptor.clone())
            .collect::<Vec<_>>();
        if all.is_empty() {
            self.retirement_cursor = 0;
            return false;
        }
        self.retirement_cursor %= all.len();
        let descriptors = (0..limit.min(all.len()))
            .map(|offset| all[(self.retirement_cursor + offset) % all.len()].clone())
            .collect::<Vec<_>>();
        self.retirement_cursor = (self.retirement_cursor + descriptors.len()) % all.len();
        for descriptor in descriptors {
            let snapshot = chat_host_round_trip(
                &self.store,
                &descriptor,
                uuid::Uuid::new_v4().hyphenated().to_string(),
                ChatHostWireCommand::Snapshot {
                    since_revision: None,
                    after_transcript_ordinal: None,
                    merge_manager_hold: None,
                    question_routing: None,
                    merge_manager_socket: None,
                },
            )
            .ok()
            .and_then(|response| response.payload)
            .and_then(|payload| match payload {
                ChatHostWirePayload::Snapshot { snapshot } => Some(snapshot),
                ChatHostWirePayload::NotModified
                | ChatHostWirePayload::Command { .. }
                | ChatHostWirePayload::DiagnosticReview { .. }
                | ChatHostWirePayload::VmScreen { .. } => None,
            });
            let Some(snapshot) = snapshot else {
                retry = true;
                continue;
            };
            if !chat_host_snapshot_is_safe_to_retire(&snapshot) {
                continue;
            }
            let stopped = chat_host_round_trip(
                &self.store,
                &descriptor,
                uuid::Uuid::new_v4().hyphenated().to_string(),
                ChatHostWireCommand::Retire {
                    expected_revision: snapshot.revision,
                },
            )
            .ok()
            .is_some_and(|response| {
                response.ok
                    && matches!(
                        response.payload,
                        Some(ChatHostWirePayload::Command { accepted: true, .. })
                    )
            });
            retry |= !stopped;
            if stopped {
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_detached_retirement_requested chat={} guardian_pid={} host_pid={}\n",
                    descriptor.identity, self.guardian_pid, descriptor.host_pid
                ));
            }
        }
        retry
    }

    fn answer(
        &mut self,
        request: &GuardianHostWireRequest,
        frontend_gone: &seeddesk_wait::Flag,
    ) -> GuardianHostWireResponse {
        let admission_error = if request.version != GUARDIAN_HOST_PROTOCOL_VERSION {
            Some("guardian-host protocol version mismatch")
        } else if request.guardian_epoch != self.guardian_epoch {
            Some("guardian-host epoch mismatch")
        } else if !uuid::Uuid::try_parse(&request.request_id)
            .is_ok_and(|uuid| uuid.hyphenated().to_string() == request.request_id)
        {
            Some("guardian-host request ID must be a canonical UUID")
        } else {
            None
        };
        if let Some(error) = admission_error {
            return self.failure(Some(request.request_id.clone()), error);
        }
        if let GuardianHostWireCommand::ClaimFrontendRecovery { identity } = &request.command {
            if request.deadline_unix_ms <= crate::host::wire::REQUEST_LIFETIME.wall_unix_millis() {
                return self.failure(
                    Some(request.request_id.clone()),
                    "The recovery request expired.",
                );
            }
            let claimed = self
                .recovery_ownership
                .as_mut()
                .context("This window has no recovery ownership")
                .and_then(|ownership| ownership.claim(&self.store, identity));
            return match claimed {
                Ok(()) => GuardianHostWireResponse {
                    version: GUARDIAN_HOST_PROTOCOL_VERSION,
                    request_id: Some(request.request_id.clone()),
                    guardian_epoch: self.guardian_epoch.clone(),
                    ok: true,
                    error: None,
                    host: None,
                },
                Err(error) => self.failure(Some(request.request_id.clone()), format!("{error:#}")),
            };
        }
        let identity = match &request.command {
            GuardianHostWireCommand::SpawnExisting { identity, .. }
            | GuardianHostWireCommand::Locate { identity }
            | GuardianHostWireCommand::RecoverExisting { identity, .. } => identity,
            GuardianHostWireCommand::ClaimFrontendRecovery { .. } => unreachable!(),
        };
        self.reap_identity(identity);
        let records = Self::records(&request.command);
        let fingerprint = guardian_host_fingerprint(&request.command);
        if records {
            if let Some((recorded, response)) = self.receipts.get(&request.request_id) {
                return if *recorded == fingerprint {
                    response.clone()
                } else {
                    self.failure(
                        Some(request.request_id.clone()),
                        "guardian request UUID was already used for a different operation",
                    )
                };
            }
        }
        if request.deadline_unix_ms <= crate::host::wire::REQUEST_LIFETIME.wall_unix_millis() {
            return self.failure(
                Some(request.request_id.clone()),
                "guardian-host request expired before execution",
            );
        }
        let response = match &request.command {
            GuardianHostWireCommand::ClaimFrontendRecovery { .. } => unreachable!(),
            GuardianHostWireCommand::SpawnExisting {
                identity,
                resuming_stored_chat,
                provider_deferred,
            } => match self.spawn_existing(
                identity,
                *resuming_stored_chat,
                *provider_deferred,
                frontend_gone,
            ) {
                Ok(host) => self.success(request, host),
                Err(error) => self.failure(
                    Some(request.request_id.clone()),
                    format!("spawn chat host: {error:#}"),
                ),
            },
            GuardianHostWireCommand::Locate { identity } => {
                if let Err(error) = validate_chat_identity(identity) {
                    self.failure(
                        Some(request.request_id.clone()),
                        format!("locate chat host: {error:#}"),
                    )
                } else {
                    match self.hosts.get(identity) {
                        Some(host) => self.success(request, host.descriptor.clone()),
                        None => {
                            self.failure(Some(request.request_id.clone()), GUARDIAN_NO_LIVE_HOST)
                        }
                    }
                }
            }
            GuardianHostWireCommand::RecoverExisting {
                identity,
                previous_socket,
            } => match self.recover_existing(identity, previous_socket, frontend_gone) {
                Ok(host) => self.success(request, host),
                Err(error) => self.failure(
                    Some(request.request_id.clone()),
                    format!("recover chat host: {error:#}"),
                ),
            },
        };
        if records {
            self.remember(request, fingerprint, response.clone());
        }
        response
    }

    pub fn spawn_existing(
        &mut self,
        identity: &str,
        resuming_stored_chat: bool,
        provider_deferred: bool,
        frontend_gone: &seeddesk_wait::Flag,
    ) -> Result<GuardianHostedChatDescriptor> {
        self.spawn_existing_with_expected(
            identity,
            None,
            resuming_stored_chat,
            provider_deferred,
            frontend_gone,
        )
    }

    fn spawn_existing_with_expected(
        &mut self,
        identity: &str,
        expected_previous_owner: Option<&GuardianHostedChatDescriptor>,
        resuming_stored_chat: bool,
        provider_deferred: bool,
        frontend_gone: &seeddesk_wait::Flag,
    ) -> Result<GuardianHostedChatDescriptor> {
        validate_chat_identity(identity)?;
        ensure!(
            !frontend_gone.is_raised(),
            "frontend disappeared before chat-host startup began"
        );
        if let Some(host) = self.hosts.get(identity) {
            return Ok(host.descriptor.clone());
        }
        let limit = crate::read_live_chat_host_limit(&self.store.shared_state_directory)?;
        ensure!(
            self.hosts.len() < limit,
            "{CHAT_HOST_CAPACITY_FULL}: this window already owns {limit} live chat hosts"
        );
        let socket_token = compact_socket_token(uuid::Uuid::new_v4());
        let host_nonce = uuid::Uuid::new_v4().simple().to_string();
        let ipc_socket_name = format!("i-{}-{socket_token}.sock", self.guardian_pid);
        ensure!(
            valid_private_socket_leaf(&ipc_socket_name, "i-"),
            "could not form chat-host IPC socket name"
        );
        let bootstrap = ChatHostBootstrap {
            version: CHAT_HOST_BOOTSTRAP_VERSION,
            guardian_pid: self.guardian_pid,
            guardian_epoch: self.guardian_epoch.clone(),
            host_nonce: host_nonce.clone(),
            identity: identity.to_owned(),
            ipc_socket_name: ipc_socket_name.clone(),
            expected_previous_owner_socket: expected_previous_owner
                .map(|host| host.ipc_socket_name.clone()),
            resuming_stored_chat,
            provider_deferred,
            project_root: self.project_root.clone(),
            codex: self.executables.codex.clone(),
            claude: self.executables.claude.clone(),
            gemini: self.executables.gemini.clone(),
            pi: self.executables.pi.clone(),
            rediscover_provider_paths: self.executables.rediscover,
        };
        let mut encoded = serde_json::to_vec(&bootstrap).context("encode chat-host bootstrap")?;
        ensure!(
            encoded.len() as u64 <= MAX_CHAT_HOST_BOOTSTRAP_BYTES,
            "chat-host bootstrap exceeds its bound"
        );
        let guardian_pid = self.guardian_pid;
        // The chat's own control group, marked as an agent's; the host enters
        // it before it runs anything, so all the chat starts is born there.
        let chat_group = chat_group_members(identity);
        let mut command = Command::new(&self.executable);
        command
            .arg(MUTATOR_CHAT_HOST_ARGUMENT)
            .stdin(Stdio::piped())
            .process_group(0);
        unsafe {
            command.pre_exec(move || {
                if let Some(members) = &chat_group {
                    // A group that refuses leaves the host in Mutator's own
                    // group: the chat still starts, and is shown too little.
                    let _ = libc::write(members.as_raw_fd(), b"0".as_ptr().cast(), 1);
                }
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != guardian_pid as libc::pid_t {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "Mutator guardian disappeared during chat-host spawn",
                    ));
                }
                Ok(())
            });
        }
        let startup_requested_unix_ms = now_unix_ms();
        let child = command.spawn().context("start per-chat host process")?;
        let mut starting = AgentStartupGuard::new(child);
        let mut input = starting
            .child_mut()?
            .stdin
            .take()
            .context("chat-host process has no bootstrap input")?;
        encoded.push(b'\n');
        input
            .write_all(&encoded)
            .context("write chat-host bootstrap")?;
        drop(input);
        let ipc_path = self.store.directory.join(&ipc_socket_name);
        let descriptor = GuardianHostedChatDescriptor {
            identity: identity.to_owned(),
            guardian_epoch: self.guardian_epoch.clone(),
            host_nonce,
            ipc_socket_name,
            host_pid: starting.child_mut()?.id(),
        };
        let deadline =
            CHAT_HOST_BOOTSTRAP.deadline(host_pressure::dilated(CHAT_HOST_BOOTSTRAP_TIMEOUT));
        let startup = (|| -> Result<()> {
            // The host publishing its socket changes the store's directory;
            // its exit, the frontend's end and the deadline end the wait too.
            let published = seeddesk_wait::Changes::of(&self.store.directory)
                .context("watch for the chat host's socket")?;
            let exit = seeddesk_wait::Process::of_child(starting.child_mut()?)
                .context("pin the starting chat host")?;
            loop {
                let present = ipc_path.exists();
                if present {
                    let verified = chat_host_round_trip(
                        &self.store,
                        &descriptor,
                        uuid::Uuid::new_v4().hyphenated().to_string(),
                        ChatHostWireCommand::Snapshot {
                            since_revision: None,
                            after_transcript_ordinal: None,
                            merge_manager_hold: None,
                            question_routing: None,
                            merge_manager_socket: None,
                        },
                    )
                    .ok()
                    .and_then(|response| response.payload)
                    .is_some_and(|payload| {
                        matches!(
                            payload,
                            ChatHostWirePayload::Snapshot { snapshot }
                                if snapshot.identity == identity
                                    && snapshot.host_pid == descriptor.host_pid
                        )
                    });
                    if verified {
                        return Ok(());
                    }
                }
                ensure!(
                    !frontend_gone.is_raised(),
                    "frontend disappeared while chat-host startup was pending"
                );
                if let Some(status) = starting.try_wait()? {
                    if self
                        .store
                        .read_chat_startup_refusal(identity)
                        .is_some_and(|refusal| {
                            refusal.at_unix_ms >= startup_requested_unix_ms
                                && refusal.reason == crate::ChatStartupRefusalReason::Capacity
                        })
                    {
                        return Err(GuardianRequestError::new(
                            GuardianRequestFailure::Capacity,
                            CHAT_HOST_CAPACITY_FULL,
                        )
                        .into());
                    }
                    bail!("chat host exited during startup with {status}");
                }
                ensure!(
                    !CHAT_HOST_BOOTSTRAP.expired(deadline),
                    "chat host did not publish its sockets before the startup deadline"
                );
                if present {
                    // The socket exists before the host answers and emits no second readiness
                    // event, so re-poll after a short real-time delay while waking immediately on
                    // host exit or frontend disconnect.
                    seeddesk_wait::first_ready(
                        &[
                            (exit.as_fd(), seeddesk_wait::Interest::Readable),
                            (frontend_gone.as_fd(), seeddesk_wait::Interest::Readable),
                        ],
                        &seeddesk_wait::Once::after(CHAT_HOST_ADMISSION_RETRY),
                    )
                    .context("wait to ask the starting chat host again")?;
                    continue;
                }
                seeddesk_wait::first_ready(
                    &[
                        (published.as_fd(), seeddesk_wait::Interest::Readable),
                        (exit.as_fd(), seeddesk_wait::Interest::Readable),
                        (frontend_gone.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &CHAT_HOST_BOOTSTRAP.until(deadline),
                )
                .context("wait for the chat host to publish its socket")?;
                published
                    .forget()
                    .context("watch for the chat host's socket")?;
            }
        })();
        if let Err(startup_error) = startup {
            // Terminate and reap the child to release its chat flock before cleaning up endpoints
            // or active owner state.
            let mut cleanup_errors = Vec::new();
            match starting.terminate_and_reap() {
                Ok(()) => {
                    // Only a confirmed-dead child makes either cleanup safe.
                    // A failed wait must retain the endpoints and active owner
                    // until a later supervisor can prove the process gone.
                    if let Err(error) = remove_dead_chat_host_endpoints(&self.store, &descriptor) {
                        cleanup_errors.push(format!(
                            "its published endpoints could not be removed ({error:#})"
                        ));
                    }
                    let ownership_cleanup = match expected_previous_owner {
                        Some(previous_host) => restore_failed_chat_host_recovery(
                            &self.store,
                            identity,
                            &descriptor.ipc_socket_name,
                            previous_host,
                        ),
                        None => release_failed_chat_host_start(&self.store, identity),
                    };
                    if let Err(error) = ownership_cleanup {
                        cleanup_errors
                            .push(format!("its durable ownership cleanup failed ({error:#})"));
                    }
                }
                Err(error) => {
                    cleanup_errors.push(format!("its child could not be reaped ({error:#})"))
                }
            }
            if !cleanup_errors.is_empty() {
                bail!(
                    "chat host startup failed ({startup_error:#}); {}",
                    cleanup_errors.join("; ")
                );
            }
            return Err(startup_error);
        }
        let child = starting.disarm()?;
        self.hosts.insert(
            identity.to_owned(),
            GuardianHostedChild {
                child: Some(child),
                descriptor: descriptor.clone(),
            },
        );
        self.crashed_hosts.remove(identity);
        Ok(descriptor)
    }

    fn recover_existing(
        &mut self,
        identity: &str,
        previous_socket: &str,
        frontend_gone: &seeddesk_wait::Flag,
    ) -> Result<GuardianHostedChatDescriptor> {
        validate_chat_identity(identity)?;
        ensure!(
            valid_private_socket_leaf(previous_socket, "i-"),
            "previous chat-host endpoint is not a valid socket leaf"
        );
        if let Some(host) = self.hosts.get(identity) {
            ensure!(
                host.descriptor.ipc_socket_name == previous_socket,
                "live host does not match the frontend's durable owner endpoint"
            );
            return Ok(host.descriptor.clone());
        }
        ensure!(
            self.crashed_hosts.get(identity).map(String::as_str) == Some(previous_socket),
            "{GUARDIAN_UNOBSERVED_HOST_EXIT}"
        );
        let previous = self
            .store
            .read_owner_record(identity)?
            .filter(|record| record.active && record.host.ipc_socket_name == previous_socket)
            .map(|record| record.host)
            .context("the durable owner no longer matches the crashed chat host")?;
        self.spawn_existing_with_expected(identity, Some(&previous), true, false, frontend_gone)
    }

    fn success(
        &self,
        request: &GuardianHostWireRequest,
        host: GuardianHostedChatDescriptor,
    ) -> GuardianHostWireResponse {
        GuardianHostWireResponse {
            version: GUARDIAN_HOST_PROTOCOL_VERSION,
            request_id: Some(request.request_id.clone()),
            guardian_epoch: self.guardian_epoch.clone(),
            ok: true,
            error: None,
            host: Some(host),
        }
    }

    fn failure(
        &self,
        request_id: Option<String>,
        error: impl Into<String>,
    ) -> GuardianHostWireResponse {
        GuardianHostWireResponse {
            version: GUARDIAN_HOST_PROTOCOL_VERSION,
            request_id,
            guardian_epoch: self.guardian_epoch.clone(),
            ok: false,
            error: Some(bounded_chat_control_text(
                &error.into(),
                MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
            )),
            host: None,
        }
    }

    fn remember(
        &mut self,
        request: &GuardianHostWireRequest,
        fingerprint: [u8; 32],
        response: GuardianHostWireResponse,
    ) {
        // Omit Locate polls from receipts so they do not evict SpawnExisting/RecoverExisting
        // idempotency entries.
        if !Self::records(&request.command) {
            return;
        }
        if self.receipts.contains_key(&request.request_id) {
            return;
        }
        while self.receipts.len() >= MAX_HOST_COMMAND_RECEIPTS {
            let Some(oldest) = self.receipt_order.pop_front() else {
                self.receipts.clear();
                break;
            };
            self.receipts.remove(&oldest);
        }
        self.receipt_order.push_back(request.request_id.clone());
        self.receipts
            .insert(request.request_id.clone(), (fingerprint, response));
    }
}

pub fn chat_host_snapshot_is_safe_to_retire(snapshot: &ChatHostSnapshotWire) -> bool {
    // A parked provider's wait is the host's own work: only a running host
    // can be resumed by it, and the host refuses to retire while one stands.
    !snapshot.provider_parked
        && chat_host_state_is_safe_to_retire(
            &snapshot.status,
            snapshot.background_tasks,
            snapshot.live_subordinate_agents,
            snapshot.durable_pending_messages,
            snapshot.build_in_progress,
            // A host still owing a shared VM slot is not one to ask about: only
            // its own reaping frees that slot, and it refuses until it has.
            snapshot
                .vm
                .as_ref()
                .is_some_and(|vm| vm.phase != "off" && vm.phase != "failed"),
            // The host's end is the end of the person's window grant: a chat
            // controlling a window, or paused while the person uses it, keeps
            // its host after the Mutator window closes.
            snapshot
                .window_control
                .as_ref()
                .is_some_and(seeddesk_core::window_access::WindowSessionStatus::holds_a_grant),
        )
}

pub fn chat_host_state_is_safe_to_retire(
    status: &str,
    background_tasks: usize,
    live_subordinate_agents: usize,
    durable_pending_messages: usize,
    build_in_progress: bool,
    holds_a_vm: bool,
    holds_a_window: bool,
) -> bool {
    let failed = status.starts_with("failed:");
    let settled = status == "ready" || failed;
    settled
        && background_tasks == 0
        && live_subordinate_agents == 0
        && !build_in_progress
        && !holds_a_vm
        && !holds_a_window
        // Ready hosts must still drain queued messages, whereas a failed host cannot deliver them
        // and those entries are already durable for the next host's recovery.
        && (failed || durable_pending_messages == 0)
}

pub fn guardian_host_fingerprint(command: &GuardianHostWireCommand) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"seeddesk-guardian-host-command-v1");
    match command {
        GuardianHostWireCommand::ClaimFrontendRecovery { identity } => {
            hash.update([4]);
            hash_host_command_part(&mut hash, identity.as_bytes());
        }
        GuardianHostWireCommand::SpawnExisting {
            identity,
            resuming_stored_chat,
            provider_deferred,
        } => {
            hash.update([1]);
            hash_host_command_part(&mut hash, identity.as_bytes());
            hash.update([u8::from(*resuming_stored_chat)]);
            hash.update([u8::from(*provider_deferred)]);
        }
        GuardianHostWireCommand::Locate { identity } => {
            hash.update([2]);
            hash_host_command_part(&mut hash, identity.as_bytes());
        }
        GuardianHostWireCommand::RecoverExisting {
            identity,
            previous_socket,
        } => {
            hash.update([3]);
            hash_host_command_part(&mut hash, identity.as_bytes());
            hash_host_command_part(&mut hash, previous_socket.as_bytes());
        }
    }
    hash.finalize().into()
}

pub fn validate_chat_identity(identity: &str) -> Result<()> {
    ensure!(
        is_chat_identity(identity),
        "chat identity must contain exactly 32 lowercase hexadecimal bytes"
    );
    Ok(())
}

pub fn serve_guardian_host_channel(
    mut stream: UnixStream,
    registry: Arc<Mutex<GuardianHostRegistry>>,
    frontend_gone: Arc<seeddesk_wait::Flag>,
) {
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(Some(host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT)));
    let mut pending = Vec::new();
    loop {
        if frontend_gone.is_raised() {
            return;
        }
        // Pin pidfds without holding the registry mutex across wait; the service thread keeps
        // ownership for PR_SET_PDEATHSIG.
        let mut unobserved = false;
        let hosts = match registry.lock() {
            Ok(mut registry) => {
                registry.reap();
                registry
                    .hosts
                    .iter()
                    .filter_map(|(identity, host)| {
                        match seeddesk_wait::Process::pin(host.descriptor.host_pid) {
                            Ok(Some(process)) => Some((identity.clone(), process)),
                            Ok(None) | Err(_) => {
                                unobserved = true;
                                None
                            }
                        }
                    })
                    .collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        let mut inputs = vec![
            (stream.as_fd(), seeddesk_wait::Interest::Readable),
            (frontend_gone.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        inputs.extend(
            hosts
                .iter()
                .map(|(_, process)| (process.as_fd(), seeddesk_wait::Interest::Readable)),
        );
        // Fall back to bounded polling when a child could not be pinned so resource exhaustion
        // never drops supervision.
        let ready = if unobserved {
            seeddesk_wait::first_ready(&inputs, &seeddesk_wait::Once::after(Duration::from_secs(5)))
        } else {
            seeddesk_wait::first_ready(&inputs, &seeddesk_wait::Forever)
        };
        match ready {
            Ok(Some(0)) => {}
            Ok(Some(1)) | Err(_) => return,
            Ok(Some(index)) => {
                if let Ok(mut registry) = registry.lock() {
                    if let Some((identity, _)) = hosts.get(index - 2) {
                        registry.reap_identity(identity);
                    }
                }
                continue;
            }
            Ok(None) => continue,
        }
        let mut chunk = [0_u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(count) => {
                if pending.len().saturating_add(count) > MAX_GUARDIAN_HOST_FRAME_BYTES {
                    return;
                }
                if pending.try_reserve(count).is_err() {
                    return;
                }
                pending.extend_from_slice(&chunk[..count]);
                while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                    let Ok(request) =
                        serde_json::from_slice::<GuardianHostWireRequest>(&pending[..=newline])
                    else {
                        return;
                    };
                    pending.drain(..=newline);
                    let response = match registry.lock() {
                        Ok(mut registry) => registry.answer(&request, &frontend_gone),
                        Err(_) => return,
                    };
                    let Ok(mut encoded) = serde_json::to_vec(&response) else {
                        return;
                    };
                    if encoded.len().saturating_add(1) > MAX_GUARDIAN_HOST_FRAME_BYTES {
                        return;
                    }
                    encoded.push(b'\n');
                    // The socket's write timeout only ends one wait early:
                    // whether the window took its answer in time is decided
                    // on the watchdog.
                    let written = seeddesk_core::unix_socket::Watched::new(
                        &stream,
                        GUARDIAN_HOST_WINDOW_READ,
                        None,
                        Some(host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT)),
                    )
                    .and_then(|mut writer| writer.write_all(&encoded));
                    if written.is_err() {
                        return;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            _ => return,
        }
    }
}

pub struct GuardianHostServiceSession {
    pub stream: UnixStream,
    pub frontend_gone: Arc<seeddesk_wait::Flag>,
    pub completed: SyncSender<()>,
}

/// Must run on a guardian-lifetime thread because Linux binds PR_SET_PDEATHSIG to the spawning
/// thread, not the process.
pub fn guardian_host_service_loop<F>(sessions: Receiver<GuardianHostServiceSession>, mut serve: F)
where
    F: FnMut(UnixStream, Arc<seeddesk_wait::Flag>),
{
    while let Ok(session) = sessions.recv() {
        serve(session.stream, session.frontend_gone);
        let _ = session.completed.send(());
    }
}

pub fn serve_guardian_host_sessions(
    sessions: Receiver<GuardianHostServiceSession>,
    registry: Arc<Mutex<GuardianHostRegistry>>,
) {
    guardian_host_service_loop(sessions, move |stream, frontend_gone| {
        serve_guardian_host_channel(stream, Arc::clone(&registry), frontend_gone);
    });
}

/// Copy (never hard-link) and atomically rename so no external path aliases a generation inode and
/// active callers keep theirs.
pub fn publish_repository_command_line_client(store: &ChatStore, source: &Path) -> Result<PathBuf> {
    let source = fs::canonicalize(source)
        .with_context(|| format!("resolve command-line client source {}", source.display()))?;
    let mut reader = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&source)
        .with_context(|| format!("open command-line client source {}", source.display()))?;
    let metadata = reader
        .metadata()
        .with_context(|| format!("inspect command-line client source {}", source.display()))?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        "command-line client source {} is not an executable file",
        source.display()
    );
    let target = store
        .shared_state_directory
        .join(REPOSITORY_COMMAND_LINE_CLIENT_NAME);
    let staged = store.shared_state_directory.join(format!(
        ".{REPOSITORY_COMMAND_LINE_CLIENT_NAME}-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let mode = metadata.permissions().mode() & 0o555;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&staged)
        .with_context(|| format!("stage command-line client {}", staged.display()))?;
    let published = io::copy(&mut reader, &mut writer)
        .context("copy the command-line client")
        .and_then(|_| {
            writer
                .sync_all()
                .context("make the command-line client durable")
        })
        .and_then(|()| {
            fs::set_permissions(&staged, fs::Permissions::from_mode(mode))
                .context("finish command-line client permissions")
        })
        .and_then(|()| {
            fs::rename(&staged, &target)
                .with_context(|| format!("publish command-line client {}", target.display()))
        });
    if let Err(error) = published {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    Ok(target)
}

/// Keeps the guardian free of Wayland objects, providers, and per-chat state so frontend aborts can
/// replace the window while chat hosts preserve work continuity; builds the `SDScheduler --service
/// --repo <canonical>` command.
fn sdscheduler_service_command(binary: &Path, root: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .arg("--service")
        .arg("--repo")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    set_sdscheduler_service_environment(&mut command);
    command
}

fn set_sdscheduler_service_environment(command: &mut Command) {
    command.env_clear();
    for name in [
        "HOME",
        "USER",
        "LOGNAME",
        "PATH",
        "LANG",
        "LC_ALL",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "SSH_AUTH_SOCK",
        "XDG_RUNTIME_DIR",
        "SEEDDESK_RUNTIME_LAYOUT",
        seeddesk_core::resource_control::BACKGROUND_WORK_SOCKET_ENV,
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}

fn installed_sdscheduler_binary() -> Result<PathBuf> {
    use seeddesk_core::locations::{RuntimeLocations, SDSCHEDULER_PATH};
    let layout = RuntimeLocations::from_session()?;
    let binary = layout.resolve(SDSCHEDULER_PATH);
    seeddesk_core::runtime_trust::verify_desktop_entry(
        &binary,
        seeddesk_core::runtime_trust::RuntimeEntry::Executable,
    )?;
    Ok(binary)
}

/// Background handle keeping `SDScheduler --service --repo <canonical>` running
/// while this guardian lives, standing by if another instance already serves
/// the repository socket.
struct SdSchedulerSupervisor {
    stop: Arc<seeddesk_wait::Flag>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for SdSchedulerSupervisor {
    fn drop(&mut self) {
        self.stop.raise();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn file_sha256_hex(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Some(seeddesk_core::digest::hex(hasher.finalize()))
}

/// Cached SHA-256 of the installed `SDScheduler` executable, recomputed only
/// when its metadata changes so standby checks do zero file I/O at steady state.
#[derive(Default)]
struct CachedBinaryDigest {
    stamp: Option<(u64, i64, i64, u64)>,
    sha256: Option<String>,
}

impl CachedBinaryDigest {
    fn of(&mut self, path: &Path) -> Option<&str> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path).ok()?;
        let stamp = (meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.len());
        if self.stamp != Some(stamp) {
            self.sha256 = file_sha256_hex(path);
            self.stamp = Some(stamp);
        }
        self.sha256.as_deref()
    }
}

/// Asks an external `SDScheduler` on `socket` to drain only when its binary differs from
/// `expected_binary_sha256` and it has no active, waiting, or running jobs, avoiding interrupting
/// live work.
fn maybe_drain_stale_external_sdscheduler(
    socket: &Path,
    expected_binary_sha256: &str,
    timeout: Duration,
) -> bool {
    let Ok(status) = seeddesk_workflow::sdscheduler_ipc::status(socket, timeout) else {
        return false;
    };
    if status.binary_sha256.as_deref() == Some(expected_binary_sha256) {
        return false;
    }
    let idle = status.active.is_empty()
        && status.waiting.is_empty()
        && status.runs.is_empty()
        && !status.draining;
    if !idle {
        return false;
    }
    match seeddesk_workflow::sdscheduler_ipc::drain_service(socket, timeout) {
        Ok(_) => {
            let _ = diagnostic_line(format!(
                "sdscheduler_service_stale_drained running_sha={} expected_sha={}\n",
                serde_json::to_string(&status.binary_sha256).unwrap_or_default(),
                serde_json::to_string(expected_binary_sha256).unwrap_or_default(),
            ));
            true
        }
        Err(_) => false,
    }
}

/// Where the service the supervisor starts says that it takes requests: a
/// datagram socket in a directory only this account can enter, whose path
/// the service is given as `NOTIFY_SOCKET`.
struct ReadyListener {
    socket: std::os::unix::net::UnixDatagram,
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl ReadyListener {
    fn new() -> io::Result<Self> {
        let parent = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|directory| directory.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let directory = tempfile::Builder::new()
            .prefix("sdscheduler-ready-")
            .tempdir_in(parent)?;
        let path = directory.path().join("notify");
        // The service cannot name a longer path in its address, and would
        // then never say that it is ready.
        if path.as_os_str().len() >= 108 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is too long for a socket address", path.display()),
            ));
        }
        let socket = std::os::unix::net::UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            path,
            _directory: directory,
        })
    }

    /// Whether any datagram waiting now says the service is ready; reads
    /// every one that waits, so a stale one never speaks for a later start.
    fn heard_ready(&self) -> bool {
        let mut buffer = [0_u8; 4096];
        let mut ready = false;
        while let Ok(length) = self.socket.recv(&mut buffer) {
            ready |= crate::sdscheduler_readiness::says_ready(&buffer[..length]);
        }
        ready
    }
}

fn supervise_sdscheduler_service(
    root: PathBuf,
    shared: PathBuf,
    readiness: Arc<crate::sdscheduler_readiness::SchedulerReadiness>,
) -> Option<SdSchedulerSupervisor> {
    use crate::sdscheduler_readiness::SchedulerPhase;
    let binary = match installed_sdscheduler_binary() {
        Ok(binary) => binary,
        Err(error) => {
            let _ = diagnostic_line(format!(
                "sdscheduler_service_unavailable reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            return None;
        }
    };
    let stop = Arc::new(seeddesk_wait::Flag::new().ok()?);
    let thread_stop = Arc::clone(&stop);
    let guardian_pid = std::process::id();
    let thread = thread::Builder::new()
        .name("mutator-sdscheduler-supervisor".to_owned())
        .spawn(move || {
            let socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&shared);
            let listener = match ReadyListener::new() {
                Ok(listener) => Some(listener),
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "sdscheduler_service_readiness_unheard reason={}\n",
                        serde_json::to_string(&error.to_string()).unwrap_or_default()
                    ));
                    None
                }
            };
            let mut backoff = Duration::from_secs(1);
            let standby_interval = Duration::from_secs(2);
            let mut binary_digest = CachedBinaryDigest::default();
            while !thread_stop.is_raised() {
                if seeddesk_workflow::sdscheduler_ipc::is_listening(&socket) {
                    readiness.set(SchedulerPhase::Unwatched);
                    if let Some(expected_sha) = binary_digest.of(&binary) {
                        if maybe_drain_stale_external_sdscheduler(
                            &socket,
                            expected_sha,
                            Duration::from_secs(2),
                        ) {
                            for _ in 0..20 {
                                if thread_stop.is_raised()
                                    || !seeddesk_workflow::sdscheduler_ipc::is_listening(&socket)
                                {
                                    break;
                                }
                                let _ = seeddesk_wait::first_ready(
                                    &[(thread_stop.as_fd(), seeddesk_wait::Interest::Readable)],
                                    &seeddesk_wait::Once::after(Duration::from_millis(100)),
                                );
                            }
                            continue;
                        }
                    }
                    let _ = seeddesk_wait::first_ready(
                        &[(thread_stop.as_fd(), seeddesk_wait::Interest::Readable)],
                        &seeddesk_wait::Once::after(standby_interval),
                    );
                    continue;
                }
                let mut command = sdscheduler_service_command(&binary, &root);
                if let Some(listener) = &listener {
                    // Whatever an earlier process said is no word of this one.
                    listener.heard_ready();
                    command.env("NOTIFY_SOCKET", &listener.path);
                }
                // SAFETY: pre_exec only calls async-signal-safe prctl/getppid.
                unsafe {
                    command.pre_exec(move || {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                        if libc::getppid() != guardian_pid as libc::pid_t {
                            return Err(io::Error::from_raw_os_error(libc::ECHILD));
                        }
                        Ok(())
                    });
                }
                let started = seeddesk_core::clock::behaviour();
                let mut child = match command.spawn() {
                    Ok(child) => child,
                    Err(error) => {
                        let _ = seeddesk_workflow::sdscheduler_ipc::record_service_stopped(&shared);
                        readiness.set(SchedulerPhase::Ended {
                            why: format!("it could not be started: {error}"),
                        });
                        let _ = diagnostic_line(format!(
                            "sdscheduler_service_start_failed reason={} retry_ms={}\n",
                            serde_json::to_string(&error.to_string()).unwrap_or_default(),
                            backoff.as_millis()
                        ));
                        let _ = seeddesk_wait::first_ready(
                            &[(thread_stop.as_fd(), seeddesk_wait::Interest::Readable)],
                            &seeddesk_wait::Once::after(backoff),
                        );
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                        continue;
                    }
                };
                let pid = child.id();
                let _ = diagnostic_line(format!("sdscheduler_service_started pid={pid}\n"));
                readiness.set(match listener {
                    Some(_) => SchedulerPhase::Starting { pid },
                    None => SchedulerPhase::Unwatched,
                });
                let waited = seeddesk_wait::Process::of_child(&child).and_then(|process| {
                    let mut ready = false;
                    loop {
                        let mut descriptors = vec![
                            (process.as_fd(), seeddesk_wait::Interest::Readable),
                            (thread_stop.as_fd(), seeddesk_wait::Interest::Readable),
                        ];
                        let hearing = listener.as_ref().filter(|_| !ready);
                        if let Some(listener) = hearing {
                            descriptors
                                .push((listener.socket.as_fd(), seeddesk_wait::Interest::Readable));
                        }
                        match seeddesk_wait::first_ready(&descriptors, &seeddesk_wait::Forever)? {
                            Some(2) => {
                                if hearing.is_some_and(ReadyListener::heard_ready) {
                                    ready = true;
                                    readiness.set(SchedulerPhase::Ready { pid });
                                    let _ = diagnostic_line(format!(
                                        "sdscheduler_service_ready pid={pid}\n"
                                    ));
                                }
                            }
                            other => break Ok(other),
                        }
                    }
                });
                if thread_stop.is_raised() || !matches!(waited, Ok(Some(0))) {
                    // SAFETY: child PID is live and owned by this supervisor.
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGTERM);
                    }
                    if let Ok(process) = seeddesk_wait::Process::of_child(&child) {
                        let _ = seeddesk_wait::first_ready(
                            &[(process.as_fd(), seeddesk_wait::Interest::Readable)],
                            &seeddesk_wait::Once::after(Duration::from_secs(5)),
                        );
                    }
                    if child.try_wait().ok().flatten().is_none() {
                        let _ = child.kill();
                    }
                    let status = child.wait().ok();
                    readiness.set(SchedulerPhase::Ended {
                        why: "the guardian stopped it".to_owned(),
                    });
                    let _ = diagnostic_line(format!(
                        "sdscheduler_service_stopped pid={pid} status={}\n",
                        serde_json::to_string(
                            &status.map_or_else(|| "unknown".to_owned(), |s| s.to_string())
                        )
                        .unwrap_or_default()
                    ));
                    if thread_stop.is_raised() {
                        break;
                    }
                } else {
                    let status = child.wait().ok();
                    let _ = seeddesk_workflow::sdscheduler_ipc::record_service_stopped(&shared);
                    readiness.set(SchedulerPhase::Ended {
                        why: status.map_or_else(
                            || "it ended".to_owned(),
                            |status| format!("it ended ({status})"),
                        ),
                    });
                    if seeddesk_core::clock::behaviour().saturating_duration_since(started)
                        >= Duration::from_secs(30)
                    {
                        backoff = Duration::from_secs(1);
                    }
                    let _ = diagnostic_line(format!(
                        "sdscheduler_service_ended pid={pid} status={} restart_ms={}\n",
                        serde_json::to_string(
                            &status.map_or_else(|| "unknown".to_owned(), |s| s.to_string())
                        )
                        .unwrap_or_default(),
                        backoff.as_millis()
                    ));
                }
                let _ = seeddesk_wait::first_ready(
                    &[(thread_stop.as_fd(), seeddesk_wait::Interest::Readable)],
                    &seeddesk_wait::Once::after(backoff),
                );
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        })
        .ok()?;
    Some(SdSchedulerSupervisor {
        stop,
        thread: Some(thread),
    })
}

pub fn run_mutator_guardian(launch_activation_token: Option<String>) -> Result<()> {
    run_mutator_guardian_recovery(launch_activation_token, None)
}

pub fn run_mutator_guardian_recovery(
    launch_activation_token: Option<String>,
    recovery: Option<&str>,
) -> Result<()> {
    let executable = std::env::current_exe().context("locate Mutator executable for guardian")?;
    let guardian_pid = std::process::id();
    let guardian_epoch = uuid::Uuid::new_v4().hyphenated().to_string();
    let registry =
        GuardianHostRegistry::new(executable.clone(), guardian_pid, guardian_epoch.clone())?;
    let sdscheduler_readiness = Arc::new(crate::sdscheduler_readiness::SchedulerReadiness::new());
    let _sdscheduler_service = supervise_sdscheduler_service(
        registry.project_root.clone(),
        registry.store.shared_state_directory.clone(),
        Arc::clone(&sdscheduler_readiness),
    );
    // Builds wait for the service the guardian starts to take requests; with
    // none started here, they ask whatever serves the socket, as before.
    let sdscheduler_readiness = _sdscheduler_service.as_ref().map(|_| sdscheduler_readiness);
    // The desk must never fail to open over this convenience: a store that
    // will not take the copy costs the host terminal its stable client and
    // nothing else.
    match publish_repository_command_line_client(&registry.store, &executable) {
        Ok(path) => {
            let _ = diagnostic_line(format!(
                "mutator_cli_client_published path={}\n",
                path.display()
            ));
        }
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_cli_client_unpublished reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }
    // Keeps the read-only canonical copy used by chat workspaces current for the guardian's
    // lifetime; non-fatal if the thread fails to spawn since chat hosts still ensure a copy exists
    // (costing only freshness).
    let canonical_root = registry.project_root.clone();
    if let Err(error) = thread::Builder::new()
        .name("mutator-canonical-source".to_owned())
        .spawn(move || crate::canonical_source::keep_canonical_source_current(canonical_root))
    {
        let _ = diagnostic_line(format!(
            "mutator_canonical_source_keeper_unstarted reason={}\n",
            serde_json::to_string(&error.to_string()).unwrap_or_default()
        ));
    }
    // Started here rather than supervise_frontends so headless tests do not run the user's real
    // toolchain sync or asset-repository keeper.
    crate::rust_toolchain_sync::start(registry.project_root.clone());
    let keeper_stop = seeddesk_wait::Flag::new()
        .map(Arc::new)
        .map_err(|error| {
            let _ = diagnostic_line(format!(
                "asset_repositories_keeper_unavailable reason={}\n",
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
        })
        .ok();
    let _keeper = keeper_stop.as_ref().and_then(|stop| {
        crate::asset_repositories::start_keeper(Arc::clone(stop), registry.project_root.clone())
    });
    // Rebuilds every clone's apps against canonical's committed state whenever canonical or a clone
    // moves; any in-flight build sandbox dies with this process.
    let _builder = keeper_stop.as_ref().and_then(|stop| {
        crate::asset_repositories::builder::start_builder(
            registry.project_root.clone(),
            Arc::clone(stop),
            sdscheduler_readiness.clone(),
        )
    });
    let supervised = supervise_frontends_recovery(
        registry,
        || {
            let mut command = Command::new(&executable);
            command.arg(MUTATOR_FRONTEND_ARGUMENT);
            command
        },
        launch_activation_token,
        recovery,
    );
    if let Some(stop) = keeper_stop {
        stop.raise();
    }
    supervised
}

/// Supervises frontend windows sequentially: a clean exit detaches the guardian and retires idle
/// hosts, while a crash restarts after `wait_out_restart_delay` (behaviour time so headless tests
/// control replacement via their clock).
#[cfg(any(test, feature = "test-support"))]
pub fn supervise_frontends(
    registry: GuardianHostRegistry,
    frontend: impl Fn() -> Command,
    launch_activation_token: Option<String>,
) -> Result<()> {
    supervise_frontends_recovery(registry, frontend, launch_activation_token, None)
}

fn select_frontend_recovery_ownership(
    store: &ChatStore,
    requested: Option<&str>,
) -> Result<GuardianRecoveryOwnership> {
    let recovery = match requested {
        Some(identity) => {
            let lease = crate::try_claim_frontend_recovery(store, identity)?
                .context("The requested drafts already belong to another window")?;
            crate::read_frontend_draft_file(store, identity)?;
            crate::harness_wishlist::read_wishlist_recovery(store, identity)?;
            lease
        }
        None => match crate::claim_available_frontend_recovery(store) {
            Ok(recovery) => recovery,
            Err(error) => {
                return Ok(GuardianRecoveryOwnership {
                    identity: uuid::Uuid::new_v4().hyphenated().to_string(),
                    lease: None,
                    problem: Some(format!("{error:#}")),
                })
            }
        },
    };
    Ok(GuardianRecoveryOwnership {
        identity: recovery.identity,
        lease: Some(recovery.lease),
        problem: None,
    })
}

fn supervise_frontends_recovery(
    mut registry: GuardianHostRegistry,
    frontend: impl Fn() -> Command,
    mut launch_activation_token: Option<String>,
    requested_recovery: Option<&str>,
) -> Result<()> {
    let guardian_pid = registry.guardian_pid;
    let guardian_epoch = registry.guardian_epoch.clone();
    let frontend_draft_store = registry.store.clone();
    registry.recovery_ownership = Some(select_frontend_recovery_ownership(
        &frontend_draft_store,
        requested_recovery,
    )?);
    let recovery_identity = registry
        .recovery_ownership
        .as_ref()
        .unwrap()
        .identity
        .clone();
    // This typed kernel lease lives through frontend replacements and final
    // host retirement, independently of the fresh authentication epoch.
    let host_registry = Arc::new(Mutex::new(registry));
    let (host_session_sender, host_sessions) = mpsc::sync_channel(1);
    let service_registry = Arc::clone(&host_registry);
    let host_service = thread::Builder::new()
        .name(format!("mutator-guardian-hosts-{guardian_pid}"))
        .spawn(move || serve_guardian_host_sessions(host_sessions, service_registry))
        .context("start persistent guardian-host service")?;
    let mut consecutive_failures = 0_u32;
    let mut orphan_sweep = None;
    loop {
        // Starts an async orphan VM sweep before startup and on every frontend replacement so a
        // frontend crash cannot leave a VM slot held by nothing.
        orphan_sweep = start_orphan_vm_sweep(&frontend_draft_store, orphan_sweep);
        let (guardian_host_stream, frontend_host_stream) =
            UnixStream::pair().context("create private guardian-host capability")?;
        let mut command = frontend();
        command
            .env(MUTATOR_GUARDIAN_EPOCH_ENV, &guardian_epoch)
            .env(MUTATOR_RECOVERY_ID_ENV, &recovery_identity);
        if let Some(problem) = host_registry.lock().ok().and_then(|registry| {
            registry
                .recovery_ownership
                .as_ref()
                .and_then(|ownership| ownership.problem.clone())
        }) {
            command.env(MUTATOR_RECOVERY_PROBLEM_ENV, problem);
        } else {
            command.env_remove(MUTATOR_RECOVERY_PROBLEM_ENV);
        }
        set_frontend_activation_environment(&mut command, launch_activation_token.as_deref());
        let mut launch = crate::inheriting_launch(&command);
        launch
            .env(
                MUTATOR_GUARDIAN_HOST_FD_ENV,
                ChildValue::number(Slot::MUTATOR_GUARDIAN_HOST),
            )
            .inherit(frontend_host_stream.as_fd(), Slot::MUTATOR_GUARDIAN_HOST);
        let spawned = launch.prepare().and_then(|mut prepared| {
            unsafe {
                prepared.command().pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != guardian_pid as libc::pid_t {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "Mutator guardian disappeared during frontend spawn",
                        ));
                    }
                    Ok(())
                });
            }
            prepared.spawn()
        });
        drop(launch);
        let started = seeddesk_core::clock::behaviour();
        let mut frontend = match spawned {
            Ok(frontend) => {
                launch_activation_token = None;
                frontend
            }
            Err(error) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                let delay = mutator_frontend_restart_delay(consecutive_failures);
                diagnostic_line(format!(
                    "mutator_frontend_spawn_failed guardian_pid={guardian_pid} reason={} restart_ms={}\n",
                    serde_json::to_string(&error.to_string()).unwrap_or_default(),
                    delay.as_millis()
                ))?;
                wait_out_restart_delay(delay);
                continue;
            }
        };
        drop(frontend_host_stream);
        let frontend_gone = Arc::new(
            seeddesk_wait::Flag::new().context("make the frontend's end for its host service")?,
        );
        let (service_completed, service_completion) = mpsc::sync_channel(1);
        if let Err(error) = host_session_sender.send(GuardianHostServiceSession {
            stream: guardian_host_stream,
            frontend_gone: Arc::clone(&frontend_gone),
            completed: service_completed,
        }) {
            terminate_process_tree(&mut frontend);
            return Err(error).context("hand frontend to persistent guardian-host service");
        }
        diagnostic_line(format!(
            "mutator_frontend_started guardian_pid={guardian_pid} frontend_pid={}\n",
            frontend.id()
        ))?;
        let status = loop {
            match frontend.wait() {
                Ok(status) => break status,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    // Fail the guardian closed if wait errors, preventing two frontends from
                    // overlapping on recovered chats.
                    let _ = frontend.kill();
                    frontend_gone.raise();
                    return Err(error).context("wait for Mutator frontend without overlap");
                }
            }
        };
        // Cancel any in-flight host bootstrap before joining so a crashing frontend does not block
        // its replacement.
        frontend_gone.raise();
        service_completion
            .recv()
            .context("persistent guardian-host service stopped unexpectedly")?;
        if status.success() {
            let _ = diagnostic_line(format!(
                "mutator_frontend_detached guardian_pid={guardian_pid}\n"
            ));
            let mut store_changes =
                crate::events::store::StoreWatch::new(frontend_draft_store.clone())?;
            let mut draft_retirement_failures = 0_u32;
            let mut next_draft_retirement = seeddesk_core::clock::behaviour();
            let mut retirement_retry = false;
            let mut unexamined = host_registry
                .lock()
                .map_err(|_| anyhow::anyhow!("guardian host registry was poisoned"))?
                .hosts
                .len();
            loop {
                let remaining = {
                    let mut registry = host_registry
                        .lock()
                        .map_err(|_| anyhow::anyhow!("guardian host registry was poisoned"))?;
                    retirement_retry |=
                        registry.retire_detached_hosts(MAX_GUARDIAN_RECOVERIES_PER_LOOP);
                    unexamined = unexamined.saturating_sub(MAX_GUARDIAN_RECOVERIES_PER_LOOP);
                    registry.reap();
                    registry.hosts.len()
                };
                if remaining == 0 {
                    if seeddesk_core::clock::behaviour() < next_draft_retirement {
                        poll_terminated_child_reaper();
                        #[allow(clippy::disallowed_methods)]
                        // sleep: exempt retiring the frontend's draft failed, and its retry
                        // backoff is a delay by design that only time ends
                        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                            next_draft_retirement
                                .saturating_duration_since(seeddesk_core::clock::behaviour()),
                        ));
                        continue;
                    }
                    let owns_recovery = host_registry.lock().ok().is_some_and(|registry| {
                        registry
                            .recovery_ownership
                            .as_ref()
                            .is_some_and(|ownership| ownership.lease.is_some())
                    });
                    match if owns_recovery {
                        retire_frontend_draft(&frontend_draft_store, &recovery_identity)
                    } else {
                        Ok(())
                    } {
                        Ok(()) => {
                            let _ = diagnostic_line(format!(
                                "mutator_frontend_draft_retired guardian_epoch={guardian_epoch}\n"
                            ));
                        }
                        Err(error) => {
                            draft_retirement_failures = draft_retirement_failures.saturating_add(1);
                            let delay = mutator_frontend_restart_delay(draft_retirement_failures);
                            next_draft_retirement = seeddesk_core::clock::behaviour() + delay;
                            if draft_retirement_failures == 1 {
                                let _ = diagnostic_line(format!(
                                    "mutator_frontend_draft_retirement_failed guardian_epoch={} reason={} retry_ms={}\n",
                                    guardian_epoch,
                                    serde_json::to_string(&format!("{error:#}"))
                                        .unwrap_or_default(),
                                    delay.as_millis()
                                ));
                            }
                            // A new guardian can never adopt this exact epoch, so keep this
                            // supervisor alive until both unlinks are durably fenced rather than
                            // leaking unreachable state after a power loss.
                            continue;
                        }
                    }
                    diagnostic_line(format!(
                        "mutator_guardian_quiescent guardian_pid={guardian_pid}\n"
                    ))?;
                    drop(host_session_sender);
                    host_service.join().map_err(|_| {
                        anyhow::anyhow!("persistent guardian-host service panicked")
                    })?;
                    return Ok(());
                }
                poll_terminated_child_reaper();
                // Finish this bounded pass before sleeping. Subsequent
                // passes require a durable change or child lifecycle event.
                if unexamined > 0 {
                    continue;
                }
                let hosts = host_registry
                    .lock()
                    .map_err(|_| anyhow::anyhow!("guardian host registry was poisoned"))?
                    .hosts
                    .values()
                    .filter_map(|host| {
                        seeddesk_wait::Process::pin(host.descriptor.host_pid)
                            .ok()
                            .flatten()
                    })
                    .collect::<Vec<_>>();
                retirement_retry |= hosts.len() != remaining;
                let retry = retirement_retry
                    .then(|| seeddesk_core::clock::behaviour() + Duration::from_secs(5));
                struct RetireBound(Option<seeddesk_core::clock::Until>);
                impl seeddesk_wait::Bound for RetireBound {
                    fn remaining(&self) -> Option<Duration> {
                        self.0
                            .as_ref()
                            .map_or(Some(Duration::MAX), seeddesk_wait::Bound::remaining)
                    }
                    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
                        self.0.as_ref().and_then(seeddesk_wait::Bound::moved)
                    }
                }
                let bound = RetireBound(retry.map(seeddesk_core::clock::behaviour_until));
                loop {
                    let ready = {
                        let mut endings = hosts
                            .iter()
                            .map(|host| (host.as_fd(), seeddesk_wait::Interest::Readable))
                            .collect::<Vec<_>>();
                        endings.push((store_changes.as_fd(), seeddesk_wait::Interest::Readable));
                        seeddesk_wait::first_ready(&endings, &bound)
                            .context("wait for a detached chat host")?
                    };
                    let changed = store_changes.take()?;
                    if ready != Some(hosts.len()) || changed.resync || changed.settings {
                        break;
                    }
                    let registry = host_registry
                        .lock()
                        .map_err(|_| anyhow::anyhow!("guardian host registry was poisoned"))?;
                    if changed
                        .metadata
                        .iter()
                        .any(|identity| registry.hosts.contains_key(identity))
                    {
                        break;
                    }
                }
                retirement_retry = false;
                unexamined = host_registry
                    .lock()
                    .map_err(|_| anyhow::anyhow!("guardian host registry was poisoned"))?
                    .hosts
                    .len();
            }
        }
        consecutive_failures =
            if seeddesk_core::clock::behaviour_since(started) >= Duration::from_secs(30) {
                1
            } else {
                consecutive_failures.saturating_add(1)
            };
        let delay = mutator_frontend_restart_delay(consecutive_failures);
        let _ = diagnostic_line(format!(
            "mutator_frontend_crashed guardian_pid={guardian_pid} status={status} restart_ms={}\n",
            delay.as_millis()
        ));
        wait_out_restart_delay(delay);
    }
}

/// Waits `delay` on the behaviour clock (`FRONTEND_RESTART_BACKOFF`) so live sessions sleep
/// normally while headless tests move simulated time to trigger frontend replacement.
fn wait_out_restart_delay(delay: Duration) {
    let backoff = FRONTEND_RESTART_BACKOFF.until(seeddesk_core::clock::behaviour() + delay);
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt the frontend's crash-restart backoff is a delay by design,
    // which only time ends
    let _ = seeddesk_wait::pause(&backoff);
}

pub const FRONTEND_RESTART_BACKOFF: seeddesk_core::clock::Timer =
    seeddesk_core::clock::Timer::named("mutator.frontend_restart_backoff");

/// Clear inherited activation env vars first so guardian replacements never reuse stale tokens.
fn set_frontend_activation_environment(command: &mut Command, token: Option<&str>) {
    command
        .env_remove(XDG_ACTIVATION_TOKEN_ENVIRONMENT)
        .env_remove(DESKTOP_STARTUP_ID_ENVIRONMENT);
    if let Some(token) = token.filter(|token| valid_activation_token(token)) {
        command
            .env(XDG_ACTIVATION_TOKEN_ENVIRONMENT, token)
            .env(DESKTOP_STARTUP_ID_ENVIRONMENT, token);
    }
}

pub struct GlobalChatHostSlot {
    pub _lock: HeldFlock,
    _index: usize,
}

/// Claims a repo-wide host slot via `flock` so independent Mutator windows are fenced and `SIGKILL`
/// releases slots automatically; unlocking avoids fork inheritance across concurrent threads and
/// `EINTR` is retried rather than counted as taken.
pub fn claim_global_chat_host_slot(store: &ChatStore) -> Result<GlobalChatHostSlot> {
    let limit = crate::read_live_chat_host_limit(&store.shared_state_directory)?;
    let purpose = CrossProcessLockPurpose::ChatHostCapacity;
    let mut published = Vec::new();
    let mut indices = (0..limit).collect::<std::collections::BTreeSet<_>>();
    // Count locks on higher-numbered slot files too, in case the live limit was lowered while those
    // hosts run.
    for entry in fs::read_dir(&store.directory).context("read existing chat-host slots")? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(index) = name
            .to_str()
            .and_then(|name| name.strip_prefix(CHAT_HOST_SLOT_PREFIX))
            .and_then(|name| name.strip_suffix(".lock"))
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| *index < crate::MAX_LIVE_CHAT_HOST_LIMIT)
        {
            indices.insert(index);
        }
    }
    let mut available = None;
    let mut occupied = 0;
    for index in indices {
        let path = store
            .directory
            .join(format!("{CHAT_HOST_SLOT_PREFIX}{index:03}.lock"));
        let opened = OpenOptions::new()
            .create(index < limit && available.is_none())
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path);
        let mut file = match opened {
            Err(error)
                if (index >= limit || available.is_some())
                    && error.kind() == io::ErrorKind::NotFound =>
            {
                continue
            }
            opened => {
                opened.with_context(|| format!("open global chat-host slot {}", path.display()))?
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect global chat-host slot {}", path.display()))?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.nlink() == 1,
            "global chat-host slot {} has unsafe ownership or link topology",
            path.display()
        );
        loop {
            match HeldFlock::acquire(file, LockMode::Exclusive, true, purpose)
                .with_context(|| format!("claim global chat-host slot {}", path.display()))?
            {
                Ok(lock) => {
                    if available.is_none() && index < limit {
                        available = Some(GlobalChatHostSlot {
                            _lock: lock,
                            _index: index,
                        });
                    }
                    break;
                }
                Err((returned, LockAttempt::Interrupted)) => file = returned,
                Err(_) => {
                    occupied += 1;
                    if published.len() < 4 {
                        if let Ok(Some(context)) = read_lock_context_at(&path) {
                            published.push(format!("slot {index}: {}", context.describe()));
                        }
                    }
                    break;
                }
            }
        }
    }
    if occupied < limit {
        if let Some(slot) = available {
            publish_lock_context(
                slot._lock.file(),
                purpose,
                LockMode::Exclusive,
                LockProvenance::ExclusiveAcquisition,
            )
            .context("publish chat-host slot acquisition")?;
            return Ok(slot);
        }
    }
    let detail = if published.is_empty() {
        "published acquisition context is unavailable".to_owned()
    } else {
        format!("published acquisitions include {}", published.join("; "))
    };
    Err(
        anyhow::Error::new(crate::ChatStartupRefusalReason::Capacity).context(format!(
        "{CHAT_HOST_CAPACITY_FULL}: the repository has {occupied} live chat hosts and a limit of {limit}; {detail}"
    )),
    )
}

#[cfg(test)]
#[path = "guardian_tests.rs"]
mod tests;
