//! Replays shortened recordings of a real Pi against the client. Every record
//! is one Pi wrote, without its token counts, timestamps and system prompt.

use super::helpers::*;
use super::*;

const PROMPT_STARTED: &str = r#"{"id":"seeddesk-4","type":"response","command":"prompt","success":true,"data":{"disposition":"started"}}"#;

/// The model service refused the key.
const WRONG_KEY: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"user","content":[{"type":"text","text":"Hello"}]}}
{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"Hello"}]}}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"401: {\"message\":\"Invalid API key\",\"type\":\"auth\"}"}}
{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"401: {\"message\":\"Invalid API key\",\"type\":\"auth\"}"}}
{"type":"turn_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"401: {\"message\":\"Invalid API key\",\"type\":\"auth\"}"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":false}
"#;

/// A failed call and the start of the pause before the next one.
const FIRST_FAILURE: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"500: {\"message\":\"Internal Server Error\"}"}}
{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"500: {\"message\":\"Internal Server Error\"}"}}
{"type":"turn_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"500: {\"message\":\"Internal Server Error\"}"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":true}
{"type":"auto_retry_start","attempt":1,"maxAttempts":3,"delayMs":2000,"errorMessage":"500: {\"message\":\"Internal Server Error\"}"}
"#;

const LAST_FAILURE: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"500: {\"message\":\"Internal Server Error\"}"}}
{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"500: {\"message\":\"Internal Server Error\"}"}}
{"type":"turn_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"500: {\"message\":\"Internal Server Error\"}"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"auto_retry_end","success":false,"attempt":3,"finalError":"500: {\"message\":\"Internal Server Error\"}"}
{"type":"agent_settled","aborted":false}
"#;

const RECOVERED: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Recovered answer."}}
{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"Recovered answer."}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Recovered answer."}],"stopReason":"stop"}}
{"type":"auto_retry_end","success":true,"attempt":1}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Recovered answer."}],"stopReason":"stop"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":false}
"#;

/// Three model answers with a tool call after the first two.
const TOOL_ROUNDS: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Let me look."}}
{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","contentIndex":1,"id":"call_1","toolName":"bash"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"Let me look."}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Let me look."},{"type":"toolCall","id":"call_1","name":"bash","arguments":{"command":"echo one; echo two"}}],"stopReason":"toolUse"}}
{"type":"tool_execution_start","toolCallId":"call_1","toolName":"bash","args":{"command":"echo one; echo two"}}
{"type":"tool_execution_update","toolCallId":"call_1","toolName":"bash","args":{"command":"echo one; echo two"},"partialResult":{"content":[{"type":"text","text":"one\n"}],"details":{}}}
{"type":"tool_execution_end","toolCallId":"call_1","toolName":"bash","isError":false}
{"type":"message_end","message":{"role":"toolResult","toolCallId":"call_1","toolName":"bash","content":[{"type":"text","text":"one\ntwo\n"}],"isError":false}}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Let me look."}],"stopReason":"toolUse"},"toolResults":[]}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Now a second check."}}
{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"Now a second check."}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Now a second check."},{"type":"toolCall","id":"call_2","name":"bash","arguments":{"command":"echo three; false"}}],"stopReason":"toolUse"}}
{"type":"tool_execution_start","toolCallId":"call_2","toolName":"bash","args":{"command":"echo three; false"}}
{"type":"tool_execution_end","toolCallId":"call_2","toolName":"bash","isError":true}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Now a second check."}],"stopReason":"toolUse"},"toolResults":[]}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"All done: final answer."}}
{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"All done: final answer."}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"All done: final answer."}],"stopReason":"stop"}}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"All done: final answer."}],"stopReason":"stop"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":false}
"#;

const REASONING: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"thinking_start","contentIndex":0}}
{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"The user greets me. "}}
{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"I should greet back."}}
{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":1}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"Hello!"}}
{"type":"message_update","assistantMessageEvent":{"type":"thinking_end","contentIndex":0,"content":"The user greets me. I should greet back."}}
{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":1,"content":"Hello!"}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":"The user greets me. I should greet back.","thinkingSignature":"reasoning_content"},{"type":"text","text":"Hello!"}],"stopReason":"stop"}}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Hello!"}],"stopReason":"stop"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":false}
"#;

/// No model is configured, so Pi refuses the message before any run.
const NO_MODELS: &str = r#"{"id":"seeddesk-4","type":"response","command":"prompt","success":false,"error":"No API key found for the selected model.\n\nUse /login to log into a provider via OAuth or API key. See:\n  /mnt/pi/node_modules/@earendil-works/pi-coding-agent/docs/providers.md\n  /mnt/pi/node_modules/@earendil-works/pi-coding-agent/docs/models.md"}"#;

