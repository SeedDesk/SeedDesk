//! Drives one Pi RPC process for one chat. Pi is the agent harness here: it
//! owns the model loop, its own file and shell tools, and the session's
//! streaming, while SeedDesk supplies the endpoint configuration, the durable
//! transcript and the turn lifecycle.

use super::{
    configuration::{
        pi_agent_directory, prepare_agent_directory, PiConfiguration, SESSIONS_FOLDER,
    },
    protocol::{
        pi_available_models, pi_dialog_request_id, PiCommand, PiModel, PiResponse,
        PiStreamingBehavior, PI_DIALOG_REQUEST, PI_INSTRUCTIONS_PATH,
    },
    stream::{one_line, PiRunOutcome, PiStream, PiUpdate},
};
use crate::agents::{
    launch::{AgentLaunch, ProviderProcessLaunch},
    model::{AgentModel, Backend},
    process::AgentProcess,
};
use crate::workspace::ProviderFile;
use crate::{
    diagnostic_chat_ready, diagnostic_stream_delta, diagnostic_turn_completed,
    diagnostic_turn_failed, is_progress_line, message_with_send_time, now_unix_ms, vm_bridge,
    ConversationCore, TurnOutcome,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{os::fd::AsRawFd, path::Path};

/// What a person can do about a model service that refuses every message. The
/// running Pi keeps the configuration it was started with.
const CONFIGURATION_ADVICE: &str = "If this keeps happening, check the address, the API key and \
    the model in Pi's configuration in ~/.pi/agent. To use a change, stop this chat's agent and \
    write again.";

pub struct PiClient {
    pub process: AgentProcess,
    pub stream: PiStream,
    pub model: AgentModel,
    /// The persistent Pi session identity. It is chosen from the chat identity
    /// (or the recorded session on resume), so restarts reopen the same Pi
    /// session instead of creating an unrelated one.
    pub session_id: String,
    pub resumed: bool,
    pub ready: bool,
    pub turn_active: bool,
    /// The model Pi currently uses, and the chat models it offers. Both come
    /// from Pi's own RPC so the Mutator shows what Pi itself can switch to.
    pub(in crate::agents) current_model: Option<PiModel>,
    pub(in crate::agents) available_models: Vec<PiModel>,
    /// The latest model switch this client asked Pi for. A refusal is shown
    /// only while that exact request is still the latest one.
    pending_model_request_id: Option<String>,
    /// Set when this window asked for the abort, so the settled run that
    /// follows is recorded as stopped rather than failed.
    aborted_by_mutator: bool,
    next_request_id: u64,
    pub(in crate::agents) prompt_request_id: Option<String>,
    pub(in crate::agents) pending_steer_request_id: Option<String>,
    /// What the person configured in Pi and this chat does without, until it
    /// has been shown.
    left_out_notice: Option<String>,
}

impl PiClient {
    pub(in crate::agents) fn start(
        executable: &Path,
        workspace: &crate::ChatWorkspace,
        chat_id: u64,
        build_access: &crate::BuildBrokerAccess,
        model: AgentModel,
        provider: ProviderProcessLaunch<'_>,
    ) -> Result<Self> {
        let ProviderProcessLaunch {
            lease: provider_lease,
            conversation: launch,
            native_questions: _,
            subagent_limit: _,
            tool_roles,
            coordinator_models,
            egress_socket,
            initial_pi_model,
        } = provider;
        if tool_roles.quarantine.is_some() {
            bail!("a Pi chat cannot run the Quarantine reviewer");
        }
        // The person configures Pi natively in `~/.pi/agent`. A chat gets its
        // own copy of what it can use there, mounted in the same place.
        let pi_dir = pi_agent_directory()?;
        let configuration = PiConfiguration::read(&pi_dir)?;
        let (session_id, resumed) = match launch {
            AgentLaunch::Resume(session) => (session.id.clone(), true),
            AgentLaunch::Start => (workspace.identity.to_string(), false),
        };
        let state = crate::agents::ProviderState::prepare_at(workspace, model, &pi_dir, &pi_dir)?;
        state.clear_parked_turn_files();
        let bridge = build_access.mcp_bridge(model, tool_roles, &coordinator_models);
        prepare_agent_directory(&state.root, &configuration, &bridge)?;
        let instructions =
            crate::agents::developer_instructions_for(workspace, tool_roles, Backend::Pi);
        let arguments = pi_arguments(&pi_dir.join(SESSIONS_FOLDER), &session_id, initial_pi_model);
        let mut command = workspace.sandboxed_agent_command_with_provider_state_and_egress(
            executable,
            &arguments,
            chat_id,
            model,
            build_access,
            Some(provider_lease.file.as_raw_fd()),
            Some(&state),
            egress_socket
                .as_ref()
                .map(|handle| handle.socket_path.as_path()),
            &[
                ProviderFile {
                    path: PI_INSTRUCTIONS_PATH,
                    contents: instructions.as_bytes(),
                },
                ProviderFile {
                    path: vm_bridge::BRIDGE_SECRETS_PATH,
                    contents: &bridge.secrets_file(),
                },
            ],
        )?;
        command.env("PI_CODING_AGENT_DIR", &pi_dir);
        let mut process =
            AgentProcess::start_with_provider_lease(command, Backend::Pi, provider_lease)
                .with_context(|| format!("start Pi {}", executable.display()))?;
        process.provider_state = Some(state);
        let mut client = Self {
            resumed,
            left_out_notice: configuration.left_out_notice(),
            ..Self::over(process, model, session_id)
        };
        let id = client.request_id();
        client
            .process
            .send(&serde_json::to_value(PiCommand::GetState { id })?)?;
        let id = client.request_id();
        client
            .process
            .send(&serde_json::to_value(PiCommand::GetAvailableModels { id })?)?;
        Ok(client)
    }

    /// A client that has not heard from `process` yet.
    fn over(process: AgentProcess, model: AgentModel, session_id: String) -> Self {
        Self {
            process,
            stream: PiStream::default(),
            model,
            session_id,
            resumed: false,
            ready: false,
            turn_active: false,
            current_model: None,
            available_models: Vec::new(),
            pending_model_request_id: None,
            aborted_by_mutator: false,
            next_request_id: 1,
            prompt_request_id: None,
            pending_steer_request_id: None,
            left_out_notice: None,
        }
    }

    /// Ask Pi to switch the running conversation to one model it offers.
    pub fn request_model_switch(&mut self, provider: &str, model_id: &str) -> Result<()> {
        ensure!(self.ready, "the Pi session is not ready");
        ensure!(
            self.available_models
                .iter()
                .any(|model| model.provider == provider && model.id == model_id),
            "Pi does not offer {provider}/{model_id} in this chat"
        );
        let id = self.request_id();
        let command = serde_json::to_value(PiCommand::SetModel {
            id: id.clone(),
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
        })?;
        self.process.send(&command)?;
        self.pending_model_request_id = Some(id);
        Ok(())
    }

    pub fn submit(&mut self, text: &str, turn_epoch: u64) -> Result<u64> {
        if !self.ready {
            bail!("the Pi session is not ready");
        }
        if self.turn_active {
            bail!("Pi is already answering a message");
        }
        self.process.begin_turn(turn_epoch)?;
        let id = self.request_id();
        self.prompt_request_id = Some(id.clone());
        let command = prompt(id, text)?;
        let delivery_id = match self.process.send_tracked(&command) {
            Ok(delivery_id) => delivery_id,
            Err(error) => {
                self.prompt_request_id = None;
                return Err(error);
            }
        };
        self.turn_active = true;
        Ok(delivery_id)
    }

    pub fn can_steer(&self) -> bool {
        self.ready && self.turn_active
    }

    /// Joins the message to the turn already running, delivered after the
    /// current assistant turn finishes its tool calls.
    pub fn steer(&mut self, text: &str) -> Result<u64> {
        if !self.ready {
            bail!("the Pi session is not ready");
        }
        if !self.turn_active {
            bail!("Pi is not answering a message");
        }
        let id = self.request_id();
        self.pending_steer_request_id = Some(id.clone());
        let command = prompt(id, text)?;
        match self.process.send_tracked(&command) {
            Ok(delivery_id) => Ok(delivery_id),
            Err(error) => {
                self.pending_steer_request_id = None;
                Err(error)
            }
        }
    }

    /// Ends the run under way. The settled run that follows is recorded as
    /// stopped, not failed.
    pub fn cancel(&mut self) {
        self.aborted_by_mutator = true;
        let id = self.request_id();
        if let Ok(command) = serde_json::to_value(PiCommand::Abort { id }) {
            let _ = self.process.send(&command);
        }
    }

    pub fn handle_message(
        &mut self,
        message: Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        chat.record_provider_activity(self.model, turn_epoch, &message)?;
        if message.get("type").and_then(Value::as_str) == Some("response") {
            let response: PiResponse =
                serde_json::from_value(message.clone()).context("read the Pi command response")?;
            if response.command_is("get_state") {
                if !response.success {
                    bail!(
                        "Pi could not open this chat's session: {}",
                        response.reason()
                    );
                }
                let reported = response
                    .data
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                ensure!(
                    reported == self.session_id,
                    "Pi opened session {reported}, but this chat recorded {}",
                    self.session_id
                );
                if let Some(model) = response.data.get("model").and_then(PiModel::from_value) {
                    self.current_model = Some(model.clone());
                    Self::show_pi_model_line(chat, format!("Pi model: {}", model.name), "state");
                } else if let Some(name) = response
                    .data
                    .get("model")
                    .and_then(|model| model.get("name"))
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty() && *name != "unknown")
                {
                    Self::show_pi_model_line(chat, format!("Pi model: {name}"), "state");
                }
                self.mark_ready(chat, chat_id)?;
                return Ok(());
            }
            if response.command_is("get_available_models") {
                if response.success {
                    self.available_models = pi_available_models(&response.data);
                }
                return Ok(());
            }
            if response.command_is("set_model") {
                let latest = self.pending_model_request_id.as_deref() == Some(response.id.as_str());
                if response.success {
                    if let Some(model) = PiModel::from_value(&response.data) {
                        self.current_model = Some(model.clone());
                        if latest {
                            let event = format!("switch-{}", response.id);
                            Self::show_pi_model_line(
                                chat,
                                format!("Pi model: {}", model.name),
                                &event,
                            );
                        }
                    }
                } else if latest {
                    let event = format!("refused-{}", response.id);
                    Self::show_pi_model_line(
                        chat,
                        format!("Could not change Pi model: {}", response.reason()),
                        &event,
                    );
                }
                if latest {
                    self.pending_model_request_id = None;
                }
                return Ok(());
            }
            if response.command_is("prompt") {
                let response_id = response.id.as_str();
                let is_steer = self.pending_steer_request_id.as_deref() == Some(response_id);
                let is_prompt = self.prompt_request_id.as_deref() == Some(response_id);
                if is_steer {
                    self.pending_steer_request_id = None;
                } else if is_prompt {
                    self.prompt_request_id = None;
                } else {
                    return Ok(());
                }
                // A refused steer is written again once the turn has ended.
                if is_steer || !self.turn_active {
                    return Ok(());
                }
                let disposition = response.data.get("disposition").and_then(Value::as_str);
                if !response.success {
                    self.turn_active = false;
                    diagnostic_turn_failed(chat_id, Backend::Pi, &response.reason())?;
                    chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                    chat.fail_turn_recoverably(
                        turn_epoch,
                        format!(
                            "Pi did not accept this message: {} {CONFIGURATION_ADVICE}",
                            sentence(&response.reason())
                        ),
                    );
                } else if disposition == Some("handled") && !self.stream.run_active() {
                    // Pi took the message as one of its own commands. No run
                    // follows, so nothing else would end the turn.
                    chat.show_progress_line(
                        &format!("pi-handled-{turn_epoch}"),
                        "Pi handled this message itself and started no answer.",
                    );
                    self.complete_turn(chat, turn_epoch, chat_id)?;
                }
                return Ok(());
            }
            return Ok(());
        }
        if message.get("type").and_then(Value::as_str) == Some(PI_DIALOG_REQUEST) {
            // Pi waits for an answer, and a Mutator chat shows no Pi dialogs.
            if let Some(id) = pi_dialog_request_id(&message) {
                self.process.send(&json!({
                    "type": "extension_ui_response",
                    "id": id,
                    "cancelled": true,
                }))?;
            }
            return Ok(());
        }
        let update = self.stream.apply(&message, chat, turn_epoch)?;
        match update {
            PiUpdate::None | PiUpdate::Progress => {}
            PiUpdate::Began => self.turn_active = true,
            PiUpdate::Delta { bytes } => {
                self.turn_active = true;
                if chat.resolve_usage_limit() {
                    chat.status = crate::ChatStatus::Streaming;
                }
                diagnostic_stream_delta(bytes, chat_id, Backend::Pi)?;
            }
            PiUpdate::Output => {
                self.turn_active = true;
                if chat.resolve_usage_limit() {
                    chat.status = crate::ChatStatus::Streaming;
                }
            }
            PiUpdate::Settled(outcome) => {
                // Pi answers a message before the run it starts. While that
                // answer is outstanding, this is the end of an earlier run.
                if self.turn_active && self.prompt_request_id.is_none() {
                    self.settle_turn(outcome, chat, turn_epoch, chat_id)?;
                }
            }
        }
        Ok(())
    }

    /// Ends the turn the way its run ended.
    fn settle_turn(
        &mut self,
        outcome: PiRunOutcome,
        chat: &mut ConversationCore,
        turn_epoch: u64,
        chat_id: u64,
    ) -> Result<()> {
        let stopped_by_mutator = std::mem::take(&mut self.aborted_by_mutator);
        match outcome {
            PiRunOutcome::Completed => self.complete_turn(chat, turn_epoch, chat_id),
            PiRunOutcome::CutOff => {
                chat.apply_and_record(crate::TranscriptRecord::System {
                    text: "This answer was cut off: the model reached its limit for one answer. \
                           Ask it to continue."
                        .to_owned(),
                    at_unix_ms: None,
                });
                self.complete_turn(chat, turn_epoch, chat_id)
            }
            PiRunOutcome::Stopped => {
                self.turn_active = false;
                chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                if !stopped_by_mutator {
                    chat.show_progress_line(
                        &format!("pi-stopped-{turn_epoch}"),
                        "Pi stopped before this answer was finished.",
                    );
                }
                chat.finish_turn_notices(turn_epoch, TurnOutcome::Stopped);
                chat.status = match chat.usage_limit {
                    Some(wait) => wait.status(),
                    None => crate::ChatStatus::Ready,
                };
                Ok(())
            }
            PiRunOutcome::Failed(detail) => {
                self.turn_active = false;
                diagnostic_turn_failed(chat_id, Backend::Pi, &detail)?;
                let message = format!("Pi's model service did not answer: {}", sentence(&detail));
                // Pi has no account SeedDesk could watch for recovery, so only
                // the failures that are worth asking again open a wait.
                match chat.provider_wait_window(None, &detail) {
                    Some(window) => {
                        chat.fail_turn_for_usage(turn_epoch, Backend::Pi, window, message);
                    }
                    None => {
                        chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                        chat.fail_turn_recoverably(
                            turn_epoch,
                            format!("{message} {CONFIGURATION_ADVICE}"),
                        );
                    }
                }
                Ok(())
            }
            PiRunOutcome::NoAnswer => {
                self.turn_active = false;
                let detail = "Pi ended this turn without asking its model. Write again to retry.";
                diagnostic_turn_failed(chat_id, Backend::Pi, detail)?;
                chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
                chat.fail_turn_recoverably(turn_epoch, detail);
                Ok(())
            }
        }
    }

    fn complete_turn(
        &mut self,
        chat: &mut ConversationCore,
        turn_epoch: u64,
        chat_id: u64,
    ) -> Result<()> {
        chat.interrupt_provider_activity_turn(self.model, turn_epoch)?;
        self.turn_active = false;
        chat.finish_turn_notices(turn_epoch, TurnOutcome::Completed);
        chat.completed_turns = chat.completed_turns.saturating_add(1);
        chat.status = match chat.usage_limit {
            Some(wait) => wait.status(),
            None => crate::ChatStatus::Ready,
        };
        diagnostic_turn_completed(chat.completed_turns, chat_id, Backend::Pi)
    }

    /// Forgets the turn under way after it ended without Pi settling it.
    pub(in crate::agents) fn clear_turn(&mut self) {
        self.turn_active = false;
        self.aborted_by_mutator = false;
        self.prompt_request_id = None;
        self.pending_steer_request_id = None;
        self.stream.reset_run();
    }

    /// `detail` of a process that ended, with what Pi itself said about a start
    /// that failed: it writes that to its error output only.
    pub(in crate::agents) fn ended_detail(&self, detail: String) -> String {
        if self.ready {
            return detail;
        }
        match self.process.startup_reason() {
            Some(reason) => format!(
                "Pi could not start: {reason}. Correct this in Pi's configuration in \
                 ~/.pi/agent, then write to this chat again"
            ),
            None => detail,
        }
    }

    fn mark_ready(&mut self, chat: &mut ConversationCore, chat_id: u64) -> Result<()> {
        if self.ready {
            return Ok(());
        }
        self.ready = true;
        if let Some(notice) = self.left_out_notice.take() {
            // Every start of this chat's Pi says the same; one line is enough.
            chat.show_progress_line("pi-left-out", &notice);
        }
        chat.status = crate::ChatStatus::Ready;
        diagnostic_chat_ready(chat_id, Backend::Pi)
    }

    /// Records Pi's model line. Before the first message the conversation's
    /// starting line is updated in place; after it, every change appends a
    /// new line so earlier model choices remain in the transcript.
    fn show_pi_model_line(chat: &mut ConversationCore, text: String, event: &str) {
        if !chat.has_agent_input_ever {
            chat.show_progress_line("pi-model", &text);
            return;
        }
        if event == "state"
            && chat
                .messages
                .iter()
                .any(|message| is_progress_line(message) && message.text == text)
        {
            return;
        }
        let item = format!("pi-model:{event}:{}", chat.transcript_messages_total);
        chat.show_progress_line(&item, &text);
    }

    fn request_id(&mut self) -> String {
        self.next_request_id += 1;
        format!("seeddesk-{}", self.next_request_id)
    }

    #[cfg(test)]
    pub(crate) fn test_pi_client_with_models(
        model: AgentModel,
        current: PiModel,
        available: Vec<PiModel>,
    ) -> Self {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("infinity");
        let process = AgentProcess::start(command, Backend::Pi).unwrap();
        Self {
            current_model: Some(current),
            available_models: available,
            ..Self::test_pi_client(process, model)
        }
    }

    /// A ready client over `process`, whose session is the fixtures' own.
    #[cfg(test)]
    pub(crate) fn test_pi_client(process: AgentProcess, model: AgentModel) -> Self {
        Self {
            ready: true,
            ..Self::over(
                process,
                model,
                "00000000-0000-0000-0000-000000000001".to_owned(),
            )
        }
    }

    #[cfg(test)]
    pub(crate) fn test_set_current_model(&mut self, model: PiModel) {
        self.current_model = Some(model);
    }
}

