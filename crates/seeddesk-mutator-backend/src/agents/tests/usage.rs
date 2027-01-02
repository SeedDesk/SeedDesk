use super::helpers::*;
use super::*;

#[test]
fn model_access_refusals_require_the_selected_model_and_account_scope() {
    for model in [
        AgentModel::CodexSol,
        AgentModel::CodexAstra63,
        AgentModel::ClaudeOpus,
        AgentModel::GeminiNeon,
    ] {
        let id = model.id();
        let codex = format!("Error: The '{id}' model is not supported when using Codex with a ChatGPT account. (status failed)");
        assert_eq!(
            model_access_refusal(model, &codex),
            model.backend() == Some(Backend::Codex)
        );
        for reason in [
            format!("Your account does not have access to model '{id}'."),
            format!("Model {id} is not available for your account."),
            format!("Model {id} is not enabled for your organization. Contact support."),
            format!("The '{id}' model is not supported on your plan."),
        ] {
            assert!(model_access_refusal(model, &reason), "{reason}");
        }
        for reason in [
            format!("The '{id}' model is currently overloaded."),
            format!("The '{id}' model is not supported by this tool."),
            format!("Your account does not have access to model {id}-other."),
            format!("Your account does not have access to model {id}.other"),
            format!("Model {id} was not found."),
            format!("Model {id} does not support image input on your plan."),
            format!("Model {id} is not available for your account settings page."),
            "403 Forbidden".into(),
            "The 'other' model is not supported when using Codex with a ChatGPT account.".into(),
            "Please sign in to your account.".into(),
        ] {
            assert!(!model_access_refusal(model, &reason), "{reason}");
        }
    }
}

#[test]
fn model_capacity_retry_ladder_remains_quadratic_and_bounded() {
    assert_eq!(
        (1..=8)
            .map(|attempts| model_capacity_retry_delay(attempts).as_secs())
            .collect::<Vec<_>>(),
        [5, 20, 45, 80, 125, 180, 245, 300]
    );
    assert_eq!(
        model_capacity_retry_delay(u32::MAX),
        MODEL_CAPACITY_RETRY_MAX
    );
}

#[test]
fn codex_http_retry_exhaustion_waits_and_retries_without_stopping_the_chat() {
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let detail = "exceeded retry limit, last status: 429 Too Many Requests";

    // The app server can refuse turn/start directly or end an accepted turn.
    // Both terminal shapes must retain the conversation and its retry clock.
    for request_refused in [false, true] {
        let mut client = CodexClient::resumed_test_client("root");
        let mut chat = chosen_chat(AgentModel::CodexSol);
        for (index, seconds) in [5, 20, 45, 80, 125, 180, 245, 300, 300, 300]
            .into_iter()
            .enumerate()
        {
            let epoch = u64::try_from(index + 1).unwrap();
            let turn_id = format!("turn-{epoch}");
            client.turn_active = true;
            client.turn_id = Some(turn_id.clone());
            client.turn_request_id = request_refused.then_some(100 + epoch);
            chat.status = ChatStatus::Waiting;
            let message = if request_refused {
                json!({"id": 100 + epoch, "error": {"message": detail}})
            } else {
                codex_turn_completed("root", Some(&turn_id), "failed", Some(detail))
            };
            client.handle_message(message, &mut chat, 1, epoch).unwrap();

            assert_eq!(chat.status, ChatStatus::CapacityLimited);
            assert!(chat.status.waits_for_provider());
            assert!(!client.turn_active);
            assert_eq!(client.thread_id.as_deref(), Some("root"));
            let wait = chat
                .usage_limit
                .expect("the failed request is retried automatically");
            assert_eq!(wait.capacity_attempts(), u32::try_from(epoch).unwrap());
            assert!(!crate::account_handover_wait(wait));
            assert_eq!(retained_usage_limit_wait(&chat.messages), Some(wait));
            assert!(chat
                .messages
                .last()
                .unwrap()
                .text
                .contains("Trying again in"));

            let delay = Duration::from_secs(seconds);
            clock.advance(delay - Duration::from_millis(1));
            assert!(!usage_limit_has_capacity(
                wait,
                &Default::default(),
                now_unix_ms()
            ));
            clock.advance(Duration::from_millis(1));
            assert!(usage_limit_has_capacity(
                wait,
                &Default::default(),
                now_unix_ms()
            ));
            // Opening the automatic retry resolves this wait without resetting
            // the ladder. Only a completed answer starts it over.
            assert!(chat.end_usage_limit("This chat is trying the provider again.".to_owned()));
        }
        client.turn_active = true;
        client.turn_id = Some("success".to_owned());
        client
            .handle_message(
                codex_turn_completed("root", Some("success"), "completed", None),
                &mut chat,
                1,
                11,
            )
            .unwrap();
        assert_eq!(chat.status, ChatStatus::Ready);
        assert!(chat.usage_limit.is_none());
        assert_eq!(chat.capacity_refusals, 0);
    }
}

