use super::{
    PendingDelivery, PendingMessage, HOST_PROVIDER_RECOVERY_RETRY_INITIAL,
    HOST_PROVIDER_RECOVERY_RETRY_MAX, HOST_PROVIDER_RECOVERY_STABLE_WINDOW,
    HOST_TRANSCRIPT_RECOVERY_RETRY_INITIAL, HOST_TRANSCRIPT_RECOVERY_RETRY_MAX,
    PROVIDER_ADMISSION_RETRY_INITIAL, PROVIDER_ADMISSION_RETRY_MAX,
};
use crate::{
    AgentClient, AgentExecutables, AgentIdentity, BuildBrokerAccess, ChatStatus, ChatWorkspace,
    ConversationCore, ProviderProcessLaunch, QueuedAgentEvent, TurnOutcome,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::VecDeque,
    fmt,
    fs::{self, DirBuilder},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

impl super::ChatHostRuntime {
    /// Gives this chat the Pi model the person chose. A running Pi is asked to
    /// switch and answers later, which the next snapshot and the progress line
    /// show. While Pi has not answered in this chat, the choice is recorded
    /// too, so every start until then uses it; that alone is enough when no Pi
    /// runs yet.
    pub fn answer_pi_model(
        &mut self,
        request: &crate::ChatHostWireRequest,
        provider: &str,
        model_id: &str,
    ) -> crate::ChatHostWireResponse {
        match self.choose_pi_model(provider, model_id) {
            Ok(()) => self.success(
                request,
                crate::ChatHostWirePayload::Command {
                    outcome: "Changing the Pi model…".to_owned(),
                    accepted: true,
                },
            ),
            Err(error) => crate::chat_host_error_response(
                Some(request.request_id.clone()),
                &self.guardian_epoch,
                self.revision,
                format!("{error:#}"),
            ),
        }
    }

    fn choose_pi_model(&mut self, provider: &str, model_id: &str) -> Result<()> {
        ensure!(
            matches!(
                self.core.agent,
                crate::ChatAgent::Single { model }
                    if model.backend() == Some(crate::Backend::Pi)
            ),
            "Only a Pi chat has a Pi model to choose."
        );
        let choice_stands = crate::pi_model_choice_stands(&self.core);
        let mut name = model_id.to_owned();
        match self.host.session.runner.as_mut() {
            Some(runner) => {
                ensure!(
                    !runner.stream_ended && !runner.client.stop_started(),
                    "Pi is stopping in this chat. Choose the model again in a moment."
                );
                let (models, _) = runner.client.pi_model_state().context(
                    "Pi is still starting in this chat. Choose the model again in a moment.",
                )?;
                if let Some(model) = models
                    .iter()
                    .find(|model| model.provider == provider && model.id == model_id)
                {
                    name.clone_from(&model.name);
                }
                runner.client.request_pi_model_switch(provider, model_id)?;
            }
            None => ensure!(
                choice_stands,
                "Pi is not running in this chat. Send a message to start it, then choose the \
                 model again."
            ),
        }
        if choice_stands {
            self.host
                .session
                .ownership
                .store
                .write_pi_model_setting(
                    &self.host.session.workspace.identity,
                    &crate::PiModelSetting::new(provider, model_id, name),
                )
                .context("The chosen Pi model could not be saved for this chat")?;
        }
        Ok(())
    }
}

/// Owns the per-process host `HostEgressProxy` and its private `0700` socket
/// directory for a Quarantine chat. Dropping this guard stops the proxy, joins
/// its threads, unlinks the Unix socket, and removes the temporary directory.
pub struct QuarantineEgressProxyGuard {
    proxy: Option<crate::egress_proxy::HostEgressProxy>,
    accepted_sign_ins: Option<Arc<crate::quarantine::gateway::AcceptedSignIns>>,
    socket_dir: PathBuf,
    provider_stderr: PathBuf,
}

impl QuarantineEgressProxyGuard {
    pub fn socket_path(&self) -> &Path {
        self.proxy
            .as_ref()
            .expect("egress proxy remains alive until Drop")
            .socket_path()
    }

    pub fn egress_handle(&self) -> crate::agents::QuarantineEgressHandle {
        crate::agents::QuarantineEgressHandle {
            socket_path: self.socket_path().to_path_buf(),
            accepted_sign_ins: self.accepted_sign_ins.clone(),
        }
    }
}

impl Drop for QuarantineEgressProxyGuard {
    fn drop(&mut self) {
        drop(self.proxy.take());
        let _ = fs::remove_dir_all(&self.socket_dir);
    }
}

pub fn quarantine_alarm_event_from_notice(
    notice: &crate::egress_proxy::BlockedEgressNotice,
) -> crate::store::BlockedEgressEvent {
    let sanitize = |raw: &str, max_bytes: usize, fallback: &str| -> String {
        let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return fallback.to_owned();
        }
        let mut end = trimmed.len().min(max_bytes);
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        let bounded = &trimmed[..end];
        if bounded.is_empty() {
            fallback.to_owned()
        } else {
            bounded.to_owned()
        }
    };
    let raw_host = notice.host.as_deref().unwrap_or(notice.target.as_str());
    crate::store::BlockedEgressEvent {
        unix_ms: notice.observed_unix_ms,
        host: sanitize(raw_host, 256, "unknown"),
        port: notice.port.unwrap_or(0),
        reason: sanitize(&notice.reason, 1024, "blocked by quarantine egress policy"),
    }
}

