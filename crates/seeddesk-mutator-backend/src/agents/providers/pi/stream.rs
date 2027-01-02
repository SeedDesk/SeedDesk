//! Turns Pi's session events into Mutator transcript updates and keeps what
//! decides how a turn ended.
//!
//! One message to Pi starts a run of several model answers: each round of tools
//! is followed by another, a failed call is retried after a pause, and a long
//! conversation is compacted at the end. Only `agent_settled` says that nothing
//! more follows by itself. How the run ended stands in the last assistant
//! message before it. Streamed deltas are provisional: an assistant message's
//! `message_end` carries its final content.

use crate::ConversationCore;
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::BTreeMap;

/// How a settled Pi run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiRunOutcome {
    Completed,
    /// The model reached its output limit in the middle of its last answer.
    CutOff,
    Stopped,
    /// The last call to the model service failed, with what Pi says about it.
    Failed(String),
    /// The run ended before the model service was asked.
    NoAnswer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiUpdate {
    None,
    /// A run or one of its rounds began. The model service has not answered yet.
    Began,
    Delta {
        bytes: usize,
    },
    /// The model answered something other than a delta of answer text.
    Output,
    /// A line about tools, retries or compaction changed.
    Progress,
    /// Pi does nothing more until it gets another message.
    Settled(PiRunOutcome),
}

/// One thinking block of the current message.
#[derive(Default)]
struct Thinking {
    text: String,
    shown: String,
}

struct RunningTool {
    item: String,
    description: String,
}

pub struct PiStream {
    /// Tool calls Pi is executing, by their identity. An end event omits the
    /// arguments, so the start event's description is kept for it.
    tools: BTreeMap<String, RunningTool>,
    /// Distinguishes transcript items from earlier provider processes.
    session: String,
    /// The turn the counters below belong to.
    turn: Option<u64>,
    /// Counts the assistant messages of a turn. Pi numbers content blocks from
    /// zero in each of them, so a block is named by both numbers.
    message: u64,
    text_blocks: BTreeMap<u64, String>,
    thinking: BTreeMap<u64, Thinking>,
    /// Counts series of retries and compactions, which get one line each.
    retries: u64,
    compactions: u64,
    /// True from a run's first `agent_start` until it settles. Pi announces
    /// every retry with another `agent_start`.
    run_active: bool,
    outcome: Option<PiRunOutcome>,
}

impl Default for PiStream {
    fn default() -> Self {
        Self {
            tools: BTreeMap::new(),
            session: uuid::Uuid::new_v4().simple().to_string(),
            turn: None,
            message: 0,
            text_blocks: BTreeMap::new(),
            thinking: BTreeMap::new(),
            retries: 0,
            compactions: 0,
            run_active: false,
            outcome: None,
        }
    }
}

/// Whether `message` shows that Pi or its model service is working on the
/// turn. A command's answer, a started round, a failed call and a pause before
/// the next one do not: a service that never answers produces them as well.
pub fn pi_message_is_turn_activity(message: &Value) -> bool {
    match event_type(message) {
        "message_update" => is_model_content(message),
        "message_end" => {
            is_assistant(message)
                && !matches!(
                    message
                        .pointer("/message/stopReason")
                        .and_then(Value::as_str),
                    Some("error" | "aborted")
                )
        }
        "compaction_end" => message.get("errorMessage").is_none(),
        "tool_execution_start"
        | "tool_execution_update"
        | "tool_execution_end"
        | "compaction_start" => true,
        _ => pi_message_ends_turn(message),
    }
}

pub fn pi_message_ends_turn(message: &Value) -> bool {
    event_type(message) == "agent_settled"
}