#[test]
fn an_explicit_usage_limit_keeps_its_own_reset_despite_http_429() {
    let chat = chosen_chat(AgentModel::CodexSol);
    for (message, detail, expected) in [
        (
            json!({"params": {"turn": {"error": {"codexErrorInfo": "usageLimitExceeded"}}}}),
            "429 Too Many Requests",
            UsageLimitWindowKind::Account,
        ),
        (
            json!({}),
            "429 Too Many Requests: you've hit your weekly limit",
            UsageLimitWindowKind::Weekly,
        ),
    ] {
        assert_eq!(
            chat.provider_wait_window(codex_usage_limit_window(&message, detail), detail),
            Some(expected),
        );
    }
    assert_eq!(chat.provider_wait_window(None, "401 Unauthorized"), None);
    assert_eq!(chat.provider_wait_window(None, "request rejected"), None);
}

#[test]
fn transient_provider_errors_retry_for_all_providers_without_false_positives() {
    let chat = chosen_chat(AgentModel::ClaudeOpus);
    for transient in [
        "There was a network issue connecting to the server, please try again.",
        "API Error: Unable to connect to API (ECONNRESET)",
        "API Error: 500 Internal Server Error",
        "API Error: 529 upstream failure",
        "INTERNAL (code 500): Internal error encountered.",
        "UNAVAILABLE (code 503): Service temporarily unavailable.",
        "DEADLINE_EXCEEDED (code 504): Request timed out.",
        "NOT_FOUND (code 404): Requested entity was not found.",
        "stream disconnected before completion: An error occurred while processing your request. (status failed)",
        "502 Bad Gateway",
        "terminated: other side closed (UND_ERR_SOCKET)",
    ] {
        assert_eq!(
            chat.provider_wait_window(None, transient),
            Some(UsageLimitWindowKind::TransientError { attempts: 1 }),
            "{transient}"
        );
    }

    // Explicit usage limits and capacity refusals keep their own wait kinds.
    assert_eq!(
        chat.provider_wait_window(
            Some(UsageLimitWindowKind::Account),
            "There was a network issue connecting to the server"
        ),
        Some(UsageLimitWindowKind::Account)
    );
    assert_eq!(
        chat.provider_wait_window(None, "The model is currently overloaded. Please try again."),
        Some(UsageLimitWindowKind::ModelCapacity { attempts: 1 })
    );

    // Non-transient refusals — even when they mention retrying or a 4xx code —
    // must never enter an automatic retry wait.
    for non_transient in [
        "401 Unauthorized",
        "400 Bad Request: invalid_request_error",
        "NOT_FOUND (code 404): Model not found.",
        "Prompt is too long",
        "This content was flagged for possible cybersecurity risk. If this seems wrong, try rephrasing your request.",
        "Please re-authenticate with your hardware key and try your request again.",
        "request rejected",
    ] {
        assert_eq!(
            chat.provider_wait_window(None, non_transient),
            None,
            "{non_transient}"
        );
    }

    // Codex stream disconnect enters TransientError without marking accounts.
    let mut codex = CodexClient::resumed_test_client("root");
    let mut codex_chat = chosen_chat(AgentModel::CodexSol);
    codex.turn_active = true;
    codex.turn_id = Some("turn-1".to_owned());
    codex_chat.status = ChatStatus::Streaming;
    codex
        .handle_message(
            codex_turn_completed(
                "root",
                Some("turn-1"),
                "failed",
                Some("stream disconnected before completion: An error occurred while processing your request."),
            ),
            &mut codex_chat,
            1,
            1,
        )
        .unwrap();
    assert_eq!(codex_chat.status, ChatStatus::TransientError);
    let wait = codex_chat
        .usage_limit
        .expect("Codex stream disconnect opens a transient retry wait");
    assert_eq!(
        wait.window,
        UsageLimitWindowKind::TransientError { attempts: 1 }
    );
    assert!(!crate::account_handover_wait(wait));
    assert!(codex_chat
        .messages
        .last()
        .is_some_and(|message| message.text.contains("Trying again in 5 seconds.")));
}