const STOPPED_WHILE_ANSWERING: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Begin "}}
{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"Begin "}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Begin "}],"stopReason":"aborted","errorMessage":"Request was aborted"}}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Begin "}],"stopReason":"aborted","errorMessage":"Request was aborted"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":true}
"#;

const STOPPED_IN_A_TOOL: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Running it."}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Running it."},{"type":"toolCall","id":"call_1","name":"bash","arguments":{"command":"sleep infinity"}}],"stopReason":"toolUse"}}
{"type":"tool_execution_start","toolCallId":"call_1","toolName":"bash","args":{"command":"sleep infinity"}}
{"type":"tool_execution_end","toolCallId":"call_1","toolName":"bash","isError":true}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Running it."}],"stopReason":"toolUse"},"toolResults":[]}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"aborted","errorMessage":"This operation was aborted"}}
{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"aborted","errorMessage":"This operation was aborted"}}
{"type":"turn_end","message":{"role":"assistant","content":[],"stopReason":"aborted","errorMessage":"This operation was aborted"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"agent_settled","aborted":true}
"#;

/// The answer is complete, and Pi compacts the conversation before it settles.
const COMPACTED_AFTER_THE_ANSWER: &str = r#"
{"type":"agent_start"}
{"type":"turn_start"}
{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Answer 1."}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Answer 1."}],"stopReason":"stop"}}
{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Answer 1."}],"stopReason":"stop"},"toolResults":[]}
{"type":"agent_end","messages":[],"willRetry":false}
{"type":"compaction_start","reason":"threshold"}
{"type":"compaction_end","reason":"threshold","result":{"summary":"No prior history."},"aborted":false,"willRetry":false}
{"type":"agent_settled","aborted":false}
"#;

fn pi_model() -> AgentModel {
    AgentModel::ALL
        .into_iter()
        .find(|model| model.backend() == Some(Backend::Pi))
        .expect("a Pi model is offered")
}

fn records(recording: &str) -> Vec<Value> {
    recording
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

struct Replay {
    client: PiClient,
    chat: ConversationCore,
}

impl Replay {
    /// A client that has just sent a message, under the identity the
    /// recordings answer.
    fn with_message_sent() -> Self {
        let model = pi_model();
        let process = AgentProcess::start(Command::new("/bin/cat"), Backend::Pi).unwrap();
        let mut replay = Self {
            client: PiClient::test_pi_client(process, model),
            chat: chosen_chat(model),
        };
        replay.send_message();
        replay
    }

    fn send_message(&mut self) {
        self.client.submit("Hello", 1).unwrap();
        self.client.prompt_request_id = Some("seeddesk-4".to_owned());
        self.chat.status = ChatStatus::Waiting;
    }

    #[track_caller]
    fn record(&mut self, record: Value) {
        self.client
            .handle_message(record, &mut self.chat, 7, 1)
            .unwrap();
    }

    /// Replays `recording`, in which the turn lasts until its last record.
    #[track_caller]
    fn play_to_the_end(&mut self, recording: &str) {
        let records = records(recording);
        let last = records.len() - 1;
        for (index, record) in records.into_iter().enumerate() {
            let shown = record.to_string();
            self.record(record);
            assert_eq!(self.client.turn_active, index < last, "{shown}");
        }
    }

    #[track_caller]
    fn play_without_ending(&mut self, recording: &str) {
        for record in records(recording) {
            let shown = record.to_string();
            self.record(record);
            assert!(self.client.turn_active, "{shown}");
        }
    }

    /// Every shown line, progress lines marked by a leading `~ `.
    fn shown(&self) -> Vec<String> {
        self.chat
            .messages
            .iter()
            .map(|message| {
                if is_progress_line(message) {
                    format!("~ {}", message.text)
                } else {
                    message.text.clone()
                }
            })
            .collect()
    }
}

#[test]
fn tool_rounds_are_one_turn_whose_answers_stay_apart() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_to_the_end(TOOL_ROUNDS);
    assert_eq!(
        replay.shown(),
        [
            "Let me look.",
            "~ bash: echo one; echo two done",
            "Now a second check.",
            "~ bash: echo three; false failed",
            "All done: final answer.",
        ]
    );
    assert_eq!(replay.chat.completed_turns, 1);
    assert_eq!(replay.chat.status, ChatStatus::Ready);
}

#[test]
fn thinking_streams_into_its_progress_line_with_each_piece() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    let mut seen_deltas = 0;
    for record in records(REASONING) {
        let thinking_delta = record
            .pointer("/assistantMessageEvent/type")
            .and_then(Value::as_str)
            == Some("thinking_delta");
        replay.record(record);
        if thinking_delta {
            seen_deltas += 1;
            let expected = match seen_deltas {
                1 => "~ The user greets me.",
                2 => "~ The user greets me. I should greet back.",
                other => panic!("unexpected thinking delta {other}"),
            };
            assert_eq!(replay.shown(), [expected], "delta {seen_deltas}");
        }
    }
    assert_eq!(
        replay.shown(),
        ["~ The user greets me. I should greet back.", "Hello!"]
    );
}