fn create_quarantine_egress_socket_directory() -> Result<(PathBuf, PathBuf)> {
    let folder = format!("sdq-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    let mut candidates = Vec::new();
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(runtime_dir);
        if crate::require_owned_real_directory(&base, "XDG_RUNTIME_DIR").is_ok() {
            candidates.push(base);
        }
    }
    candidates.push(PathBuf::from("/tmp"));
    let mut selected = None;
    for base in candidates {
        let dir = base.join(&folder);
        let sock = dir.join("e.sock");
        if sock.as_os_str().as_bytes().len() <= 107 {
            selected = Some((dir, sock));
            break;
        }
    }
    let (socket_dir, socket_path) = selected.context(
        "could not select a short host directory for the Quarantine egress proxy socket",
    )?;
    DirBuilder::new()
        .mode(0o700)
        .create(&socket_dir)
        .with_context(|| {
            format!(
                "create private Quarantine egress socket directory {}",
                socket_dir.display()
            )
        })?;
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).with_context(|| {
        format!(
            "restrict Quarantine egress socket directory {}",
            socket_dir.display()
        )
    })?;
    crate::require_owned_real_directory(&socket_dir, "Quarantine egress socket directory")?;
    Ok((socket_dir, socket_path))
}

/// Start a per-process host `HostEgressProxy` for a Quarantine chat, persisting
/// every `DenyAndAlarm` event into `.quarantine-egress-v1` (which also triggers
/// `publish_chat_change`).
pub fn start_quarantine_egress_proxy(
    store: crate::ChatStore,
    chat_identity: String,
    backend: crate::Backend,
) -> Result<QuarantineEgressProxyGuard> {
    let policy = crate::egress_proxy::EgressPolicy::for_backend(backend)?;
    let (socket_dir, socket_path) = create_quarantine_egress_socket_directory()?;
    let provider_stderr = store.quarantine_stderr_path(&chat_identity);
    let alarm_cb: crate::egress_proxy::AlarmCallback = Arc::new(move |notice| {
        let event = quarantine_alarm_event_from_notice(&notice);
        if let Err(error) = store.record_quarantine_blocked_egress(&chat_identity, event) {
            let _ = crate::diagnostic_line(format!(
                "mutator_quarantine_egress_record_failed chat={chat_identity} error={error:#}\n"
            ));
        }
    });
    let (proxy_result, accepted_sign_ins) = match backend {
        crate::Backend::Claude | crate::Backend::Codex => {
            let accepted = Arc::new(crate::quarantine::gateway::AcceptedSignIns::new());
            let gateway = Arc::new(crate::quarantine::gateway::QuarantineGateway::new(
                backend,
                crate::quarantine::gateway::QUARANTINE_GATEWAY_PORT,
                Arc::clone(&accepted),
            ));
            (
                crate::egress_proxy::HostEgressProxy::start_with_plain_handler(
                    policy,
                    socket_path,
                    alarm_cb,
                    gateway.into_plain_handler(),
                ),
                Some(accepted),
            )
        }
        crate::Backend::Gemini => (
            crate::egress_proxy::HostEgressProxy::start(policy, socket_path, alarm_cb),
            None,
        ),
        crate::Backend::Pi => (
            crate::egress_proxy::HostEgressProxy::start(policy, socket_path, alarm_cb),
            None,
        ),
    };
    match proxy_result {
        Ok(proxy) => Ok(QuarantineEgressProxyGuard {
            proxy: Some(proxy),
            accepted_sign_ins,
            socket_dir,
            provider_stderr,
        }),
        Err(error) => {
            let _ = fs::remove_dir_all(&socket_dir);
            Err(error)
        }
    }
}

