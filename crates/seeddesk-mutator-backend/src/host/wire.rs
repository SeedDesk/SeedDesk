use crate::chat_identity_in_proposal;
use crate::diagnostic_line;
use crate::events::mpsc::{self, Receiver, SyncSender, TrySendError};
use crate::host_pressure;
use crate::parse_chat_log_header;
use crate::submitted_item_prefix;
use crate::unix_peer_credentials;
use crate::unix_peer_uid;
use crate::vm_bridge;
use crate::vm_controller;
use crate::AgentExecutables;
use crate::AgentModel;
use crate::Backend;
use crate::CandidateAction;
use crate::CandidateRequest;
use crate::ChatAgent;
use crate::ChatMessage;
use crate::ChatSpend;
use crate::ChatStatus;
use crate::ChatStore;
use crate::DiagnosticConsentWire;
use crate::DurableHostStop;
use crate::FlakeGateWire;
use crate::FlakeSignOffScope;
use crate::FlakeSignOffTarget;
use crate::GuardianHostedChatDescriptor;
use crate::MergeSource;
use crate::MessageDisposition;
use crate::PreparedChatConsentWire;
use crate::SoakConsentWire;
use crate::Speaker;
use crate::TranscriptRecord;
use crate::TranscriptTail;
use crate::HOST_COMMAND_ITEM_NAMESPACE;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::repository_apps::GateScope;
use seeddesk_core::{
    application_performance_protocol::ApplicationProcessRole,
    desktop_observation::ObservedProcess,
    socket_end::{end_socket, EndOnDrop},
    unix_socket::connect_with_timeout as connect_unix_with_timeout,
};
use seeddesk_workflow::merge_manager_protocol::{
    GitOperationKind, ManagerPhase, ManagerSnapshot, ProposalStatus, RepairChatBinding,
    RepairModel, RepairRepository, ValidationFailureContext,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::fd::AsFd;
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self},
    io::{self, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub const CHAT_HOST_PROTOCOL_VERSION: u32 = 10;
/// Internal acknowledgements and control responses, never message content.
pub const MAX_CHAT_HOST_FRAME_BYTES: usize = 64 * 1024;
/// Historical threshold used by regression fixtures, not a transport limit.
#[cfg(any(test, feature = "test-support"))]
pub const MAX_CHAT_HOST_SNAPSHOT_BYTES: usize = 1024 * 1024;
pub const MAX_CHAT_HOST_DIAGNOSTIC_REVIEW_BYTES: usize = 2 * 1024 * 1024;
/// Wire cap for a 1280x800 guest screen frame: even pure-noise PNG (<3.5 MiB) plus 4/3 Base64
/// expansion fits under 6 MiB so busy desktops never fail.
pub const MAX_CHAT_HOST_VM_SCREEN_BYTES: usize = 6 * 1024 * 1024;
/// Max wait for a guest screenshot behind in-flight agent VM work (not the sub-second dump cost).
/// Bounded so slow guest work does not tie up a connection worker; the viewer simply retries.
pub const VM_SCREEN_GUEST_WAIT: Duration = Duration::from_secs(8);
pub const MAX_CHAT_HOST_PENDING_CONNECTIONS: usize = 32;
pub const CHAT_HOST_CONNECTION_WORKERS: usize = 4;
pub const CHAT_HOST_ADMISSION_RETRY: Duration = Duration::from_millis(10);
/// Notice shown when an already-running agent holds a message (unlike take-over): still connecting,
/// turn ID not yet reported, or input frame not yet mapped to this window.
pub const HELD_MESSAGE_NOTICE: &str = "This chat's agent cannot take a message this instant; \
     yours goes out as soon as it can.";
pub const CHAT_CONTROL_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
pub const CHAT_CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(2);
/// Duplicating a real agent worktree and its attachments is similarly a
/// bounded background mutation, but its cost scales with user work rather
/// than with one small IPC frame.
pub const CHAT_HOST_DUPLICATE_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a forwarded chat-control request remains valid. The event loop re-checks this after
/// dequeueing before any mutation so timed-out requests never run late; retries renew the deadline
/// while keeping the same operation ID.
pub const CHAT_CONTROL_REQUEST_LIFETIME: Duration = Duration::from_secs(2);
/// Completed operations retained by one owning host. Durable transcript and
/// outbox identifiers independently deduplicate submissions; this cache also
/// makes status and merge retries deterministic after a response is lost.
pub const MAX_CHAT_CONTROL_RECEIPTS: usize = 1024;
pub const MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StableCommandSpeaker {
    User,
    Instruction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCommandItemScope {
    GeneratedPrefix,
    Exact,
}

impl HostCommandItemScope {
    pub fn matches(self, recorded: &str, item_prefix: &str, expected_item: &str) -> bool {
        match self {
            Self::GeneratedPrefix => recorded.starts_with(item_prefix),
            Self::Exact => recorded == expected_item,
        }
    }
}

pub fn retained_host_command_operation(
    messages: &[ChatMessage],
    scope: HostCommandItemScope,
    item_prefix: &str,
    expected_item: &str,
    expected_speaker: StableCommandSpeaker,
    expected_text: &str,
) -> StableUserOperation {
    let mut found = None;
    for message in messages.iter().filter(|message| {
        message
            .item_id
            .as_deref()
            .is_some_and(|item| scope.matches(item, item_prefix, expected_item))
    }) {
        if found.is_some() {
            return StableUserOperation::Conflict;
        }
        let speaker = match message.speaker {
            Speaker::User => Some(StableCommandSpeaker::User),
            Speaker::Instruction => Some(StableCommandSpeaker::Instruction),
            Speaker::Agent | Speaker::System | Speaker::Failure => None,
        };
        found = Some(
            message.item_id.as_deref() == Some(expected_item)
                && speaker == Some(expected_speaker)
                && message.text == expected_text,
        );
    }
    match found {
        Some(true) => StableUserOperation::Exact,
        Some(false) => StableUserOperation::Conflict,
        None => StableUserOperation::Absent,
    }
}

/// Validate a host command against the append-only transcript. Items embed both UUID and semantic
/// fingerprint, so matching only the UUID prefix is a durable conflict after receipt eviction or
/// restart.
pub fn durable_host_command_operation(
    path: &Path,
    identity: &str,
    scope: HostCommandItemScope,
    item_prefix: &str,
    expected_item: &str,
    expected_speaker: StableCommandSpeaker,
    expected_text: &str,
) -> Result<StableUserOperation> {
    let (repeated, found) = durable_host_command_record(
        path,
        identity,
        scope,
        item_prefix,
        expected_item,
        |item, speaker, text| {
            item == expected_item && speaker == expected_speaker && text == expected_text
        },
    )?;
    Ok(match (repeated, found) {
        (true, _) => StableUserOperation::Conflict,
        (false, Some(true)) => StableUserOperation::Exact,
        (false, Some(false)) => StableUserOperation::Conflict,
        (false, None) => StableUserOperation::Absent,
    })
}

/// Retrieve an already committed instruction without reconstructing explanatory
/// text from mutable state. Duplicate items and a different speaker remain
/// conflicts; callers still pass the returned text through normal validation.
pub fn durable_host_instruction_text(
    path: &Path,
    identity: &str,
    item: &str,
) -> Result<Option<String>> {
    let (repeated, found) = durable_host_command_record(
        path,
        identity,
        HostCommandItemScope::Exact,
        item,
        item,
        |_, speaker, text| (speaker, text),
    )?;
    ensure!(
        !repeated,
        "saved continuation has duplicate transcript items"
    );
    found
        .map(|(speaker, text)| {
            ensure!(
                speaker == StableCommandSpeaker::Instruction,
                "saved continuation has another speaker"
            );
            Ok(text)
        })
        .transpose()
}

fn durable_host_command_record<T>(
    path: &Path,
    identity: &str,
    scope: HostCommandItemScope,
    item_prefix: &str,
    expected_item: &str,
    mut select: impl FnMut(&str, StableCommandSpeaker, String) -> T,
) -> Result<(bool, Option<T>)> {
    let mut tail = TranscriptTail::open(path)?;
    let mut first = true;
    let mut found = None;
    let mut repeated = false;
    loop {
        let (records, problem) = tail.take_complete_lines();
        for record in records {
            if first {
                let header = parse_chat_log_header(&record, path)?;
                ensure!(
                    header.uuid == identity,
                    "chat log {} records identity {}, expected {identity}",
                    path.display(),
                    header.uuid
                );
                first = false;
                continue;
            }
            let (item, speaker, text) = match record {
                TranscriptRecord::User { item, text, .. } => {
                    (item, StableCommandSpeaker::User, text)
                }
                TranscriptRecord::Instruction { item, text, .. } => {
                    (item, StableCommandSpeaker::Instruction, text)
                }
                _ => continue,
            };
            let Some(item) = item.as_deref() else {
                continue;
            };
            if !scope.matches(item, item_prefix, expected_item) {
                continue;
            }
            if found.is_some() {
                repeated = true;
            } else {
                found = Some(select(item, speaker, text));
            }
        }
        if let Some(problem) = problem {
            bail!(
                "cannot inspect durable host commands in {}: {problem}",
                path.display()
            );
        }
        if !tail.has_immediate_work()? {
            break;
        }
    }
    ensure!(!first, "chat log {} has no identity record", path.display());
    ensure!(
        tail.pending.is_empty(),
        "chat log {} ends in an incomplete record",
        path.display()
    );
    Ok((repeated, found))
}

/// Validate a prepared opening's model transition against the transcript. Because the transition
/// commits before its User outbox entry, this scan closes the crash window between them without
/// turning the transition into a displayed message.
pub fn durable_retarget_operation(
    path: &Path,
    identity: &str,
    item_prefix: &str,
    expected_item: &str,
    expected_target: ChatAgent,
) -> Result<StableUserOperation> {
    let mut tail = TranscriptTail::open(path)?;
    let mut first = true;
    let mut found = None;
    let mut repeated = false;
    loop {
        let (records, problem) = tail.take_complete_lines();
        for record in records {
            if first {
                let header = parse_chat_log_header(&record, path)?;
                ensure!(
                    header.uuid == identity,
                    "chat log {} records identity {}, expected {identity}",
                    path.display(),
                    header.uuid
                );
                first = false;
                continue;
            }
            let TranscriptRecord::Retargeted { item, to, .. } = record else {
                continue;
            };
            if !item.starts_with(item_prefix) {
                continue;
            }
            if found.is_some() {
                repeated = true;
            } else {
                found = Some(item == expected_item && to == expected_target);
            }
        }
        if let Some(problem) = problem {
            bail!(
                "cannot inspect durable prepared model changes in {}: {problem}",
                path.display()
            );
        }
        if !tail.has_immediate_work()? {
            break;
        }
    }
    ensure!(!first, "chat log {} has no identity record", path.display());
    ensure!(
        tail.pending.is_empty(),
        "chat log {} ends in an incomplete record",
        path.display()
    );
    Ok(match (repeated, found) {
        (true, _) => StableUserOperation::Conflict,
        (false, Some(true)) => StableUserOperation::Exact,
        (false, Some(false)) => StableUserOperation::Conflict,
        (false, None) => StableUserOperation::Absent,
    })
}

pub fn bounded_chat_control_text(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let suffix = "\n…[chat-control response truncated]";
    let mut end = limit.saturating_sub(suffix.len()).min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{suffix}", &text[..end])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StableUserOperation {
    Absent,
    Exact,
    Conflict,
}

impl ChatHostIpcServer {
    /// `vm_gateway` serves guest screen requests on the connection worker rather than the chat
    /// event loop so slow screen dumps never stall the conversation.
    pub fn start(
        store: &ChatStore,
        socket_name: &str,
        guardian_epoch: &str,
        host_nonce: &str,
        vm_gateway: Arc<vm_controller::VmGateway>,
    ) -> Result<Self> {
        ensure!(
            valid_private_socket_leaf(socket_name, "i-"),
            "invalid private chat-host socket leaf {socket_name:?}"
        );
        let socket_path = store.directory.join(socket_name);
        match fs::remove_file(&socket_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "remove stale chat-host IPC socket {}",
                        socket_path.display()
                    )
                })
            }
        }
        let listener = seeddesk_core::unix_socket::bind(&socket_path)
            .map(|listener| Arc::new(EndOnDrop::new(listener)))
            .with_context(|| format!("bind chat-host IPC socket {}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .context("make chat-host IPC listener cancellable")?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restrict chat-host IPC socket {}", socket_path.display()))?;
        let (connection_sender, connection_receiver) =
            mpsc::sync_channel::<EndOnDrop<UnixStream>>(MAX_CHAT_HOST_PENDING_CONNECTIONS);
        let connection_receiver = Arc::new(Mutex::new(connection_receiver));
        let (request_sender, requests) =
            mpsc::sync_channel::<ChatHostIpcRequest>(MAX_CHAT_HOST_PENDING_CONNECTIONS);
        let stop =
            Arc::new(seeddesk_wait::Flag::new().context("make the chat-host IPC server's stop")?);
        let serving = Arc::new(seeddesk_wait::Shared::new(0_usize));
        let mut workers = Vec::with_capacity(CHAT_HOST_CONNECTION_WORKERS);
        for worker in 0..CHAT_HOST_CONNECTION_WORKERS {
            let worker_serving = Arc::clone(&serving);
            let connections = Arc::clone(&connection_receiver);
            let requests = request_sender.clone();
            let expected_epoch = guardian_epoch.to_owned();
            let expected_nonce = host_nonce.to_owned();
            let worker_stop = Arc::clone(&stop);
            let worker_gateway = Arc::clone(&vm_gateway);
            workers.push(
                thread::Builder::new()
                    .name(format!("mutator-chat-host-ipc-{worker}"))
                    .spawn(move || loop {
                        if worker_stop.is_raised() {
                            return;
                        }
                        let stream = {
                            let Ok(receiver) = connections.lock() else {
                                return;
                            };
                            match receiver.recv_with_stop(&worker_stop, &seeddesk_wait::Forever) {
                                Ok(Ok(Some(stream))) => stream,
                                _ => return,
                            }
                        };
                        worker_serving.update(|serving| *serving += 1);
                        serve_chat_host_ipc_connection(
                            stream,
                            &requests,
                            &expected_epoch,
                            &expected_nonce,
                            &worker_stop,
                            &worker_gateway,
                        );
                        worker_serving.update(|serving| *serving -= 1);
                    })
                    .context("start bounded chat-host IPC worker")?,
            );
        }
        let accept_stop = Arc::clone(&stop);
        let accepting = Arc::clone(&listener);
        let acceptor = thread::Builder::new()
            .name("mutator-chat-host-accept".to_owned())
            .spawn(move || loop {
                if accept_stop.is_raised() {
                    return;
                }
                match accepting.accept() {
                    Ok((stream, _)) => match connection_sender.try_send(EndOnDrop::new(stream)) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {}
                        Err(TrySendError::Disconnected(_)) => return,
                    },
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if crate::gate::await_connection_or_stop(&**accepting, &accept_stop)
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            })
            .context("start bounded chat-host IPC acceptor")?;
        Ok(Self {
            socket_path,
            requests,
            stop,
            listener,
            acceptor: Some(acceptor),
            workers,
            serving,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn await_serving(&self, count: usize, bound: &impl seeddesk_wait::Bound) -> bool {
        self.serving
            .wait_until(bound, |serving| *serving >= count)
            .is_some()
    }
}

impl Drop for ChatHostIpcServer {
    fn drop(&mut self) {
        self.stop.raise();
        // Refuse every new connection now, for every copy of the listener a
        // concurrently forked child may still hold until its exec; closing it
        // alone would leave the host accepting after it left.
        end_socket(&**self.listener);
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

pub fn valid_private_socket_leaf(name: &str, prefix: &str) -> bool {
    name.starts_with(prefix)
        && name.ends_with(".sock")
        && name.len() <= 96
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub fn chat_host_error_response(
    request_id: Option<String>,
    guardian_epoch: &str,
    revision: u64,
    error: impl Into<String>,
) -> ChatHostWireResponse {
    ChatHostWireResponse {
        version: CHAT_HOST_PROTOCOL_VERSION,
        request_id,
        guardian_epoch: guardian_epoch.to_owned(),
        revision,
        ok: false,
        retryable: false,
        error: Some(bounded_chat_control_text(
            &error.into(),
            MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
        )),
        payload: None,
    }
}

const CHAT_HOST_REQUEST_READ: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.chat_host_request_read");
/// The chat host's event loop answering a request a connection queued for it:
/// a host stuck in slow work must not hold the requesting window forever.
const CHAT_HOST_REPLY: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.chat_host_reply");

pub fn serve_chat_host_ipc_connection(
    mut stream: EndOnDrop<UnixStream>,
    sender: &SyncSender<ChatHostIpcRequest>,
    expected_epoch: &str,
    expected_nonce: &str,
    stop: &seeddesk_wait::Flag,
    vm_gateway: &vm_controller::VmGateway,
) {
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(Some(host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT)));
    if unix_peer_uid(&stream).ok() != Some(unsafe { libc::geteuid() }) {
        return;
    }
    let mut line = Vec::new();
    let read_deadline =
        CHAT_HOST_REQUEST_READ.deadline(host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT));
    let request = loop {
        if stop.is_raised() || CHAT_HOST_REQUEST_READ.expired(read_deadline) {
            return;
        }
        if !matches!(
            seeddesk_wait::first_ready(
                &[
                    (stream.as_fd(), seeddesk_wait::Interest::Readable),
                    (stop.as_fd(), seeddesk_wait::Interest::Readable)
                ],
                &CHAT_HOST_REQUEST_READ.until(read_deadline),
            ),
            Ok(Some(0))
        ) {
            return;
        }
        let mut chunk = [0_u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(count) => {
                if line.try_reserve(count).is_err() {
                    return;
                }
                line.extend_from_slice(&chunk[..count]);
                if let Some(newline) = chunk[..count].iter().position(|byte| *byte == b'\n') {
                    let newline = line.len() - count + newline;
                    if newline + 1 != line.len() {
                        return;
                    }
                    break serde_json::from_slice::<ChatHostWireRequest>(&line);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
    };
    let request = match request {
        Ok(request) => request,
        Err(_) => return,
    };
    let reject = if request.version != CHAT_HOST_PROTOCOL_VERSION {
        Some("chat-host protocol version mismatch")
    } else if request.guardian_epoch != expected_epoch {
        Some("chat-host guardian epoch mismatch")
    } else if request.host_nonce != expected_nonce {
        Some("chat-host capability nonce mismatch")
    } else if !uuid::Uuid::try_parse(&request.request_id)
        .is_ok_and(|uuid| uuid.hyphenated().to_string() == request.request_id)
    {
        Some("chat-host request ID must be a canonical lowercase UUID")
    } else {
        None
    };
    if let Some(reason) = reject {
        let response =
            chat_host_error_response(Some(request.request_id), expected_epoch, 0, reason);
        let _ = write_chat_host_response(&mut stream, &response);
        return;
    }
    if matches!(request.command, ChatHostWireCommand::VmScreen) {
        let response = answer_vm_screen(&request, expected_epoch, vm_gateway);
        let _ = write_chat_host_response(&mut stream, &response);
        return;
    }
    let reply_timeout = Duration::from_millis(
        request
            .deadline_unix_ms
            .saturating_sub(REQUEST_LIFETIME.wall_unix_millis())
            .clamp(
                1,
                u64::try_from(host_pressure::dilated(CHAT_HOST_DUPLICATE_TIMEOUT).as_millis())
                    .unwrap_or(u64::MAX),
            ),
    );
    let queued_at = seeddesk_core::clock::measurement();
    let request_id = request.request_id.clone();
    let is_submit = matches!(request.command, ChatHostWireCommand::Submit { .. });
    let (reply, response) = mpsc::sync_channel(1);
    match sender.try_send(ChatHostIpcRequest {
        request,
        reply,
        queued_at,
    }) {
        Ok(()) => {}
        Err(TrySendError::Full(request)) => {
            let mut response = chat_host_error_response(
                Some(request.request.request_id),
                expected_epoch,
                0,
                "chat-host request queue is full; retry with the same UUID",
            );
            // Earlier delivery of this UUID may already have been admitted.
            response.retryable = true;
            let _ = write_chat_host_response(&mut stream, &response);
            return;
        }
        Err(TrySendError::Disconnected(request)) => {
            let response = chat_host_error_response(
                Some(request.request.request_id),
                expected_epoch,
                0,
                "chat host is shutting down",
            );
            let _ = write_chat_host_response(&mut stream, &response);
            return;
        }
    }
    let reply_deadline = CHAT_HOST_REPLY.deadline(reply_timeout);
    loop {
        // A response published before shutdown still owes this connection its
        // acknowledgement. The ready queue wins over cancellation; an empty
        // queue remains immediately cancellable.
        if CHAT_HOST_REPLY.expired(reply_deadline) {
            let _ = diagnostic_line(format!(
                "mutator_host_reply_deadline request={request_id} wait_us={}\n",
                seeddesk_core::clock::measured_since(queued_at).as_micros(),
            ));
            // A deadline says nothing about whether the host already stored
            // this operation. Keep the exact UUID retryable, including when
            // its eventual receipt can no longer reach this connection.
            let mut response = chat_host_error_response(
                Some(request_id),
                expected_epoch,
                0,
                "chat-host acknowledgement deadline elapsed; retry with the same UUID",
            );
            response.retryable = true;
            let _ = write_chat_host_response(&mut stream, &response);
            return;
        }
        match response.recv_with_stop(stop, &CHAT_HOST_REPLY.until(reply_deadline)) {
            Ok(Ok(Some(response))) => {
                let waited = seeddesk_core::clock::measured_since(queued_at);
                let writing = seeddesk_core::clock::measurement();
                let result = write_chat_host_response(&mut stream, &response);
                if is_submit || result.is_err() {
                    let _ = diagnostic_line(format!(
                        "mutator_host_reply_timing request={request_id} wait_us={} write_us={} written={} error={}\n",
                        waited.as_micros(), seeddesk_core::clock::measured_since(writing).as_micros(), result.is_ok(),
                        serde_json::to_string(&result.as_ref().err().map(|error| format!("{error:#}"))).unwrap_or_default(),
                    ));
                }
                return;
            }
            Ok(Ok(None)) if stop.is_raised() => return,
            Ok(Ok(None)) => {}
            Ok(Err(_)) | Err(_) => {
                let _ = diagnostic_line(format!(
                    "mutator_host_reply_abandoned request={request_id} wait_us={}\n",
                    seeddesk_core::clock::measured_since(queued_at).as_micros(),
                ));
                return;
            }
        }
    }
}

/// Serves a read-only VM screen snapshot (`answer_screen_within`) off the event loop so frame dumps
/// do not stall chat, sharing `vm_gateway` lease enforcement and bounding watchers to one
/// outstanding picture; response revision is not the conversation revision.
pub fn answer_vm_screen(
    request: &ChatHostWireRequest,
    guardian_epoch: &str,
    vm_gateway: &vm_controller::VmGateway,
) -> ChatHostWireResponse {
    let reply = vm_gateway.answer_screen_within(VM_SCREEN_GUEST_WAIT);
    let image = match (reply.outcome, reply.image_png_base64) {
        (vm_bridge::VmPortalOutcome::Ok, Some(image)) => image,
        (vm_bridge::VmPortalOutcome::Ok, None) => {
            return chat_host_error_response(
                Some(request.request_id.clone()),
                guardian_epoch,
                0,
                "this chat's VM answered without a picture of its screen",
            )
        }
        // Every other outcome already says, in the words a person can act on,
        // why there is nothing to look at: no VM, a lease taken away, a guest
        // that did not answer in time.
        (_, _) => {
            return chat_host_error_response(
                Some(request.request_id.clone()),
                guardian_epoch,
                0,
                reply.summary,
            )
        }
    };
    ChatHostWireResponse {
        version: CHAT_HOST_PROTOCOL_VERSION,
        request_id: Some(request.request_id.clone()),
        guardian_epoch: guardian_epoch.to_owned(),
        revision: 0,
        ok: true,
        retryable: false,
        error: None,
        payload: Some(ChatHostWirePayload::VmScreen {
            image_png_base64: image,
        }),
    }
}

pub fn write_chat_host_response(
    stream: &mut UnixStream,
    response: &ChatHostWireResponse,
) -> Result<()> {
    let encoded = crate::encode_content_json(response).context("encode chat-host IPC response")?;
    let encoded_limit = match &response.payload {
        Some(ChatHostWirePayload::Snapshot { .. }) => usize::MAX,
        Some(ChatHostWirePayload::DiagnosticReview { .. }) => MAX_CHAT_HOST_DIAGNOSTIC_REVIEW_BYTES,
        Some(ChatHostWirePayload::VmScreen { .. }) => MAX_CHAT_HOST_VM_SCREEN_BYTES,
        _ => MAX_CHAT_HOST_FRAME_BYTES,
    };
    ensure!(
        encoded.len() <= encoded_limit,
        "chat-host IPC response exceeds its {encoded_limit} byte encoded limit"
    );
    // The socket's write timeout only ends one wait early: whether the window
    // or guardian took its answer in time is decided on the watchdog.
    seeddesk_core::unix_socket::Watched::new(
        stream,
        CHAT_HOST_ANSWER_READ,
        None,
        Some(host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT)),
    )
    .and_then(|mut writer| writer.write_all(&encoded))
    .context("write chat-host IPC response")
}

const CHAT_HOST_ANSWER_READ: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.chat_host_answer_read");
const CHAT_HOST_REQUEST_WRITE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.chat_host_request_write");

pub fn chat_host_round_trip(
    store: &ChatStore,
    host: &GuardianHostedChatDescriptor,
    request_id: String,
    command: ChatHostWireCommand,
) -> Result<ChatHostWireResponse> {
    chat_host_round_trip_observed(store, host, request_id, command).1
}

const CHAT_HOST_RESPONSE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.chat_host_response");

/// Perform one authenticated host exchange and separately report a failure
/// before any request could be written. Once writing begins, a later error
/// has an ambiguous outcome and must retain the exact operation UUID for retry.
pub fn chat_host_round_trip_observed(
    store: &ChatStore,
    host: &GuardianHostedChatDescriptor,
    request_id: String,
    command: ChatHostWireCommand,
) -> (bool, Result<ChatHostWireResponse>) {
    chat_host_round_trip_observed_with_takeover(store, host, request_id, command, None)
}
pub fn chat_host_round_trip_observed_with_takeover(
    store: &ChatStore,
    host: &GuardianHostedChatDescriptor,
    request_id: String,
    command: ChatHostWireCommand,
    personal_takeover: Option<String>,
) -> (bool, Result<ChatHostWireResponse>) {
    let operation_timeout = host_pressure::dilated(chat_host_operation_timeout(&command));
    let socket_path = store.directory.join(&host.ipc_socket_name);
    let stream = match connect_unix_with_timeout(&socket_path, CHAT_CONTROL_CONNECT_TIMEOUT) {
        Ok(stream) => stream,
        Err(error) => {
            return (
                true,
                Err(error).with_context(|| {
                    format!("connect isolated chat host {}", socket_path.display())
                }),
            )
        }
    };
    let mut request_started = false;
    let mut request_refused = false;
    let response = (|| -> Result<ChatHostWireResponse> {
        let credentials = unix_peer_credentials(&stream)
            .context("authenticate isolated chat-host process before disclosing its nonce")?;
        ensure!(
            credentials.uid == unsafe { libc::geteuid() }
                && u32::try_from(credentials.pid).ok() == Some(host.host_pid),
            "isolated chat-host endpoint belongs to uid {} pid {}, expected uid {} pid {}",
            credentials.uid,
            credentials.pid,
            unsafe { libc::geteuid() },
            host.host_pid
        );
        stream
            .set_read_timeout(Some(operation_timeout))
            .context("bound isolated chat-host response")?;
        let request = ChatHostWireRequest {
            personal_takeover,
            version: CHAT_HOST_PROTOCOL_VERSION,
            guardian_epoch: host.guardian_epoch.clone(),
            host_nonce: host.host_nonce.clone(),
            request_id: request_id.clone(),
            deadline_unix_ms: REQUEST_LIFETIME
                .wall_unix_millis()
                .saturating_add(u64::try_from(operation_timeout.as_millis()).unwrap_or(u64::MAX)),
            command,
        };
        // The socket's write timeout only ends one wait early: whether the
        // host took the request in time is decided on the watchdog.
        let mut writer = seeddesk_core::unix_socket::Watched::new(
            &stream,
            CHAT_HOST_REQUEST_WRITE,
            None,
            Some(host_pressure::dilated(CHAT_CONTROL_IO_TIMEOUT)),
        )
        .context("bound isolated chat-host request")?;
        request_started = true;
        serde_json::to_writer(&mut writer, &request)
            .inspect_err(|error| {
                request_refused = error
                    .io_error_kind()
                    .is_some_and(peer_closed_before_reading);
            })
            .context("encode isolated chat-host request")?;
        writer
            .write_all(b"\n")
            .inspect_err(|error| {
                request_refused = peer_closed_before_reading(error.kind());
            })
            .context("write isolated chat-host request")?;
        // The socket's read timeout only ends one wait early: whether the
        // host answered in time is decided on the watchdog, and a read that
        // timed out keeps what it already read for the next one.
        let deadline = CHAT_HOST_RESPONSE.deadline(operation_timeout);
        let mut bytes = Vec::new();
        let mut reader = stream;
        loop {
            let mut chunk = [0_u8; 64 * 1024];
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    bytes.try_reserve(read).context(
                        "Not enough memory to load the chat's answer; your edit is unchanged",
                    )?;
                    bytes.extend_from_slice(&chunk[..read]);
                    if chunk[..read].contains(&b'\n') {
                        break;
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                    ) && !CHAT_HOST_RESPONSE.expired(deadline) => {}
                Err(error) => return Err(error).context("read isolated chat-host response"),
            }
        }
        decode_chat_host_response(&bytes, host, &request_id)
    })();
    let unreachable = response.is_err()
        && (!request_started
            || host_gone_after_refused_request(request_refused, || {
                connect_unix_with_timeout(&socket_path, CHAT_CONTROL_CONNECT_TIMEOUT).is_ok()
            }));
    (unreachable, response)
}

fn peer_closed_before_reading(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
}

/// Distinguishes a dead host from a transient close: a forked child can hold the listening socket
/// briefly after host exit, letting `connect()` succeed before closing; if a reconnect probe fails,
/// the host is gone.
fn host_gone_after_refused_request(refused: bool, reconnects: impl FnOnce() -> bool) -> bool {
    refused && !reconnects()
}

fn decode_chat_host_response(
    bytes: &[u8],
    host: &GuardianHostedChatDescriptor,
    request_id: &str,
) -> Result<ChatHostWireResponse> {
    ensure!(
        !bytes.is_empty(),
        "isolated chat host closed the connection before acknowledging the request"
    );
    ensure!(
        bytes.last() == Some(&b'\n'),
        "isolated chat-host response ended before its complete frame arrived"
    );
    let response: ChatHostWireResponse =
        serde_json::from_slice(bytes).context("decode isolated chat-host response")?;
    let encoded_limit = match &response.payload {
        Some(ChatHostWirePayload::Snapshot { .. }) => usize::MAX,
        Some(ChatHostWirePayload::DiagnosticReview { .. }) => MAX_CHAT_HOST_DIAGNOSTIC_REVIEW_BYTES,
        Some(ChatHostWirePayload::VmScreen { .. }) => MAX_CHAT_HOST_VM_SCREEN_BYTES,
        _ => MAX_CHAT_HOST_FRAME_BYTES,
    };
    ensure!(
        bytes.len() <= encoded_limit,
        "isolated chat-host response kind exceeds its {encoded_limit} byte encoded bound"
    );
    ensure!(
        response.version == CHAT_HOST_PROTOCOL_VERSION
            && response.guardian_epoch == host.guardian_epoch
            && response.request_id.as_deref() == Some(request_id),
        "isolated chat-host response does not match its request"
    );
    Ok(response)
}

/// A read-only fleet snapshot consumes one absolute question-call budget,
/// including connect, request write and response read. Mutation retry APIs
/// keep their existing independent semantics.
pub fn chat_host_snapshot_until(
    store: &ChatStore,
    host: &GuardianHostedChatDescriptor,
    deadline: std::time::Instant,
    cancellation: &seeddesk_wait::Flag,
) -> Result<ChatHostWireResponse> {
    use std::os::fd::AsFd;
    let clock = crate::question_routing::CALL_ANSWER;
    ensure!(
        !clock.expired(deadline) && !cancellation.is_raised(),
        "fleet observation ended"
    );
    let socket_path = store.directory.join(&host.ipc_socket_name);
    let stream = seeddesk_core::unix_socket::connect_until(
        &socket_path,
        clock,
        deadline,
        Some(cancellation),
    )?;
    let mut stream = EndOnDrop::new(stream);
    stream.set_nonblocking(true)?;
    let credentials = unix_peer_credentials(&stream)?;
    ensure!(
        credentials.uid == unsafe { libc::geteuid() }
            && u32::try_from(credentials.pid).ok() == Some(host.host_pid),
        "fleet child endpoint identity does not match its host"
    );
    let request_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let request = ChatHostWireRequest {
        personal_takeover: None,
        version: CHAT_HOST_PROTOCOL_VERSION,
        guardian_epoch: host.guardian_epoch.clone(),
        host_nonce: host.host_nonce.clone(),
        request_id: request_id.clone(),
        deadline_unix_ms: REQUEST_LIFETIME.wall_unix_millis().saturating_add(
            u64::try_from(clock.remaining(deadline).as_millis()).unwrap_or(u64::MAX),
        ),
        command: ChatHostWireCommand::Snapshot {
            since_revision: None,
            after_transcript_ordinal: Some(usize::MAX),
            merge_manager_hold: None,
            question_routing: None,
            merge_manager_socket: None,
        },
    };
    let mut encoded = serde_json::to_vec(&request)?;
    encoded.push(b'\n');
    let wait = |stream: &UnixStream, interest| -> Result<()> {
        ensure!(
            !clock.expired(deadline) && !cancellation.is_raised(),
            "fleet observation ended"
        );
        let ready = seeddesk_wait::first_ready(
            &[
                (stream.as_fd(), interest),
                (cancellation.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &clock.until(deadline),
        )?;
        ensure!(
            ready == Some(0) && !clock.expired(deadline) && !cancellation.is_raised(),
            "fleet observation ended"
        );
        Ok(())
    };
    let mut offset = 0;
    while offset < encoded.len() {
        wait(&stream, seeddesk_wait::Interest::Writable)?;
        match stream.write(&encoded[offset..]) {
            Ok(0) => anyhow::bail!("fleet child closed while receiving its request"),
            Ok(written) => offset += written,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut bytes = Vec::new();
    loop {
        wait(&stream, seeddesk_wait::Interest::Readable)?;
        let mut chunk = [0; 64 * 1024];
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                bytes
                    .try_reserve(read)
                    .context("Not enough memory to load the child's snapshot")?;
                bytes.extend_from_slice(&chunk[..read]);
                if chunk[..read].contains(&b'\n') {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    decode_chat_host_response(&bytes, host, &request_id)
}

pub fn chat_host_operation_timeout(command: &ChatHostWireCommand) -> Duration {
    match command {
        // A person's decision may wait behind the current bounded compositor
        // exchange before making its own. The frontend remains responsive.
        ChatHostWireCommand::WindowControl { .. } | ChatHostWireCommand::BrowseAsAgent => {
            Duration::from_secs(15)
        }
        ChatHostWireCommand::Candidate { .. } => Duration::from_secs(45),
        // Covers a Git command (120s nominal budget under host pressure), starting the provider on
        // a stopped merge, and durably recording its instruction.
        ChatHostWireCommand::Merge { .. }
        | ChatHostWireCommand::ResolveProposalConflict { .. }
        | ChatHostWireCommand::CarryMergeRepair { .. } => Duration::from_secs(90),
        ChatHostWireCommand::Duplicate { .. } => CHAT_HOST_DUPLICATE_TIMEOUT,
        // Approving a requested chat creates a private worktree of its own,
        // which is the same Git work a duplication performs and needs the
        // same room to finish before a window calls the outcome unknown.
        ChatHostWireCommand::PreparedChatDecision { .. } => CHAT_HOST_DUPLICATE_TIMEOUT,
        ChatHostWireCommand::DiagnosticAttachSafe
        | ChatHostWireCommand::DiagnosticAttachRecentJournal => Duration::from_secs(5),
        // Long enough that the host's own bounded wait is what a person sees
        // when the guest is busy with the agent's work, rather than a
        // connection giving up first and leaving the outcome unknown.
        ChatHostWireCommand::VmScreen => {
            VM_SCREEN_GUEST_WAIT.saturating_add(Duration::from_secs(2))
        }
        _ => CHAT_CONTROL_IO_TIMEOUT,
    }
}

pub const MAX_HOST_COMMAND_RECEIPTS: usize = MAX_CHAT_CONTROL_RECEIPTS;

/// One semantic mutation of a hosted conversation. The frontend supplies
/// intent and display policy; this command owns the one write-ahead-outbox,
/// transcript, and provider path by which that intent can take effect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostCommand {
    Submit {
        text: String,
    },
    Instruction {
        text: String,
    },
    /// Queue a fully constructed mixed-chat handover after the selected
    /// provider process has been started or resumed. Process selection stays
    /// in the current in-process caller until the next extraction stage.
    Handover {
        text: String,
        model: AgentModel,
        fed: usize,
    },
    /// Take back one user message that is still only written, not said.
    WithdrawQueued {
        item: String,
    },
    /// Ends the provider process. `explicit: true` (user Stop) discards the durable outbox so
    /// queued items do not respawn an unwanted provider; `explicit: false` (guardian retirement)
    /// preserves the outbox for the next host.
    Stop {
        #[serde(default)]
        explicit: bool,
    },
}

#[derive(Clone, Debug)]
pub struct HostCommandRequest {
    pub personal_takeover: Option<String>,
    pub request_id: String,
    pub deadline_unix_ms: u64,
    /// Existing protocols may already have a durable item namespace. New
    /// host-only commands leave this empty and use the fingerprinted item.
    pub durable_item: Option<String>,
    pub command: HostCommand,
}

/// Cross-process request lifetime watchdog (epoch ms). Queued requests past this deadline are
/// refused rather than run for nobody, and the headless harness holds this watchdog still across
/// all processes.
pub const REQUEST_LIFETIME: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.request_lifetime");

impl HostCommandRequest {
    pub fn fresh(command: HostCommand) -> Self {
        Self {
            personal_takeover: None,
            request_id: uuid::Uuid::new_v4().hyphenated().to_string(),
            deadline_unix_ms: REQUEST_LIFETIME.wall_unix_millis().saturating_add(
                u64::try_from(host_pressure::dilated(CHAT_CONTROL_REQUEST_LIFETIME).as_millis())
                    .unwrap_or(u64::MAX),
            ),
            durable_item: None,
            command,
        }
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"seeddesk-host-command-v1");
        if let Some(chat) = &self.personal_takeover {
            hash.update(b"personal-takeover-v1");
            hash_host_command_part(&mut hash, chat.as_bytes());
        }
        match &self.durable_item {
            Some(item) => {
                hash.update([1]);
                hash_host_command_part(&mut hash, item.as_bytes());
            }
            None => hash.update([0]),
        }
        match &self.command {
            HostCommand::Submit { text } => {
                hash.update([1]);
                hash_host_command_part(&mut hash, text.as_bytes());
            }
            HostCommand::Instruction { text } => {
                hash.update([2]);
                hash_host_command_part(&mut hash, text.as_bytes());
            }
            HostCommand::Handover { text, model, fed } => {
                hash.update([3]);
                hash_host_command_part(&mut hash, text.as_bytes());
                hash_host_command_part(&mut hash, model.context_key().as_bytes());
                hash.update(u64::try_from(*fed).unwrap_or(u64::MAX).to_be_bytes());
            }
            HostCommand::WithdrawQueued { item } => {
                hash.update([5]);
                hash_host_command_part(&mut hash, item.as_bytes());
            }
            HostCommand::Stop { explicit } => {
                hash.update([4]);
                hash.update([u8::from(*explicit)]);
            }
        }
        hash.finalize().into()
    }

    pub fn item_scope(&self) -> HostCommandItemScope {
        if self.durable_item.is_some() {
            HostCommandItemScope::Exact
        } else {
            HostCommandItemScope::GeneratedPrefix
        }
    }

    pub fn item_prefix(&self) -> String {
        self.durable_item
            .clone()
            .unwrap_or_else(|| format!("{HOST_COMMAND_ITEM_NAMESPACE}{}:", self.request_id))
    }

    /// Durable identity includes the semantic fingerprint. A restarted host
    /// can therefore distinguish an exact retry from reuse of the same UUID
    /// for different text without retaining an unbounded receipt journal.
    pub fn item(&self) -> String {
        if let Some(item) = &self.durable_item {
            return item.clone();
        }
        let fingerprint = self
            .fingerprint()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!("{}{fingerprint}", self.item_prefix())
    }
}

pub fn hash_host_command_part(hash: &mut Sha256, bytes: &[u8]) {
    hash.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_be_bytes());
    hash.update(bytes);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostCommandOutcome {
    Message(MessageDisposition),
    Recorded,
    StoredForRetry(String),
    HandoverQueued,
    /// A queued user message was removed, or was already gone.
    Withdrawn,
    Stopped,
    Refused(String),
}

impl HostCommandOutcome {
    pub fn accepted(&self) -> bool {
        !matches!(self, Self::Refused(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostCommandReply {
    Applied(HostCommandOutcome),
    Replayed(HostCommandOutcome),
    Rejected(String),
    Retry(String),
}

#[derive(Debug)]
pub struct HostCommandReceipt {
    fingerprint: [u8; 32],
    outcome: Option<HostCommandOutcome>,
}

#[derive(Debug, Default)]
pub struct HostCommandReceipts {
    pub entries: BTreeMap<String, HostCommandReceipt>,
    pub order: VecDeque<String>,
}

pub enum HostCommandAdmission {
    Execute,
    Replay(HostCommandOutcome),
    Reject(String),
}

impl HostCommandReceipts {
    pub fn admit(&mut self, request: &HostCommandRequest, now: u64) -> HostCommandAdmission {
        let valid_id = uuid::Uuid::try_parse(&request.request_id)
            .is_ok_and(|parsed| parsed.hyphenated().to_string() == request.request_id);
        if !valid_id {
            return HostCommandAdmission::Reject(
                "host command request_id must be a lowercase hyphenated UUID".to_owned(),
            );
        }
        let fingerprint = request.fingerprint();
        if let Some(receipt) = self.entries.get(&request.request_id) {
            if receipt.fingerprint != fingerprint {
                return HostCommandAdmission::Reject(
                    "host command request UUID was already used for a different operation"
                        .to_owned(),
                );
            }
            return receipt
                .outcome
                .clone()
                .map_or(HostCommandAdmission::Execute, HostCommandAdmission::Replay);
        }
        if request.deadline_unix_ms <= now {
            return HostCommandAdmission::Reject(
                "host command expired before its conversation could execute it".to_owned(),
            );
        }
        while self.entries.len() >= MAX_HOST_COMMAND_RECEIPTS {
            let Some(oldest) = self.order.pop_front() else {
                self.entries.clear();
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(request.request_id.clone());
        self.entries.insert(
            request.request_id.clone(),
            HostCommandReceipt {
                fingerprint,
                outcome: None,
            },
        );
        HostCommandAdmission::Execute
    }

    pub fn complete(&mut self, request_id: &str, outcome: HostCommandOutcome) {
        if let Some(receipt) = self.entries.get_mut(request_id) {
            receipt.outcome = Some(outcome);
        }
    }

    pub fn restore_stop(&mut self, stop: DurableHostStop) {
        if self.entries.contains_key(&stop.request_id) {
            return;
        }
        while self.entries.len() >= MAX_HOST_COMMAND_RECEIPTS {
            let Some(oldest) = self.order.pop_front() else {
                self.entries.clear();
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(stop.request_id.clone());
        self.entries.insert(
            stop.request_id,
            HostCommandReceipt {
                fingerprint: stop.fingerprint,
                outcome: Some(HostCommandOutcome::Stopped),
            },
        );
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostBootstrap {
    pub version: u32,
    pub guardian_pid: u32,
    pub guardian_epoch: String,
    pub host_nonce: String,
    pub identity: String,
    pub ipc_socket_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_previous_owner_socket: Option<String>,
    pub resuming_stored_chat: bool,
    /// Start this host without a provider; see
    /// [`GuardianHostWireCommand::SpawnExisting`].
    pub provider_deferred: bool,
    pub project_root: PathBuf,
    pub codex: PathBuf,
    pub claude: PathBuf,
    #[serde(default)]
    pub gemini: PathBuf,
    pub pi: PathBuf,
    #[serde(default)]
    pub rediscover_provider_paths: bool,
}

impl ChatHostBootstrap {
    pub fn executables(&self) -> AgentExecutables {
        AgentExecutables {
            codex: self.codex.clone(),
            claude: self.claude.clone(),
            gemini: self.gemini.clone(),
            pi: self.pi.clone(),
            rediscover: self.rediscover_provider_paths,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostWireRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_takeover: Option<String>,
    pub version: u32,
    pub guardian_epoch: String,
    pub host_nonce: String,
    pub request_id: String,
    pub deadline_unix_ms: u64,
    pub command: ChatHostWireCommand,
}

/// One immutable proposal merge the manager returned to its originating
/// chat. Both commits are captured before the manager advances its queue, so
/// a retry can never silently substitute a later integration revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalConflictMerge {
    pub operation_id: String,
    pub proposal_id: String,
    pub proposal_oid: String,
    pub integration_oid: String,
    pub model: AgentModel,
    /// Reason the manager re-delegated this conflict. Renewed delegations often leave nothing for
    /// Git to merge (integration is already present), so this notice informs the agent instead of
    /// leaving a silent disagreement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// The asset repositories the proposal works in: in each, the chat's
    /// accepted commit and the integration commit it merges into its
    /// worktree there, as it merges `integration_oid` into its SeedDesk one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositoryConflictMerge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryConflictMerge {
    pub name: String,
    pub proposal_oid: String,
    pub integration_oid: String,
}

/// Durable Merge Manager repair instruction. All fields come from the manager's durable phase so
/// restarts replay identically, and `instruction_id` matches the durable instruction recorded in
/// the chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeRepairInstruction {
    pub operation_id: String,
    pub instruction_id: String,
    pub operation: GitOperationKind,
    /// The integration commit the chat started from, which its result must
    /// descend from.
    pub base_oid: String,
    /// The commit a synchronization conflict merges into the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming_oid: Option<String>,
    /// The failed gate's output, for a validation repair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_output_path: Option<PathBuf>,
    pub model: AgentModel,
    /// How many models the manager has handed this repair, this one included.
    pub attempt: u32,
    /// Why the manager could not take the chat's last result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// The asset repositories the repair works in: the chat's worktree in
    /// each starts at its `before_oid` and merges its `target_oid`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepairRepository>,
    /// What the failed gate reported and which proposals it tested, for a
    /// validation repair, as the manager recorded them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Box<ValidationFailureContext>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRepairPhase {
    pub operation_id: String,
    pub operation: seeddesk_workflow::merge_manager_protocol::GitOperationKind,
    pub base_oid: String,
    pub repositories: Vec<RepairRepository>,
    pub repair_chat: Option<RepairChatBinding>,
    /// The instruction to hand that chat, once the manager has published one
    /// for a model this window can run.
    pub instruction: Option<MergeRepairInstruction>,
}

pub fn merge_repair_phase(snapshot: &ManagerSnapshot) -> Option<MergeRepairPhase> {
    let ManagerPhase::RepairingInChat {
        operation_id,
        operation,
        base_oid,
        incoming_oid,
        validation_output_path,
        model,
        attempt,
        instruction_id,
        notice,
        repair_chat,
        repositories,
        ..
    } = &snapshot.phase
    else {
        return None;
    };
    let instruction = instruction_id.as_ref().and_then(|instruction_id| {
        Some(MergeRepairInstruction {
            operation_id: operation_id.clone(),
            instruction_id: instruction_id.clone(),
            operation: *operation,
            base_oid: base_oid.clone(),
            incoming_oid: incoming_oid.clone(),
            validation_output_path: validation_output_path.clone(),
            model: AgentModel::from_repair_model(*model)?,
            attempt: *attempt,
            notice: notice.clone(),
            repositories: repositories.clone(),
            failure: snapshot
                .repairs
                .iter()
                .find(|repair| repair.operation_id == *operation_id)
                .and_then(|repair| repair.failure.clone().map(Box::new)),
        })
    });
    Some(MergeRepairPhase {
        operation_id: operation_id.clone(),
        operation: *operation,
        base_oid: base_oid.clone(),
        repositories: repositories.clone(),
        repair_chat: repair_chat.clone(),
        instruction,
    })
}

/// Bounded manager fields needed to deliver one conflict; extracting this avoids cloning the full
/// `ManagerSnapshot`, whose retained activity stream can approach the wire limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalConflictDispatch {
    pub chat_id: String,
    pub proposal_model: RepairModel,
    pub operation_id: String,
    pub proposal_id: String,
    pub proposal_oid: String,
    /// Whether the proposal has SeedDesk work of its own, rather than work
    /// in asset repositories alone: only then is the chat's SeedDesk commit
    /// part of the resolution it hands back.
    pub changes_seeddesk: bool,
    pub integration_oid: String,
    pub notice: Option<String>,
    pub repositories: Vec<RepositoryConflictMerge>,
}

pub fn proposal_conflict_dispatches(snapshot: &ManagerSnapshot) -> Vec<ProposalConflictDispatch> {
    snapshot
        .proposals
        .iter()
        .filter_map(|proposal| {
            let ProposalStatus::Conflict {
                operation_id,
                integration_oid,
                notice,
                repositories,
            } = &proposal.status
            else {
                return None;
            };
            Some(ProposalConflictDispatch {
                chat_id: proposal.chat_id.clone(),
                proposal_model: proposal.model,
                operation_id: operation_id.clone(),
                proposal_id: proposal.proposal_id.clone(),
                proposal_oid: proposal.commit_oid.clone(),
                changes_seeddesk: proposal.base_oid != proposal.commit_oid,
                integration_oid: integration_oid.clone(),
                notice: notice.clone(),
                repositories: repositories
                    .iter()
                    .filter_map(|delegated| {
                        let part = proposal
                            .repositories
                            .iter()
                            .find(|part| part.name == delegated.name)?;
                        Some(RepositoryConflictMerge {
                            name: delegated.name.clone(),
                            proposal_oid: part.commit_oid.clone(),
                            integration_oid: delegated.oid.clone(),
                        })
                    })
                    .collect(),
            })
        })
        .collect()
}

/// Reports stopped conflict delegations for proposals in `retired` (preventing newly opened windows
/// from re-narrating old stops). `Queued` transitions are silent; stopped ones carry the manager's
/// reason verbatim so the chat does not look succeeded.
pub fn blocked_conflict_reports(
    snapshot: &ManagerSnapshot,
    retired: &[String],
) -> Vec<(String, String)> {
    retired
        .iter()
        .filter_map(|proposal_id| {
            let proposal = snapshot
                .proposals
                .iter()
                .find(|proposal| proposal.proposal_id == *proposal_id)?;
            let ProposalStatus::Blocked { reason } = &proposal.status else {
                return None;
            };
            let identity = chat_identity_in_proposal(&proposal.chat_id)?;
            Some((
                identity.to_owned(),
                format!(
                    "The Merge Manager stopped proposal {proposal_id} instead of taking its conflict resolution back: {reason}"
                ),
            ))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChatHostWireCommand {
    WindowControl {
        request: seeddesk_core::window_access::WindowSessionCommand,
    },
    Snapshot {
        #[serde(deserialize_with = "Option::deserialize")]
        since_revision: Option<u64>,
        #[serde(deserialize_with = "Option::deserialize")]
        after_transcript_ordinal: Option<usize>,
        /// Merge manager hold state seen by the requester (`None` for guardian liveness probes or
        /// older windows). Never collapse unknown with unheld: automatic protocol updates only run
        /// when the requester knows, so pings never merge or rebuild queued chats.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge_manager_hold: Option<MergeManagerHold>,
        /// Routed inter-chat questions/messages for this chat. Left `None` when inactive so hosts
        /// of any age not participating keep reading the legacy request shape.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        question_routing: Option<crate::question_routing::QuestionRoutingHold>,
        /// Merge Manager socket path from a window that reaches one; the host keeps the last seen
        /// path so `crate::keep_going` can hand over accepted work mid-turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge_manager_socket: Option<PathBuf>,
    },
    Submit {
        text: String,
        /// Change an unstarted chat to this model before admitting the first
        /// message. Absent on ordinary messages and requests written before
        /// prepared model replacement existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<ChatAgent>,
    },
    Instruction {
        text: String,
    },
    /// Records a durable failure in the chat log without sending it to any model; windows must send
    /// this command because the isolated host is the sole log writer.
    Failure {
        text: String,
    },
    /// Record an event without handing it to the agent. The owning host is
    /// the only transcript writer, including for window archive choices.
    SystemNote {
        text: String,
    },
    Handover {
        text: String,
        model: AgentModel,
        fed: usize,
    },
    Merge {
        source: MergeSource,
    },
    /// Open File Explorer under this chat's ordinary agent filesystem policy.
    BrowseAsAgent,
    /// Merge the exact integration commit which conflicted in the manager
    /// into the exact proposal branch, then wake the proposal's recorded
    /// model if Git needs a resolution.
    ResolveProposalConflict {
        conflict: ProposalConflictMerge,
    },
    /// Hand one instruction the Merge Manager published for the automatic
    /// repair this chat carries to the model it names, merging the commit a
    /// synchronization conflict brings in first.
    CarryMergeRepair {
        repair: MergeRepairInstruction,
    },
    /// Converts the chat to mixed mode. Carries no model field because the host's durable state is
    /// authoritative (frontend state may be stale), and is idempotent so blind retries are safe.
    ToMixed,
    /// Converts a mixed chat to solo on `model` (unlike `ToMixed`, this is user choice). Idempotent
    /// once solo on that model, so blind retries are safe.
    ToSolo {
        model: AgentModel,
    },
    Candidate {
        action: CandidateAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge_manager_socket: Option<PathBuf>,
        /// Whether this press is the person's explicit Merge untested
        /// request rather than the ordinary offer. The host authorizes the
        /// two separately; it never infers one from the other.
        #[serde(default)]
        request: CandidateRequest,
        /// The Merge Manager repair operation the chat currently carries, which may differ from the
        /// one it was created for if the chat took on a later repair.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repair_operation: Option<String>,
    },
    Duplicate {
        agent: ChatAgent,
        chat_id: u64,
    },
    Dispatch {
        text: String,
    },
    QuestionReply {
        key: String,
        answers: Option<Vec<String>>,
    },
    DiagnosticReview {
        diagnostic_request_id: String,
        digest: String,
    },
    DiagnosticDecision {
        diagnostic_request_id: String,
        digest: String,
        decision: DiagnosticDecisionWire,
    },
    SoakDecision {
        operation_id: String,
        digest: String,
        decision: SoakDecisionWire,
    },
    /// Settles these exact tests with the Flake Gate without repeating them; each target carries
    /// test content alongside identity so a sign-off cannot land on a test edited while the card
    /// stood.
    FlakeSignOff {
        targets: Vec<FlakeSignOffTarget>,
        #[serde(default)]
        scope: FlakeSignOffScope,
    },
    DiagnosticAttachSafe,
    DiagnosticAttachRecentJournal,
    /// Person-only Mutator window decision for this chat's interactive VM; because VM slots are
    /// expensive, neither granting nor revoking one may be sent by any agent tool.
    VmControl {
        action: VmControlActionWire,
    },
    /// Person-only Settings decision to widen coordinator permissions (no agent tool may send it);
    /// only widenings cross this command, as the window writes narrowings directly.
    CoordinatorDecision {
        decision: CoordinatorDecisionWire,
    },
    /// The person's press approving the work a Keep Going chat submitted
    /// while its agent went on working (`crate::keep_going`). Only a window
    /// reaches the Merge Manager, so a window sends it.
    KeepGoingMerge {
        step: crate::keep_going::KeepGoingMergeStep,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge_manager_socket: Option<PathBuf>,
    },
    /// One picture of this chat's guest screen, for the person watching it.
    ///
    /// It carries nothing at all, and that is the whole of its safety: there
    /// is no coordinate, no key, and no application in it, so no press
    /// anywhere in the window that watches a guest can be turned into
    /// something the guest is told. The host answers it with the same screen
    /// dump the `snapshot` tool returns, off its own event loop, because a
    /// picture is a read and the conversation must not wait behind one.
    VmScreen,
    PreparedChatDecision {
        prepared_chat_request_id: String,
        decision: PreparedChatDecisionWire,
    },
    /// Stop only if the host still has the exact safe state a detached
    /// guardian observed. The host rechecks both the revision and live-work
    /// predicates on its serial event loop before durably committing Stop.
    Retire {
        expected_revision: u64,
    },
    /// Stops leftover background tasks via the agent CLI without touching the agent; carries no
    /// payload because the host's retained set is the sole authoritative list and the CLI's
    /// task-set report drives the count down.
    StopBackgroundTasks,
    /// A Mutator window brought this chat forward for the first `presses`
    /// presses of its badge, so a window opened later does not do it again.
    WindowBadgeAnswered {
        presses: u64,
    },
    /// Withdraws a queued user message where `item` is the projected outbox ID or its prefix (if
    /// undescribed); messages already written to the transcript or handed to the provider cannot be
    /// withdrawn.
    WithdrawQueued {
        item: String,
    },
    CoordinatorStop {
        parent: String,
    },
    Stop,
    /// Gives this chat another Pi model: a running Pi is asked to switch to
    /// it, and while Pi has not answered here yet the chat keeps the choice
    /// for every start until it has (`store/provider.rs`).
    SetPiModel {
        provider: String,
        model_id: String,
    },
}

impl ChatHostWireCommand {
    /// True for Merge Manager-initiated work (returned conflicts or automatic repairs) rather than
    /// person-requested commands; callers retry these quietly and never announce them over the
    /// person's own work.
    pub fn is_manager_delegation(&self) -> bool {
        matches!(
            self,
            Self::ResolveProposalConflict { .. } | Self::CarryMergeRepair { .. }
        )
    }
}

/// Name every kind of request once, so the word a timing record carries for
/// a request and the list of words the safe diagnostic feed admits are the
/// same list, and a new request cannot be added without one.
macro_rules! chat_host_command_kinds {
    ($($variant:ident => $kind:literal,)*) => {
        pub const CHAT_HOST_COMMAND_KINDS: &[&str] = &[$($kind),*];

        impl ChatHostWireCommand {
            /// What kind of request this is, by its tag on the wire: a fixed
            /// word that carries nothing of the request itself.
            pub fn kind(&self) -> &'static str {
                match self {
                    $(Self::$variant { .. } => $kind,)*
                }
            }
        }
    };
}

chat_host_command_kinds! {
    WindowControl => "window_control",
    Snapshot => "snapshot",
    Submit => "submit",
    Instruction => "instruction",
    Failure => "failure",
    SystemNote => "system_note",
    Handover => "handover",
    Merge => "merge",
    BrowseAsAgent => "browse_as_agent",
    ResolveProposalConflict => "resolve_proposal_conflict",
    CarryMergeRepair => "carry_merge_repair",
    ToMixed => "to_mixed",
    ToSolo => "to_solo",
    Candidate => "candidate",
    Duplicate => "duplicate",
    Dispatch => "dispatch",
    QuestionReply => "question_reply",
    DiagnosticReview => "diagnostic_review",
    DiagnosticDecision => "diagnostic_decision",
    SoakDecision => "soak_decision",
    FlakeSignOff => "flake_sign_off",
    DiagnosticAttachSafe => "diagnostic_attach_safe",
    DiagnosticAttachRecentJournal => "diagnostic_attach_recent_journal",
    VmControl => "vm_control",
    CoordinatorDecision => "coordinator_decision",
    KeepGoingMerge => "keep_going_merge",
    VmScreen => "vm_screen",
    PreparedChatDecision => "prepared_chat_decision",
    Retire => "retire",
    StopBackgroundTasks => "stop_background_tasks",
    WindowBadgeAnswered => "window_badge_answered",
    WithdrawQueued => "withdraw_queued",
    CoordinatorStop => "coordinator_stop",
    Stop => "stop",
    SetPiModel => "set_pi_model",
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticDecisionWire {
    ShareOnce,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoakDecisionWire {
    Start,
    Deny,
}

/// A widening of a chat's coordinator setting the person pressed for. Only a
/// widening ever needs a chat's host: a window writes a narrowing itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum CoordinatorDecisionWire {
    /// Switch coordinator mode on. The host, which knows the model the chat
    /// runs on, allows that one alone the first time.
    SwitchOn,
    /// Let the chat start chats on the option `key` names: a model's key in
    /// `src/agent_models.json`, or the mixed option's.
    Allow { key: String },
}

impl CoordinatorDecisionWire {
    /// The journal's name for it, which names no model.
    pub const fn wire(&self) -> &'static str {
        match self {
            Self::SwitchOn => "switch_on",
            Self::Allow { .. } => "allow",
        }
    }
}

/// Deliberately two actions (request vs take away) rather than a full lifecycle: distinguishing
/// request cancellation from active-VM revocation belongs to the lease, not the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmControlActionWire {
    Grant,
    Release,
}

impl VmControlActionWire {
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Grant => "grant",
            Self::Release => "release",
        }
    }
}

/// VM control status, written only while the chat holds a VM or failure so older windows still read
/// ordinary snapshots without error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmStatusWire {
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The exact committed revision whose accepted or diagnostic bundle this
    /// guest boots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub grant_available: bool,
    pub release_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreparedChatDecisionWire {
    /// Prepare the requested chat, numbered as the window would have numbered
    /// a chat it started itself. The identity it is known by is its own UUID;
    /// this is only the label its row and branch carry.
    Create {
        chat_id: u64,
    },
    Cancel,
}

/// Frontend-read snapshot of what the merge manager holds; treated as a fact rather than
/// permission—the host compares it against observed HEAD, so reports for superseded commits block
/// nothing and host-performed approvals stand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeManagerHold {
    /// The chat revision the manager has already taken — queued, integrating,
    /// under repair, integrated, or landed — or `None` when it holds no commit
    /// of this chat's at all.
    #[serde(deserialize_with = "Option::deserialize")]
    pub accepted_revision: Option<String>,
    /// Derived sidebar stage including Active/Canon facts outside the manager snapshot; `None`
    /// means known absence, whereas an absent enclosing `MergeManagerHold` means the caller has not
    /// read the manager.
    #[serde(deserialize_with = "Option::deserialize")]
    pub merge_indicator: Option<ChatMergeIndicator>,
    /// Manager records for the exact chats named in the host's last wait snapshot; omitted when
    /// empty so hosts of any age waiting on nothing read the unchanged hold shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waited_chats: Vec<crate::landing_wait::ManagerLandingRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostMessageWire {
    pub speaker: String,
    pub text: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub item_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub model: Option<AgentModel>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub at_unix_ms: Option<u64>,
}

/// Queued user message whose `item` ID begins with the submitting request UUID so a window that
/// missed the response can distinguish its own copy from identical queued text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostQueuedMessageWire {
    pub item: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// One background task as a snapshot describes it to a window: what the
/// provider said the task is, and when this chat's host first saw it, so the
/// window can show a live age against its own clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostBackgroundTaskWire {
    pub description: String,
    pub first_observed_unix_ms: u64,
}

/// Host-owned live process root consumed by the frontend and passed to the stable broker only
/// transiently for lineage validation; never written to transcripts or performance history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostProcessRoleWire {
    pub role: ApplicationProcessRole,
    pub process: ObservedProcess,
}

/// Which kind of brokered diagnostic a chat is running, as a window is told
/// it: the kind alone, never the command line or VM case that make it one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunningDiagnosticWire {
    /// `make focused`.
    FocusedCommand,
    /// `make test-vm`.
    FocusedVmTest,
    /// `make vm-build`.
    VmLabBuild,
    /// `make test-all-profile`.
    FullRepository,
    FreshInstall,
    /// The release runtime a Build preview press builds for Try.
    PreviewBuild,
}

impl RunningDiagnosticWire {
    pub fn of(diagnostic: &crate::DiagnosticOperation) -> Option<Self> {
        match diagnostic.kind()? {
            crate::BuildRequestKind::FocusedCommand => Some(Self::FocusedCommand),
            crate::BuildRequestKind::FreshInstall => Some(Self::FreshInstall),
            crate::BuildRequestKind::FocusedVm(_) => Some(Self::FocusedVmTest),
            crate::BuildRequestKind::VmLab { .. } => Some(Self::VmLabBuild),
            crate::BuildRequestKind::TestAllProfile(_) => Some(Self::FullRepository),
            crate::BuildRequestKind::PreviewBuild => Some(Self::PreviewBuild),
            crate::BuildRequestKind::Acceptance | crate::BuildRequestKind::FlakeGate => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostSnapshotWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_control: Option<seeddesk_core::window_access::WindowSessionStatus>,
    /// How many of `window_control`'s badge presses a Mutator window has
    /// answered. Sent only once a badge of the present grant was pressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_badge_answered: Option<u64>,
    pub identity: String,
    pub host_pid: u32,
    /// At most the host itself, its one provider, and its one serialized build
    /// sandbox. Omitted when `/proc` cannot supply an exact live identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub process_roles: Vec<ChatHostProcessRoleWire>,
    pub revision: u64,
    pub status: String,
    pub background_tasks: usize,
    /// True while the post-turn fence stands (transcript recovery, sync, or workspace observation
    /// settling) so restored frontends do not send durable submissions as liveness probes; omitted
    /// when false for older frontends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub submission_fenced: bool,
    /// Exact live Codex collaboration descendants. Omitted at zero to retain
    /// the ordinary idle wire shape for older windows; the default maps a
    /// snapshot from an older host to no reported descendants.
    #[serde(default, skip_serializing_if = "count_is_zero")]
    pub live_subordinate_agents: usize,
    /// The bounded described prefix of those background tasks, written only
    /// while the provider reports any, preserving the ordinary snapshot
    /// older Mutator frontends understand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_task_details: Vec<ChatHostBackgroundTaskWire>,
    /// When the chat last came to rest with background tasks still reported
    /// — the moment its agent's answer ended — written only while that quiet
    /// spell is standing, like the field above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_tasks_quiet_since_unix_ms: Option<u64>,
    /// Whether that quiet spell has outlasted its grace period, so a window
    /// stops promising an answer and offers the controls that end the wait.
    /// Absent whenever false, like the fields above.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background_tasks_overdue: bool,
    /// Provider-predicted next user input offered in the empty message field; omitted when absent
    /// for older-frontend compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_suggestion: Option<String>,
    /// Bounded one-line summary of the last turn error when the host stands ready or failed after
    /// it; omitted when absent for older-frontend compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_error: Option<String>,
    pub completed_turns: u64,
    pub transcript_messages_total: usize,
    pub retained_transcript_base: usize,
    pub retained_messages: Vec<ChatHostMessageWire>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub voice: Option<AgentModel>,
    pub spend: ChatSpend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_availability: Option<crate::SpendAvailability>,
    pub workspace_head_oid: String,
    #[serde(default)]
    pub root_code_changes: seeddesk_workflow::preview_closure::RootCodeChanges,
    /// Asset-repository worktree `(repo, commit)` pairs that, together with `workspace_head_oid`,
    /// define a proposal's revision; omitted when empty for wire compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_app_heads: Vec<(String, String)>,
    pub workspace_dirty: bool,
    pub build_ready: bool,
    pub build_in_progress: bool,
    /// The provider is reaped while its exact gate subscription, or its wait
    /// for other chats to land, owns the turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provider_parked: bool,
    /// Chats this chat's agent is waiting on (both mid-call and while parked), used by windows to
    /// display merge-manager records for that exact set; omitted when idle for wire compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_wait: Option<crate::landing_wait::LandingWaitWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_wait: Option<crate::restart_wait::RestartWaitWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_check_wait: Option<crate::release_check_wait::ReleaseCheckWaitWire>,
    /// Monotonic time already spent in the live authoritative gate. It is
    /// absent whenever no gate is running, preserving the ordinary snapshot
    /// older Mutator frontends understand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_elapsed_millis: Option<u64>,
    /// `SDScheduler` attempt ID for the live build; windows read job progress, capacity waits,
    /// failures, and forecasts directly from their `SDScheduler` subscription rather than from this
    /// host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_attempt_id: Option<String>,
    /// Legacy field retained for `deny_unknown_fields` compatibility when reading snapshots from
    /// older hosts; never written, and read only as indicating `build_authoritative`.
    #[serde(default, skip_serializing)]
    pub build_scope: Option<GateScope>,
    /// True while running an authoritative gate (an acceptance whose preview was classified before
    /// its sandbox started); omitted when false for older-frontend compatibility.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub build_authoritative: bool,
    /// Authoritative gate failures since the chat's last message, read under the same lock as the
    /// live attempt; omitted unless a gate is running so older hosts remain distinguishable from
    /// zero failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_failures: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_diagnostic: Option<RunningDiagnosticWire>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub candidate_action: Option<CandidateAction>,
    /// Shift-override action for revisions this session cannot preview; populated only when
    /// `candidate_action` is `None` and the override would actually act.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreviewed_candidate_action: Option<CandidateAction>,
    /// Why Try is disabled when no action is offered, or—when an action is present—only a large-app
    /// size advisory (every window renders it as a size warning alongside an action).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_try_reason: Option<String>,
    /// True when the offered Try targets an accepted generation whose gate deferred its runtime,
    /// telling newer windows to label the control Build preview while older windows still show and
    /// execute Try this version.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview_build_required: bool,
    /// Accepted work a Keep Going chat submitted that waits for the person's
    /// **Merge submitted work** press. Written only while there is some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_submission: Option<crate::keep_going::KeptSubmissionWire>,
    /// True while this chat's preview is the generation currently loaded in the broker (omitted
    /// when false for wire compatibility).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview_active: bool,
    /// Commit OID of the loaded preview (written only beside `preview_active`) so windows compute
    /// the Active badge immediately against workspace state without waiting on the broker's
    /// generation record, which updates once a minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_revision_oid: Option<String>,
    pub workspace_status: String,
    pub durable_pending_messages: usize,
    pub durable_pending_bytes: usize,
    /// Pending messages in oldest-first order (omitted when empty for wire compatibility).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_messages: Vec<ChatHostQueuedMessageWire>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<crate::questions::QuestionCard>,
    /// Questions this chat holds for child chats and its agent's disposition of them; omitted when
    /// empty for wire compatibility.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_questions: Vec<crate::question_routing::HeldQuestionWire>,
    /// Messages this chat's agent wrote to chats it prepared that are still
    /// on their way, written only while there are any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_messages: Vec<crate::question_routing::ChildMessage>,
    /// Which of the messages from the chat that prepared this one a window is
    /// handing over were already handed to its agent, written only while a
    /// window hands one over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub received_parent_messages: Vec<String>,
    pub turn_epoch: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub pending_diagnostic: Option<DiagnosticConsentWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_prepared_chat: Option<PreparedChatConsentWire>,
    /// A frozen, resource-bounded diagnostic soak awaiting the person's Start
    /// press. Omitted as soon as it is decided; progress is read through the
    /// chat-scoped soak status stream rather than copied into every snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_soak: Option<SoakConsentWire>,
    /// What this chat's exact revision still owes the Flake Gate, and the
    /// run repeating those tests while one is going on. A chat whose range
    /// changed no test writes nothing here at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flake_gate: Option<FlakeGateWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm: Option<VmStatusWire>,
    /// Configured subscription account the provider started on (or last ran on when stopped);
    /// omitted for single-login providers without configured accounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_account: Option<ChatHostAccountWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine: Option<QuarantineSnapshotWire>,
    /// The running Pi session's current model and every chat model it offers.
    /// Omitted for other providers, dormant chats and older hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_models: Option<ChatHostPiModelsWire>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostPiModelWire {
    pub provider: String,
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostPiModelsWire {
    #[serde(deserialize_with = "Option::deserialize")]
    pub current: Option<ChatHostPiModelWire>,
    pub models: Vec<ChatHostPiModelWire>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuarantineSnapshotWire {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<crate::store::QuarantineRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact_sheet: Option<crate::quarantine::PrFactSheet>,
    /// Legacy field retained only for `deny_unknown_fields` compatibility with older chat hosts;
    /// never written and nothing reads its value.
    #[serde(default, skip_serializing)]
    pub precheck: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_egress: Option<crate::store::QuarantineEgressLog>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_summary: Option<crate::quarantine::QuarantineReviewSummary>,
}

/// Which of one provider's accounts a chat runs on, by the account's own
/// identity. A window names it from the account list it already reads, so a
/// rename in Settings reaches the header without the host being asked again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostAccountWire {
    pub backend: Backend,
    pub account: String,
}

fn count_is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
// Snapshots are by far the common payload. Boxing them would add an allocation
// to every frontend refresh merely to shrink the uncommon command response.
#[allow(clippy::large_enum_variant)]
pub enum ChatHostWirePayload {
    Snapshot {
        snapshot: ChatHostSnapshotWire,
    },
    NotModified,
    Command {
        outcome: String,
        accepted: bool,
    },
    DiagnosticReview {
        request_id: String,
        digest: String,
        content: String,
    },
    /// Raw guest display dump as Base64 PNG; omits separate dimensions because the window reads
    /// them directly from the PNG to avoid mismatched metadata.
    VmScreen {
        image_png_base64: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatHostWireResponse {
    pub version: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    pub request_id: Option<String>,
    pub guardian_epoch: String,
    pub revision: u64,
    pub ok: bool,
    pub retryable: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub payload: Option<ChatHostWirePayload>,
}

impl ChatHostWireResponse {
    /// Existing Command payload keeps older windows wire-compatible. This
    /// refusal is not retained as a receipt: enabling the provider reuses UUID.
    pub fn mark_merge_repair_provider_disabled(&mut self) {
        self.retryable = false;
        self.payload = Some(ChatHostWirePayload::Command {
            outcome: "merge_repair_provider_disabled".to_owned(),
            accepted: false,
        });
    }
    pub fn merge_repair_provider_disabled(&self) -> bool {
        !self.ok
            && !self.retryable
            && matches!(&self.payload, Some(ChatHostWirePayload::Command { outcome, accepted: false }) if outcome == "merge_repair_provider_disabled")
    }

    /// Marks pre-execution refusal via the existing Command payload for strict wire compatibility;
    /// `retryable` still governs re-offering the request, not whether an earlier delivery ran.
    pub fn mark_not_executed(&mut self) {
        debug_assert!(!self.ok && self.error.is_some());
        self.payload = Some(ChatHostWirePayload::Command {
            outcome: "refused_before_execution".to_owned(),
            accepted: false,
        });
    }

    pub fn refused_before_execution(&self) -> bool {
        !self.ok
            && self.error.is_some()
            && matches!(
                &self.payload,
                Some(ChatHostWirePayload::Command { outcome, accepted: false })
                    if outcome == "refused_before_execution"
            )
    }
}

pub struct ChatHostIpcRequest {
    pub queued_at: Instant,
    pub request: ChatHostWireRequest,
    pub reply: SyncSender<ChatHostWireResponse>,
}

pub struct ChatHostIpcServer {
    pub socket_path: PathBuf,
    pub requests: Receiver<ChatHostIpcRequest>,
    stop: Arc<seeddesk_wait::Flag>,
    listener: Arc<EndOnDrop<UnixListener>>,
    acceptor: Option<thread::JoinHandle<()>>,
    workers: Vec<thread::JoinHandle<()>>,
    /// How many connections the workers are serving right now, which a test
    /// waits on; the workers keep their own shares.
    #[cfg_attr(not(test), allow(dead_code))]
    serving: Arc<seeddesk_wait::Shared<usize>>,
}

#[derive(Debug)]
pub struct ChatHostWireReceipt {
    fingerprint: [u8; 32],
    response: Option<ChatHostWireResponse>,
}

#[derive(Debug, Default)]
pub struct ChatHostWireReceipts {
    pub entries: BTreeMap<String, ChatHostWireReceipt>,
    pub order: VecDeque<String>,
}

impl ChatHostWireReceipts {
    /// Freeze a marked precondition's semantic identity before its first write.
    pub fn reserve_takeover(&mut self, request: &ChatHostWireRequest) {
        if self.entries.contains_key(&request.request_id) {
            return;
        }
        while self.entries.len() >= MAX_HOST_COMMAND_RECEIPTS {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                self.entries.clear();
                break;
            }
        }
        self.order.push_back(request.request_id.clone());
        self.entries.insert(
            request.request_id.clone(),
            ChatHostWireReceipt {
                fingerprint: chat_host_request_fingerprint(request),
                response: None,
            },
        );
    }
    pub fn records(command: &ChatHostWireCommand) -> bool {
        // StopBackgroundTasks uses a fresh UUID per press and targets only live provider tasks, so
        // a receipt would never replay and would only evict useful ones.
        !matches!(
            command,
            ChatHostWireCommand::Snapshot { .. }
                | ChatHostWireCommand::DiagnosticReview { .. }
                | ChatHostWireCommand::VmScreen
                | ChatHostWireCommand::StopBackgroundTasks
                // Repeating it changes nothing, so it needs no receipt either.
                | ChatHostWireCommand::WindowBadgeAnswered { .. }
        )
    }

    pub fn get(
        &self,
        request: &ChatHostWireRequest,
        guardian_epoch: &str,
        revision: u64,
    ) -> Option<ChatHostWireResponse> {
        // Read-only polling responses need no exact-once replay; caching Snapshot projections or ~1
        // MB VmScreen payloads would burn max response size on every poll per chat.
        if !Self::records(&request.command) {
            return None;
        }
        let receipt = self.entries.get(&request.request_id)?;
        let fingerprint = chat_host_request_fingerprint(request);
        if receipt.fingerprint == fingerprint {
            receipt.response.clone()
        } else {
            Some(chat_host_error_response(
                Some(request.request_id.clone()),
                guardian_epoch,
                revision,
                "chat-host request UUID was already used for a different operation",
            ))
        }
    }

    pub fn insert(&mut self, request: &ChatHostWireRequest, response: ChatHostWireResponse) {
        if !Self::records(&request.command) {
            return;
        }
        if let Some(receipt) = self.entries.get_mut(&request.request_id) {
            if receipt.fingerprint == chat_host_request_fingerprint(request)
                && receipt.response.is_none()
            {
                receipt.response = Some(response);
            }
            return;
        }
        while self.entries.len() >= MAX_HOST_COMMAND_RECEIPTS {
            let Some(oldest) = self.order.pop_front() else {
                self.entries.clear();
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(request.request_id.clone());
        self.entries.insert(
            request.request_id.clone(),
            ChatHostWireReceipt {
                fingerprint: chat_host_request_fingerprint(request),
                response: Some(response),
            },
        );
    }
}

fn chat_host_request_fingerprint(request: &ChatHostWireRequest) -> [u8; 32] {
    let ordinary = chat_host_wire_fingerprint(&request.command);
    if let Some(chat) = &request.personal_takeover {
        let mut hash = Sha256::new();
        hash.update(ordinary);
        hash.update(b"personal-takeover-v1");
        hash_host_command_part(&mut hash, chat.as_bytes());
        hash.finalize().into()
    } else {
        ordinary
    }
}

/// Each variant opens with a tag no other variant opens with: a number below 32, or a name that is
/// no prefix of another. Receipts replay an earlier answer on an equal fingerprint, so a shared tag
/// would let one command be answered as another. New variants take a name.
pub fn chat_host_wire_fingerprint(command: &ChatHostWireCommand) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"seeddesk-chat-host-wire-command-v1");
    match command {
        ChatHostWireCommand::WindowControl { request } => {
            hash.update(b"window-control");
            hash.update(serde_json::to_vec(request).expect("window commands serialize"));
        }
        ChatHostWireCommand::Snapshot {
            since_revision,
            after_transcript_ordinal,
            merge_manager_hold,
            question_routing,
            merge_manager_socket,
        } => {
            hash.update([1]);
            if let Some(socket) = merge_manager_socket {
                hash.update(b"merge-manager-socket");
                hash_host_command_part(&mut hash, socket.as_os_str().as_encoded_bytes());
            }
            match since_revision {
                Some(revision) => {
                    hash.update([1]);
                    hash.update(revision.to_be_bytes());
                }
                None => hash.update([0]),
            }
            match after_transcript_ordinal {
                Some(ordinal) => {
                    hash.update([1]);
                    hash.update(u64::try_from(*ordinal).unwrap_or(u64::MAX).to_be_bytes());
                }
                None => hash.update([0]),
            }
            match merge_manager_hold {
                Some(hold) => {
                    hash.update([1]);
                    match &hold.accepted_revision {
                        Some(revision) => {
                            hash.update([1]);
                            hash_host_command_part(&mut hash, revision.as_bytes());
                        }
                        None => hash.update([0]),
                    }
                    match hold.merge_indicator {
                        Some(indicator) => {
                            hash.update([1]);
                            hash_host_command_part(
                                &mut hash,
                                serde_json::to_string(&indicator)
                                    .unwrap_or_default()
                                    .as_bytes(),
                            );
                        }
                        None => hash.update([0]),
                    }
                    // Absent from the hash while empty, like it is from the
                    // wire, so an ordinary hold hashes as it always has.
                    if !hold.waited_chats.is_empty() {
                        hash.update([2]);
                        hash_host_command_part(
                            &mut hash,
                            serde_json::to_string(&hold.waited_chats)
                                .unwrap_or_default()
                                .as_bytes(),
                        );
                    }
                }
                None => hash.update([0]),
            }
            // Absent from the hash while absent from the wire, so a request
            // that routes nothing hashes as it always has.
            if let Some(routing) = question_routing {
                hash.update([3]);
                hash_host_command_part(
                    &mut hash,
                    serde_json::to_string(routing)
                        .unwrap_or_default()
                        .as_bytes(),
                );
            }
        }
        ChatHostWireCommand::Submit { text, agent } => {
            hash.update([2]);
            hash_host_command_part(&mut hash, text.as_bytes());
            match agent {
                Some(agent) => {
                    hash.update([1]);
                    hash_host_command_part(
                        &mut hash,
                        serde_json::to_string(agent).unwrap_or_default().as_bytes(),
                    );
                }
                None => hash.update([0]),
            }
        }
        ChatHostWireCommand::Instruction { text } => {
            hash.update([3]);
            hash_host_command_part(&mut hash, text.as_bytes());
        }
        ChatHostWireCommand::Handover { text, model, fed } => {
            hash.update([4]);
            hash_host_command_part(&mut hash, text.as_bytes());
            hash_host_command_part(&mut hash, model.context_key().as_bytes());
            hash.update(u64::try_from(*fed).unwrap_or(u64::MAX).to_be_bytes());
        }
        ChatHostWireCommand::CoordinatorStop { parent } => {
            hash.update(b"coordinator-stop");
            hash_host_command_part(&mut hash, parent.as_bytes());
        }
        ChatHostWireCommand::Stop => hash.update([5]),
        ChatHostWireCommand::StopBackgroundTasks => hash.update([19]),
        ChatHostWireCommand::WindowBadgeAnswered { presses } => {
            hash.update(b"window-badge-answered");
            hash.update(presses.to_be_bytes());
        }
        ChatHostWireCommand::BrowseAsAgent => hash.update([31]),
        ChatHostWireCommand::WithdrawQueued { item } => {
            hash.update(b"withdraw-queued");
            hash_host_command_part(&mut hash, item.as_bytes());
        }
        ChatHostWireCommand::Failure { text } => {
            hash.update(b"failure");
            hash_host_command_part(&mut hash, text.as_bytes());
        }
        ChatHostWireCommand::SystemNote { text } => {
            hash.update(b"system-note");
            hash_host_command_part(&mut hash, text.as_bytes());
        }
        ChatHostWireCommand::Merge { source } => {
            hash.update([6, *source as u8]);
        }
        ChatHostWireCommand::ResolveProposalConflict { conflict } => {
            hash.update([18]);
            hash_host_command_part(&mut hash, conflict.operation_id.as_bytes());
            hash_host_command_part(&mut hash, conflict.proposal_id.as_bytes());
            hash_host_command_part(&mut hash, conflict.proposal_oid.as_bytes());
            hash_host_command_part(&mut hash, conflict.integration_oid.as_bytes());
            hash_host_command_part(&mut hash, conflict.model.context_key().as_bytes());
            for repository in &conflict.repositories {
                hash_host_command_part(&mut hash, repository.name.as_bytes());
                hash_host_command_part(&mut hash, repository.proposal_oid.as_bytes());
                hash_host_command_part(&mut hash, repository.integration_oid.as_bytes());
            }
        }
        ChatHostWireCommand::CarryMergeRepair { repair } => {
            hash.update([24]);
            hash_host_command_part(&mut hash, repair.operation_id.as_bytes());
            hash_host_command_part(&mut hash, repair.instruction_id.as_bytes());
            hash_host_command_part(&mut hash, repair.base_oid.as_bytes());
            hash_host_command_part(
                &mut hash,
                repair.incoming_oid.as_deref().unwrap_or("").as_bytes(),
            );
            hash_host_command_part(&mut hash, repair.model.context_key().as_bytes());
            for repository in &repair.repositories {
                hash_host_command_part(&mut hash, repository.name.as_bytes());
                hash_host_command_part(
                    &mut hash,
                    repository.before_oid.as_deref().unwrap_or("").as_bytes(),
                );
                hash_host_command_part(
                    &mut hash,
                    repository.target_oid.as_deref().unwrap_or("").as_bytes(),
                );
            }
        }
        ChatHostWireCommand::ToMixed => hash.update([16]),
        ChatHostWireCommand::ToSolo { model } => {
            hash.update([27]);
            hash_host_command_part(&mut hash, model.context_key().as_bytes());
        }
        ChatHostWireCommand::Candidate {
            action,
            merge_manager_socket,
            request,
            repair_operation,
        } => {
            hash.update([7, *action as u8, *request as u8]);
            if let Some(socket) = merge_manager_socket {
                hash_host_command_part(&mut hash, socket.as_os_str().as_encoded_bytes());
            }
            if let Some(operation) = repair_operation {
                hash.update([1]);
                hash_host_command_part(&mut hash, operation.as_bytes());
            }
        }
        ChatHostWireCommand::Duplicate { agent, chat_id } => {
            hash.update([8]);
            hash_host_command_part(&mut hash, agent.diagnostic_backend().as_bytes());
            hash_host_command_part(&mut hash, agent.diagnostic_model().as_bytes());
            hash.update(chat_id.to_be_bytes());
        }
        ChatHostWireCommand::Dispatch { text } => {
            hash.update([9]);
            hash_host_command_part(&mut hash, text.as_bytes());
        }
        ChatHostWireCommand::QuestionReply { key, answers } => {
            hash.update([26]);
            hash.update(serde_json::to_vec(&(key, answers)).expect("question reply serializes"));
        }
        ChatHostWireCommand::DiagnosticReview {
            diagnostic_request_id,
            digest,
        } => {
            hash.update([12]);
            hash_host_command_part(&mut hash, diagnostic_request_id.as_bytes());
            hash_host_command_part(&mut hash, digest.as_bytes());
        }
        ChatHostWireCommand::DiagnosticDecision {
            diagnostic_request_id,
            digest,
            decision,
        } => {
            hash.update([13, *decision as u8]);
            hash_host_command_part(&mut hash, diagnostic_request_id.as_bytes());
            hash_host_command_part(&mut hash, digest.as_bytes());
        }
        ChatHostWireCommand::SoakDecision {
            operation_id,
            digest,
            decision,
        } => {
            hash.update([20, *decision as u8]);
            hash_host_command_part(&mut hash, operation_id.as_bytes());
            hash_host_command_part(&mut hash, digest.as_bytes());
        }
        ChatHostWireCommand::FlakeSignOff { targets, scope } => {
            hash.update([21, *scope as u8]);
            for target in targets {
                hash_host_command_part(&mut hash, target.identity.as_bytes());
                hash_host_command_part(&mut hash, target.fingerprint.as_bytes());
            }
        }
        ChatHostWireCommand::DiagnosticAttachSafe => hash.update([14]),
        ChatHostWireCommand::DiagnosticAttachRecentJournal => hash.update([15]),
        ChatHostWireCommand::PreparedChatDecision {
            prepared_chat_request_id,
            decision,
        } => {
            hash.update(b"prepared-chat-decision");
            match decision {
                PreparedChatDecisionWire::Create { chat_id } => {
                    hash.update([1]);
                    hash.update(chat_id.to_be_bytes());
                }
                PreparedChatDecisionWire::Cancel => hash.update([0]),
            }
            hash_host_command_part(&mut hash, prepared_chat_request_id.as_bytes());
        }
        ChatHostWireCommand::Retire { expected_revision } => {
            hash.update([10]);
            hash.update(expected_revision.to_be_bytes());
        }
        ChatHostWireCommand::VmScreen => hash.update([17]),
        ChatHostWireCommand::KeepGoingMerge {
            step,
            merge_manager_socket,
        } => {
            hash.update(b"keep-going-merge");
            hash_host_command_part(
                &mut hash,
                &serde_json::to_vec(step).expect("Keep Going merge steps serialize"),
            );
            if let Some(socket) = merge_manager_socket {
                hash_host_command_part(&mut hash, socket.as_os_str().as_encoded_bytes());
            }
        }
        ChatHostWireCommand::CoordinatorDecision { decision } => {
            hash.update(b"coordinator-decision");
            hash_host_command_part(
                &mut hash,
                &serde_json::to_vec(decision).expect("coordinator decisions serialize"),
            );
        }
        ChatHostWireCommand::VmControl { action } => {
            hash.update([11]);
            hash_host_command_part(&mut hash, action.wire().as_bytes());
        }
        ChatHostWireCommand::SetPiModel { provider, model_id } => {
            hash.update(b"set-pi-model");
            hash_host_command_part(&mut hash, provider.as_bytes());
            hash_host_command_part(&mut hash, model_id.as_bytes());
        }
    }
    hash.finalize().into()
}

/// Give a prepared model transition the same UUID namespace as the opening
/// it precedes while retaining the complete authenticated wire semantics.
pub fn prepared_retarget_item(request: &ChatHostWireRequest) -> (String, String) {
    let prefix = submitted_item_prefix(&request.request_id);
    let fingerprint = chat_host_request_fingerprint(request)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let item = format!("{prefix}{fingerprint}");
    (prefix, item)
}

pub fn chat_status_wire(status: &ChatStatus) -> String {
    match status {
        ChatStatus::Connecting => "connecting".to_owned(),
        ChatStatus::Ready => "ready".to_owned(),
        ChatStatus::Waiting => "waiting".to_owned(),
        ChatStatus::Streaming => "streaming".to_owned(),
        ChatStatus::Stalled => "stalled".to_owned(),
        ChatStatus::UsageLimited => "usage_limited".to_owned(),
        ChatStatus::CapacityLimited => "capacity_limited".to_owned(),
        ChatStatus::TransientError => "transient_error".to_owned(),
        ChatStatus::CredentialLimited => "credential_limited".to_owned(),
        ChatStatus::ModelAccessLimited => "model_access_limited".to_owned(),
        ChatStatus::TransportProblem(detail) => format!("transport_problem:{detail}"),
        ChatStatus::Failed(detail) => format!("failed:{detail}"),
    }
}

pub fn chat_status_from_wire(status: &str) -> ChatStatus {
    match status {
        "connecting" => ChatStatus::Connecting,
        "ready" => ChatStatus::Ready,
        "waiting" => ChatStatus::Waiting,
        "streaming" => ChatStatus::Streaming,
        "stalled" => ChatStatus::Stalled,
        "usage_limited" => ChatStatus::UsageLimited,
        "capacity_limited" => ChatStatus::CapacityLimited,
        "transient_error" => ChatStatus::TransientError,
        "credential_limited" => ChatStatus::CredentialLimited,
        "model_access_limited" => ChatStatus::ModelAccessLimited,
        other if other.starts_with("transport_problem:") => ChatStatus::TransportProblem(
            other
                .strip_prefix("transport_problem:")
                .unwrap_or_default()
                .to_owned(),
        ),
        other if other.starts_with("failed:") => {
            ChatStatus::Failed(other.strip_prefix("failed:").unwrap_or_default().to_owned())
        }
        other => ChatStatus::TransportProblem(format!(
            "isolated host reported an unknown status {other:?}"
        )),
    }
}

/// Human-facing prose notice (or empty string when silent) for a socket-applied command; never
/// return machine tags like `message:Submit` into the UI notice band.
pub fn host_command_outcome_label(outcome: &HostCommandOutcome) -> String {
    match outcome {
        HostCommandOutcome::Message(
            MessageDisposition::Submit | MessageDisposition::Steer | MessageDisposition::Recorded,
        )
        | HostCommandOutcome::Recorded
        | HostCommandOutcome::Withdrawn
        | HostCommandOutcome::Stopped => String::new(),
        HostCommandOutcome::Message(MessageDisposition::Hold) => HELD_MESSAGE_NOTICE.to_owned(),
        HostCommandOutcome::Message(MessageDisposition::Refuse) => {
            "This chat's agent stopped before taking the message. The message is stored \
             and will be retried when the recorded conversation is resumed."
                .to_owned()
        }
        HostCommandOutcome::StoredForRetry(detail) | HostCommandOutcome::Refused(detail) => {
            detail.clone()
        }
        HostCommandOutcome::HandoverQueued => {
            "The handover is queued for this conversation.".to_owned()
        }
    }
}

fn merged_color() -> crate::Color {
    crate::themed(|palette| palette.sidebar.merged)
}
fn queued_color() -> crate::Color {
    crate::themed(|palette| palette.sidebar.queued)
}
fn conflict_color() -> crate::Color {
    crate::themed(|palette| palette.sidebar.conflict)
}
fn active_color() -> crate::Color {
    crate::themed(|palette| palette.sidebar.active_change)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatMergeIndicator {
    Conflict,
    Queued,
    Merged,
    Active,
    Canon,
}

impl ChatMergeIndicator {
    /// Precedence: Conflict > Queued > Merged > Active ([chat_change_is_running]) > Canon.
    /// Intentionally falls back to Canon when a chat moves on, because a separate "moved on" state
    /// would diverge whenever its landing is unloaded or its worktree is unreadable.
    pub fn for_chat(
        snapshot: Option<&seeddesk_workflow::merge_manager_protocol::ManagerSnapshot>,
        identity: &str,
        landed: bool,
        active: bool,
    ) -> Option<Self> {
        Self::for_stages(
            snapshot.map_or_else(crate::manager::ChatProposalStages::default, |snapshot| {
                crate::manager::ChatProposalStages::of(snapshot, identity)
            }),
            landed,
            active,
        )
    }

    /// [`Self::for_chat`] over stages already read off the manager's
    /// snapshot, for a caller that reads every chat's at once through
    /// [`proposal_stages_by_chat`].
    pub const fn for_stages(
        stages: crate::manager::ChatProposalStages,
        landed: bool,
        active: bool,
    ) -> Option<Self> {
        if stages.conflicted {
            Some(Self::Conflict)
        } else if stages.awaiting_integration {
            Some(Self::Queued)
        } else if stages.integrated {
            Some(Self::Merged)
        } else if active {
            Some(Self::Active)
        } else if landed || stages.landed {
            Some(Self::Canon)
        } else {
            None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Conflict => crate::localization::text("Conflict"),
            Self::Queued => crate::localization::text("Queued"),
            Self::Merged => crate::localization::text("Merged"),
            Self::Active => crate::localization::text("Active"),
            Self::Canon => crate::localization::text("Landed"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Conflict => {
                crate::localization::text("Conflict: its work came back to it to reconcile")
            }
            Self::Queued => crate::localization::text("Queued with the Merge Manager"),
            Self::Merged => {
                crate::localization::text("Merged by the Merge Manager, not landed yet")
            }
            Self::Active => crate::localization::text("Running on this desktop now"),
            Self::Canon => crate::localization::text("Landed: its work is on the main branch"),
        }
    }

    pub fn color(self) -> crate::Color {
        match self {
            Self::Conflict => conflict_color(),
            Self::Queued => queued_color(),
            Self::Merged => merged_color(),
            Self::Active => active_color(),
            Self::Canon => crate::canon_color(),
        }
    }

    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Conflict => "!",
            Self::Queued => "…",
            Self::Merged => "⇥",
            Self::Active => "▶",
            Self::Canon => "✓",
        }
    }
}

/// Allows auto-retry after usage waits, restarts, or account handovers only when safe:
/// Queued/Merged (pending repair), active unapproved `previewing`, and unobserved stages block it,
/// whereas Conflict and landed states (Canon/Active) allow it because handover already retired
/// prior waits.
pub const fn usage_limit_automatic_retry_allowed(
    merge_indicator_observed: bool,
    merge_indicator: Option<ChatMergeIndicator>,
    previewing: bool,
) -> bool {
    merge_indicator_observed
        && match merge_indicator {
            None | Some(ChatMergeIndicator::Conflict | ChatMergeIndicator::Canon) => true,
            Some(ChatMergeIndicator::Active) => !previewing,
            Some(ChatMergeIndicator::Queued | ChatMergeIndicator::Merged) => false,
        }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