impl PiResponse {
    fn command_is(&self, command: &str) -> bool {
        self.command == command
    }

    /// Why Pi refused the command. The first paragraph says it; the rest names
    /// Pi's terminal commands and files inside the sandbox.
    fn reason(&self) -> String {
        let error = self.error.as_deref().unwrap_or_default();
        let first = error.trim().split("\n\n").next().unwrap_or_default();
        match one_line(first, 400) {
            reason if reason.is_empty() => "Pi gave no reason".to_owned(),
            reason => reason,
        }
    }
}

/// How every chat starts Pi. A model chosen for a new chat overrides Pi's
/// configured default for its first session only. The chat's folder comes from
/// the agent's own work, so Pi takes no settings, tools or packages from it.
fn pi_arguments(sessions: &Path, session_id: &str, initial_model: Option<PiModel>) -> Vec<String> {
    let sessions = sessions.to_string_lossy();
    let mut arguments: Vec<String> = [
        "--mode",
        "rpc",
        "--no-approve",
        "--append-system-prompt",
        PI_INSTRUCTIONS_PATH,
        "--session-dir",
        &*sessions,
        "--session-id",
        session_id,
    ]
    .map(str::to_owned)
    .into();
    if let Some(model) = initial_model {
        arguments.extend([
            "--provider".to_owned(),
            model.provider,
            "--model".to_owned(),
            model.id,
        ]);
    }
    arguments
}

