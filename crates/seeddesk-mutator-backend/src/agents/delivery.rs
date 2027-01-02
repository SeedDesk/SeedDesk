use super::{providers::claude_command_lifecycle, transport::response_has_non_null_error};
use crate::MessageDisposition;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderDeliveryEvidence {
    None,
    Accepted,
    SubmitRefused,
    SteerRefused,
}

pub fn refused_dispatch_state(evidence: ProviderDeliveryEvidence) -> Option<ProviderDispatchState> {
    match evidence {
        ProviderDeliveryEvidence::SubmitRefused => Some(ProviderDispatchState::Refused),
        ProviderDeliveryEvidence::SteerRefused => Some(ProviderDispatchState::RetryAfterTurn),
        ProviderDeliveryEvidence::None | ProviderDeliveryEvidence::Accepted => None,
    }
}

pub fn codex_delivery_evidence(
    turn_request_id: Option<u64>,
    outstanding_steers: &BTreeMap<u64, String>,
    message: &Value,
) -> ProviderDeliveryEvidence {
    let Some(id) = message.get("id").and_then(Value::as_u64) else {
        return ProviderDeliveryEvidence::None;
    };
    if message.get("method").is_some() {
        return ProviderDeliveryEvidence::None;
    }
    let refusal = response_has_non_null_error(message);
    if turn_request_id == Some(id) {
        if refusal {
            ProviderDeliveryEvidence::SubmitRefused
        } else if message
            .pointer("/result/turn/id")
            .and_then(Value::as_str)
            .is_some()
        {
            ProviderDeliveryEvidence::Accepted
        } else {
            ProviderDeliveryEvidence::None
        }
    } else if outstanding_steers.contains_key(&id) {
        if refusal {
            ProviderDeliveryEvidence::SteerRefused
        } else if message.get("result").is_some_and(Value::is_object) {
            ProviderDeliveryEvidence::Accepted
        } else {
            ProviderDeliveryEvidence::None
        }
    } else {
        ProviderDeliveryEvidence::None
    }
}

/// Whether a Gemini ACP `session/prompt` reply is the immediate superseded
/// yield (`{"stopReason": "end_turn"}` with no `usage` object) that `agy acp`
/// emits when a mid-turn steer preempts the active prompt.
pub(in crate::agents) fn gemini_is_superseded_yield(message: &Value) -> bool {
    message.get("error").is_none()
        && message
            .pointer("/result/stopReason")
            .and_then(Value::as_str)
            == Some("end_turn")
        && message.pointer("/result/usage").is_none()
}

pub fn gemini_delivery_evidence(
    session_id: Option<&str>,
    prompt_request_id: Option<u64>,
    pending_steer_request_id: Option<u64>,
    disposition: Option<MessageDisposition>,
    message: &Value,
) -> ProviderDeliveryEvidence {
    if let Some(steer_id) = pending_steer_request_id {
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || message.get("method").is_some()
        {
            return ProviderDeliveryEvidence::None;
        }
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            return ProviderDeliveryEvidence::None;
        };
        if id == steer_id {
            return match acp_response_outcome(message) {
                AcpResponseOutcome::Accepted => ProviderDeliveryEvidence::Accepted,
                AcpResponseOutcome::Refused => ProviderDeliveryEvidence::SteerRefused,
                AcpResponseOutcome::None => ProviderDeliveryEvidence::None,
            };
        }
        if prompt_request_id == Some(id) {
            // agy acp yields a preempted prompt with end_turn and no usage; natural completion
            // carries usage and must not spend the steer.
            return if gemini_is_superseded_yield(message) {
                ProviderDeliveryEvidence::Accepted
            } else {
                ProviderDeliveryEvidence::None
            };
        }
        return ProviderDeliveryEvidence::None;
    }

    let response = acp_delivery_evidence(prompt_request_id, message);
    if response != ProviderDeliveryEvidence::None {
        return if response == ProviderDeliveryEvidence::SubmitRefused
            && disposition == Some(MessageDisposition::Steer)
        {
            ProviderDeliveryEvidence::SteerRefused
        } else {
            response
        };
    }
    if prompt_request_id.is_some()
        && disposition.is_some()
        && gemini_update_proves_prompt_started(session_id, message)
    {
        return ProviderDeliveryEvidence::Accepted;
    }
    ProviderDeliveryEvidence::None
}

