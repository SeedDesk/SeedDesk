//! The records Pi's RPC mode exchanges. Pi speaks strict JSONL on stdin and
//! stdout: one JSON object per line, LF-terminated, and a client correlates
//! each response with the command that asked for it by its `id`.

use serde::Serialize;
use serde_json::Value;

/// The oldest Pi release a chat can run on: the first whose `agent_settled`
/// says whether the run was stopped. It also has the built-in MCP client, the
/// exposure of single tools and the prompt dispositions this client relies on.
pub const PI_MINIMUM_VERSION: [u32; 3] = [1, 1, 0];

/// Where the sandbox shows Pi its developer instructions.
pub const PI_INSTRUCTIONS_PATH: &str = "/run/seeddesk-mutator-instructions";

/// The most models kept from one list: room for the catalogs of several hosted
/// providers beside the person's own models. Every chat snapshot carries them.
const MAX_MODELS: usize = 1024;

/// The release `pi --version` names, or `None` for any other text. A
/// prerelease counts as the release it leads to.
pub fn pi_release(text: &str) -> Option<[u32; 3]> {
    let text = text.trim();
    let version = text.strip_prefix("pi ").unwrap_or(text);
    if version.chars().any(char::is_whitespace) {
        return None;
    }
    let core = version
        .split_once(['-', '+'])
        .map_or(version, |(core, _)| core);
    let mut parts = core.split('.').map(|part| {
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    });
    let release = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(release)
}

/// A question an extension of Pi asks the person, which blocks Pi until it is
/// answered. Notifications and status updates use the same record and expect
/// no answer.
pub fn pi_dialog_request_id(message: &Value) -> Option<&str> {
    if message.get("type").and_then(Value::as_str) != Some(PI_DIALOG_REQUEST)
        || !matches!(
            message.get("method").and_then(Value::as_str),
            Some("select" | "confirm" | "input" | "editor")
        )
    {
        return None;
    }
    message.get("id").and_then(Value::as_str)
}

pub const PI_DIALOG_REQUEST: &str = "extension_ui_request";

/// One command record sent to Pi on stdin.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PiCommand {
    /// A user message. It joins the run already under way, and starts one
    /// when Pi is idle. Without a streaming behaviour Pi refuses a message that
    /// meets a run, which also lasts through its retry pauses and compaction.
    Prompt {
        id: String,
        message: String,
        #[serde(rename = "streamingBehavior")]
        streaming_behavior: PiStreamingBehavior,
    },
    /// Ends the run under way.
    Abort { id: String },
    /// The current session state, including its identity.
    GetState { id: String },
    /// Every model the configured endpoints offer.
    GetAvailableModels { id: String },
    /// Switches the running session to one model named by provider and ID.
    SetModel {
        id: String,
        provider: String,
        #[serde(rename = "modelId")]
        model_id: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PiStreamingBehavior {
    /// Delivered before the run's next model call.
    Steer,
}

/// One model Pi offers, as its RPC names it. Names are display text and never
/// identities: switching and matching use `provider` and `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiModel {
    pub provider: String,
    pub id: String,
    pub name: String,
}

impl PiModel {
    const MAX_FIELD_BYTES: usize = 512;

    pub fn from_value(value: &Value) -> Option<Self> {
        let provider = bounded_model_field(value.get("provider")?.as_str()?)?;
        let id = bounded_model_field(value.get("id")?.as_str()?)?;
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .and_then(bounded_model_field)
            .unwrap_or(id);
        Some(Self {
            provider: provider.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
        })
    }

    pub fn label(&self) -> String {
        if self.name == self.id {
            format!("{} · {}", self.id, self.provider)
        } else {
            format!("{} · {}", self.name, self.provider)
        }
    }
}

fn bounded_model_field(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= PiModel::MAX_FIELD_BYTES {
        return Some(trimmed);
    }
    let mut end = PiModel::MAX_FIELD_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    (end > 0).then_some(&trimmed[..end])
}

/// The chat models a `get_available_models` answer offers, in Pi's order and
/// without duplicates. Image and classifier entries cannot answer a chat.
pub fn pi_available_models(data: &Value) -> Vec<PiModel> {
    let Some(entries) = data.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut models: Vec<PiModel> = Vec::new();
    for entry in entries {
        if entry
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "chat")
        {
            continue;
        }
        let Some(model) = PiModel::from_value(entry) else {
            continue;
        };
        if !models
            .iter()
            .any(|known| known.provider == model.provider && known.id == model.id)
        {
            models.push(model);
        }
        if models.len() >= MAX_MODELS {
            break;
        }
    }
    models
}

