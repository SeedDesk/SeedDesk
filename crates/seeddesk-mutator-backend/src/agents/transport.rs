use super::model::Backend;
use super::providers::{
    claude_assistant_is_error, claude_message_is_subagent,
    gemini::stream::gemini_update_is_synthetic_error_banner, pi_message_is_turn_activity,
};
use crate::{ChatStatus, ConversationCore};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Must exceed Codex silent thinking/tool-call gaps (~49s median, ~20% reach 90s) and stay below
/// consent-card wait before reap.
pub const AGENT_RESPONSE_STALL_TIMEOUT: Duration = Duration::from_secs(90);
const _: () = assert!(
    AGENT_RESPONSE_STALL_TIMEOUT.as_millis() < crate::DIAGNOSTIC_PROVIDER_WAIT_LIFETIME.as_millis()
        && AGENT_RESPONSE_STALL_TIMEOUT.as_millis()
            < crate::PREPARE_CHAT_CONSENT_LIFETIME.as_millis(),
    "a turn must be able to go silent before its wait on a consent card ends"
);
pub fn response_error(message: &Value) -> Option<String> {
    message
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_owned)
}
pub fn response_has_non_null_error(message: &Value) -> bool {
    message.get("error").is_some_and(|error| !error.is_null())
}

pub fn apply_codex_completed_item(item: &Value, chat: &mut ConversationCore) -> Result<bool> {
    if item.get("type").and_then(Value::as_str) != Some("agentMessage") {
        return Ok(false);
    }
    let item_id = required_json_string(item, "/id")?;
    let text = required_json_string(item, "/text")?;
    ensure!(
        chat.complete_assistant_item(item_id, text),
        "Codex output could not be committed to the durable transcript"
    );
    chat.status = ChatStatus::Streaming;
    Ok(true)
}

pub fn agent_transport_problem(line: &str, backend: Backend) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let label = backend.label();
    let model_transport = match backend {
        Backend::Codex => {
            lower.contains("responses_websocket") || lower.contains("backend-api/codex/responses")
        }
        Backend::Claude => {
            lower.contains("api error")
                || lower.contains("api.anthropic.com")
                || lower.contains("anthropic api")
        }
        Backend::Gemini => {
            lower.contains("googleapis.com")
                || lower.contains("generativelanguage")
                || lower.contains("cloudcode")
                || lower.contains("antigravity")
                || lower.contains("gemini api")
        }
        Backend::Pi => {
            lower.contains("connection refused")
                || lower.contains("econnrefused")
                || lower.contains("connection reset")
                || lower.contains("network error")
                || lower.contains("timed out")
        }
    };
    if !model_transport {
        return None;
    }
    if lower.contains("failed to lookup address")
        || lower.contains("name or service not known")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("dns error")
    {
        return Some(format!("DNS lookup failed while contacting {label}"));
    }

    let connection_failure = lower.contains("failed to connect")
        || lower.contains("unable to connect")
        || lower.contains("connection reset")
        || lower.contains("connection refused")
        || lower.contains("network error")
        || lower.contains("timed out")
        || lower.contains("econnreset")
        || lower.contains("econnrefused");
    connection_failure.then(|| format!("could not connect to the {label} model service"))
}

pub fn agent_message_is_turn_activity(backend: Backend, message: &Value) -> bool {
    match backend {
        Backend::Pi => pi_message_is_turn_activity(message),
        Backend::Codex => message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| method.starts_with("turn/") || method.starts_with("item/")),
        Backend::Claude => {
            if claude_message_is_subagent(message) || claude_assistant_is_error(message) {
                return false;
            }
            matches!(
                message.get("type").and_then(Value::as_str),
                Some("stream_event" | "assistant" | "result")
            ) || (message.get("type").and_then(Value::as_str) == Some("system")
                && message.get("subtype").and_then(Value::as_str) == Some("compact_boundary"))
        }
        Backend::Gemini => {
            if gemini_update_is_synthetic_error_banner(message) {
                return false;
            }
            matches!(
                message.get("method").and_then(Value::as_str),
                Some("session/update" | "session/request_permission")
            )
        }
    }
}

pub fn transport_observation_is_current(
    current_epoch: u64,
    turn_active: bool,
    last_protocol_evidence_at: Option<Instant>,
    latest_status_evidence_at: Option<Instant>,
    observed_epoch: u64,
    observed_at: Instant,
) -> bool {
    observed_epoch == current_epoch
        && turn_active
        && last_protocol_evidence_at.is_none_or(|protocol| observed_at > protocol)
        && latest_status_evidence_at.is_none_or(|latest| observed_at > latest)
}

/// Window-snapshot check (deliberately coarser than `message_disposition`): true when a message
/// joins an in-flight turn rather than opening or waiting for one.
/// Includes stalled/network-lost turns (agent still reads input) and `Connecting` turns already
/// handed off (message waits in outbox for that turn).
pub fn turn_takes_a_message(status: &ChatStatus) -> bool {
    match status {
        ChatStatus::Connecting
        | ChatStatus::Waiting
        | ChatStatus::Streaming
        | ChatStatus::Stalled
        | ChatStatus::TransportProblem(_) => true,
        ChatStatus::Ready
        | ChatStatus::UsageLimited
        | ChatStatus::CapacityLimited
        | ChatStatus::TransientError
        | ChatStatus::ModelAccessLimited
        | ChatStatus::CredentialLimited
        | ChatStatus::Failed(_) => false,
    }
}

/// True when a background-task notification begins a new unprompted turn: CLI wakes the model only
/// when idle (mid-turn notifications fold into the running turn).
/// Failed or non-Ready chats stay in their current state.
pub fn background_continuation_begins(turn_active: bool, status: &ChatStatus) -> bool {
    !turn_active && matches!(status, ChatStatus::Ready)
}

pub fn response_has_stalled(status: &ChatStatus, elapsed: Duration) -> bool {
    matches!(
        status,
        ChatStatus::Waiting | ChatStatus::Streaming | ChatStatus::TransportProblem(_)
    ) && elapsed >= AGENT_RESPONSE_STALL_TIMEOUT
}

pub fn required_json_string<'a>(message: &'a Value, pointer: &str) -> Result<&'a str> {
    message
        .pointer(pointer)
        .and_then(Value::as_str)
        .with_context(|| format!("agent message omitted string {pointer}"))
}

pub fn required_json_index(message: &Value, pointer: &str) -> Result<u64> {
    message
        .pointer(pointer)
        .and_then(Value::as_u64)
        .with_context(|| format!("agent message omitted index {pointer}"))
}