pub(in crate::agents) fn gemini_update_proves_prompt_started(
    session_id: Option<&str>,
    message: &Value,
) -> bool {
    let Some(session_id) = session_id else {
        return false;
    };
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return false;
    }
    match message.get("method").and_then(Value::as_str) {
        Some("session/update") => {
            message.pointer("/params/sessionId").and_then(Value::as_str) == Some(session_id)
                && matches!(
                    message
                        .pointer("/params/update/sessionUpdate")
                        .and_then(Value::as_str),
                    Some(
                        "agent_thought_chunk"
                            | "agent_message_chunk"
                            | "tool_call"
                            | "tool_call_update"
                    )
                )
        }
        Some("session/request_permission") => message
            .pointer("/params/sessionId")
            .and_then(Value::as_str)
            .is_none_or(|id| id == session_id),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcpResponseOutcome {
    None,
    Accepted,
    Refused,
}

fn acp_response_outcome(message: &Value) -> AcpResponseOutcome {
    let accepted = message
        .pointer("/result/stopReason")
        .and_then(Value::as_str)
        .is_some();
    let refused = message
        .get("error")
        .and_then(Value::as_object)
        .is_some_and(|error| {
            error.get("code").and_then(Value::as_i64).is_some()
                && error.get("message").and_then(Value::as_str).is_some()
        });
    match (
        accepted,
        refused,
        message.get("result"),
        message.get("error"),
    ) {
        (true, false, Some(_), None) => AcpResponseOutcome::Accepted,
        (false, true, None, Some(_)) => AcpResponseOutcome::Refused,
        // Missing, null, conflicting, or structurally invalid JSON-RPC
        // evidence cannot safely spend or retry the durable outbox item.
        _ => AcpResponseOutcome::None,
    }
}

fn acp_delivery_evidence(
    prompt_request_id: Option<u64>,
    message: &Value,
) -> ProviderDeliveryEvidence {
    let matches = message.get("id").and_then(Value::as_u64).is_some_and(|id| {
        message.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && message.get("method").is_none()
            && prompt_request_id == Some(id)
    });
    if !matches {
        return ProviderDeliveryEvidence::None;
    }
    match acp_response_outcome(message) {
        AcpResponseOutcome::Accepted => ProviderDeliveryEvidence::Accepted,
        AcpResponseOutcome::Refused => ProviderDeliveryEvidence::SubmitRefused,
        AcpResponseOutcome::None => ProviderDeliveryEvidence::None,
    }
}

/// Only command_lifecycle acknowledges mid-turn steers; terminal result can race with a newly
/// flushed steer on the reader thread.
pub fn claude_delivery_evidence(
    awaiting_command: Option<&str>,
    disposition: Option<MessageDisposition>,
    message: &Value,
) -> ProviderDeliveryEvidence {
    if let Some(lifecycle) = claude_command_lifecycle(message) {
        if Some(lifecycle.command) != awaiting_command {
            return ProviderDeliveryEvidence::None;
        }
        return claude_lifecycle_state_evidence(lifecycle.state);
    }
    if disposition == Some(MessageDisposition::Submit)
        && message.get("type").and_then(Value::as_str) == Some("result")
    {
        ProviderDeliveryEvidence::Accepted
    } else {
        ProviderDeliveryEvidence::None
    }
}

pub fn claude_lifecycle_state_evidence(state: &str) -> ProviderDeliveryEvidence {
    match state {
        // The CLI has the frame: queued for the next model step, folded
        // into the running turn, or already answered.
        "queued" | "started" | "completed" => ProviderDeliveryEvidence::Accepted,
        // The CLI dropped the frame without the model ever seeing it, so
        // the message must be handed over again once this turn ends.
        "cancelled" | "discarded" => ProviderDeliveryEvidence::SteerRefused,
        // An unknown state proves nothing either way; keep waiting.
        _ => ProviderDeliveryEvidence::None,
    }
}

/// Pi RPC prompt responses carry the command and request id, and `success`
/// says whether Pi accepted the prompt before starting or queueing it.
pub fn pi_delivery_evidence(
    prompt_request_id: Option<&str>,
    pending_steer_request_id: Option<&str>,
    disposition: Option<MessageDisposition>,
    message: &Value,
) -> ProviderDeliveryEvidence {
    if message.get("type").and_then(Value::as_str) != Some("response")
        || message.get("command").and_then(Value::as_str) != Some("prompt")
    {
        return ProviderDeliveryEvidence::None;
    }
    let Some(id) = message.get("id").and_then(Value::as_str) else {
        return ProviderDeliveryEvidence::None;
    };
    let is_steer = pending_steer_request_id == Some(id);
    let is_prompt = prompt_request_id == Some(id);
    if !is_steer && !is_prompt {
        return ProviderDeliveryEvidence::None;
    }
    if message.get("success").and_then(Value::as_bool) == Some(true) {
        return ProviderDeliveryEvidence::Accepted;
    }
    if is_steer || disposition == Some(MessageDisposition::Steer) {
        ProviderDeliveryEvidence::SteerRefused
    } else {
        ProviderDeliveryEvidence::SubmitRefused
    }
}

/// Durable state of the oldest provider-bound operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderDispatchState {
    #[default]
    Ready,
    Unknown,
    Refused,
    RetryAfterTurn,
}

impl ProviderDispatchState {
    pub fn is_ready(state: &Self) -> bool {
        *state == Self::Ready
    }
}