pub struct AgentRunner {
    pub identity: AgentIdentity,
    pub client: AgentClient,
    pub egress_proxy: Option<QuarantineEgressProxyGuard>,
    pub stream_ended: bool,
    /// Whether the backend conversation ID is persisted yet: Claude's is known pre-launch, whereas
    /// Codex names its thread only after the app-server responds.
    pub session_recorded: bool,
    /// Whether the transcript already carries the explanation that this
    /// conversation could not be recorded, so a store that keeps refusing the
    /// record says so once instead of once per poll.
    pub session_problem_reported: bool,
    /// FIFO queue of messages waiting for handshake or active-turn readiness (including mixed
    /// handovers). User messages remain owned by the user until sent and are returned if the agent
    /// never answers.
    pub pending: VecDeque<PendingMessage>,
    /// Retains a popped event until fully adopted so unwinding recovery can retry it.
    pub pending_event: Option<Arc<QueuedAgentEvent>>,
    /// The message at `pending.front()` has entered the writer queue and is
    /// waiting for the writer thread's post-flush acknowledgement. It remains
    /// in the sidecar throughout this interval.
    pub delivery_in_flight: Option<PendingDelivery>,
    pub turn_epoch: u64,
    pub last_turn_activity_at: Option<Instant>,
    pub last_protocol_evidence_at: Option<Instant>,
    pub latest_status_evidence_at: Option<Instant>,
}

impl AgentRunner {
    pub(in crate::host::runtime) fn start(
        identity: AgentIdentity,
        executables: &AgentExecutables,
        workspace: &ChatWorkspace,
        chat_id: u64,
        build_access: &BuildBrokerAccess,
        mut provider: ProviderProcessLaunch<'_>,
    ) -> Result<Self> {
        let store = crate::ChatStore::open(&workspace.canonical_root)?;
        let egress_proxy = match (
            store.quarantine_state(&workspace.identity),
            provider.tool_roles.quarantine,
        ) {
            (crate::store::QuarantineState::Unreadable, _)
            | (_, Some(crate::coordinator_tools::QuarantineToolRole::Unreadable)) => {
                bail!(crate::coordinator_tools::QuarantineToolRole::Unreadable.refusal());
            }
            (crate::store::QuarantineState::Quarantine(_), _)
            | (_, Some(crate::coordinator_tools::QuarantineToolRole::Active)) => {
                let guard = start_quarantine_egress_proxy(
                    store,
                    workspace.identity.clone(),
                    identity.backend,
                )?;
                provider.egress_socket = Some(guard.egress_handle());
                Some(guard)
            }
            (crate::store::QuarantineState::Absent, None) => None,
        };
        let executables = executables.selected(&crate::MutatorSettingsStore::open(
            &workspace.canonical_root,
        )?)?;
        crate::agents::verify_provider_executable(
            identity.backend,
            executables.path(identity.backend),
        )?;
        // The sandbox hands the agent the person's Git identity, read now
        // (`identity_inputs`); a quarantine sandbox hands it none.
        if egress_proxy.is_none() {
            crate::agents::require_git_identity(
                &workspace.common_git_directory,
                crate::agents::GitIdentityFollowUp::TryAgain,
            )?;
        }
        let client = AgentClient::start(
            &identity,
            &executables,
            workspace,
            chat_id,
            build_access,
            provider,
        )?;
        Ok(Self {
            identity,
            client,
            egress_proxy,
            stream_ended: false,
            session_recorded: false,
            session_problem_reported: false,
            pending: VecDeque::new(),
            pending_event: None,
            delivery_in_flight: None,
            turn_epoch: 0,
            last_turn_activity_at: None,
            last_protocol_evidence_at: None,
            latest_status_evidence_at: None,
        })
    }

    pub(in crate::host::runtime) fn submit(
        &mut self,
        chat: &mut ConversationCore,
        text: &str,
    ) -> Result<u64> {
        let turn_epoch = self
            .turn_epoch
            .checked_add(1)
            .context("Mutator turn epoch overflowed")?;
        // Consume the epoch before fencing. If writing the request fails after
        // the diagnostic reader accepted this boundary, a later recovery must
        // not reuse the same epoch for unrelated buffered stderr.
        self.turn_epoch = turn_epoch;
        let delivery_id = match self.client.submit(text, turn_epoch) {
            Ok(delivery_id) => delivery_id,
            Err(error) => {
                self.client.abandon_pending_fence();
                return Err(error);
            }
        };
        let submitted_at = seeddesk_core::clock::behaviour();
        self.last_turn_activity_at = Some(submitted_at);
        self.last_protocol_evidence_at = None;
        // Stderr lacks turn IDs and fast replies may arrive before stdin returns, so reset status
        // evidence rather than fencing against stale bytes.
        self.latest_status_evidence_at = None;
        chat.status = ChatStatus::Waiting;
        Ok(delivery_id)
    }