#[test]
fn a_running_tool_line_updates_while_the_tool_works() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    for record in records(TOOL_ROUNDS) {
        let kind = record["type"].as_str().unwrap().to_owned();
        replay.record(record);
        if kind == "tool_execution_start"
            && replay
                .shown()
                .last()
                .is_some_and(|line| line.contains("echo one"))
        {
            assert_eq!(
                replay.shown().last().unwrap(),
                "~ Running bash: echo one; echo two"
            );
        }
        if kind == "tool_execution_update"
            && replay
                .shown()
                .last()
                .is_some_and(|line| line.contains("echo one"))
        {
            assert_eq!(
                replay.shown().last().unwrap(),
                "~ Updating bash: echo one; echo two"
            );
        }
    }
}

#[test]
fn a_call_identity_used_again_keeps_the_earlier_tool_line() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_to_the_end(&TOOL_ROUNDS.replace("call_2", "call_1"));
    assert_eq!(
        replay
            .shown()
            .iter()
            .filter(|line| line.starts_with("~ bash"))
            .count(),
        2
    );
}

#[test]
fn a_running_tool_explains_silence_until_it_ends() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    for record in records(TOOL_ROUNDS) {
        let kind = record["type"].as_str().unwrap().to_owned();
        replay.record(record);
        match kind.as_str() {
            "tool_execution_start" | "tool_execution_update" => {
                assert!(replay.client.stream.awaits_tool_results());
            }
            _ => assert!(!replay.client.stream.awaits_tool_results(), "{kind}"),
        }
    }
}

#[test]
fn a_refused_key_is_shown_with_what_to_do() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_to_the_end(WRONG_KEY);
    let shown = replay.shown();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].starts_with("Error: "), "{shown:?}");
    assert!(shown[0].contains("Invalid API key"), "{shown:?}");
    assert!(shown[0].contains("~/.pi/agent"), "{shown:?}");
    assert_eq!(replay.chat.status, ChatStatus::Ready);
    assert_eq!(replay.chat.completed_turns, 0);
    assert!(replay.chat.usage_limit.is_none());
}

#[test]
fn a_service_that_stays_down_opens_a_wait_only_after_pi_gave_up() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_without_ending(FIRST_FAILURE);
    assert_eq!(
        replay.shown(),
        [
            "~ The model service did not answer. Pi tries again in 2 seconds (attempt 1 of 3): \
             500: {\"message\":\"Internal Server Error\"}"
        ]
    );
    assert!(replay.chat.usage_limit.is_none());
    replay.play_to_the_end(LAST_FAILURE);
    let shown = replay.shown();
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert_eq!(shown[0], "~ Pi stopped trying again after 3 attempts.");
    assert!(shown[1].contains("Internal Server Error"), "{shown:?}");
    assert!(shown[1].contains("Trying again in"), "{shown:?}");
    assert_eq!(replay.chat.status, ChatStatus::TransientError);

    // The next attempt ends the wait with the model's own words, and with
    // nothing that comes before them.
    replay.send_message();
    replay.record(records(PROMPT_STARTED).remove(0));
    for record in records(FIRST_FAILURE) {
        replay.record(record);
        assert!(replay.chat.usage_limit.is_some());
    }
    replay.play_to_the_end(RECOVERED);
    assert!(replay.chat.usage_limit.is_none());
    assert_eq!(replay.chat.status, ChatStatus::Ready);
}

#[test]
fn a_recovered_call_completes_the_turn_the_failure_began() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_without_ending(FIRST_FAILURE);
    replay.play_to_the_end(RECOVERED);
    assert_eq!(
        replay.shown(),
        [
            "~ The model service answered again after 1 attempt.",
            "Recovered answer."
        ]
    );
    assert_eq!(replay.chat.completed_turns, 1);
    assert_eq!(replay.chat.status, ChatStatus::Ready);
}

