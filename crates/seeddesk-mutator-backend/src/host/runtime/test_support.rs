//! Shared deterministic test fixtures and builders for `host/` and `portals`
//! unit tests. Every helper that unwraps or asserts carries `#[track_caller]`
//! so failures point directly at the calling test.

use crate::gate::{ActiveBrokerBuild, GateInspector};
use crate::host::runtime::{AgentRunner, ChatHostRuntime, QueuedMessageRecord};
use crate::parking::DurableGateWait;
use crate::tests_prelude::*;
use crate::{
    AgentClient, AgentExecutables, AgentIdentity, AgentModel, AgentProcess, AgentSession, Backend,
    ChatAgent, ChatHostWireCommand, ChatHostWireRequest, ChatHostWireResponse, ChatStatus,
    ChatStore, ClaudeClient, ClaudeStream, ConversationCore, HostedChat, RecordedBackend,
    CHAT_SIDECAR_SCHEMA,
};
use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

pub const TEST_EPOCH: &str = "11111111-2222-4333-8444-555555555555";
pub const TEST_NONCE: &str = "0123456789abcdef0123456789abcdef";
const TEST_SOCKET: &str = "i-45-09abcdef.sock";
pub const TEST_REQUEST_ID: &str = "22222222-2222-4333-8444-555555555555";

/// Owns a temporary chat workspace, its host runtime, store handle, and chat
/// identity. Fields are public so tests can split-borrow `runtime`, `store`,
/// and `identity` directly without extra clones.
pub struct HostTestRig {
    pub temporary: TempDir,
    pub runtime: ChatHostRuntime,
    pub store: ChatStore,
    pub identity: String,
}

impl HostTestRig {
    #[track_caller]
    pub fn single(chat_id: u64) -> Self {
        Self::single_socket(chat_id, TEST_SOCKET)
    }

    #[track_caller]
    pub fn single_socket(chat_id: u64, socket: &str) -> Self {
        let (temporary, host, chat) = test_hosted_single_chat(chat_id);
        Self::from_hosted(temporary, host, chat, TEST_EPOCH, TEST_NONCE, socket)
    }

    #[track_caller]
    pub fn single_with(chat_id: u64, epoch: &str, nonce: &str, socket: &str) -> Self {
        let (temporary, host, chat) = test_hosted_single_chat(chat_id);
        Self::from_hosted(temporary, host, chat, epoch, nonce, socket)
    }

    #[track_caller]
    pub fn single_clocked(
        chat_id: u64,
    ) -> (Self, &'static seeddesk_core::clock::harness::HarnessClock) {
        Self::single_clocked_with(chat_id, TEST_EPOCH, TEST_NONCE, TEST_SOCKET)
    }

    #[track_caller]
    pub fn single_clocked_socket(
        chat_id: u64,
        socket: &str,
    ) -> (Self, &'static seeddesk_core::clock::harness::HarnessClock) {
        Self::single_clocked_with(chat_id, TEST_EPOCH, TEST_NONCE, socket)
    }

    #[track_caller]
    pub fn single_clocked_with(
        chat_id: u64,
        epoch: &str,
        nonce: &str,
        socket: &str,
    ) -> (Self, &'static seeddesk_core::clock::harness::HarnessClock) {
        let (temporary, host, chat) = test_hosted_single_chat(chat_id);
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        (
            Self::from_hosted(temporary, host, chat, epoch, nonce, socket),
            clock,
        )
    }

    #[track_caller]
    pub fn single_for_socket(chat_id: u64, model: AgentModel, socket: &str) -> Self {
        let (temporary, host, chat) = test_hosted_single_chat_for(chat_id, model);
        Self::from_hosted(temporary, host, chat, TEST_EPOCH, TEST_NONCE, socket)
    }

    #[track_caller]
    pub fn single_in_workspace(chat_id: u64) -> Self {
        let (temporary, host, chat) = test_hosted_single_chat_in_workspace(chat_id);
        Self::from_hosted(temporary, host, chat, TEST_EPOCH, TEST_NONCE, TEST_SOCKET)
    }

    #[track_caller]
    pub fn mixed(chat_id: u64) -> Self {
        Self::mixed_socket(chat_id, TEST_SOCKET)
    }