    /// Take up the turn a Codex question reply opened, and say whether there
    /// was one: that turn was numbered when its request was fenced.
    pub(in crate::host::runtime) fn observe_question_turn(
        &mut self,
        chat: &mut ConversationCore,
    ) -> bool {
        if let AgentClient::Codex(client) = &mut self.client {
            if let Some(epoch) = client.take_question_turn_epoch() {
                self.turn_epoch = epoch;
                if self.client.turn_active() {
                    self.last_turn_activity_at = Some(seeddesk_core::clock::behaviour());
                    self.last_protocol_evidence_at = None;
                    self.latest_status_evidence_at = None;
                    chat.status = ChatStatus::Waiting;
                }
                return true;
            }
        }
        false
    }

    /// Advance turn_epoch from 0 on unprompted turns so portal requests and parks are not rejected
    /// as turnless.
    pub(in crate::host::runtime) fn begin_unprompted_turn(
        &mut self,
        chat: &mut ConversationCore,
        observed_at: Instant,
    ) -> Result<()> {
        let turn_epoch = self
            .turn_epoch
            .checked_add(1)
            .context("Mutator turn epoch overflowed")?;
        self.turn_epoch = turn_epoch;
        // No request opened this turn, so the fence travels on its own. One
        // the writer could not take leaves the agent's diagnostics with the
        // turn before, which only costs this turn its network notices.
        let fenced = self.client.fence_unprompted_turn(turn_epoch);
        // Arm the stall watchdog exactly as a submission would.
        self.last_turn_activity_at = Some(observed_at);
        self.last_protocol_evidence_at = None;
        self.latest_status_evidence_at = None;
        if matches!(chat.status, ChatStatus::Ready | ChatStatus::Connecting) {
            chat.status = ChatStatus::Waiting;
        }
        fenced
    }

    /// Kill the agent and its process tree silently (caller records any transcript note). Charges
    /// unreported streamed spend first since a cut-short turn never emits final usage.
    pub(in crate::host::runtime) fn terminate(&mut self, chat: &mut ConversationCore) {
        self.client.charge_unreported_spend(chat);
        if let Err(error) = chat.questions.disconnect(None) {
            chat.fail(format!("Could not close the agent’s questions: {error:#}"));
        }
        if self.stream_ended {
            // `stream_ended` is a protocol/pipe fact, not proof that the CLI
            // and everything it launched exited. Recovery must fence the old
            // process tree before another provider enters the same worktree.
            self.client.stop();
            self.egress_proxy.take();
            return;
        }
        self.client.stop();
        self.egress_proxy.take();
        if self.client.turn_active() {
            chat.finish_turn_notices(self.turn_epoch, TurnOutcome::Stopped);
            if let Err(error) =
                chat.interrupt_provider_activity_turn(self.identity.model, self.turn_epoch)
            {
                chat.fail(format!(
                    "Provider activity could not be finished before the agent stopped: {error:#}"
                ));
            }
            self.client.clear_turn();
        }
        self.last_turn_activity_at = None;
        // Mark stream_ended immediately so dying process output does not pollute the transcript
        // after termination.
        self.stream_ended = true;
    }

    /// Take this agent's output stream as over — it closed, failed, or said
    /// something that could not be read — and charge the chat for what the
    /// process streamed and will now never report.
    pub(in crate::host::runtime) fn end_stream(&mut self, chat: &mut ConversationCore) {
        self.client.charge_unreported_spend(chat);
        self.stream_ended = true;
    }

    pub(in crate::host::runtime) fn mark_startup_complete(&mut self) {
        self.client.mark_startup_complete();
    }

    pub(in crate::host::runtime) fn poll_terminated(&mut self) -> Result<bool> {
        self.client.poll_stopped()
    }

    #[cfg(test)]
    pub(in crate::host::runtime) fn wait_terminated(&mut self) -> Result<()> {
        self.client.wait_stopped()
    }

    pub fn termination_started(&self) -> bool {
        self.client.stop_started()
    }

    /// Format process-exit failure without claiming lost CLI history on an unconfirmed resume,
    /// since transport, setup, or provider errors can prevent confirmation.
    pub(in crate::host::runtime) fn ended_failure(&self, detail: String) -> String {
        let label = self.identity.backend.label();
        let message = match self.client.unfinished_resume() {
            Some(_) => format!(
                "Could not resume this {label} conversation: {detail}. \
                 Your saved chat is unchanged. Try resuming it again."
            ),
            None => detail,
        };
        match &self.egress_proxy {
            Some(guard) => {
                let separator = if message.ends_with('.') { " " } else { ". " };
                format!(
                    "{message}{separator}Its own messages, if it wrote any, are in {}. \
                     A Quarantine review shows a program only a few of this computer's \
                     system files. If a message there names one that is missing, SeedDesk \
                     needs an update for this version of {label}.",
                    guard.provider_stderr.display()
                )
            }
            None => message,
        }
    }
}