/// Chat models from `pi --list-models`, whose table names a provider and
/// model on each row. The CLI has no display names, so each model's name is
/// its ID; the RPC `get_available_models` answer supplies names once a session
/// runs. Without the table's header the output is a message, such as that no
/// model is available, and names none.
pub fn pi_models_from_list(stdout: &str) -> Vec<PiModel> {
    let mut models: Vec<PiModel> = Vec::new();
    let rows = stdout
        .lines()
        .skip_while(|line| !line.split_whitespace().take(2).eq(["provider", "model"]))
        .skip(1);
    for line in rows {
        let mut fields = line.split_whitespace();
        let (Some(provider), Some(id)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Some(provider) = bounded_model_field(provider) else {
            continue;
        };
        let Some(id) = bounded_model_field(id) else {
            continue;
        };
        if models
            .iter()
            .any(|known| known.provider == provider && known.id == id)
        {
            continue;
        }
        models.push(PiModel {
            provider: provider.to_owned(),
            id: id.to_owned(),
            name: id.to_owned(),
        });
        if models.len() >= MAX_MODELS {
            break;
        }
    }
    models
}

/// A command response: whether Pi accepted the command and its payload. A
/// failure here happened before acceptance; failures after acceptance arrive
/// through the session event stream instead.
#[derive(serde::Deserialize)]
pub struct PiResponse {
    /// Absent when Pi could not read the command it answers.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub success: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_prompt_says_that_it_may_join_a_run() {
        let command = PiCommand::Prompt {
            id: "seeddesk-1".to_owned(),
            message: "hello".to_owned(),
            streaming_behavior: PiStreamingBehavior::Steer,
        };
        let value = serde_json::to_value(&command).expect("serialize the prompt");
        assert_eq!(value["type"], "prompt");
        assert_eq!(value["id"], "seeddesk-1");
        assert_eq!(value["message"], "hello");
        assert_eq!(value["streamingBehavior"], "steer");
    }

    #[test]
    fn a_release_is_read_from_every_form_pi_prints() {
        for (text, release) in [
            ("1.12.0", Some([1, 12, 0])),
            ("pi 1.1.0\n", Some([1, 1, 0])),
            ("1.1.0-beta.2", Some([1, 1, 0])),
            ("1.2.3+build", Some([1, 2, 3])),
            ("1.2", None),
            ("1.2.3.4", None),
            ("1.+2.3", None),
            ("1..3", None),
            ("1.2.3 warning", None),
            ("", None),
        ] {
            assert_eq!(pi_release(text), release, "{text:?}");
        }
    }

    #[test]
    fn only_dialogs_are_questions_that_block_pi() {
        let request = |method: &str| {
            serde_json::json!({
                "type": "extension_ui_request",
                "id": "uuid-1",
                "method": method,
            })
        };
        for method in ["select", "confirm", "input", "editor"] {
            assert_eq!(pi_dialog_request_id(&request(method)), Some("uuid-1"));
        }
        for method in [
            "notify",
            "setStatus",
            "setWidget",
            "setTitle",
            "set_editor_text",
        ] {
            assert_eq!(pi_dialog_request_id(&request(method)), None, "{method}");
        }
    }

    #[test]
    fn set_model_names_the_target_by_provider_and_id() {
        let command = PiCommand::SetModel {
            id: "seeddesk-3".to_owned(),
            provider: "strix-2".to_owned(),
            model_id: "gufo/qwen4-35b-a3b".to_owned(),
        };
        let value = serde_json::to_value(&command).expect("serialize the model switch");
        assert_eq!(value["type"], "set_model");
        assert_eq!(value["provider"], "strix-2");
        assert_eq!(value["modelId"], "gufo/qwen4-35b-a3b");
    }

    #[test]
    fn a_model_list_table_names_models_by_provider_and_id() {
        let models = pi_models_from_list(
            "provider  model                    context  max-out  thinking  images\n\
             strix-2   gufo/qwen4-35b-a3b     1.0M     32.8K    yes       yes\n\
             strix-2   gufo/qwen4-35b-a3b     1.0M     32.8K    yes       yes\n\n",
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].provider, "strix-2");
        assert_eq!(models[0].id, "gufo/qwen4-35b-a3b");
        assert_eq!(models[0].label(), "gufo/qwen4-35b-a3b · strix-2");
        assert!(pi_models_from_list("provider model\n").is_empty());
    }

    #[test]
    fn a_message_instead_of_a_table_names_no_models() {
        let message = "No models available. Use /login to log into a provider via OAuth or API \
                       key. See:\n  /opt/pi/docs/providers.md\n  /opt/pi/docs/models.md\n";
        assert!(pi_models_from_list(message).is_empty());
        // Text before the table is no row of it.
        let models = pi_models_from_list(&format!(
            "{message}provider  model  context\nlocal     one    64K\n"
        ));
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].label(), "one · local");
    }

    #[test]
    fn available_models_keep_chat_models_and_skip_duplicates() {
        let models = pi_available_models(&serde_json::json!({
            "models": [
                {"id": "one", "provider": "local", "name": "One"},
                {"id": "one", "provider": "local", "name": "One again"},
                {"id": "image", "provider": "local", "type": "image"},
                {"id": "two", "provider": "other"}
            ]
        }));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].label(), "One · local");
        assert_eq!(models[1].label(), "two · other");
    }

    #[test]
    fn a_response_reads_the_command_it_answers() {
        let response: PiResponse = serde_json::from_value(serde_json::json!({
            "id": "seeddesk-1",
            "type": "response",
            "command": "get_state",
            "success": true,
            "data": {"sessionId": "abc"},
        }))
        .expect("deserialize the response");
        assert_eq!(response.command, "get_state");
        assert!(response.success);
        assert_eq!(response.data["sessionId"], "abc");
    }
}