    #[track_caller]
    pub fn mixed_clocked(
        chat_id: u64,
    ) -> (Self, &'static seeddesk_core::clock::harness::HarnessClock) {
        let (temporary, host, chat) = test_hosted_mixed_chat(chat_id);
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        (
            Self::from_hosted(temporary, host, chat, TEST_EPOCH, TEST_NONCE, TEST_SOCKET),
            clock,
        )
    }

    #[track_caller]
    pub fn mixed_socket(chat_id: u64, socket: &str) -> Self {
        let (temporary, host, chat) = test_hosted_mixed_chat(chat_id);
        Self::from_hosted(temporary, host, chat, TEST_EPOCH, TEST_NONCE, socket)
    }

    #[track_caller]
    fn from_hosted(
        temporary: TempDir,
        host: HostedChat,
        chat: impl Into<ConversationCore>,
        epoch: &str,
        nonce: &str,
        socket: &str,
    ) -> Self {
        let identity = host.session.workspace.identity.clone();
        let store = host.session.ownership.store.clone();
        let runtime = test_chat_host_runtime(host, chat, epoch, nonce, socket);
        Self {
            temporary,
            runtime,
            store,
            identity,
        }
    }

    pub fn worktree(&self) -> &Path {
        &self.runtime.host.session.workspace.path
    }

    pub fn canonical_root(&self) -> &Path {
        &self.runtime.host.session.workspace.canonical_root
    }

    #[track_caller]
    pub fn queued(&self) -> Vec<QueuedMessageRecord> {
        self.store.read_chat_queued(&self.identity).unwrap()
    }

    pub fn wire_request(
        &self,
        request_id: &str,
        command: ChatHostWireCommand,
    ) -> ChatHostWireRequest {
        wire_request_for(&self.runtime, request_id, command)
    }

    pub fn answer(
        &mut self,
        request_id: &str,
        command: ChatHostWireCommand,
    ) -> ChatHostWireResponse {
        answer_ipc_command(&mut self.runtime, request_id, command)
    }

    pub fn answer_default(&mut self, command: ChatHostWireCommand) -> ChatHostWireResponse {
        self.answer(TEST_REQUEST_ID, command)
    }

    #[track_caller]
    pub fn gate_inspector(&self) -> Arc<GateInspector> {
        gate_inspector(&self.runtime)
    }

    #[track_caller]
    pub fn begin_active_build(&self) -> ActiveBrokerBuild {
        begin_active_build(&self.runtime)
    }

    #[track_caller]
    pub fn install_fake_executables(&mut self, name: &str, script: &str) -> PathBuf {
        let path = write_executable_script(self.worktree(), name, script);
        set_all_executables(&mut self.runtime, path.clone());
        path
    }

    #[track_caller]
    pub fn install_claude_runner(&mut self, turn_epoch: u64) -> u32 {
        install_claude_runner(&mut self.runtime, turn_epoch)
    }

    #[track_caller]
    pub fn write_runner_session(&self) {
        write_runner_session(&self.runtime);
    }
}

#[track_caller]
pub fn test_runtime_default(
    host: HostedChat,
    chat: impl Into<ConversationCore>,
) -> ChatHostRuntime {
    test_chat_host_runtime(host, chat, TEST_EPOCH, TEST_NONCE, TEST_SOCKET)
}

#[track_caller]
pub fn test_runtime_socket(
    host: HostedChat,
    chat: impl Into<ConversationCore>,
    socket: &str,
) -> ChatHostRuntime {
    test_chat_host_runtime(host, chat, TEST_EPOCH, TEST_NONCE, socket)
}

pub fn wire_request_for(
    runtime: &ChatHostRuntime,
    request_id: &str,
    command: ChatHostWireCommand,
) -> ChatHostWireRequest {
    test_chat_host_wire_request(
        request_id,
        &runtime.guardian_epoch,
        &runtime.owner.host_nonce,
        command,
    )
}

pub fn answer_ipc_command(
    runtime: &mut ChatHostRuntime,
    request_id: &str,
    command: ChatHostWireCommand,
) -> ChatHostWireResponse {
    let request = wire_request_for(runtime, request_id, command);
    runtime.answer_ipc(&request)
}

pub fn snapshot_command() -> ChatHostWireCommand {
    ChatHostWireCommand::Snapshot {
        since_revision: None,
        after_transcript_ordinal: None,
        merge_manager_hold: None,
        question_routing: None,
        merge_manager_socket: None,
    }
}