#[derive(Debug)]
pub struct ProviderWriterAdmissionRejected {
    detail: String,
}

impl fmt::Display for ProviderWriterAdmissionRejected {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for ProviderWriterAdmissionRejected {}

pub fn provider_writer_admission_was_rejected(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ProviderWriterAdmissionRejected>()
        .is_some()
}

pub fn finish_provider_writer_admission<T>(
    dispatch: Result<T>,
    clear_unknown: impl FnOnce() -> Result<()>,
) -> Result<T> {
    match dispatch {
        Ok(delivery) => Ok(delivery),
        Err(dispatch_error) => {
            if let Err(clear_error) = clear_unknown() {
                bail!(
                    "provider dispatch failed before writer admission ({dispatch_error:#}), and \
                     its durable unknown phase could not be cleared; delivery remains paused: \
                     {clear_error:#}"
                );
            }
            Err(anyhow::Error::new(ProviderWriterAdmissionRejected {
                detail: format!("{dispatch_error:#}"),
            }))
        }
    }
}

#[derive(Debug, Default)]
pub struct ProviderAdmissionRetry {
    pub failures: u32,
    pub next_attempt: Option<Instant>,
}

pub fn provider_admission_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(7);
    PROVIDER_ADMISSION_RETRY_INITIAL
        .saturating_mul(1_u32 << exponent)
        .min(PROVIDER_ADMISSION_RETRY_MAX)
}

impl ProviderAdmissionRetry {
    pub fn ready(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|next| now >= next)
    }

    pub fn failed(&mut self, now: Instant) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let delay = provider_admission_retry_delay(self.failures);
        self.next_attempt = Some(now + delay);
        delay
    }

    pub fn reset(&mut self) {
        self.failures = 0;
        self.next_attempt = None;
    }
}

#[derive(Debug, Default)]
pub struct HostProviderRecoveryRetry {
    pub failures: u32,
    pub next_attempt: Option<Instant>,
    healthy_since: Option<Instant>,
}

pub fn host_provider_recovery_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(7);
    HOST_PROVIDER_RECOVERY_RETRY_INITIAL
        .saturating_mul(1_u32 << exponent)
        .min(HOST_PROVIDER_RECOVERY_RETRY_MAX)
}

impl HostProviderRecoveryRetry {
    pub fn ready(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|next| now >= next)
    }

    pub fn failed(&mut self, now: Instant) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let delay = host_provider_recovery_retry_delay(self.failures);
        self.next_attempt = Some(now + delay);
        self.healthy_since = None;
        delay
    }

    /// Count spawn as a failed attempt until proven stable so immediate-exit binaries cannot
    /// fork-loop every tick.
    pub fn restarted(&mut self, now: Instant) -> Duration {
        self.failed(now)
    }

    pub fn observe_health(&mut self, now: Instant, healthy: bool, durable_progress: bool) {
        if self.failures == 0 {
            return;
        }
        if durable_progress {
            self.reset();
            return;
        }
        if !healthy {
            self.healthy_since = None;
            return;
        }
        let healthy_since = *self.healthy_since.get_or_insert(now);
        if now.saturating_duration_since(healthy_since) >= HOST_PROVIDER_RECOVERY_STABLE_WINDOW {
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.failures = 0;
        self.next_attempt = None;
        self.healthy_since = None;
    }
}

#[derive(Debug, Default)]
pub struct HostTranscriptRecoveryRetry {
    pub failures: u32,
    pub next_attempt: Option<Instant>,
}

pub fn host_transcript_recovery_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(7);
    HOST_TRANSCRIPT_RECOVERY_RETRY_INITIAL
        .saturating_mul(1_u32 << exponent)
        .min(HOST_TRANSCRIPT_RECOVERY_RETRY_MAX)
}

impl HostTranscriptRecoveryRetry {
    pub fn ready(&self, now: Instant) -> bool {
        self.next_attempt.is_none_or(|next| now >= next)
    }