#[test]
fn thinking_is_one_progress_line_above_its_answer() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_to_the_end(REASONING);
    assert_eq!(
        replay.shown(),
        ["~ The user greets me. I should greet back.", "Hello!"]
    );
}

#[test]
fn a_refused_message_shows_pis_reason_and_not_its_terminal_commands() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(NO_MODELS).remove(0));
    let shown = replay.shown();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(
        shown[0].starts_with(
            "Error: Pi did not accept this message: No API key found for the selected model. "
        ),
        "{shown:?}"
    );
    assert!(shown[0].contains("~/.pi/agent"), "{shown:?}");
    assert!(!shown[0].contains("/login"), "{shown:?}");
    assert!(!replay.client.turn_active);
    assert_eq!(replay.chat.status, ChatStatus::Ready);
}

#[test]
fn a_stopped_run_is_neither_an_answer_nor_a_failure() {
    for (recording, first) in [
        (STOPPED_WHILE_ANSWERING, "Begin "),
        (STOPPED_IN_A_TOOL, "Running it."),
    ] {
        let mut replay = Replay::with_message_sent();
        replay.record(records(PROMPT_STARTED).remove(0));
        replay.play_to_the_end(recording);
        let shown = replay.shown();
        assert_eq!(shown[0], first);
        assert_eq!(
            shown.last().unwrap(),
            "~ Pi stopped before this answer was finished."
        );
        assert!(!shown.iter().any(|line| line.starts_with("Error")));
        assert_eq!(replay.chat.completed_turns, 0);
        assert_eq!(replay.chat.status, ChatStatus::Ready);

        // The next message starts afresh.
        replay.send_message();
        replay.record(records(PROMPT_STARTED).remove(0));
        replay.play_to_the_end(RECOVERED);
        assert_eq!(replay.chat.completed_turns, 1);
    }
}

#[test]
fn a_run_stopped_in_a_retry_pause_is_stopped_and_not_failed() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_without_ending(FIRST_FAILURE);
    replay.record(json!({"type": "agent_settled", "aborted": true}));
    assert!(!replay.client.turn_active);
    assert!(replay.chat.usage_limit.is_none());
    assert!(!replay.shown().iter().any(|line| line.starts_with("Error")));
}

#[test]
fn compaction_keeps_the_turn_open_and_is_one_line() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_to_the_end(COMPACTED_AFTER_THE_ANSWER);
    assert_eq!(
        replay.shown(),
        [
            "Answer 1.",
            "~ Pi summarized the earlier conversation to make room for more work. The Mutator \
             transcript is unchanged."
        ]
    );
    assert_eq!(replay.chat.completed_turns, 1);
}

#[test]
fn an_answer_cut_off_at_the_output_limit_says_so() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_to_the_end(
        &COMPACTED_AFTER_THE_ANSWER.replace("\"stopReason\":\"stop\"", "\"stopReason\":\"length\""),
    );
    let shown = replay.shown();
    assert_eq!(shown[0], "Answer 1.");
    assert!(
        shown.last().unwrap().starts_with("This answer was cut off"),
        "{shown:?}"
    );
    assert_eq!(replay.chat.completed_turns, 1);
}

#[test]
fn a_run_without_any_model_answer_is_a_failure() {
    let mut replay = Replay::with_message_sent();
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.record(json!({"type": "agent_start"}));
    replay.record(json!({"type": "agent_settled", "aborted": false}));
    assert!(!replay.client.turn_active);
    assert!(replay.shown()[0].starts_with("Error: "));
    assert_eq!(replay.chat.completed_turns, 0);
}

#[test]
fn a_message_pi_handles_itself_ends_the_turn_unless_a_run_started() {
    let handled = json!({
        "id": "seeddesk-4",
        "type": "response",
        "command": "prompt",
        "success": true,
        "data": {"disposition": "handled"},
    });
    let mut replay = Replay::with_message_sent();
    replay.record(handled.clone());
    assert!(!replay.client.turn_active);
    assert_eq!(replay.chat.status, ChatStatus::Ready);
    assert_eq!(replay.shown().len(), 1);

    let mut replay = Replay::with_message_sent();
    replay.record(json!({"type": "agent_start"}));
    replay.record(handled);
    assert!(replay.client.turn_active, "the started run ends the turn");
    replay.play_to_the_end(RECOVERED);
    assert_eq!(replay.chat.completed_turns, 1);
}

