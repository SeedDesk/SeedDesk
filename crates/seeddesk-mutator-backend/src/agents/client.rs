use super::{
    delivery::{
        claude_delivery_evidence, codex_delivery_evidence, gemini_delivery_evidence,
        pi_delivery_evidence, ProviderDeliveryEvidence,
    },
    events::AgentEventReceiver,
    identity::AgentIdentity,
    launch::{AgentExecutables, AgentLaunch, ProviderProcessLaunch},
    model::Backend,
    providers::codex::collaboration::codex_message_belongs_to_root,
    providers::{pi_message_ends_turn, ClaudeClient, CodexClient, GeminiClient, PiClient},
    transport::agent_message_is_turn_activity,
};
use crate::{
    AgentSession, BuildBrokerAccess, ChatWorkspace, ConversationCore, MessageDisposition,
    CHAT_SIDECAR_SCHEMA,
};
use anyhow::{bail, Result};
use seeddesk_core::desktop_observation::ObservedProcess;
use serde_json::Value;

pub enum AgentClient {
    Codex(CodexClient),
    Claude(ClaudeClient),
    Gemini(GeminiClient),
    Pi(PiClient),
}
impl AgentClient {
    pub fn start(
        agent: &AgentIdentity,
        executables: &AgentExecutables,
        workspace: &ChatWorkspace,
        chat_id: u64,
        build_access: &BuildBrokerAccess,
        provider: ProviderProcessLaunch<'_>,
    ) -> Result<Self> {
        let launch = provider.conversation;
        if let AgentLaunch::Resume(session) = launch {
            if session.backend != agent.backend.recorded() {
                bail!(
                    "this conversation was recorded on {}; a {} agent cannot take it up",
                    session.backend.label(),
                    agent.backend.label()
                );
            }
        }
        let executable = executables.path(agent.backend);
        Ok(match agent.backend {
            Backend::Codex => AgentClient::Codex(CodexClient::start(
                executable,
                workspace,
                chat_id,
                build_access,
                agent.model,
                provider,
            )?),
            Backend::Claude => {
                let session_id = match launch {
                    AgentLaunch::Start => agent.claude_session.clone(),
                    AgentLaunch::Resume(session) => session.id.clone(),
                };
                AgentClient::Claude(ClaudeClient::start(
                    executable,
                    workspace,
                    chat_id,
                    build_access,
                    session_id,
                    agent.model,
                    provider,
                )?)
            }
            Backend::Gemini => AgentClient::Gemini(GeminiClient::start(
                executable,
                workspace,
                chat_id,
                build_access,
                agent.model,
                provider,
            )?),
            Backend::Pi => AgentClient::Pi(PiClient::start(
                executable,
                workspace,
                chat_id,
                build_access,
                agent.model,
                provider,
            )?),
        })
    }

    /// The recorded conversation this process was told to take up while it
    /// has not confirmed that it did. A process that ends in this state ended
    /// on exactly that failure.
    pub fn unfinished_resume(&self) -> Option<&str> {
        match self {
            AgentClient::Codex(client) => client
                .resumed_thread_id
                .as_deref()
                .filter(|_| client.thread_id.is_none()),
            AgentClient::Claude(client) => {
                (client.resumed && !client.ready).then_some(client.session_id.as_str())
            }
            AgentClient::Gemini(client) => client
                .resumed_session_id
                .as_deref()
                .filter(|_| !client.ready()),
            AgentClient::Pi(client) => {
                (client.resumed && !client.ready).then_some(client.session_id.as_str())
            }
        }
    }

    /// `detail` of a process that ended, with the reason the provider itself
    /// gave for a start that failed where it gives one.
    pub fn ended_detail(&self, detail: String) -> String {
        match self {
            AgentClient::Pi(client) => client.ended_detail(detail),
            AgentClient::Codex(_) | AgentClient::Claude(_) | AgentClient::Gemini(_) => detail,
        }
    }