#[track_caller]
pub fn gate_inspector(runtime: &ChatHostRuntime) -> Arc<GateInspector> {
    runtime
        .host
        .session
        .build_broker
        .vm_gateway()
        .gate_inspector
        .clone()
        .unwrap()
}

#[track_caller]
pub fn begin_active_build(runtime: &ChatHostRuntime) -> ActiveBrokerBuild {
    ActiveBrokerBuild::begin(
        &runtime.host.session.build_broker.build_state,
        &runtime.host.session.build_broker.active_builds,
    )
    .unwrap()
}

#[track_caller]
pub fn write_executable_script(directory: &Path, name: &str, body: &str) -> PathBuf {
    let path = directory.join(name);
    seeddesk_atomic_file::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

pub fn set_all_executables(runtime: &mut ChatHostRuntime, executable: PathBuf) {
    runtime.executables = AgentExecutables {
        codex: executable.clone(),
        claude: executable.clone(),
        pi: executable.clone(),
        gemini: executable,
        rediscover: false,
    };
}

pub fn test_claude_client(identity: &AgentIdentity, process: AgentProcess) -> ClaudeClient {
    ClaudeClient {
        account: None,
        process,
        stream: ClaudeStream::default(),
        session_id: identity.claude_session.clone(),
        model: identity.model,
        resumed: false,
        ready: true,
        turn_active: true,
        awaiting_command: None,
        lifecycle_correlated: false,
        stop_task_serial: 0,
    }
}

pub fn test_agent_runner(identity: AgentIdentity, client: AgentClient) -> AgentRunner {
    AgentRunner {
        egress_proxy: None,
        identity,
        client,
        stream_ended: false,
        session_recorded: true,
        session_problem_reported: false,
        pending: VecDeque::new(),
        pending_event: None,
        delivery_in_flight: None,
        turn_epoch: 0,
        last_turn_activity_at: None,
        last_protocol_evidence_at: None,
        latest_status_evidence_at: None,
    }
}

#[track_caller]
pub fn test_claude_runner(identity: AgentIdentity, turn_epoch: u64) -> AgentRunner {
    let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Claude).unwrap();
    test_claude_runner_with(identity, process, turn_epoch)
}

pub fn test_claude_runner_with(
    identity: AgentIdentity,
    process: AgentProcess,
    turn_epoch: u64,
) -> AgentRunner {
    let client = AgentClient::Claude(test_claude_client(&identity, process));
    AgentRunner {
        turn_epoch,
        ..test_agent_runner(identity, client)
    }
}

#[track_caller]
pub fn test_claude_runner_for_chat(
    agent: ChatAgent,
    chat_identity: &str,
    turn_epoch: u64,
) -> AgentRunner {
    let agent_identity = AgentIdentity::of_chat(agent, chat_identity)
        .unwrap()
        .unwrap();
    test_claude_runner(agent_identity, turn_epoch)
}

#[track_caller]
pub fn install_claude_runner(runtime: &mut ChatHostRuntime, turn_epoch: u64) -> u32 {
    let identity = runtime.own_identity();
    let runner = test_claude_runner_for_chat(runtime.core.agent, &identity, turn_epoch);
    let pid = match &runner.client {
        AgentClient::Claude(client) => client.process.child.id(),
        _ => unreachable!(),
    };
    runtime.host.session.runner = Some(runner);
    pid
}

#[track_caller]
pub fn install_running_claude_with_session(runtime: &mut ChatHostRuntime, turn_epoch: u64) -> u32 {
    let identity = runtime.own_identity();
    let agent_identity = AgentIdentity::of_chat(runtime.core.agent, &identity)
        .unwrap()
        .expect("single-agent test chat");
    assert_eq!(agent_identity.model, AgentModel::ClaudeOpus);
    let session = AgentSession {
        schema: CHAT_SIDECAR_SCHEMA,
        backend: RecordedBackend::Claude,
        id: agent_identity.claude_session.clone(),
    };
    runtime
        .host
        .session
        .ownership
        .store
        .write_agent_session(&identity, &session)
        .unwrap();
    let mut runner = test_claude_runner(agent_identity, turn_epoch);
    runner.last_turn_activity_at = Some(seeddesk_core::clock::behaviour());
    let pid = match &runner.client {
        AgentClient::Claude(client) => client.process.child.id(),
        _ => unreachable!(),
    };
    runtime.host.session.runner = Some(runner);
    runtime.core.status = ChatStatus::Waiting;
    pid
}