/// A steer Pi takes up after it settled starts a run of its own. A message sent
/// before that run's end was noticed must not end with it.
#[test]
fn an_earlier_runs_end_does_not_end_the_turn_of_an_unanswered_message() {
    let mut replay = Replay::with_message_sent();
    for record in records(RECOVERED) {
        replay.record(record);
    }
    assert!(replay.client.turn_active);
    assert_eq!(replay.chat.completed_turns, 0);
    replay.record(records(PROMPT_STARTED).remove(0));
    replay.play_to_the_end(TOOL_ROUNDS);
    assert_eq!(replay.chat.completed_turns, 1);
}

#[test]
fn only_work_on_the_turn_counts_as_activity() {
    let replay = Replay::with_message_sent();
    let client = AgentClient::Pi(replay.client);
    for recording in [WRONG_KEY, FIRST_FAILURE] {
        for record in records(recording) {
            let ends = record["type"] == "agent_settled";
            assert_eq!(client.is_turn_activity(&record), ends, "{record}");
            assert_eq!(client.is_terminal_turn_message(&record), ends, "{record}");
        }
    }
    for record in records(PROMPT_STARTED).iter().chain(&records(NO_MODELS)) {
        assert!(!client.is_turn_activity(record), "{record}");
    }
    for recording in [TOOL_ROUNDS, REASONING, COMPACTED_AFTER_THE_ANSWER] {
        for record in records(recording) {
            let kind = record["type"].as_str().unwrap();
            let expected = match kind {
                "message_end" => record["message"]["role"] == "assistant",
                "agent_start" | "turn_start" | "message_start" | "turn_end" | "agent_end" => false,
                _ => true,
            };
            assert_eq!(client.is_turn_activity(&record), expected, "{record}");
        }
    }
}

#[test]
fn every_message_carries_its_send_time_and_may_join_a_run() {
    let mut replay = Replay::with_message_sent();
    replay.client.steer("/compact").unwrap();
    for expected in ["Hello", "/compact"] {
        let sent = loop {
            let event = replay
                .client
                .process
                .events
                .recv_timeout(TEST_LOADED_PROCESS_DEADLINE)
                .unwrap();
            if let AgentEvent::Message { bytes, .. } = event {
                break serde_json::from_slice::<Value>(&bytes).unwrap();
            }
        };
        assert_eq!(sent["type"], "prompt");
        assert_eq!(sent["streamingBehavior"], "steer");
        let message = sent["message"].as_str().unwrap();
        assert!(message.starts_with("[Sent "), "{message}");
        assert!(message.ends_with(&format!("]\n\n{expected}")), "{message}");
    }
}

#[test]
fn a_dialog_is_cancelled_and_a_notice_is_not_answered() {
    let mut replay = Replay::with_message_sent();
    replay.record(json!({
        "type": "extension_ui_request", "id": "uuid-5", "method": "notify", "message": "Hi",
    }));
    replay.record(json!({
        "type": "extension_ui_request", "id": "uuid-2", "method": "confirm", "title": "Clear?",
        "message": "All messages will be lost.",
    }));
    let mut written = Vec::new();
    while written.len() < 2 {
        let event = replay
            .client
            .process
            .events
            .recv_timeout(TEST_LOADED_PROCESS_DEADLINE)
            .unwrap();
        if let AgentEvent::Message { bytes, .. } = event {
            written.push(serde_json::from_slice::<Value>(&bytes).unwrap());
        }
    }
    assert_eq!(
        written[1],
        json!({"type": "extension_ui_response", "id": "uuid-2", "cancelled": true})
    );
    assert!(replay.shown().is_empty());
}

#[test]
fn an_oversized_repetition_is_skipped_and_every_other_oversized_record_refused() {
    let repetition = format!(
        "{{\"type\":\"agent_end\",\"messages\":[\"{}\"]}}\n",
        "x".repeat(300)
    );
    let settled = "{\"type\":\"agent_settled\",\"aborted\":false}\n";
    let read = |text: String, backend: Backend| {
        let mut reader = std::io::BufReader::with_capacity(16, std::io::Cursor::new(text));
        let mut line = Vec::new();
        read_bounded_agent_line_reserved(&mut reader, &mut line, 128, backend)
            .map(|reservation| (reservation.is_some(), line))
    };
    assert_eq!(
        read(format!("{repetition}{settled}"), Backend::Pi).unwrap(),
        (true, settled.as_bytes().to_vec())
    );
    assert!(read(format!("{repetition}{settled}"), Backend::Claude).is_err());
    let other = repetition.replace("agent_end", "turn_end");
    assert!(read(format!("{other}{settled}"), Backend::Pi).is_err());
    // A repetition cut off by the end of the stream is no complete record.
    assert!(read(repetition.trim_end().to_owned(), Backend::Pi).is_err());
}