/// The send time in front also keeps a message that starts with `/` from being
/// taken as one of Pi's own commands.
fn prompt(id: String, text: &str) -> Result<Value> {
    Ok(serde_json::to_value(PiCommand::Prompt {
        id,
        message: message_with_send_time(text, now_unix_ms()),
        streaming_behavior: PiStreamingBehavior::Steer,
    })?)
}

/// `text` with the full stop that lets another sentence follow it.
fn sentence(text: &str) -> String {
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::model::ChatAgent;

    fn test_client() -> (PiClient, ConversationCore) {
        let model = AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let process =
            AgentProcess::start(std::process::Command::new("/bin/cat"), Backend::Pi).unwrap();
        let client = PiClient::test_pi_client(process, model);
        let chat = ConversationCore::new(ChatAgent::chosen(model));
        (client, chat)
    }

    #[test]
    fn every_start_hands_over_the_instructions_and_trusts_nothing_in_the_chats_folder() {
        let sessions = Path::new("/home/person/.pi/agent/sessions");
        let resumed = pi_arguments(sessions, "session", None);
        for pair in [
            ["--append-system-prompt", PI_INSTRUCTIONS_PATH],
            ["--session-dir", "/home/person/.pi/agent/sessions"],
            ["--session-id", "session"],
        ] {
            assert!(
                resumed.windows(2).any(|window| window == pair),
                "{resumed:?}"
            );
        }
        assert!(resumed.iter().any(|argument| argument == "--no-approve"));
        assert!(!resumed.iter().any(|argument| argument == "--model"));
        let chosen = PiModel {
            provider: "local".to_owned(),
            id: "one".to_owned(),
            name: "One".to_owned(),
        };
        let started = pi_arguments(sessions, "session", Some(chosen));
        assert_eq!(started[..resumed.len()], resumed);
        assert_eq!(
            started[resumed.len()..],
            ["--provider", "local", "--model", "one"]
        );
    }

    #[test]
    fn pi_model_list_and_switch_responses_update_the_snapshot_state() {
        let (mut client, mut chat) = test_client();
        let first = serde_json::json!({
            "id": "seeddesk-local-model",
            "provider": "seeddesk-local",
            "name": "First"
        });
        let second = serde_json::json!({
            "id": "seeddesk-local-model-two",
            "provider": "seeddesk-local",
            "name": "Second"
        });
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-1",
                    "type": "response",
                    "command": "get_available_models",
                    "success": true,
                    "data": {"models": [first, second]}
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(client.available_models.len(), 2);
        client.pending_model_request_id = Some("seeddesk-2".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-2",
                    "type": "response",
                    "command": "set_model",
                    "success": true,
                    "data": second
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            client.current_model.as_ref().unwrap().id,
            "seeddesk-local-model-two"
        );
        assert!(client.pending_model_request_id.is_none());
        assert!(chat
            .messages
            .iter()
            .any(|message| message.text.contains("Pi model: Second")));
    }

    #[test]
    fn a_refused_pi_model_switch_keeps_the_current_model_and_reports_why() {
        let (mut client, mut chat) = test_client();
        client.current_model = Some(PiModel {
            provider: "seeddesk-local".to_owned(),
            id: "seeddesk-local-model".to_owned(),
            name: "First".to_owned(),
        });
        client.pending_model_request_id = Some("seeddesk-3".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-3",
                    "type": "response",
                    "command": "set_model",
                    "success": false,
                    "error": "No API key for other/model"
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(client.current_model.as_ref().unwrap().name, "First");
        assert!(client.pending_model_request_id.is_none());
        assert!(chat.messages.iter().any(|message| message
            .text
            .contains("Could not change Pi model: No API key for other/model")));
    }

    #[test]
    fn a_pi_model_change_before_the_first_message_updates_the_starting_line_and_later_changes_append(
    ) {
        let (mut client, mut chat) = test_client();
        let first = serde_json::json!({
            "id": "seeddesk-local-model",
            "provider": "seeddesk-local",
            "name": "First"
        });
        let second = serde_json::json!({
            "id": "seeddesk-local-model-two",
            "provider": "seeddesk-local",
            "name": "Second"
        });
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-1",
                    "type": "response",
                    "command": "get_state",
                    "success": true,
                    "data": {
                        "sessionId": "00000000-0000-0000-0000-000000000001",
                        "model": first
                    }
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Pi model: First"]
        );

        // Selecting a model before the first message changes the conversation's starting line.
        client.pending_model_request_id = Some("seeddesk-2".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-2",
                    "type": "response",
                    "command": "set_model",
                    "success": true,
                    "data": second
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Pi model: Second"]
        );

        // Once the conversation has started, each later change adds its own model line and
        // leaves the earlier one untouched.
        chat.push_user_message("Hello");
        client.pending_model_request_id = Some("seeddesk-3".to_owned());
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-3",
                    "type": "response",
                    "command": "set_model",
                    "success": true,
                    "data": first
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .filter_map(|message| {
                    (is_progress_line(message) && message.text.starts_with("Pi model:"))
                        .then_some(message.text.as_str())
                })
                .collect::<Vec<_>>(),
            ["Pi model: Second", "Pi model: First"]
        );

        // A restart reporting the same current model does not duplicate or rewrite its line.
        client
            .handle_message(
                serde_json::json!({
                    "id": "seeddesk-1",
                    "type": "response",
                    "command": "get_state",
                    "success": true,
                    "data": {
                        "sessionId": "00000000-0000-0000-0000-000000000001",
                        "model": first
                    }
                }),
                &mut chat,
                7,
                1,
            )
            .unwrap();
        assert_eq!(
            chat.messages
                .iter()
                .filter(|message| is_progress_line(message))
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Pi model: Second", "Pi model: First"]
        );
    }
}
