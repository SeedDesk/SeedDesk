use super::{
    protocol::{
        gemini_arguments, gemini_initialize_request, gemini_jsonrpc_error, gemini_jsonrpc_result,
        gemini_response_id, gemini_session_request, gemini_set_model_request,
        verify_gemini_initialize, GeminiPhase, GEMINI_FIRST_DYNAMIC_REQUEST_ID,
        GEMINI_INITIALIZE_REQUEST_ID, GEMINI_SESSION_REQUEST_ID, GEMINI_SET_MODEL_REQUEST_ID,
    },
    stream::{GeminiStream, GeminiStreamUpdate},
};
use crate::agents::{
    launch::{AgentLaunch, ProviderProcessLaunch},
    model::{AgentModel, Backend},
    process::AgentProcess,
    transport::{required_json_string, response_error},
    usage::{gemini_credential_refusal, usage_limit_window_from_detail},
};
use crate::workspace::ProviderFile;
use crate::{
    diagnostic_chat_ready, diagnostic_steer_refused, diagnostic_stream_delta,
    diagnostic_turn_completed, diagnostic_turn_failed, message_with_send_time, now_unix_ms,
    vm_bridge, BuildBrokerAccess, ChatStatus, ChatWorkspace, ConversationCore, TurnOutcome,
    UsageLimitWindowKind,
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

/// Each `agy acp` process runs `gemini-4-neon-xhigh` in Bubblewrap with isolated state and
/// mirrored OAuth (no host D-Bus/keyring); error origin separates provider errors from model text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeminiTurnErrorOrigin {
    /// A JSON-RPC error response, which only the `agy` program writes.
    Rpc,
    /// A held-back message chunk shaped like `agy`'s warning banner, which
    /// the model can also write.
    Banner,
}

pub struct GeminiClient {
    pub account: Option<Box<crate::GeminiSessionContext>>,
    pub process: AgentProcess,
    pub(in crate::agents) phase: GeminiPhase,
    pub(in crate::agents) session_id: Option<String>,
    pub(in crate::agents) resumed_session_id: Option<String>,
    project_root: PathBuf,
    pub model: AgentModel,
    next_request_id: u64,
    pub(in crate::agents) prompt_request_id: Option<u64>,
    pub(in crate::agents) pending_steer_request_id: Option<u64>,
    prompt_is_unconfirmed_steer: bool,
    parked_turn_cancel_sent: bool,
    pub(in crate::agents) prompted: bool,
    pub(in crate::agents) stream: GeminiStream,
    instructions: String,
    mcp_bridge: vm_bridge::McpBridgeDeclaration,
    prefer_load: bool,
    quarantine: bool,
}