#[track_caller]
pub fn write_runner_session(runtime: &ChatHostRuntime) {
    let identity = runtime.own_identity();
    let source_session = runtime
        .host
        .session
        .runner
        .as_ref()
        .unwrap()
        .client
        .session()
        .unwrap();
    let store = &runtime.host.session.ownership.store;
    store
        .write_agent_session(&identity, &source_session)
        .unwrap();
    store.ensure_sidecars_durable().unwrap();
}

pub fn runner_pid(runner: &AgentRunner) -> u32 {
    match &runner.client {
        AgentClient::Claude(client) => client.process.child.id(),
        AgentClient::Codex(client) => client.process.child.id(),
        AgentClient::Gemini(client) => client.process.child.id(),
        AgentClient::Pi(client) => client.process.child.id(),
    }
}

#[track_caller]
pub fn test_pi_runner_with_models(
    agent: ChatAgent,
    chat_identity: &str,
    current: crate::agents::PiModel,
    available: Vec<crate::agents::PiModel>,
) -> AgentRunner {
    let identity = AgentIdentity::of_chat(agent, chat_identity)
        .unwrap()
        .unwrap();
    let client = AgentClient::Pi(crate::agents::PiClient::test_pi_client_with_models(
        identity.model,
        current,
        available,
    ));
    test_agent_runner(identity, client)
}

#[track_caller]
pub fn claude_client_mut(runtime: &mut ChatHostRuntime) -> &mut ClaudeClient {
    let Some(AgentClient::Claude(client)) = runtime
        .host
        .session
        .runner
        .as_mut()
        .map(|runner| &mut runner.client)
    else {
        panic!("the test installed Claude");
    };
    client
}

pub fn test_durable_gate_wait(attempt_id: impl Into<String>) -> DurableGateWait {
    DurableGateWait {
        flake_gate: false,
        id: "a".repeat(32),
        attempt_id: attempt_id.into(),
        revision_oid: "d".repeat(40),
        model: AgentModel::ClaudeOpus,
        phase: Some("running".to_owned()),
        outcome: None,
        interrupted_attempt: None,
        implicit: false,
        diagnostic: None,
        earlier_outcome: None,
    }
}

/// Child process guard that always kills and reaps its child on drop so no
/// test helper process can outlive an assertion failure or panic.
pub struct ReapedChild(pub Child);

impl ReapedChild {
    #[track_caller]
    pub fn sleep_infinity() -> Self {
        Self(Command::new("/bin/sleep").arg("infinity").spawn().unwrap())
    }
}

impl Drop for ReapedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Repeatedly runs `step` until `done` or `deadline` without sleeping between steps: waited-on work
/// (provider exits, gate observer samples) happens in other threads/processes that emit no wakeup
/// events.
pub fn step_until(
    runtime: &mut ChatHostRuntime,
    deadline: Instant,
    mut step: impl FnMut(&mut ChatHostRuntime),
    done: impl Fn(&ChatHostRuntime) -> bool,
) -> bool {
    loop {
        step(runtime);
        if done(runtime) {
            return true;
        }
        if seeddesk_test_seal::hang_guard::passed(deadline) {
            return false;
        }
        std::thread::yield_now();
    }
}

#[track_caller]
pub fn step_until_assert(
    runtime: &mut ChatHostRuntime,
    deadline: Instant,
    step: impl FnMut(&mut ChatHostRuntime),
    done: impl Fn(&ChatHostRuntime) -> bool,
    context: &str,
) {
    assert!(
        step_until(runtime, deadline, step, done),
        "{context}: {:?}",
        runtime.core.status
    );
}

#[track_caller]
pub fn reap_portal_requester(runtime: &mut ChatHostRuntime) {
    let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
    while !runtime.stop_portal_requester().unwrap() {
        assert!(
            seeddesk_test_seal::hang_guard::now() < deadline,
            "portal requester did not stop before deadline"
        );
        std::thread::yield_now();
    }
}

#[track_caller]
pub fn await_provider_exit(pid: u32, deadline: Instant) {
    if let Some(provider) = seeddesk_wait::Process::pin(pid).unwrap() {
        provider
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
            .unwrap();
    }
}
