use super::{
    protocol::{
        claude_arguments, claude_command_uuid, claude_environment, claude_initialize_request,
        claude_quarantine_environment, claude_user_message, fork_claude_start,
        CLAUDE_INSTRUCTIONS_PATH, CLAUDE_STOP_TASK_REQUEST_PREFIX, CLAUDE_SUBAGENT_LIMIT_ENV,
    },
    stream::{ClaudeStream, ClaudeUpdate},
};
use crate::agents::{
    delivery::{claude_lifecycle_state_evidence, ProviderDeliveryEvidence},
    launch::{AgentLaunch, ProviderProcessLaunch},
    model::{AgentModel, Backend},
    process::AgentProcess,
    transport::background_continuation_begins,
};
use crate::workspace::ProviderFile;
use crate::{
    diagnostic_background_continuation, diagnostic_background_tasks, diagnostic_chat_ready,
    diagnostic_line, diagnostic_queued_continuation, diagnostic_stream_delta,
    diagnostic_turn_completed, diagnostic_turn_failed, now_unix_ms, vm_bridge, BuildBrokerAccess,
    ChatStatus, ChatWorkspace, ConversationCore, TurnOutcome,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::os::fd::AsRawFd;
use std::path::Path;

pub struct ClaudeClient {
    /// The Claude account this process was started on. Only a client built
    /// directly by a test has none.
    pub account: Option<Box<crate::ClaudeSessionContext>>,
    pub process: AgentProcess,
    pub stream: ClaudeStream,
    pub session_id: String,
    pub model: AgentModel,
    pub resumed: bool,
    pub ready: bool,
    pub turn_active: bool,
    /// Input frame name awaiting CLI lifecycle evidence before its durable outbox entry commits;
    /// cleared on echo.
    /// At most one frame is ever in flight because the outbox hands over the next only after this
    /// one commits.
    pub awaiting_command: Option<String>,
    /// Set once this process echoes any command UUID; until then, mid-turn steering cannot be
    /// proven consumed.
    pub lifecycle_correlated: bool,
    pub stop_task_serial: u64,
}

impl ClaudeClient {
    pub(in crate::agents) fn start(
        executable: &Path,
        workspace: &ChatWorkspace,
        chat_id: u64,
        build_access: &BuildBrokerAccess,
        session_id: String,
        model: AgentModel,
        provider: ProviderProcessLaunch<'_>,
    ) -> Result<Self> {
        let ProviderProcessLaunch {
            lease: provider_lease,
            conversation: launch,
            native_questions: _,
            subagent_limit,
            tool_roles,
            coordinator_models,
            egress_socket,
            initial_pi_model: _,
        } = provider;
        if let Some(crate::coordinator_tools::QuarantineToolRole::Unreadable) =
            tool_roles.quarantine
        {
            bail!(crate::coordinator_tools::QuarantineToolRole::Unreadable.refusal());
        }
        let quarantine = tool_roles.quarantine.is_some();
        let account = Box::new(crate::ClaudeSessionContext::prepare(
            workspace, model, launch,
        )?);
        let state = if quarantine {
            crate::quarantine::gateway::maybe_renew_quarantine_claude(
                executable,
                &account.accounts,
                &account.selected.id,
                &account.home,
            );
            let storage = crate::store::quarantine_storage_directory(&workspace.canonical_root)?;
            let cell = crate::store::quarantine_cell_directory(&storage, &workspace.identity)?;
            let accepted_sign_ins = egress_socket
                .as_ref()
                .and_then(|handle| handle.accepted_sign_ins.clone());
            let state = crate::agents::ProviderState::prepare_quarantine(
                model,
                &account.home,
                &cell,
                accepted_sign_ins,
            )?;
            state.prepare_claude_quarantine_identity(&account)?;
            state
        } else {
            let state = crate::agents::ProviderState::prepare(workspace, model, &account.home)?;
            if matches!(launch, AgentLaunch::Resume(_)) {
                state.import_claude_session(
                    &account.home,
                    &account.accounts.default_home,
                    &session_id,
                )?;
            }
            state.prepare_claude_identity(&account)?;
            state
        };
        state.clear_parked_turn_files();
        let bridge = build_access.mcp_bridge(model, tool_roles, &coordinator_models);
        let instructions =
            crate::agents::developer_instructions_for(workspace, tool_roles, Backend::Claude);
        let mut arguments = claude_arguments(&session_id, model, launch, &bridge);
        if !quarantine && matches!(launch, AgentLaunch::Start) {
            if let Some(source) = state.place_claude_terminal_fork(&workspace.directory)? {
                fork_claude_start(&mut arguments, &source)?;
            }
        }
        let mut command = workspace.sandboxed_agent_command_with_provider_state_and_egress(
            executable,
            &arguments,
            chat_id,
            model,
            build_access,
            Some(provider_lease.file.as_raw_fd()),
            Some(&state),
            egress_socket.as_ref().map(|h| h.socket_path.as_path()),
            &[
                ProviderFile {
                    path: CLAUDE_INSTRUCTIONS_PATH,
                    contents: instructions.as_bytes(),
                },
                ProviderFile {
                    path: vm_bridge::BRIDGE_SECRETS_PATH,
                    contents: &bridge.secrets_file(),
                },
            ],
        )?;
        command.envs(claude_environment());
        if quarantine {
            command.envs(claude_quarantine_environment());
        }
        if let Some(limit) = subagent_limit {
            command.env(CLAUDE_SUBAGENT_LIMIT_ENV, limit.to_string());
        }
        command.env("CLAUDE_CONFIG_DIR", account.configuration_directory());
        let mut process =
            AgentProcess::start_with_provider_lease(command, Backend::Claude, provider_lease)
                .with_context(|| format!("start exact Claude Code CLI {}", executable.display()))?;
        process.provider_state = Some(state);
        process.send(&claude_initialize_request())?;
        let resumed = matches!(launch, AgentLaunch::Resume(_));
        let mut stream = ClaudeStream::for_process(model, resumed);
        if quarantine {
            stream = stream.quarantined(crate::vm_bridge::VM_MCP_SERVER_NAME);
        }
        Ok(Self {
            account: Some(account),
            process,
            stream,
            session_id,
            model,
            resumed,
            ready: false,
            turn_active: false,
            awaiting_command: None,
            lifecycle_correlated: false,
            stop_task_serial: 0,
        })
    }

    /// Sends stop_task control requests; the chat's task count drops only when the CLI later emits
    /// its ordinary task-set message.
    /// An error for a task that is already gone is recorded as informational news, not a failure.
    pub fn stop_background_tasks(&mut self, task_ids: &[String]) -> Result<()> {
        for task_id in task_ids {
            self.stop_task_serial = self.stop_task_serial.wrapping_add(1);
            self.process.send(&json!({
                "type": "control_request",
                "request_id": format!("{CLAUDE_STOP_TASK_REQUEST_PREFIX}{}", self.stop_task_serial),
                "request": {"subtype": "stop_task", "task_id": task_id}
            }))?;
        }
        Ok(())
    }

    fn require_account_access(&self) -> Result<()> {
        match &self.account {
            Some(account) => account.require_access(),
            None => Ok(()),
        }
    }

    pub fn submit(&mut self, text: &str, turn_epoch: u64) -> Result<u64> {
        if !self.ready {
            bail!("Claude session is not ready");
        }
        if self.turn_active {
            bail!("Claude is already answering a message");
        }
        self.require_account_access()?;
        self.process.begin_turn(turn_epoch)?;
        let command = claude_command_uuid();
        let delivery_id =
            self.process
                .send_tracked(&claude_user_message(text, now_unix_ms(), &command))?;
        self.awaiting_command = Some(command);
        self.turn_active = true;
        Ok(delivery_id)
    }

    /// Transport allows steering mid-turn, but mid-turn frames have no terminal message to
    /// acknowledge their durable outbox entry.
    /// Requires lifecycle_correlated—proven by the initial turn's command_lifecycle echo—before
    /// steering.
    pub fn can_steer(&self) -> bool {
        self.ready && self.turn_active && self.lifecycle_correlated
    }

    pub fn steer(&mut self, text: &str) -> Result<u64> {
        if !self.ready {
            bail!("Claude session is not ready");
        }
        if !self.turn_active {
            bail!("Claude is not answering a message");
        }
        if !self.lifecycle_correlated {
            bail!("this Claude CLI has not named an input frame back to the Mutator");
        }
        self.require_account_access()?;
        // No turn is opened and no turn epoch is fenced: this frame joins the
        // turn already under way, so the stderr and diagnostics that follow
        // keep belonging to the turn that was already running.
        let command = claude_command_uuid();
        let delivery_id =
            self.process
                .send_tracked(&claude_user_message(text, now_unix_ms(), &command))?;
        self.awaiting_command = Some(command);
        Ok(delivery_id)
    }

    pub fn handle_message(
        &mut self,
        message: Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        chat.record_provider_activity(self.model, turn_epoch, &message)?;
        let update = self.stream.apply(&message, chat)?;
        // A suggestion answers the turn that has just ended, so the agent
        // starting to answer anything again takes it away.
        if matches!(
            update,
            ClaudeUpdate::Delta { .. } | ClaudeUpdate::Output | ClaudeUpdate::TurnFailed { .. }
        ) {
            chat.prompt_suggestion = None;
        }
        match update {
            ClaudeUpdate::None => {}
            ClaudeUpdate::PromptSuggestion { suggestion } => {
                chat.prompt_suggestion = Some(suggestion);
            }
            ClaudeUpdate::Ready => {
                self.ready = true;
                if let Some(account) = self.account.as_mut() {
                    if account.switching() {
                        chat.apply_and_record(crate::TranscriptRecord::System {
                            text: format!(
                                "Continuing with Claude account {}.",
                                account.selected.display_name()
                            ),
                            at_unix_ms: None,
                        });
                    }
                    account.ready()?;
                }
                chat.status = ChatStatus::Ready;
                diagnostic_chat_ready(chat_id, Backend::Claude)?;
            }
            ClaudeUpdate::Delta { bytes } => {
                self.turn_active = true;
                if chat.resolve_usage_limit() {
                    chat.status = ChatStatus::Streaming;
                }
                diagnostic_stream_delta(bytes, chat_id, Backend::Claude)?;
            }
            ClaudeUpdate::Output => {
                self.turn_active = true;
                if chat.resolve_usage_limit() {
                    chat.status = ChatStatus::Streaming;
                }
            }
            ClaudeUpdate::TurnCompleted => {
                chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                self.turn_active = false;
                chat.finish_turn_notices(turn_epoch, TurnOutcome::Completed);
                chat.completed_turns = chat.completed_turns.saturating_add(1);
                // Resuming with a dangling background task emits a zero-model-call turn end;
                // preserve standing usage_limit wait.
                chat.status = match chat.usage_limit {
                    Some(wait) => wait.status(),
                    None => ChatStatus::Ready,
                };
                diagnostic_turn_completed(chat.completed_turns, chat_id, Backend::Claude)?;
            }
            ClaudeUpdate::TurnFailed {
                detail,
                usage_limit,
            } => {
                self.turn_active = false;
                diagnostic_turn_failed(chat_id, Backend::Claude, &detail)?;
                if usage_limit.is_none()
                    && crate::handle_model_refusal(
                        chat,
                        turn_epoch,
                        self.model,
                        &detail,
                        self.account
                            .as_mut()
                            .map(|account| (&account.accounts, &mut account.selected)),
                    )?
                {
                    chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                    return Ok(());
                }
                match chat.provider_wait_window(usage_limit, &detail) {
                    Some(window) => {
                        if window == crate::UsageLimitWindowKind::Credential
                            && crate::claude_account_refusal(&detail)
                        {
                            let account = self
                                .account
                                .as_ref()
                                .filter(|account| account.managed_accounts)
                                .map(|account| account.selected.display_name().to_owned());
                            let notice =
                                crate::claude_account_refusal_notice(account.as_deref(), &detail);
                            chat.fail_turn_for_refused_account(
                                turn_epoch,
                                Backend::Claude,
                                detail,
                                notice,
                            );
                        } else {
                            // A person repairs an added account's sign-in in
                            // Settings: no terminal is pointed at its profile.
                            let repair = self
                                .account
                                .as_ref()
                                .filter(|account| account.selected.id != crate::DEFAULT_ACCOUNT)
                                .map(|account| {
                                    format!(
                                        "press Sign in again beside {} in Settings → Providers → Claude accounts",
                                        account.selected.display_name()
                                    )
                                });
                            chat.fail_turn_for_usage_repaired(
                                turn_epoch,
                                Backend::Claude,
                                window,
                                detail,
                                repair,
                            );
                        }
                        if let (Some(account), Some(wait)) = (&mut self.account, chat.usage_limit) {
                            if crate::account_handover_wait(wait) {
                                account.note_quota_failure(wait)?;
                            }
                        }
                    }
                    None => {
                        chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                        chat.fail_turn_recoverably(turn_epoch, detail);
                    }
                }
            }
            ClaudeUpdate::BackgroundTasks { pending } => {
                diagnostic_background_tasks(pending, chat_id, Backend::Claude)?;
            }
            ClaudeUpdate::ContextCompacted { event_id } => {
                ensure!(
                    chat.note_context_compaction(self.model, &event_id),
                    "Claude context compaction could not be committed to the durable transcript"
                );
            }
            ClaudeUpdate::BackgroundTaskStopAnswered { error } => {
                if let Some(error) = error {
                    let _ = diagnostic_line(format!(
                        "mutator_background_task_stop_refused chat={chat_id} reason={}\n",
                        serde_json::to_string(&error).unwrap_or_default()
                    ));
                }
            }
            ClaudeUpdate::CommandLifecycle { command, state } => {
                // Matching awaiting_command with non-None delivery evidence both commits its
                // durable outbox entry (via correlated evidence above) and proves this process can
                // acknowledge frames for steering.
                if self.awaiting_command.as_deref() == Some(command.as_str())
                    && claude_lifecycle_state_evidence(&state) != ProviderDeliveryEvidence::None
                {
                    self.awaiting_command = None;
                    self.lifecycle_correlated = true;
                }
                // Late steered input with no remaining model step triggers an implicit CLI
                // continuation turn on started.
                if state == "started"
                    && background_continuation_begins(self.turn_active, &chat.status)
                {
                    self.turn_active = true;
                    chat.status = ChatStatus::Waiting;
                    diagnostic_queued_continuation(chat_id, Backend::Claude)?;
                }
            }
            ClaudeUpdate::TaskNotification => {
                if background_continuation_begins(self.turn_active, &chat.status) {
                    self.turn_active = true;
                    chat.status = ChatStatus::Waiting;
                    diagnostic_background_continuation(chat_id, Backend::Claude)?;
                }
            }
            ClaudeUpdate::QuarantineRefused { detail } => {
                // Stop the process before it can use a tool it should not
                // have, then end the turn it was starting.
                self.process.begin_fenced_termination();
                chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                self.turn_active = false;
                diagnostic_turn_failed(chat_id, Backend::Claude, &detail)?;
                chat.fail_turn(turn_epoch, detail);
            }
            ClaudeUpdate::UnsupportedRequest {
                request_id,
                subtype,
            } => {
                self.process.send(&json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "error",
                        "request_id": request_id,
                        "error": format!("Mutator does not yet implement Claude client request {subtype}")
                    }
                }))?;
                chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                self.turn_active = false;
                chat.fail_turn(
                    turn_epoch,
                    format!("Claude requested unsupported interaction {subtype}"),
                );
            }
        }
        Ok(())
    }
}