    pub fn failed(&mut self, now: Instant) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let delay = host_transcript_recovery_retry_delay(self.failures);
        self.next_attempt = Some(now + delay);
        delay
    }

    pub fn reset(&mut self) {
        self.failures = 0;
        self.next_attempt = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::{test_pi_runner_with_models, HostTestRig};
    use crate::tests_prelude::*;

    fn pi_rig(chat_id: u64, socket: &str) -> HostTestRig {
        HostTestRig::single_for_socket(chat_id, AgentModel::first_offered(Backend::Pi), socket)
    }

    fn pi_model(id: &str) -> crate::agents::PiModel {
        crate::agents::PiModel {
            provider: "seeddesk-local".to_owned(),
            id: id.to_owned(),
            name: format!("Model {id}"),
        }
    }

    fn run_pi(rig: &mut HostTestRig) {
        rig.runtime.host.session.runner = Some(test_pi_runner_with_models(
            rig.runtime.core.agent,
            &rig.identity,
            pi_model("one"),
            vec![pi_model("one"), pi_model("two")],
        ));
    }

    fn choose(rig: &mut HostTestRig, id: &str) -> crate::ChatHostWireResponse {
        rig.answer(
            &uuid::Uuid::new_v4().to_string(),
            crate::ChatHostWireCommand::SetPiModel {
                provider: "seeddesk-local".to_owned(),
                model_id: id.to_owned(),
            },
        )
    }

    fn recorded(rig: &HostTestRig) -> Option<(String, String)> {
        rig.store
            .read_pi_model_setting(&rig.identity)
            .unwrap()
            .map(|setting| (setting.id, setting.name))
    }

    #[test]
    fn a_pi_model_chosen_before_pi_answered_is_recorded_whether_or_not_pi_runs() {
        let mut rig = pi_rig(984, "i-984-pi-choice.sock");
        rig.runtime.host.session.runner = None;
        let response = choose(&mut rig, "two");
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(recorded(&rig), Some(("two".to_owned(), "two".to_owned())));

        // A message under way is no answer yet: a restart now would still
        // find nothing in Pi's own session.
        run_pi(&mut rig);
        rig.runtime.core.has_agent_input_ever = true;
        let response = choose(&mut rig, "one");
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(
            recorded(&rig),
            Some(("one".to_owned(), "Model one".to_owned()))
        );

        // A model Pi does not offer changes nothing.
        let response = choose(&mut rig, "three");
        assert!(!response.ok);
        assert_eq!(
            recorded(&rig),
            Some(("one".to_owned(), "Model one".to_owned()))
        );
    }

    #[test]
    fn every_start_before_pi_answered_uses_the_chosen_model() {
        let mut rig = pi_rig(986, "i-986-pi-choice.sock");
        let response = choose(&mut rig, "two");
        assert!(response.ok, "{:?}", response.error);
        let recorded = crate::AgentSession {
            schema: crate::CHAT_SIDECAR_SCHEMA,
            backend: crate::RecordedBackend::Pi,
            id: rig.identity.clone(),
        };
        let started_on = |rig: &HostTestRig, launch: crate::AgentLaunch| {
            rig.runtime
                .host
                .session
                .pi_model_to_start_on(&rig.runtime.core, Backend::Pi, launch)
                .unwrap()
                .map(|model| model.id)
        };
        let two = Some("two".to_owned());
        assert_eq!(started_on(&rig, crate::AgentLaunch::Start), two);
        // A changed setting replaces a Pi nobody has spoken to by resuming the
        // conversation recorded for it, which Pi itself never wrote down.
        assert_eq!(started_on(&rig, crate::AgentLaunch::Resume(&recorded)), two);
        rig.runtime.core.has_agent_input_ever = true;
        assert_eq!(started_on(&rig, crate::AgentLaunch::Resume(&recorded)), two);
        rig.runtime.core.has_answered_ever = true;
        assert_eq!(
            started_on(&rig, crate::AgentLaunch::Resume(&recorded)),
            None,
            "Pi's own session keeps the model once it answered"
        );
    }

    #[test]
    fn once_pi_answered_only_a_running_pi_changes_its_model() {
        let mut rig = pi_rig(985, "i-985-pi-choice.sock");
        rig.runtime.core.has_agent_input_ever = true;
        rig.runtime.core.has_answered_ever = true;
        run_pi(&mut rig);
        let response = choose(&mut rig, "two");
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(recorded(&rig), None, "Pi's own session keeps the model now");

        rig.runtime.host.session.runner = None;
        let response = choose(&mut rig, "two");
        assert!(!response.ok);
        assert!(response
            .error
            .unwrap()
            .contains("Send a message to start it"));
        assert_eq!(recorded(&rig), None);
    }

    #[test]
    fn unpublished_agent_process_is_reaped_before_its_startup_error_returns() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep infinity"]);
        let process = AgentProcess::start(command, Backend::Claude).unwrap();
        let pid = i32::try_from(process.child.id()).unwrap();
        assert!(!process.startup_complete);
        assert!(foreign_process_runs(pid));

        drop(process);

        assert!(
            !foreign_process_runs(pid),
            "a provider not yet published into ChatSession must be gone when armed Drop returns"
        );
    }

    #[test]
    fn writer_admission_decides_whether_unknown_dispatch_must_survive() {
        for reason in ["agent input queue is full", "agent input writer stopped"] {
            let mut unknown = true;
            let error =
                finish_provider_writer_admission::<u64>(Err(anyhow::anyhow!(reason)), || {
                    unknown = false;
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(format!("{error:#}"), reason);
            assert!(provider_writer_admission_was_rejected(&error));
            assert!(
                !unknown,
                "a frame rejected before writer admission is safe to retry"
            );
        }

        assert_eq!(
            finish_provider_writer_admission(Ok(17_u64), || {
                panic!("an admitted frame must retain its unknown phase")
            })
            .unwrap(),
            17
        );

        let error =
            finish_provider_writer_admission::<u64>(Err(anyhow::anyhow!("queue is full")), || {
                Err(anyhow::anyhow!("disk is read-only"))
            })
            .unwrap_err();
        assert!(format!("{error:#}").contains("delivery remains paused"));
        assert!(
            !provider_writer_admission_was_rejected(&error),
            "a failed durable rollback must stay paused as ambiguous delivery"
        );
    }

    #[test]
    fn provider_retry_backoff_is_bounded_and_resets_after_progress() {
        let now = seeddesk_core::clock::behaviour();
        let mut admission = ProviderAdmissionRetry::default();
        assert!(admission.ready(now));
        let first = admission.failed(now);
        assert_eq!(first, PROVIDER_ADMISSION_RETRY_INITIAL);
        assert!(!admission.ready(now));
        assert!(admission.ready(now + first));
        for _ in 0..32 {
            admission.failed(now);
        }
        assert_eq!(
            provider_admission_retry_delay(admission.failures),
            PROVIDER_ADMISSION_RETRY_MAX
        );
        admission.reset();
        assert!(admission.ready(now));
        assert_eq!(admission.failures, 0);

        let mut recovery = HostProviderRecoveryRetry::default();
        assert!(recovery.ready(now));
        assert_eq!(recovery.failed(now), HOST_PROVIDER_RECOVERY_RETRY_INITIAL);
        assert!(!recovery.ready(now));
        for _ in 0..32 {
            recovery.failed(now);
        }
        assert_eq!(
            host_provider_recovery_retry_delay(recovery.failures),
            HOST_PROVIDER_RECOVERY_RETRY_MAX
        );
        recovery.reset();
        assert!(recovery.ready(now));
        assert_eq!(recovery.failures, 0);

        let mut transcript = HostTranscriptRecoveryRetry::default();
        assert_eq!(
            transcript.failed(now),
            HOST_TRANSCRIPT_RECOVERY_RETRY_INITIAL
        );
        for _ in 0..32 {
            transcript.failed(now);
        }
        assert_eq!(
            host_transcript_recovery_retry_delay(transcript.failures),
            HOST_TRANSCRIPT_RECOVERY_RETRY_MAX
        );
        transcript.reset();
        assert!(transcript.ready(now));
    }

    #[test]
    fn successful_spawn_does_not_reset_a_provider_crash_loop() {
        let origin = seeddesk_core::clock::behaviour();
        let mut now = origin;
        let mut recovery = HostProviderRecoveryRetry::default();
        for expected_failure in 1..=20 {
            let delay = recovery.restarted(now);
            assert_eq!(recovery.failures, expected_failure);
            assert_eq!(delay, host_provider_recovery_retry_delay(expected_failure));
            assert!(!recovery.ready(now));
            now += delay;
            assert!(recovery.ready(now));
        }
        assert_eq!(
            host_provider_recovery_retry_delay(recovery.failures),
            HOST_PROVIDER_RECOVERY_RETRY_MAX
        );

        recovery.observe_health(now, true, false);
        recovery.observe_health(
            now + HOST_PROVIDER_RECOVERY_STABLE_WINDOW - Duration::from_millis(1),
            true,
            false,
        );
        assert_eq!(recovery.failures, 20);
        recovery.observe_health(now + HOST_PROVIDER_RECOVERY_STABLE_WINDOW, true, false);
        assert_eq!(recovery.failures, 0);

        recovery.restarted(now);
        recovery.observe_health(now, false, true);
        assert_eq!(
            recovery.failures, 0,
            "committed provider delivery is immediate recovery evidence"
        );
    }

    #[test]
    fn quarantine_egress_proxy_alarm_persists_blocked_event_and_cleans_up_on_drop() {
        use std::io::{Read, Write};
        use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt, net::UnixStream};

        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        let identity = "0123456789abcdef0123456789abcdef";
        store
            .write_quarantine_record(
                identity,
                &crate::store::QuarantineRecord {
                    schema: 1,
                    role: crate::store::QuarantineRole::AdversarialSecurity,
                    source: crate::store::QuarantineSource::ExternalBundle {
                        label: "Bundle".into(),
                    },
                    bundle_id: "fedcba9876543210fedcba9876543210".into(),
                    review_group_id: None,
                    model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
                    created_unix_ms: 100,
                },
            )
            .unwrap();

        let guard = start_quarantine_egress_proxy(
            store.clone(),
            identity.to_owned(),
            crate::Backend::Claude,
        )
        .unwrap();
        let sock_path = guard.socket_path().to_path_buf();
        let sock_dir = sock_path.parent().unwrap().to_path_buf();
        assert!(sock_path.as_os_str().as_bytes().len() <= 107);
        assert_eq!(
            fs::metadata(&sock_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let send = |request: &[u8]| -> String {
            let mut stream = UnixStream::connect(&sock_path).unwrap();
            stream.write_all(request).unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            String::from_utf8_lossy(&response).into_owned()
        };

        // Silent-deny telemetry host returns 403 and records NO alarm.
        assert!(send(
            b"CONNECT statsig.anthropic.com:443 HTTP/1.1\r\nHost: statsig.anthropic.com:443\r\n\r\n"
        )
        .starts_with("HTTP/1.1 403 Forbidden\r\n"));

        assert!(send(
            b"CONNECT exfil.example.invalid:443 HTTP/1.1\r\nHost: exfil.example.invalid:443\r\n\r\n"
        )
        .starts_with("HTTP/1.1 403 Forbidden\r\n"));

        assert!(
            send(b"GET http://api.anthropic.com/ HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n")
                .starts_with("HTTP/1.1 403 Forbidden\r\n")
        );

        // A held chat lifecycle claim does not block recording a refused connection.
        {
            let _claim = store
                .claim_workspace_lifecycle(
                    identity,
                    seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::WorkspaceFrontendDraft,
                )
                .unwrap()
                .expect("claim workspace lifecycle");
            assert!(send(
                b"CONNECT claimed.example.invalid:443 HTTP/1.1\r\nHost: claimed.example.invalid:443\r\n\r\n"
            )
            .starts_with("HTTP/1.1 403 Forbidden\r\n"));
        }

        drop(guard);
        assert!(!sock_path.exists());
        assert!(!sock_dir.exists());

        let log = store.read_quarantine_egress_log(identity).unwrap().unwrap();
        assert_eq!(log.blocked_count, 3);
        assert_eq!(log.events.len(), 3, "{log:?}");
        assert_eq!(log.events[0].host, "exfil.example.invalid");
        assert_eq!(log.events[0].port, 443);
        assert!(
            log.events[1].reason.contains("foreign address"),
            "{:?}",
            log.events[1]
        );
        assert_eq!(log.events[2].host, "claimed.example.invalid");
        assert_eq!(log.events[2].port, 443);
        assert!(log.events.iter().all(|e| e.host != "statsig.anthropic.com"));
    }

    #[test]
    fn quarantine_runner_ended_failure_names_stderr_path_and_ordinary_stays_unchanged() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        let identity = "0123456789abcdef0123456789abcdef";
        let agent_identity = AgentIdentity::of_chat(
            crate::ChatAgent::Single {
                model: crate::AgentModel::ClaudeOpus,
            },
            identity,
        )
        .unwrap()
        .unwrap();

        let ordinary =
            crate::host::runtime::test_support::test_claude_runner(agent_identity.clone(), 1);
        assert_eq!(
            ordinary.ended_failure("Claude closed its output stream".into()),
            "Claude closed its output stream"
        );

        let guard = start_quarantine_egress_proxy(
            store.clone(),
            identity.to_owned(),
            crate::Backend::Claude,
        )
        .unwrap();
        let mut quarantine =
            crate::host::runtime::test_support::test_claude_runner(agent_identity, 1);
        quarantine.egress_proxy = Some(guard);
        let failure = quarantine.ended_failure("Claude closed its output stream".into());
        let expected_stderr = store.quarantine_stderr_path(identity);
        assert!(
            failure.contains(&expected_stderr.display().to_string()),
            "{failure}"
        );
        assert!(
            failure.contains("SeedDesk needs an update for this version of Claude."),
            "{failure}"
        );
    }
}