impl GeminiClient {
    pub(in crate::agents) fn start(
        executable: &Path,
        workspace: &ChatWorkspace,
        chat_id: u64,
        build_access: &BuildBrokerAccess,
        model: AgentModel,
        provider: ProviderProcessLaunch<'_>,
    ) -> Result<Self> {
        let ProviderProcessLaunch {
            lease: provider_lease,
            conversation: launch,
            // `GeminiClient` does not implement a native-question RPC handler;
            // built-in `ask_question` is unconditionally refused by the Gemini
            // `PreToolUse` hook so every chat uses `mcp_seeddesk_vm_ask_question`.
            native_questions: _,
            // `agy` exposes no concurrent subagent limit knob, matching
            // `model_takes_subagent_limit`.
            subagent_limit: _,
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
        let account = Box::new(crate::GeminiSessionContext::prepare(
            workspace, model, launch,
        )?);
        let agent_home = crate::agent_home_directory()?;
        let sandbox_gemini_dir = agent_home.join(".gemini");
        let (state, project_root) = if quarantine {
            crate::refuse_gemini_release_too_old_for_quarantine(executable)?;
            let storage = crate::store::quarantine_storage_directory(&workspace.canonical_root)?;
            let cell = crate::store::quarantine_cell_directory(&storage, &workspace.identity)?;
            let state = crate::agents::ProviderState::prepare_quarantine_at(
                model,
                &account.home,
                &sandbox_gemini_dir,
                &cell,
                None,
            )?;
            (state, cell)
        } else {
            let state = crate::agents::ProviderState::prepare_at(
                workspace,
                model,
                &account.home,
                &sandbox_gemini_dir,
            )?;
            (state, workspace.directory.clone())
        };
        state.clear_parked_turn_files();
        let mut resumed_session_id = account.resume_session().map(str::to_owned);
        if !quarantine && matches!(launch, AgentLaunch::Start) && resumed_session_id.is_none() {
            resumed_session_id = state.place_gemini_terminal_fork()?;
        }
        let mut instructions =
            crate::agents::developer_instructions_for(workspace, tool_roles, Backend::Gemini);
        if !quarantine {
            if let Some(history) = account.history_instructions()? {
                instructions.push_str("\n\n");
                instructions.push_str(&history);
            }
        }
        let mut mcp_bridge = build_access.mcp_bridge(model, tool_roles, &coordinator_models);
        if quarantine {
            mcp_bridge = mcp_bridge.with_review_files(&project_root);
        }
        let mut command = workspace.sandboxed_agent_command_with_provider_state_and_egress(
            executable,
            &gemini_arguments(Some(&sandbox_gemini_dir)),
            chat_id,
            model,
            build_access,
            Some(provider_lease.file.as_raw_fd()),
            Some(&state),
            egress_socket.as_ref().map(|h| h.socket_path.as_path()),
            &[ProviderFile {
                path: vm_bridge::BRIDGE_SECRETS_PATH,
                contents: &mcp_bridge.secrets_file(),
            }],
        )?;
        let sandbox_app_data = sandbox_gemini_dir.join("antigravity-cli");
        let sandbox_xdg_config = sandbox_gemini_dir.join("xdg-config");
        command
            .env("ANTIGRAVITY_GEMINI_DIR", &sandbox_gemini_dir)
            .env("ANTIGRAVITY_APP_DATA_DIR", &sandbox_app_data)
            .env("XDG_CONFIG_HOME", &sandbox_xdg_config)
            .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
            .env("ANTIGRAVITY_BROWSER_TOOLS_ENABLED", "0")
            .env("BROWSER", "/usr/bin/false")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("XAUTHORITY");
        if quarantine {
            command.env(crate::command_guard::QUARANTINE_GUARD_ENV, "1");
        } else if tool_roles.keeps_a_plan() {
            command.env(crate::command_guard::GEMINI_DENY_UPDATE_STEPS_ENV, "1");
        }
        let mut process =
            AgentProcess::start_with_provider_lease(command, Backend::Gemini, provider_lease)
                .with_context(|| format!("start exact Antigravity CLI {}", executable.display()))?;
        process.provider_state = Some(state);
        process.send(&gemini_initialize_request())?;
        Ok(Self {
            account: Some(account),
            process,
            phase: GeminiPhase::Initialize,
            session_id: None,
            resumed_session_id,
            project_root,
            model,
            next_request_id: GEMINI_FIRST_DYNAMIC_REQUEST_ID,
            prompt_request_id: None,
            pending_steer_request_id: None,
            prompt_is_unconfirmed_steer: false,
            parked_turn_cancel_sent: false,
            prompted: false,
            stream: GeminiStream::default(),
            instructions,
            mcp_bridge,
            prefer_load: false,
            quarantine,
        })
    }

    pub(in crate::agents) fn ready(&self) -> bool {
        self.phase == GeminiPhase::Ready
            && self
                .account
                .as_ref()
                .is_none_or(|account| account.recovery_requested.is_none())
    }

    pub(in crate::agents) fn submit(&mut self, text: &str, turn_epoch: u64) -> Result<u64> {
        if !self.ready() {
            bail!("Gemini session is not ready");
        }
        if self.prompt_request_id.is_some() {
            bail!("Gemini is already answering a message");
        }
        let session_id = self
            .session_id
            .as_deref()
            .context("Gemini session is ready without an identity")?;
        let request_id = self.next_request_id;
        self.next_request_id = self
            .next_request_id
            .checked_add(1)
            .context("Gemini request identifier overflowed")?;
        let prompt = message_with_send_time(text, now_unix_ms());
        self.process.begin_turn(turn_epoch)?;
        let delivery_id = self.process.send_tracked(&json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": prompt}]
            }
        }))?;
        self.prompt_request_id = Some(request_id);
        self.pending_steer_request_id = None;
        self.prompt_is_unconfirmed_steer = false;
        self.parked_turn_cancel_sent = false;
        self.prompted = true;
        self.stream.reset();
        Ok(delivery_id)
    }

    pub(in crate::agents) fn can_steer(&self) -> bool {
        self.ready()
            && self.session_id.is_some()
            && self.prompt_request_id.is_some()
            && self.pending_steer_request_id.is_none()
    }

    pub(in crate::agents) fn steer(&mut self, text: &str) -> Result<u64> {
        if !self.ready() {
            bail!("Gemini session is not ready");
        }
        if self.prompt_request_id.is_none() {
            bail!("Gemini is not answering a message");
        }
        if self.pending_steer_request_id.is_some() {
            bail!("Gemini is already waiting for a steer confirmation");
        }
        let session_id = self
            .session_id
            .as_deref()
            .context("Gemini session is ready without an identity")?;
        let request_id = self.next_request_id;
        self.next_request_id = self
            .next_request_id
            .checked_add(1)
            .context("Gemini request identifier overflowed")?;
        let prompt = message_with_send_time(text, now_unix_ms());
        let delivery_id = self.process.send_tracked(&json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": prompt}]
            }
        }))?;
        self.pending_steer_request_id = Some(request_id);
        Ok(delivery_id)
    }

    pub(in crate::agents) fn is_turn_activity(&self, message: &Value) -> bool {
        if gemini_response_id(message).is_some_and(|id| {
            self.prompt_request_id == Some(id) || self.pending_steer_request_id == Some(id)
        }) {
            return true;
        }
        crate::agents::transport::agent_message_is_turn_activity(Backend::Gemini, message)
    }

    pub(in crate::agents) fn is_terminal_turn_message(&self, message: &Value) -> bool {
        self.pending_steer_request_id.is_none()
            && gemini_response_id(message).is_some_and(|id| self.prompt_request_id == Some(id))
    }

    pub(in crate::agents) fn cancel(&mut self) {
        if let (Some(session_id), Some(_)) = (&self.session_id, self.prompt_request_id) {
            let _ = self.process.send(&json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": {"sessionId": session_id}
            }));
        }
    }

    /// Cancel an active Gemini `session/prompt` once after its `Stop` hook
    /// confirmed the model finished its closing reply for a parked turn while
    /// background tasks kept `agy acp` from returning `end_turn`.
    pub fn cancel_parked_yield(&mut self) -> bool {
        if self.parked_turn_cancel_sent
            || self.session_id.is_none()
            || self.prompt_request_id.is_none()
            || self.pending_steer_request_id.is_some()
        {
            return false;
        }
        self.parked_turn_cancel_sent = true;
        self.cancel();
        true
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_park_yield_test(
        project_root: PathBuf,
        session_id: &str,
        state_root: PathBuf,
    ) -> Self {
        let mut process =
            AgentProcess::start(std::process::Command::new("/bin/cat"), Backend::Gemini)
                .expect("spawn cat for Gemini loopback");
        process.provider_state = Some(crate::agents::ProviderState::for_test_root(state_root));
        Self {
            account: None,
            process,
            phase: GeminiPhase::Ready,
            session_id: Some(session_id.to_owned()),
            resumed_session_id: None,
            project_root,
            model: AgentModel::GeminiNeon,
            next_request_id: GEMINI_FIRST_DYNAMIC_REQUEST_ID,
            prompt_request_id: None,
            pending_steer_request_id: None,
            prompt_is_unconfirmed_steer: false,
            parked_turn_cancel_sent: false,
            prompted: false,
            stream: GeminiStream::default(),
            instructions: String::new(),
            mcp_bridge: vm_bridge::McpBridgeDeclaration {
                command: "/usr/bin/true".to_owned(),
                arguments: Vec::new(),
                environment: std::collections::BTreeMap::new(),
                secrets: std::collections::BTreeMap::new(),
            },
            prefer_load: false,
            quarantine: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_session_reopen_test(project_root: PathBuf, session_id: &str) -> Self {
        let mut client = Self::for_park_yield_test(project_root, session_id, PathBuf::new());
        client.phase = GeminiPhase::Session;
        client.session_id = None;
        client.resumed_session_id = Some(session_id.to_owned());
        client.process.provider_state = None;
        client
    }

    fn handle_server_message(
        &mut self,
        message: &Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<bool> {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            return Ok(false);
        };
        if method != "session/update" {
            if let Some(text) = self.stream.flush_pending_error_banner(chat)? {
                if chat.resolve_usage_limit() {
                    chat.status = ChatStatus::Streaming;
                }
                diagnostic_stream_delta(text.len(), chat_id, Backend::Gemini)?;
            }
            self.stream.reset();
        }
        match method {
            "session/update" => {
                self.apply_update(message, chat, chat_id, turn_epoch)?;
            }
            "session/request_permission" => {
                self.prompt_is_unconfirmed_steer = false;
                let Some(id) = message.get("id").cloned() else {
                    return Ok(true);
                };
                let options = message.pointer("/params/options").and_then(Value::as_array);
                // `agy` runs with `--dangerously-skip-permissions` and asks nothing for allowed
                // calls,
                // so any permission question in Quarantine belongs to a call that must not run.
                let wanted: &[&str] = if self.quarantine {
                    &["reject_once", "reject_always"]
                } else {
                    &["allow_once", "allow_always", "reject_once"]
                };
                let selected = wanted.iter().find_map(|kind| {
                    options
                        .into_iter()
                        .flatten()
                        .find(|option| option.get("kind").and_then(Value::as_str) == Some(*kind))
                        .and_then(|option| option.get("optionId").and_then(Value::as_str))
                });
                let outcome = match selected {
                    Some(option_id) => {
                        json!({"outcome": {"outcome": "selected", "optionId": option_id}})
                    }
                    None => json!({"outcome": {"outcome": "cancelled"}}),
                };
                self.process.send(&gemini_jsonrpc_result(id, outcome))?;
            }
            _ => {
                if let Some(id) = message.get("id").cloned() {
                    self.process.send(&gemini_jsonrpc_error(
                        id,
                        -32601,
                        &format!("SeedDesk Mutator does not implement Gemini ACP method {method}"),
                    ))?;
                }
            }
        }
        Ok(true)
    }

    fn apply_update(
        &mut self,
        message: &Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        if !self.ready() {
            return Ok(());
        }
        if message.pointer("/params/sessionId").and_then(Value::as_str)
            != self.session_id.as_deref()
        {
            return Ok(());
        }
        if crate::agents::delivery::gemini_update_proves_prompt_started(
            self.session_id.as_deref(),
            message,
        ) {
            self.prompt_is_unconfirmed_steer = false;
        }
        chat.record_provider_activity(self.model, turn_epoch, message)?;
        let update = message
            .pointer("/params/update")
            .context("Gemini session/update omitted params.update")?;
        match self.stream.apply(update, chat)? {
            GeminiStreamUpdate::None => Ok(()),
            GeminiStreamUpdate::Output => {
                if chat.usage_limit.is_some() && chat.resolve_usage_limit() {
                    chat.status = ChatStatus::Waiting;
                }
                Ok(())
            }
            GeminiStreamUpdate::Delta { text } => {
                if chat.resolve_usage_limit() {
                    chat.status = ChatStatus::Streaming;
                }
                diagnostic_stream_delta(text.len(), chat_id, Backend::Gemini)
            }
        }
    }

    pub(in crate::agents) fn handle_message(
        &mut self,
        message: Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        if self.handle_server_message(&message, chat, chat_id, turn_epoch)? {
            return Ok(());
        }
        let Some(id) = gemini_response_id(&message) else {
            return Ok(());
        };
        if self.prompt_request_id == Some(id) {
            if let Some(steer_id) = self.pending_steer_request_id.take() {
                // agy acp supersedes the running prompt with end_turn (no usage) on steer, or it
                // may finish naturally first; keep steer_id unconfirmed until output or reply so a
                // refusal retries.
                let pending_banner = self.stream.take_pending_error_banner();
                let superseded = crate::agents::delivery::gemini_is_superseded_yield(&message);
                if !superseded
                    && pending_banner.is_none()
                    && response_error(&message).is_none()
                    && message
                        .pointer("/result/stopReason")
                        .and_then(Value::as_str)
                        == Some("end_turn")
                {
                    if let Some(account) = self.account.as_mut() {
                        account.confirmed_turn()?;
                    }
                    chat.completed_turns = chat.completed_turns.saturating_add(1);
                }
                self.prompt_request_id = Some(steer_id);
                self.prompt_is_unconfirmed_steer = !superseded;
                self.parked_turn_cancel_sent = false;
                self.stream.reset();
                self.stream.forget_tool_results();
                return Ok(());
            }
            if self.prompt_is_unconfirmed_steer {
                self.prompt_is_unconfirmed_steer = false;
                if let Some(detail) = response_error(&message) {
                    self.prompt_request_id = None;
                    self.stream.reset();
                    self.stream.forget_tool_results();
                    chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                    diagnostic_steer_refused(chat_id, Backend::Gemini, &detail)?;
                    chat.finish_turn_notices(turn_epoch, TurnOutcome::Completed);
                    chat.status = ChatStatus::Ready;
                    return Ok(());
                }
            }
            return self.finish_prompt(&message, chat, chat_id, turn_epoch);
        }
        if self.pending_steer_request_id == Some(id) {
            self.pending_steer_request_id = None;
            if let Some(detail) = response_error(&message) {
                diagnostic_steer_refused(chat_id, Backend::Gemini, &detail)?;
            }
            return Ok(());
        }
        match (self.phase, id) {
            (GeminiPhase::Initialize, GEMINI_INITIALIZE_REQUEST_ID) => {
                if let Some(error) = response_error(&message) {
                    bail!("Gemini ACP initialize failed: {error}");
                }
                let result = message
                    .get("result")
                    .context("Gemini ACP initialize answered without a result")?;
                verify_gemini_initialize(result, self.resumed_session_id.is_some())?;
                self.prefer_load = !result
                    .pointer("/agentCapabilities/sessionCapabilities/resume")
                    .is_some_and(Value::is_object);
                self.process.send(&gemini_session_request(
                    &self.project_root,
                    self.resumed_session_id.as_deref(),
                    &self.mcp_bridge,
                    &self.instructions,
                    self.prefer_load,
                ))?;
                self.phase = GeminiPhase::Session;
            }
            (GeminiPhase::Session, GEMINI_SESSION_REQUEST_ID) => {
                if let Some(error) = response_error(&message) {
                    if let Some(account) = self.account.as_mut() {
                        if account.request_fallback(&error)? {
                            chat.fail_turn_recoverably_with_text(
                                turn_epoch,
                                format!(
                                    "Error: Gemini could not resume the previous session on account {}; rebuilding from saved history.",
                                    account.selected.display_name()
                                ),
                            );
                            return Ok(());
                        }
                    }
                    if gemini_credential_refusal(&error) {
                        self.record_turn_usage_or_credential_failure(
                            chat,
                            chat_id,
                            turn_epoch,
                            UsageLimitWindowKind::Credential,
                            error,
                            GeminiTurnErrorOrigin::Rpc,
                        )?;
                        // This process holds no session and is never asked for one again, so only a
                        // replacement can take the chat up once the sign-in works.
                        self.process.begin_fenced_termination();
                        return Ok(());
                    }
                    bail!("Gemini ACP session setup failed: {error}");
                }
                let result = message
                    .get("result")
                    .context("Gemini ACP session setup answered without a result")?;
                let session_id = match &self.resumed_session_id {
                    Some(session_id) => result
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .unwrap_or(session_id)
                        .to_owned(),
                    None => required_json_string(result, "/sessionId")
                        .context("Gemini session/new did not return its session identity")?
                        .to_owned(),
                };
                self.session_id = Some(session_id.clone());
                self.process
                    .send(&gemini_set_model_request(&session_id, self.model.id()))?;
                self.phase = GeminiPhase::SetModel;
            }
            (GeminiPhase::SetModel, GEMINI_SET_MODEL_REQUEST_ID) => {
                if let Some(error) = response_error(&message) {
                    if self.model_refused(chat, turn_epoch, &error)? {
                        self.process.begin_fenced_termination();
                        return Ok(());
                    }
                    bail!("Gemini ACP model selection failed: {error}");
                }
                self.phase = GeminiPhase::Ready;
                if let Some(account) = self.account.as_mut() {
                    if account.switching() {
                        chat.apply_and_record(crate::TranscriptRecord::System {
                            text: format!(
                                "Continuing with Gemini account {}.",
                                account.selected.display_name()
                            ),
                            at_unix_ms: None,
                        });
                    }
                    if let Some(session_id) = self.session_id.as_deref() {
                        account.ready(session_id)?;
                    }
                }
                chat.status = ChatStatus::Ready;
                diagnostic_chat_ready(chat_id, Backend::Gemini)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn record_turn_usage_or_credential_failure(
        &mut self,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
        window: UsageLimitWindowKind,
        detail: String,
        origin: GeminiTurnErrorOrigin,
    ) -> Result<()> {
        diagnostic_turn_failed(chat_id, Backend::Gemini, &detail)?;
        let repair = self
            .account
            .as_ref()
            .filter(|account| account.selected.id != crate::DEFAULT_ACCOUNT)
            .map(|account| {
                format!(
                    "press Sign in again beside {} in Settings → Providers → Gemini accounts",
                    account.selected.display_name()
                )
            });
        match origin {
            GeminiTurnErrorOrigin::Rpc => {
                chat.fail_turn_for_usage_repaired(
                    turn_epoch,
                    Backend::Gemini,
                    window,
                    detail,
                    repair,
                );
            }
            GeminiTurnErrorOrigin::Banner => {
                chat.fail_turn_for_provider_warning(
                    turn_epoch,
                    Backend::Gemini,
                    Some(window),
                    detail,
                    repair,
                );
            }
        }
        if let (Some(account), Some(wait)) = (&mut self.account, chat.usage_limit) {
            if crate::account_handover_wait(wait) {
                account.note_quota_failure(wait)?;
            }
        }
        Ok(())
    }

    fn model_refused(
        &mut self,
        chat: &mut ConversationCore,
        epoch: u64,
        detail: &str,
    ) -> Result<bool> {
        crate::handle_model_refusal(
            chat,
            epoch,
            self.model,
            detail,
            self.account
                .as_mut()
                .map(|account| (&account.accounts, &mut account.selected)),
        )
    }

    fn handle_turn_error(
        &mut self,
        error: String,
        origin: GeminiTurnErrorOrigin,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        if let Some(account) = self.account.as_mut() {
            if account.request_fallback(&error)? {
                diagnostic_turn_failed(chat_id, Backend::Gemini, &error)?;
                chat.fail_turn_recoverably_with_text(
                    turn_epoch,
                    format!(
                        "Error: Gemini rejected the resumed session's signature on account {}; continuing from saved history.",
                        account.selected.display_name()
                    ),
                );
                return Ok(());
            }
        }
        let explicit = if gemini_credential_refusal(&error) {
            Some(UsageLimitWindowKind::Credential)
        } else {
            usage_limit_window_from_detail(&error)
        };
        if origin == GeminiTurnErrorOrigin::Rpc
            && explicit.is_none()
            && self.model_refused(chat, turn_epoch, &error)?
        {
            diagnostic_turn_failed(chat_id, Backend::Gemini, &error)?;
            return Ok(());
        }
        match chat.provider_wait_window(explicit, &error) {
            Some(window) => {
                self.record_turn_usage_or_credential_failure(
                    chat, chat_id, turn_epoch, window, error, origin,
                )?;
            }
            None => {
                diagnostic_turn_failed(chat_id, Backend::Gemini, &error)?;
                match origin {
                    GeminiTurnErrorOrigin::Rpc => chat.fail_turn_recoverably(turn_epoch, error),
                    GeminiTurnErrorOrigin::Banner => chat.fail_turn_for_provider_warning(
                        turn_epoch,
                        Backend::Gemini,
                        None,
                        error,
                        None,
                    ),
                }
            }
        }
        Ok(())
    }

    fn finish_prompt(
        &mut self,
        message: &Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        self.prompt_request_id = None;
        self.pending_steer_request_id = None;
        self.prompt_is_unconfirmed_steer = false;
        let parked_yield_cancelled = std::mem::take(&mut self.parked_turn_cancel_sent);
        let pending_banner = self.stream.take_pending_error_banner();
        self.stream.reset();
        self.stream.forget_tool_results();
        chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
        if let Some(error) = response_error(message) {
            return self.handle_turn_error(
                error,
                GeminiTurnErrorOrigin::Rpc,
                chat,
                chat_id,
                turn_epoch,
            );
        }
        let stop_reason = required_json_string(message, "/result/stopReason")?;
        match stop_reason {
            "end_turn" => {
                if let Some(banner) = pending_banner {
                    return self.handle_turn_error(
                        banner.detail,
                        GeminiTurnErrorOrigin::Banner,
                        chat,
                        chat_id,
                        turn_epoch,
                    );
                }
                if let Some(account) = self.account.as_mut() {
                    account.confirmed_turn()?;
                }
                chat.finish_turn_notices(turn_epoch, TurnOutcome::Completed);
                chat.completed_turns = chat.completed_turns.saturating_add(1);
                // Real model output resolves a usage wait as it streams, so a
                // turn ending with a wait still standing never proved the
                // provider accepted work.
                chat.status = match chat.usage_limit {
                    Some(wait) => wait.status(),
                    None => ChatStatus::Ready,
                };
                diagnostic_turn_completed(chat.completed_turns, chat_id, Backend::Gemini)?;
            }
            "cancelled" if parked_yield_cancelled => {
                if let Some(account) = self.account.as_mut() {
                    account.confirmed_turn()?;
                }
                chat.finish_turn_notices(turn_epoch, TurnOutcome::Completed);
                chat.completed_turns = chat.completed_turns.saturating_add(1);
                chat.status = match chat.usage_limit {
                    Some(wait) => wait.status(),
                    None => ChatStatus::Ready,
                };
                diagnostic_turn_completed(chat.completed_turns, chat_id, Backend::Gemini)?;
            }
            "cancelled" => {
                chat.finish_turn_notices(turn_epoch, TurnOutcome::Stopped);
                chat.status = ChatStatus::Ready;
            }
            "max_tokens" | "max_requests" | "max_turn_requests" | "refusal" => {
                let detail = format!("Gemini turn stopped with {stop_reason}");
                diagnostic_turn_failed(chat_id, Backend::Gemini, &detail)?;
                chat.fail_turn_recoverably(turn_epoch, detail);
            }
            other => {
                let detail = format!("Gemini turn returned unknown stop reason {other}");
                diagnostic_turn_failed(chat_id, Backend::Gemini, &detail)?;
                chat.fail_turn_recoverably(turn_epoch, detail);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentEvent;
    use crate::tests_prelude::*;
    use std::process::Command;

    /// Spawn `/bin/cat` inside `AgentProcess::start` so every JSON-RPC frame
    /// `GeminiClient` writes to stdin echoes back on `process.events`.
    fn test_gemini_client(
        resumed_session_id: Option<String>,
        account: Option<Box<crate::GeminiSessionContext>>,
    ) -> GeminiClient {
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Gemini)
            .expect("spawn cat for JSON-RPC loopback");
        let bridge = vm_bridge::McpBridgeDeclaration {
            command: "/usr/bin/true".to_owned(),
            arguments: vec!["--mcp".to_owned()],
            environment: std::collections::BTreeMap::from([(
                "SEEDDESK_TEST".to_owned(),
                "1".to_owned(),
            )]),
            secrets: std::collections::BTreeMap::new(),
        };
        GeminiClient {
            account,
            process,
            phase: GeminiPhase::Initialize,
            session_id: None,
            resumed_session_id,
            project_root: PathBuf::from("/tmp/project"),
            model: AgentModel::GeminiNeon,
            next_request_id: GEMINI_FIRST_DYNAMIC_REQUEST_ID,
            prompt_request_id: None,
            pending_steer_request_id: None,
            prompt_is_unconfirmed_steer: false,
            parked_turn_cancel_sent: false,
            prompted: false,
            stream: GeminiStream::default(),
            instructions: "SeedDesk Mutator acceptance contract v1".to_owned(),
            mcp_bridge: bridge,
            prefer_load: false,
            quarantine: false,
        }
    }

    fn next_sent(client: &GeminiClient) -> Value {
        let timeout = crate::tests_prelude::test_budget(Duration::from_secs(5));
        loop {
            match client
                .process
                .events
                .recv_timeout(timeout)
                .expect("expected echoed JSON-RPC line")
            {
                AgentEvent::Message { bytes, .. } => {
                    return serde_json::from_slice(&bytes).expect("valid JSON-RPC line");
                }
                AgentEvent::InputWritten { .. } => continue,
                AgentEvent::TransportProblem { detail, .. } | AgentEvent::Failed(detail) => {
                    panic!("unexpected agent transport failure: {detail}");
                }
                AgentEvent::Ended => panic!("unexpected EOF from cat loopback"),
            }
        }
    }

    #[test]
    fn gemini_acp_lifecycle_handshake_streaming_permission_and_cancel() {
        let mut client = test_gemini_client(None, None);
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::GeminiNeon));

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": GEMINI_INITIALIZE_REQUEST_ID,
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": true,
                            "sessionCapabilities": {"resume": {}}
                        },
                        "authMethods": [{"id": "google_oauth", "name": "Google OAuth"}]
                    }
                }),
                &mut chat,
                1,
                1,
            )
            .unwrap();
        assert_eq!(client.phase, GeminiPhase::Session);
        let session_req = next_sent(&client);
        assert_eq!(session_req["method"], "session/new");
        assert_eq!(
            session_req["params"]["mcpServers"][0]["name"],
            vm_bridge::VM_MCP_SERVER_NAME
        );
        assert_eq!(
            session_req["params"]["_meta"]["antigravity"]["systemPrompt"]["append"],
            "SeedDesk Mutator acceptance contract v1"
        );

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": GEMINI_SESSION_REQUEST_ID,
                    "result": {"sessionId": "gem-session-1"}
                }),
                &mut chat,
                1,
                1,
            )
            .unwrap();
        assert_eq!(client.phase, GeminiPhase::SetModel);
        let set_model = next_sent(&client);
        assert_eq!(set_model["method"], "session/set_model");
        assert_eq!(set_model["params"]["sessionId"], "gem-session-1");
        assert_eq!(set_model["params"]["modelId"], "gemini-4-neon-xhigh");

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": GEMINI_SET_MODEL_REQUEST_ID,
                    "result": {}
                }),
                &mut chat,
                1,
                1,
            )
            .unwrap();
        assert!(client.ready());
        assert_eq!(chat.status, ChatStatus::Ready);

        client.submit("Build the widget", 1).unwrap();
        let prompt = next_sent(&client);
        assert_eq!(prompt["method"], "session/prompt");
        let prompt_id = prompt["id"].as_u64().unwrap();

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 99,
                    "method": "session/request_permission",
                    "params": {
                        "options": [
                            {"optionId": "deny", "kind": "reject_once"},
                            {"optionId": "allow", "kind": "allow_once"}
                        ]
                    }
                }),
                &mut chat,
                1,
                1,
            )
            .unwrap();
        let permission = next_sent(&client);
        assert_eq!(permission["id"], 99);
        assert_eq!(permission["result"]["outcome"]["outcome"], "selected");
        assert_eq!(permission["result"]["outcome"]["optionId"], "allow");

        let mut q_client = test_gemini_client(None, None);
        q_client.quarantine = true;
        let mut q_chat = ConversationCore::new(ChatAgent::chosen(AgentModel::GeminiNeon));
        for (request_id, options, expected_outcome, expected_option) in [
            (
                100,
                json!([
                    {"optionId": "deny", "kind": "reject_once"},
                    {"optionId": "allow", "kind": "allow_once"}
                ]),
                "selected",
                Some("deny"),
            ),
            (
                101,
                json!([
                    {"optionId": "deny-always", "kind": "reject_always"},
                    {"optionId": "allow", "kind": "allow_once"}
                ]),
                "selected",
                Some("deny-always"),
            ),
            (
                102,
                json!([
                    {"optionId": "allow", "kind": "allow_once"},
                    {"optionId": "allow-always", "kind": "allow_always"}
                ]),
                "cancelled",
                None,
            ),
        ] {
            q_client
                .handle_message(
                    json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "method": "session/request_permission",
                        "params": {"options": options}
                    }),
                    &mut q_chat,
                    1,
                    1,
                )
                .unwrap();
            let reply = next_sent(&q_client);
            assert_eq!(reply["id"], request_id);
            assert_eq!(reply["result"]["outcome"]["outcome"], expected_outcome);
            assert_eq!(
                reply["result"]["outcome"]["optionId"].as_str(),
                expected_option
            );
        }

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "gem-session-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "Hello from Neon"}
                        }
                    }
                }),
                &mut chat,
                1,
                1,
            )
            .unwrap();
        assert_eq!(chat.status, ChatStatus::Streaming);

        client.cancel();
        let cancel = next_sent(&client);
        assert_eq!(cancel["method"], "session/cancel");
        assert_eq!(cancel["params"]["sessionId"], "gem-session-1");

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": prompt_id,
                    "result": {"stopReason": "end_turn"}
                }),
                &mut chat,
                1,
                1,
            )
            .unwrap();
        assert_eq!(chat.status, ChatStatus::Ready);
        assert_eq!(chat.completed_turns, 1);
        assert!(chat
            .messages
            .iter()
            .any(|m| m.text.contains("Hello from Neon")));
    }

    #[test]
    fn gemini_session_load_suppresses_replay_and_triggers_cross_account_fallback() {
        let (temporary, store) = test_chat_store();
        let identity = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let accounts = crate::AccountsStore::at(
            crate::AccountProvider::Gemini,
            temporary.path().join("gemini-accounts"),
        );
        let mut first = accounts.read().unwrap().accounts.remove(0);
        first.id = "11111111111111111111111111111111".into();
        first.label = "second@example.invalid".into();
        let context = Box::new(crate::GeminiSessionContext::for_test(
            store,
            identity.to_owned(),
            accounts,
            first,
            crate::GeminiSessionBinding {
                account: "default".into(),
                session: "prior-session".into(),
                native_from_account: Some("default".into()),
                ..Default::default()
            },
        ));
        let mut client = test_gemini_client(Some("prior-session".to_owned()), Some(context));
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::GeminiNeon));

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": GEMINI_INITIALIZE_REQUEST_ID,
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {"loadSession": true},
                        "authMethods": [{"id": "google_oauth", "name": "Google OAuth"}]
                    }
                }),
                &mut chat,
                2,
                1,
            )
            .unwrap();
        let load = next_sent(&client);
        assert_eq!(load["method"], "session/load");
        assert_eq!(load["params"]["sessionId"], "prior-session");

        // Replay emitted while still loading must never enter the transcript.
        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "prior-session",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "REPLAY MUST NOT APPEAR"}
                        }
                    }
                }),
                &mut chat,
                2,
                1,
            )
            .unwrap();
        assert!(chat.messages.is_empty());

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": GEMINI_SESSION_REQUEST_ID,
                    "error": {
                        "code": -32000,
                        "message": "Invalid thought_signature for this account"
                    }
                }),
                &mut chat,
                2,
                1,
            )
            .unwrap();
        assert_eq!(
            client.account.as_ref().unwrap().recovery_requested,
            Some(crate::GeminiAccountRecovery::RebuildHistory)
        );
        assert!(!client.ready());
    }

    #[test]
    fn gemini_sign_in_refused_at_session_setup_waits_and_ends_the_process() {
        for (error, waits) in [
            ("UNAUTHENTICATED: invalid_grant", true),
            ("cannot reopen saved session", false),
        ] {
            let mut client = test_gemini_client(None, None);
            client.phase = GeminiPhase::Session;
            let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::GeminiNeon));
            let handled = client.handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": GEMINI_SESSION_REQUEST_ID,
                    "error": {"code": -32000, "message": error}
                }),
                &mut chat,
                5,
                1,
            );
            // Any other setup failure is the host's to end.
            assert_eq!(handled.is_ok(), waits, "{error}");
            assert_eq!(client.process.fenced_termination_started(), waits);
            assert_eq!(
                chat.usage_limit.map(|wait| wait.window),
                waits.then_some(UsageLimitWindowKind::Credential),
                "{error}"
            );
            assert!(!client.ready());
        }
    }

    #[test]
    fn gemini_steer_race_preserves_bubble_clears_tools_and_retries_refusal() {
        let mut client = test_gemini_client(None, None);
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::GeminiNeon));
        client.phase = GeminiPhase::Ready;
        client.session_id = Some("gem-session-race".to_owned());
        chat.status = ChatStatus::Ready;

        client.submit("first prompt", 1).unwrap();
        let prompt_id = next_sent(&client)["id"].as_u64().unwrap();
        assert_eq!(client.prompt_request_id, Some(prompt_id));

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "gem-session-race",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "Part 1 "}
                        }
                    }
                }),
                &mut chat,
                3,
                1,
            )
            .unwrap();

        // Steering while prompt 1 is active must NOT split prompt 1's bubble if
        // a late chunk arrives before prompt 1 yields.
        client.steer("mid-turn steer").unwrap();
        let steer_id = next_sent(&client)["id"].as_u64().unwrap();
        assert_eq!(client.pending_steer_request_id, Some(steer_id));
        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "gem-session-race",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "and part 2."}
                        }
                    }
                }),
                &mut chat,
                3,
                1,
            )
            .unwrap();
        let combined: Vec<_> = chat
            .messages
            .iter()
            .filter(|m| m.text.contains("Part 1"))
            .collect();
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].text, "Part 1 and part 2.");

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "gem-session-race",
                        "update": {
                            "sessionUpdate": "tool_call",
                            "toolCallId": "call-late",
                            "status": "in_progress"
                        }
                    }
                }),
                &mut chat,
                3,
                1,
            )
            .unwrap();
        assert!(client.stream.awaits_tool_results());

        let natural_done = json!({
            "jsonrpc": "2.0",
            "id": prompt_id,
            "result": {"stopReason": "end_turn", "usage": {"inputTokens": 42}}
        });
        assert_eq!(
            crate::agents::delivery::gemini_delivery_evidence(
                client.session_id.as_deref(),
                client.prompt_request_id,
                client.pending_steer_request_id,
                Some(crate::MessageDisposition::Steer),
                &natural_done,
            ),
            crate::agents::delivery::ProviderDeliveryEvidence::None
        );
        client
            .handle_message(natural_done, &mut chat, 3, 1)
            .unwrap();
        assert_eq!(client.prompt_request_id, Some(steer_id));
        assert_eq!(client.pending_steer_request_id, None);
        assert!(client.prompt_is_unconfirmed_steer);
        assert!(!client.stream.awaits_tool_results());
        assert_eq!(chat.completed_turns, 1);

        // If the promoted steer is refused with a JSON-RPC error, delivery
        // evidence must classify it as SteerRefused (RetryAfterTurn) and the
        // client must settle back to Ready instead of failing the turn.
        let steer_refused = json!({
            "jsonrpc": "2.0",
            "id": steer_id,
            "error": {"code": -32000, "message": "steer rejected"}
        });
        assert_eq!(
            crate::agents::delivery::gemini_delivery_evidence(
                client.session_id.as_deref(),
                client.prompt_request_id,
                client.pending_steer_request_id,
                Some(crate::MessageDisposition::Steer),
                &steer_refused,
            ),
            crate::agents::delivery::ProviderDeliveryEvidence::SteerRefused
        );
        client
            .handle_message(steer_refused, &mut chat, 3, 1)
            .unwrap();
        assert_eq!(client.prompt_request_id, None);
        assert!(!client.prompt_is_unconfirmed_steer);
        assert_eq!(chat.status, ChatStatus::Ready);
        assert_eq!(chat.completed_turns, 1);
    }

    #[test]
    fn gemini_parked_yield_cancel_sends_once_and_completes_turn_on_cancelled_reply() {
        let mut client = test_gemini_client(None, None);
        let mut chat = ConversationCore::new(ChatAgent::chosen(AgentModel::GeminiNeon));
        client.phase = GeminiPhase::Ready;
        client.session_id = Some("gem-session-park".to_owned());
        chat.status = ChatStatus::Ready;

        client.submit("run gate and park", 1).unwrap();
        let prompt_id = next_sent(&client)["id"].as_u64().unwrap();
        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "gem-session-park",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "Parked on gate."}
                        }
                    }
                }),
                &mut chat,
                4,
                1,
            )
            .unwrap();
        assert_eq!(chat.status, ChatStatus::Streaming);

        assert!(client.cancel_parked_yield());
        assert!(!client.cancel_parked_yield(), "cancel must send only once");
        let cancel = next_sent(&client);
        assert_eq!(cancel["method"], "session/cancel");
        assert_eq!(cancel["params"]["sessionId"], "gem-session-park");

        client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": prompt_id,
                    "result": {"stopReason": "cancelled"}
                }),
                &mut chat,
                4,
                1,
            )
            .unwrap();
        assert_eq!(chat.status, ChatStatus::Ready);
        assert_eq!(chat.completed_turns, 1);
        assert!(chat
            .messages
            .iter()
            .any(|m| m.text.contains("Parked on gate.")));
    }
}