fn event_type(record: &Value) -> &str {
    record
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn is_assistant(record: &Value) -> bool {
    record.pointer("/message/role").and_then(Value::as_str) == Some("assistant")
}

/// Whether a `message_update` carries a part of an answer: text, thinking or a
/// tool call.
fn is_model_content(record: &Value) -> bool {
    record
        .pointer("/assistantMessageEvent/type")
        .and_then(Value::as_str)
        .is_some_and(|kind| {
            ["text_", "thinking_", "toolcall_"]
                .iter()
                .any(|prefix| kind.starts_with(prefix))
        })
}

impl PiStream {
    fn item_id(&self, kind: &str, turn_epoch: u64, suffix: &str) -> String {
        format!("pi-{}-{}-{}-{}", self.session, kind, turn_epoch, suffix)
    }

    fn enter_turn(&mut self, turn_epoch: u64) {
        if self.turn != Some(turn_epoch) {
            self.turn = Some(turn_epoch);
            self.message = 0;
            self.retries = 0;
            self.compactions = 0;
            self.text_blocks.clear();
            self.thinking.clear();
        }
    }

    /// True while Pi executes a tool, which explains a long silence.
    pub fn awaits_tool_results(&self) -> bool {
        !self.tools.is_empty()
    }

    pub fn run_active(&self) -> bool {
        self.run_active
    }

    /// Forget the run under way, as a turn that ended without settling must.
    pub fn reset_run(&mut self) {
        self.tools.clear();
        self.run_active = false;
        self.outcome = None;
    }

    pub fn apply(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        self.enter_turn(turn_epoch);
        match event_type(record) {
            // Pi announces an unprompted turn before its first content. Mutator
            // assigns the turn epoch when it first observes activity, so these
            // events must begin the turn to keep all its items in one epoch.
            "agent_start" => {
                if !self.run_active {
                    self.run_active = true;
                    self.outcome = None;
                }
                Ok(PiUpdate::Began)
            }
            "turn_start" => Ok(PiUpdate::Began),
            "message_start" if is_assistant(record) => {
                // The model is asked again only once every tool has answered.
                self.tools.clear();
                Ok(PiUpdate::None)
            }
            "message_update" => self.message_update(record, chat, turn_epoch),
            "message_end" if is_assistant(record) => self.message_end(record, chat, turn_epoch),
            "tool_execution_start" => self.tool_started(record, chat, turn_epoch),
            "tool_execution_update" => self.tool_updated(record, chat, turn_epoch),
            "tool_execution_end" => self.tool_ended(record, chat, turn_epoch),
            "auto_retry_start" => {
                let text = format!(
                    "The model service did not answer. Pi tries again in {} (attempt {} of {}): {}",
                    seconds(record),
                    count(record, "attempt"),
                    count(record, "maxAttempts"),
                    quoted(record, "errorMessage"),
                );
                self.show_retry(&text, chat, turn_epoch)
            }
            "auto_retry_end" => {
                let attempts = match count(record, "attempt") {
                    1 => "1 attempt".to_owned(),
                    attempts => format!("{attempts} attempts"),
                };
                let text = if record.get("success").and_then(Value::as_bool) == Some(true) {
                    format!("The model service answered again after {attempts}.")
                } else {
                    format!("Pi stopped trying again after {attempts}.")
                };
                let update = self.show_retry(&text, chat, turn_epoch);
                self.retries += 1;
                update
            }
            "compaction_start" => self.show_compaction(
                "Pi is summarizing the earlier conversation to make room for more work.",
                chat,
                turn_epoch,
            ),
            "summarization_retry_scheduled" => {
                let text = format!(
                    "Pi could not summarize the earlier conversation and tries again in {} \
                     (attempt {} of {}): {}",
                    seconds(record),
                    count(record, "attempt"),
                    count(record, "maxAttempts"),
                    quoted(record, "errorMessage"),
                );
                self.show_compaction(&text, chat, turn_epoch)
            }
            "compaction_end" => {
                let text = if record.get("errorMessage").is_some() {
                    format!(
                        "Pi could not summarize the earlier conversation: {}",
                        quoted(record, "errorMessage")
                    )
                } else if record.get("aborted").and_then(Value::as_bool) == Some(true) {
                    "Pi stopped summarizing the earlier conversation.".to_owned()
                } else {
                    "Pi summarized the earlier conversation to make room for more work. The \
                     Mutator transcript is unchanged."
                        .to_owned()
                };
                let update = self.show_compaction(&text, chat, turn_epoch);
                self.compactions += 1;
                update
            }
            "agent_settled" => {
                self.complete_message(chat, turn_epoch)?;
                let outcome = self.outcome.take();
                self.reset_run();
                // A run stopped in a retry pause ends with the failed answer
                // before the pause, so Pi's own word comes first.
                let stopped = record.get("aborted").and_then(Value::as_bool) == Some(true);
                Ok(PiUpdate::Settled(if stopped {
                    PiRunOutcome::Stopped
                } else {
                    outcome.unwrap_or(PiRunOutcome::NoAnswer)
                }))
            }
            _ => Ok(PiUpdate::None),
        }
    }

    fn message_update(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        if !is_model_content(record) {
            return Ok(PiUpdate::None);
        }
        let event = &record["assistantMessageEvent"];
        let index = event
            .get("contentIndex")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let part = |name: &str| event.get(name).and_then(Value::as_str).unwrap_or_default();
        match event_type(event) {
            "thinking_delta" => {
                self.thinking
                    .entry(index)
                    .or_default()
                    .text
                    .push_str(part("delta"));
                self.show_thinking(index, false, chat, turn_epoch)?;
            }
            "thinking_end" => {
                self.thinking.entry(index).or_default().text = part("content").to_owned();
                self.show_thinking(index, true, chat, turn_epoch)?;
            }
            "text_delta" => {
                // The thinking before an answer stands above it, complete.
                self.show_all_thinking(chat, turn_epoch)?;
                let delta = part("delta");
                self.text_blocks.entry(index).or_default().push_str(delta);
                let item = self.text_item(turn_epoch);
                ensure!(
                    chat.append_assistant_delta(&item, delta),
                    "Pi output could not be committed to the durable transcript"
                );
                return Ok(PiUpdate::Delta { bytes: delta.len() });
            }
            "text_end" => {
                self.text_blocks.insert(index, part("content").to_owned());
            }
            _ => {}
        }
        Ok(PiUpdate::Output)
    }

    /// Takes the finished message's own content, which replaces everything
    /// streamed for it, and remembers how it ended.
    fn message_end(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let message = &record["message"];
        let content = message
            .get("content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if content.iter().any(|block| event_type(block) == "text") {
            self.text_blocks.clear();
        }
        for (index, block) in (0_u64..).zip(content) {
            let part = |name: &str| block.get(name).and_then(Value::as_str).unwrap_or_default();
            match event_type(block) {
                "text" => {
                    self.text_blocks.insert(index, part("text").to_owned());
                }
                "thinking" => {
                    self.thinking.entry(index).or_default().text = part("thinking").to_owned();
                }
                _ => {}
            }
        }
        self.complete_message(chat, turn_epoch)?;
        let outcome = match message.get("stopReason").and_then(Value::as_str) {
            Some("error") => PiRunOutcome::Failed(
                message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .map(|detail| one_line(detail, MAX_ERROR_BYTES))
                    .filter(|detail| !detail.is_empty())
                    .unwrap_or_else(|| "no reason was given".to_owned()),
            ),
            Some("aborted") => PiRunOutcome::Stopped,
            Some("length") => PiRunOutcome::CutOff,
            _ => PiRunOutcome::Completed,
        };
        let answered = matches!(outcome, PiRunOutcome::Completed | PiRunOutcome::CutOff);
        self.outcome = Some(outcome);
        Ok(if answered {
            PiUpdate::Output
        } else {
            PiUpdate::None
        })
    }

    /// Completes what the current message shows, and moves on to the next one.
    fn complete_message(&mut self, chat: &mut ConversationCore, turn_epoch: u64) -> Result<()> {
        self.show_all_thinking(chat, turn_epoch)?;
        let text = self.text_blocks.values().cloned().collect::<String>();
        if !text.is_empty() {
            let item = self.text_item(turn_epoch);
            ensure!(
                chat.complete_assistant_item(&item, &text),
                "Pi output could not be committed to the durable transcript"
            );
        }
        self.text_blocks.clear();
        self.thinking.clear();
        self.message += 1;
        Ok(())
    }

    /// The text blocks of one message share one answer item.
    fn text_item(&self, turn_epoch: u64) -> String {
        self.item_id("text", turn_epoch, &self.message.to_string())
    }

    fn show_all_thinking(&mut self, chat: &mut ConversationCore, turn_epoch: u64) -> Result<()> {
        let blocks: Vec<u64> = self.thinking.keys().copied().collect();
        for index in blocks {
            self.show_thinking(index, true, chat, turn_epoch)?;
        }
        Ok(())
    }

    /// Shows a thinking block as one progress line. New text streams in as
    /// small appended pieces; only a final rewrite that changes earlier text
    /// replaces the whole line.
    fn show_thinking(
        &mut self,
        index: u64,
        _finished: bool,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<()> {
        let item = self.item_id("thinking", turn_epoch, &format!("{}-{index}", self.message));
        let Some(block) = self.thinking.get_mut(&index) else {
            return Ok(());
        };
        let text = block.text.trim().to_owned();
        if text.is_empty() || text == block.shown {
            return Ok(());
        }
        if let Some(extension) = text.strip_prefix(block.shown.as_str()) {
            ensure!(
                chat.append_progress_delta(&item, extension),
                "Pi output could not be committed to the durable transcript"
            );
        } else {
            ensure!(
                chat.show_progress_line(&item, &text),
                "Pi output could not be committed to the durable transcript"
            );
        }
        block.shown = text;
        Ok(())
    }

    fn tool_started(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let id = tool_call_id(record);
        let tool = RunningTool {
            item: self.tool_item(id, turn_epoch),
            description: tool_description(record),
        };
        chat.show_progress_line(&tool.item, &format!("Running {}", tool.description));
        self.tools.insert(id.to_owned(), tool);
        Ok(PiUpdate::Progress)
    }

    fn tool_updated(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let id = tool_call_id(record);
        let description = self
            .tools
            .get(id)
            .map_or_else(|| tool_description(record), |tool| tool.description.clone());
        let item = self.tool_item(id, turn_epoch);
        chat.show_progress_line(&item, &format!("Updating {description}"));
        Ok(PiUpdate::Progress)
    }

    fn tool_ended(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let id = tool_call_id(record);
        let tool = self.tools.remove(id).unwrap_or_else(|| RunningTool {
            item: self.tool_item(id, turn_epoch),
            description: tool_description(record),
        });
        let failed = record.get("isError").and_then(Value::as_bool) == Some(true);
        let result = if failed { "failed" } else { "done" };
        chat.show_progress_line(&tool.item, &format!("{} {result}", tool.description));
        Ok(PiUpdate::Progress)
    }

    /// Some model services number the calls of every answer from the start, so
    /// the call's own identity is not enough to name its line.
    fn tool_item(&self, id: &str, turn_epoch: u64) -> String {
        self.item_id("tool", turn_epoch, &format!("{}-{id}", self.message))
    }

    fn show_retry(
        &self,
        text: &str,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let item = self.item_id("retry", turn_epoch, &self.retries.to_string());
        chat.show_progress_line(&item, text);
        Ok(PiUpdate::Progress)
    }

    fn show_compaction(
        &self,
        text: &str,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let item = self.item_id("compaction", turn_epoch, &self.compactions.to_string());
        chat.show_progress_line(&item, text);
        Ok(PiUpdate::Progress)
    }
}

/// The longest error text of Pi or its model service a transcript line quotes.
const MAX_ERROR_BYTES: usize = 600;

fn tool_call_id(record: &Value) -> &str {
    record
        .get("toolCallId")
        .and_then(Value::as_str)
        .unwrap_or("call")
}

fn count(record: &Value, name: &str) -> u64 {
    record.get(name).and_then(Value::as_u64).unwrap_or(1)
}

fn seconds(record: &Value) -> String {
    match count(record, "delayMs").div_ceil(1000) {
        1 => "1 second".to_owned(),
        seconds => format!("{seconds} seconds"),
    }
}

fn quoted(record: &Value, name: &str) -> String {
    let text = record.get(name).and_then(Value::as_str).unwrap_or_default();
    match one_line(text, MAX_ERROR_BYTES) {
        text if text.is_empty() => "no reason was given".to_owned(),
        text => text,
    }
}

/// `text` on one line, cut after `limit` bytes.
pub(super) fn one_line(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// A short, human-readable description of a Pi tool call, including the
/// bash command or file path instead of only the tool's name.
fn tool_description(record: &Value) -> String {
    let name = record
        .get("toolName")
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let args = record.get("args").cloned().unwrap_or(Value::Null);
    let path = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("filePath"))
        .and_then(Value::as_str);
    let detail = match name {
        "bash" => args
            .get("command")
            .and_then(Value::as_str)
            .map(|command| format!("bash: {command}")),
        "read" => path.map(|path| format!("read {path}")),
        "edit" => path.map(|path| format!("edit {path}")),
        "write" => path.map(|path| format!("write {path}")),
        _ => None,
    };
    let detail = detail.unwrap_or_else(|| {
        let rendered = args.to_string();
        format!("{name}: {rendered}")
    });
    let detail = detail.replace(['\n', '\r'], " ");
    const MAX_DETAILS: usize = 300;
    if detail.len() > MAX_DETAILS {
        let mut end = MAX_DETAILS - 3;
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &detail[..end])
    } else {
        detail
    }
}

#[cfg(test)]
mod tests {
    use super::{tool_description, PiStream, PiUpdate};
    use serde_json::json;

    #[test]
    fn bash_details_include_the_command() {
        let record = json!({
            "toolName": "bash",
            "args": {"command": "ls -la && cat Cargo.toml"},
        });
        assert_eq!(tool_description(&record), "bash: ls -la && cat Cargo.toml");
    }

    #[test]
    fn file_tools_include_the_path() {
        let read = json!({"toolName": "read", "args": {"path": "src/main.rs"}});
        assert_eq!(tool_description(&read), "read src/main.rs");
        let edit = json!({"toolName": "edit", "args": {"file_path": "src/lib.rs"}});
        assert_eq!(tool_description(&edit), "edit src/lib.rs");
        let write = json!({"toolName": "write", "args": {"path": "a.txt", "content": "secret"}});
        assert_eq!(tool_description(&write), "write a.txt");
    }

    #[test]
    fn other_tools_and_long_details_are_bounded() {
        let other = json!({"toolName": "web", "args": {"query": "x"}});
        assert_eq!(tool_description(&other), "web: {\"query\":\"x\"}");
        let long = json!({"toolName": "bash", "args": {"command": "x".repeat(400)}});
        assert!(tool_description(&long).len() <= 301);
    }

    #[test]
    fn separate_turns_create_separate_transcript_items() {
        use crate::{agents::model::ChatAgent, ConversationCore};
        use serde_json::json;

        let model = crate::agents::model::AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let mut chat = ConversationCore::new(ChatAgent::chosen(model));
        let mut stream = PiStream::default();
        let delta = |text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_delta",
                    "contentIndex": 0,
                    "delta": text,
                },
            })
        };
        stream.apply(&delta("first"), &mut chat, 1).unwrap();
        stream.apply(&delta("second"), &mut chat, 2).unwrap();

        assert_eq!(chat.messages.len(), 2);
        let first = chat.messages[0].item_id.as_deref().unwrap_or("");
        let second = chat.messages[1].item_id.as_deref().unwrap_or("");
        assert!(first.ends_with("-text-1-0"), "{first}");
        assert!(second.ends_with("-text-2-0"), "{second}");
        assert_ne!(first, second);
    }

    #[test]
    fn multiple_text_blocks_form_one_response_item() {
        use crate::{agents::model::ChatAgent, ConversationCore};
        use serde_json::json;

        let model = crate::agents::model::AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let mut chat = ConversationCore::new(ChatAgent::chosen(model));
        let mut stream = PiStream::default();
        let delta = |index: u64, text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_delta",
                    "contentIndex": index,
                    "delta": text,
                },
            })
        };
        let end = |index: u64, text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_end",
                    "contentIndex": index,
                    "content": text,
                },
            })
        };

        stream.apply(&delta(0, "No"), &mut chat, 1).unwrap();
        stream.apply(&end(0, "No"), &mut chat, 1).unwrap();
        stream
            .apply(&delta(1, " flake for arch_guest."), &mut chat, 1)
            .unwrap();
        stream
            .apply(&end(1, " flake for arch_guest."), &mut chat, 1)
            .unwrap();

        assert_eq!(chat.messages.len(), 1);
        assert_eq!(chat.messages[0].text, "No flake for arch_guest.");
        assert!(chat.messages[0]
            .item_id
            .as_deref()
            .is_some_and(|item| item.ends_with("-text-1-0")));
    }

    #[test]
    fn a_started_run_begins_the_turn_before_the_first_content() {
        use crate::ConversationCore;
        use serde_json::json;

        let mut chat = ConversationCore::new(crate::ChatAgent::Mixed);
        let mut stream = PiStream::default();
        for kind in ["agent_start", "turn_start"] {
            let update = stream.apply(&json!({"type": kind}), &mut chat, 0).unwrap();
            assert_eq!(update, PiUpdate::Began, "{kind} must begin the turn");
        }
        for kind in ["text_start", "thinking_start", "toolcall_start"] {
            let record = json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": kind, "contentIndex": 0},
            });
            let update = stream.apply(&record, &mut chat, 0).unwrap();
            assert_eq!(update, PiUpdate::Output, "{kind} is the model's answer");
        }
        assert!(chat.messages.is_empty(), "nothing is shown before content");
    }

    #[test]
    fn restarted_providers_do_not_reuse_transcript_items() {
        use crate::{agents::model::ChatAgent, ConversationCore};
        use serde_json::json;

        let model = crate::agents::model::AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let mut chat = ConversationCore::new(ChatAgent::chosen(model));
        let delta = |text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_delta",
                    "contentIndex": 0,
                    "delta": text,
                },
            })
        };

        PiStream::default()
            .apply(&delta("first"), &mut chat, 1)
            .unwrap();
        PiStream::default()
            .apply(&delta("second"), &mut chat, 1)
            .unwrap();

        assert_eq!(chat.messages.len(), 2);
        assert_ne!(chat.messages[0].item_id, chat.messages[1].item_id);
    }
}