    /// Backend conversation held once assigned: Claude uses the launch identity immediately,
    /// whereas Codex assigns thread_id only once its app-server answers.
    pub fn session(&self) -> Option<AgentSession> {
        let (backend, id) = match self {
            AgentClient::Codex(client) => (Backend::Codex, client.thread_id.clone()?),
            AgentClient::Claude(client) => (Backend::Claude, client.session_id.clone()),
            AgentClient::Gemini(client) if client.ready() => {
                (Backend::Gemini, client.session_id.clone()?)
            }
            AgentClient::Gemini(_) => return None,
            // Pi creates the session before it answers. Until then there is
            // nothing a later process could take up.
            AgentClient::Pi(client) if client.ready => (Backend::Pi, client.session_id.clone()),
            AgentClient::Pi(_) => return None,
        };
        Some(AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: backend.recorded(),
            id,
        })
    }

    pub fn events(&self) -> &AgentEventReceiver {
        match self {
            AgentClient::Codex(client) => &client.process.events,
            AgentClient::Claude(client) => &client.process.events,
            AgentClient::Gemini(client) => &client.process.events,
            AgentClient::Pi(client) => &client.process.events,
        }
    }

    /// The exact provider sandbox root, for transient aggregate process-role
    /// attribution by the stable broker.
    pub fn process_identity(&self) -> Option<ObservedProcess> {
        match self {
            AgentClient::Codex(client) => client.process.process_identity(),
            AgentClient::Claude(client) => client.process.process_identity(),
            AgentClient::Gemini(client) => client.process.process_identity(),
            AgentClient::Pi(client) => client.process.process_identity(),
        }
    }

    pub fn account_recovery_requested(&self) -> bool {
        match self {
            AgentClient::Codex(client) => client
                .account
                .as_ref()
                .is_some_and(|account| account.recovery_requested.is_some()),
            AgentClient::Gemini(client) => client
                .account
                .as_ref()
                .is_some_and(|account| account.recovery_requested.is_some()),
            AgentClient::Claude(_) | AgentClient::Pi(_) => false,
        }
    }

    pub fn ready_for_input(&self) -> bool {
        match self {
            AgentClient::Codex(client) => {
                client.thread_id.is_some()
                    && client
                        .account
                        .as_ref()
                        .is_none_or(|account| account.recovery_requested.is_none())
            }
            AgentClient::Claude(client) => client.ready,
            AgentClient::Gemini(client) => client.ready(),
            AgentClient::Pi(client) => client.ready,
        }
    }

    /// The Pi session's current model and every chat model it offers, while
    /// its process is alive. Other providers have no Pi model selector.
    pub fn pi_model_state(
        &self,
    ) -> Option<(&[crate::agents::PiModel], Option<&crate::agents::PiModel>)> {
        let AgentClient::Pi(client) = self else {
            return None;
        };
        if !client.ready || client.available_models.is_empty() {
            return None;
        }
        Some((
            client.available_models.as_slice(),
            client.current_model.as_ref(),
        ))
    }

    /// Asks this chat's Pi session to switch models. Only Pi accepts it.
    pub fn request_pi_model_switch(&mut self, provider: &str, model_id: &str) -> Result<()> {
        match self {
            AgentClient::Pi(client) => client.request_model_switch(provider, model_id),
            AgentClient::Codex(_) | AgentClient::Claude(_) | AgentClient::Gemini(_) => {
                bail!("Only a Pi chat can switch its Pi model")
            }
        }
    }

    pub fn mark_startup_complete(&mut self) {
        match self {
            AgentClient::Codex(client) => client.process.mark_startup_complete(),
            AgentClient::Claude(client) => client.process.mark_startup_complete(),
            AgentClient::Gemini(client) => client.process.mark_startup_complete(),
            AgentClient::Pi(client) => client.process.mark_startup_complete(),
        }
    }

    /// End this agent process and every process it launched.
    pub fn stop(&mut self) {
        match self {
            AgentClient::Codex(client) => client.process.begin_fenced_termination(),
            AgentClient::Claude(client) => client.process.begin_fenced_termination(),
            AgentClient::Gemini(client) => {
                client.cancel();
                client.process.begin_fenced_termination();
            }
            AgentClient::Pi(client) => {
                client.cancel();
                client.process.begin_fenced_termination();
            }
        }
    }

    /// Where the chat host names a parked turn's marker files for this
    /// provider. None for Codex, which has no tool hook, for a Quarantine
    /// provider, and once the provider has ended.
    pub fn park_arm_directory(&self) -> Option<&std::path::Path> {
        let process = match self {
            AgentClient::Claude(client) => &client.process,
            AgentClient::Gemini(client) => &client.process,
            AgentClient::Codex(_) => return None,
            AgentClient::Pi(_) => return None,
        };
        process.provider_state.as_ref()?.park_marker_directory()
    }

    pub fn gemini_park_yield_directory(&self) -> Option<&std::path::Path> {
        match self {
            AgentClient::Gemini(_) => self.park_arm_directory(),
            AgentClient::Codex(_) | AgentClient::Claude(_) | AgentClient::Pi(_) => None,
        }
    }

    pub fn cancel_parked_gemini_yield(&mut self) -> bool {
        match self {
            AgentClient::Gemini(client) => client.cancel_parked_yield(),
            AgentClient::Codex(_) | AgentClient::Claude(_) | AgentClient::Pi(_) => false,
        }
    }

    /// Prices unclosed tool/model calls when a turn aborts: Claude CLI reports cost only in the
    /// turn-end result, while Codex and Gemini are charged only what they report.
    pub fn charge_unreported_spend(&mut self, chat: &mut ConversationCore) -> bool {
        match self {
            AgentClient::Claude(client) => client.stream.charge_unreported(chat),
            AgentClient::Codex(_) | AgentClient::Gemini(_) | AgentClient::Pi(_) => false,
        }
    }

    pub fn poll_stopped(&mut self) -> Result<bool> {
        match self {
            AgentClient::Codex(client) => client.process.poll_fenced_termination(),
            AgentClient::Claude(client) => client.process.poll_fenced_termination(),
            AgentClient::Gemini(client) => client.process.poll_fenced_termination(),
            AgentClient::Pi(client) => client.process.poll_fenced_termination(),
        }
    }

    #[cfg(test)]
    pub fn wait_stopped(&mut self) -> Result<()> {
        match self {
            AgentClient::Codex(client) => client.process.wait_for_fenced_termination(),
            AgentClient::Claude(client) => client.process.wait_for_fenced_termination(),
            AgentClient::Gemini(client) => client.process.wait_for_fenced_termination(),
            AgentClient::Pi(client) => client.process.wait_for_fenced_termination(),
        }
    }

    pub fn stop_started(&self) -> bool {
        match self {
            AgentClient::Codex(client) => client.process.fenced_termination_started(),
            AgentClient::Claude(client) => client.process.fenced_termination_started(),
            AgentClient::Gemini(client) => client.process.fenced_termination_started(),
            AgentClient::Pi(client) => client.process.fenced_termination_started(),
        }
    }

    pub fn submit(&mut self, text: &str, turn_epoch: u64) -> Result<u64> {
        match self {
            AgentClient::Codex(client) => client.submit(text, turn_epoch),
            AgentClient::Claude(client) => client.submit(text, turn_epoch),
            AgentClient::Gemini(client) => client.submit(text, turn_epoch),
            AgentClient::Pi(client) => client.submit(text, turn_epoch),
        }
    }

    pub fn abandon_pending_fence(&mut self) {
        match self {
            AgentClient::Codex(client) => client.process.abandon_pending_fence(),
            AgentClient::Claude(client) => client.process.abandon_pending_fence(),
            AgentClient::Gemini(client) => client.process.abandon_pending_fence(),
            AgentClient::Pi(client) => client.process.abandon_pending_fence(),
        }
    }

    /// Assign the agent's diagnostics from now on to `turn_epoch`, a turn the
    /// agent began by itself.
    pub fn fence_unprompted_turn(&mut self, turn_epoch: u64) -> Result<()> {
        match self {
            AgentClient::Codex(client) => client.process.input.fence_without_request(turn_epoch),
            AgentClient::Claude(client) => client.process.input.fence_without_request(turn_epoch),
            AgentClient::Gemini(client) => client.process.input.fence_without_request(turn_epoch),
            AgentClient::Pi(client) => client.process.input.fence_without_request(turn_epoch),
        }
    }

    pub fn can_steer(&self) -> bool {
        match self {
            AgentClient::Codex(client) => client.can_steer(),
            AgentClient::Claude(client) => client.can_steer(),
            AgentClient::Gemini(client) => client.can_steer(),
            AgentClient::Pi(client) => client.can_steer(),
        }
    }

    pub fn steer(&mut self, text: &str) -> Result<u64> {
        match self {
            AgentClient::Codex(client) => client.steer(text),
            AgentClient::Claude(client) => client.steer(text),
            AgentClient::Gemini(client) => client.steer(text),
            AgentClient::Pi(client) => client.steer(text),
        }
    }

    pub fn turn_active(&self) -> bool {
        match self {
            AgentClient::Codex(client) => client.turn_active,
            AgentClient::Claude(client) => client.turn_active,
            AgentClient::Gemini(client) => client.prompt_request_id.is_some(),
            AgentClient::Pi(client) => client.turn_active,
        }
    }

    pub fn is_turn_activity(&self, message: &Value) -> bool {
        match self {
            AgentClient::Codex(client) => {
                codex_message_belongs_to_root(client.root_thread_id(), message)
                    && agent_message_is_turn_activity(Backend::Codex, message)
            }
            AgentClient::Claude(_) => agent_message_is_turn_activity(Backend::Claude, message),
            AgentClient::Pi(_) => agent_message_is_turn_activity(Backend::Pi, message),
            AgentClient::Gemini(client) => client.is_turn_activity(message),
        }
    }

    /// True when waiting on explicit tool lifecycles rather than the model service: Claude, Gemini
    /// and Pi report tool start/completion, whereas Codex can leave a terminal command running
    /// after its model moved on.
    pub fn awaits_tool_results(&self) -> bool {
        match self {
            AgentClient::Claude(client) => client.stream.awaits_tool_results(),
            AgentClient::Gemini(client) => client.stream.awaits_tool_results(),
            AgentClient::Pi(client) => client.stream.awaits_tool_results(),
            AgentClient::Codex(_) => false,
        }
    }

    pub fn is_terminal_turn_message(&self, message: &Value) -> bool {
        match self {
            AgentClient::Codex(client) => {
                codex_message_belongs_to_root(client.root_thread_id(), message)
                    && message.get("method").and_then(Value::as_str) == Some("turn/completed")
            }
            AgentClient::Claude(_) => message.get("type").and_then(Value::as_str) == Some("result"),
            AgentClient::Pi(_) => pi_message_ends_turn(message),
            AgentClient::Gemini(client) => client.is_terminal_turn_message(message),
        }
    }

    /// Evidence causally tied to the one provider frame whose durable outbox
    /// entry is in flight. Generic turn activity is insufficient: delayed
    /// background output can race with a newly queued message.
    pub fn delivery_evidence(
        &self,
        disposition: Option<MessageDisposition>,
        message: &Value,
    ) -> ProviderDeliveryEvidence {
        match self {
            AgentClient::Codex(client) => {
                codex_delivery_evidence(client.turn_request_id, &client.outstanding_steers, message)
            }
            AgentClient::Claude(client) => {
                claude_delivery_evidence(client.awaiting_command.as_deref(), disposition, message)
            }
            AgentClient::Gemini(client) => gemini_delivery_evidence(
                client.session_id.as_deref(),
                client.prompt_request_id,
                client.pending_steer_request_id,
                disposition,
                message,
            ),
            AgentClient::Pi(client) => pi_delivery_evidence(
                client.prompt_request_id.as_deref(),
                client.pending_steer_request_id.as_deref(),
                disposition,
                message,
            ),
        }
    }

    pub fn clear_turn(&mut self) {
        match self {
            AgentClient::Pi(client) => client.clear_turn(),
            AgentClient::Codex(client) => {
                client.turn_active = false;
                client.turn_id = None;
                client.turn_request_id = None;
            }
            AgentClient::Claude(client) => {
                client.turn_active = false;
                client.stream.forget_tool_results();
            }
            AgentClient::Gemini(client) => {
                client.prompt_request_id = None;
                client.pending_steer_request_id = None;
                client.stream.reset();
                client.stream.forget_tool_results();
            }
        }
    }

    pub fn handle_message(
        &mut self,
        message: Value,
        chat: &mut ConversationCore,
        chat_id: u64,
        turn_epoch: u64,
    ) -> Result<()> {
        match self {
            AgentClient::Codex(client) => client.handle_message(message, chat, chat_id, turn_epoch),
            AgentClient::Claude(client) => {
                client.handle_message(message, chat, chat_id, turn_epoch)
            }
            AgentClient::Gemini(client) => {
                client.handle_message(message, chat, chat_id, turn_epoch)
            }
            AgentClient::Pi(client) => client.handle_message(message, chat, chat_id, turn_epoch),
        }
    }
}
