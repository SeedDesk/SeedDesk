//! Whole conversations with Pi on real chat hosts and the Pi double
//! (`tests/vm/fake_pi.py`), which sends what a real Pi was recorded sending.
//! A word in the message chooses what Pi's model does, and a test that looks
//! into a running turn holds the double there (`HostedChats::hold_pi`).

use super::hosted::{
    await_submission, projection, question_book, runs, say_in_chat, select, send_and_await,
};
use super::*;
use crate::frontend::headless::hosted::set_session;
use crate::frontend::headless::{newest_exchanged, HeadlessMutator, ProviderDoubles};
use crate::{CoordinatorSetter, CoordinatorSetting};

/// What the double answers to a message that asks for nothing in particular.
const PLAIN_ANSWER: &str = "Hello from fake Pi";
const STEP: Duration = Duration::from_millis(500);

fn pi_model() -> AgentModel {
    AgentModel::first_offered(Backend::Pi)
}

fn open_pi_window() -> HeadlessMutator {
    let (temporary, repository) = test_repository_with_providers();
    HeadlessMutator::open_hosted_with(temporary, repository, &[Backend::Pi])
}

fn open_picker(headless: &mut HeadlessMutator) {
    headless.focus();
    headless.click_area(crate::new_chat_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
}

/// Create the chat the open picker offers for Pi.
fn create_pi_chat(headless: &mut HeadlessMutator) -> (usize, String) {
    let tile = headless
        .mutator
        .picker_layout()
        .options
        .into_iter()
        .find(|(choice, _)| *choice == PickerChoice::Single(pi_model()))
        .expect("the picker offers Pi")
        .1;
    // The tile's upper part chooses Pi; its lower part is the model field.
    headless.click((f64::from(tile.x + tile.width / 2), f64::from(tile.y + 10)));
    headless.run_until("the new Pi chat to be created", |headless| {
        headless.mutator.active_chat.is_some_and(|index| {
            !headless.mutator.chats[index].shared.liveness.is_settling()
                && headless.mutator.workers.filesystem.is_idle()
        })
    });
    let index = headless.mutator.active_chat.expect("the Pi chat is open");
    let entry = &headless.mutator.chats[index];
    assert_eq!(entry.chat.agent, ChatAgent::chosen(pi_model()));
    (index, entry.identity().to_owned())
}

fn new_pi_chat(headless: &mut HeadlessMutator) -> (usize, String) {
    open_picker(headless);
    create_pi_chat(headless)
}

/// Write a new chat's first message, which one press prepares and the next
/// one sends.
fn prepare_opening(headless: &mut HeadlessMutator, text: &str) {
    headless.type_text(text);
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
}

fn send_opening(headless: &mut HeadlessMutator, text: &str) {
    prepare_opening(headless, text);
    headless.press_key(Keysym::Return, None);
}

fn press_settings(headless: &mut HeadlessMutator) {
    // A narrow header keeps Settings in the panel its compact control opens.
    if let Some(toggle) = headless.mutator.header_toggle_area_now() {
        if !headless.mutator.header_panel_shown() {
            headless.click_area(toggle);
        }
    }
    let (width, height) = (
        i32::try_from(headless.mutator.width).unwrap(),
        i32::try_from(headless.mutator.height).unwrap(),
    );
    let settings = headless
        .mutator
        .widget_target_geometry(ClickTarget::ChatSettings, (0.0, 0.0), width, height)
        .2;
    headless.click_area(settings);
    headless.settle_filesystem();
}

fn answers(headless: &HeadlessMutator, identity: &str) -> Vec<String> {
    texts_of(headless, identity, Speaker::Agent)
}

/// What the Mutator itself wrote into the chat, progress lines included.
fn notes(headless: &HeadlessMutator, identity: &str) -> Vec<String> {
    texts_of(headless, identity, Speaker::System)
}

fn failures(headless: &HeadlessMutator, identity: &str) -> Vec<String> {
    let mut notes = notes(headless, identity);
    notes.retain(|text| text.starts_with("Error: "));
    notes
}

fn texts_of(headless: &HeadlessMutator, identity: &str, wanted: Speaker) -> Vec<String> {
    projection(headless, identity)
        .into_iter()
        .filter(|(speaker, _)| *speaker == wanted)
        .map(|(_, text)| text)
        .collect()
}

/// How many turns the chat hosts took for finished.
fn finished_turns(headless: &HeadlessMutator) -> usize {
    headless
        .hosted()
        .host_diagnostics()
        .matches("mutator_turn_completed ")
        .count()
}

/// The records of `kind` the double wrote down, oldest first.
fn pi_records(headless: &HeadlessMutator, kind: &str) -> Vec<serde_json::Value> {
    headless
        .hosted()
        .provider_input_log_of(Backend::Pi)
        .split_inclusive('\n')
        // The double may be in the middle of writing the last one.
        .filter(|line| line.ends_with('\n'))
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a whole record"))
        .filter(|record| record["type"] == kind)
        .collect()
}

/// Wait until the turn is over and `answer` is the last thing said in it.
fn await_answer(headless: &mut HeadlessMutator, index: usize, identity: &str, answer: &str) {
    await_submission(
        headless,
        identity,
        "Pi's answer and the end of its turn",
        |headless| {
            newest_exchanged(&projection(headless, identity))
                == Some(&(Speaker::Agent, answer.to_owned()))
                && !headless.mutator.chats[index].agent_is_running()
        },
    );
}

/// Every model round ends with a record of its own. The turn is over only when
/// Pi says so, and a later round must not take an earlier one's text away.
#[test]
fn two_tool_rounds_stay_one_running_turn_and_keep_every_text() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (index, identity) = new_pi_chat(&mut headless);
    let mut second_tool = headless.hosted().hold_pi("tool-2");
    send_opening(&mut headless, "PI_TOOL_ROUNDS");
    second_tool.wait(&mut headless, &identity);
    headless.run_until("the second round's text", |headless| {
        answers(headless, &identity) == ["Let me look.", "Now a second check."]
    });
    assert_eq!(
        finished_turns(&headless),
        0,
        "the end of the first round was taken for the end of the turn"
    );
    headless.run_until("the window to show the turn running", |headless| {
        headless.mutator.chats[index].agent_is_running()
    });

    second_tool.release();
    await_answer(&mut headless, index, &identity, "All done: final answer.");
    assert_eq!(
        answers(&headless, &identity),
        [
            "Let me look.",
            "Now a second check.",
            "All done: final answer."
        ]
    );
    assert_eq!(finished_turns(&headless), 1);
    // The second command failed, which is for the model to deal with.
    assert!(failures(&headless, &identity).is_empty());
}

#[test]
fn a_refusal_of_the_model_service_is_shown_and_is_no_answer() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (_, identity) = new_pi_chat(&mut headless);
    send_opening(&mut headless, "PI_WRONG_KEY");
    await_submission(
        &mut headless,
        &identity,
        "the wrong key to be reported",
        |headless| !failures(headless, &identity).is_empty(),
    );
    let failures = failures(&headless, &identity);
    assert!(
        failures.len() == 1 && failures[0].contains("Invalid API key"),
        "{failures:?}"
    );
    assert!(answers(&headless, &identity).is_empty());
    assert_eq!(finished_turns(&headless), 0);
}

/// Pi asks a server that is down three more times. The person is told once,
/// when it has given up.
#[test]
fn a_server_that_stays_down_is_reported_once_after_the_last_attempt() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (_, identity) = new_pi_chat(&mut headless);
    let mut last_pause = headless.hosted().hold_pi("retry-3");
    send_opening(&mut headless, "PI_SERVER_DOWN");
    last_pause.wait(&mut headless, &identity);
    assert!(
        failures(&headless, &identity).is_empty(),
        "an attempt Pi repeats was reported as the end"
    );
    last_pause.release();
    await_submission(
        &mut headless,
        &identity,
        "the server to be reported as down",
        |headless| !failures(headless, &identity).is_empty(),
    );
    let failures = failures(&headless, &identity);
    assert!(
        failures.len() == 1 && failures[0].contains("ECONNREFUSED"),
        "{failures:?}"
    );
    assert!(answers(&headless, &identity).is_empty());
    assert_eq!(finished_turns(&headless), 0);
}

/// Pi waits before it asks again, and is still in the same run meanwhile: a
/// message sent then joins that run instead of being refused.
#[test]
fn a_retry_that_succeeds_shows_no_failure_and_takes_a_message_sent_during_its_pause() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (index, identity) = new_pi_chat(&mut headless);
    prepare_opening(&mut headless, "PI_RETRY");
    send_and_await(&mut headless, index, "Recovered answer.");
    assert!(failures(&headless, &identity).is_empty());
    assert_eq!(finished_turns(&headless), 1);

    let mut pause = headless.hosted().hold_pi("retry-1");
    say_in_chat(&mut headless, &identity, "PI_RETRY once more");
    pause.wait(&mut headless, &identity);
    headless.run_until("the window to show the turn running", |headless| {
        headless.mutator.chats[index].agent_is_running()
    });
    assert_eq!(
        finished_turns(&headless),
        1,
        "the pause was taken for the end of the turn"
    );
    say_in_chat(&mut headless, &identity, "Also this");
    let prompts = pi_records(&headless, "prompt");
    let joined = prompts.last().expect("the message reached Pi");
    assert_eq!(joined["message"], "Also this");
    assert_eq!(joined["streamingBehavior"], "steer");

    pause.release();
    await_answer(&mut headless, index, &identity, PLAIN_ANSWER);
    assert_eq!(
        answers(&headless, &identity),
        ["Recovered answer.", PLAIN_ANSWER]
    );
    assert!(failures(&headless, &identity).is_empty());
    assert_eq!(finished_turns(&headless), 2);
    assert_eq!(pi_records(&headless, "prompt").len(), 3);
}

/// Pi shortens a long conversation after its answer, still in the same run.
#[test]
fn a_message_sent_while_pi_compacts_the_conversation_is_answered() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (index, identity) = new_pi_chat(&mut headless);
    let mut compaction = headless.hosted().hold_pi("compaction");
    send_opening(&mut headless, "PI_COMPACTION");
    compaction.wait(&mut headless, &identity);
    headless.run_until("the answer before the compaction", |headless| {
        answers(headless, &identity) == [PLAIN_ANSWER]
    });
    say_in_chat(&mut headless, &identity, "Also this");
    assert_eq!(
        finished_turns(&headless),
        0,
        "the compaction was taken for the end of the turn"
    );

    compaction.release();
    await_answer(&mut headless, index, &identity, PLAIN_ANSWER);
    assert_eq!(answers(&headless, &identity), [PLAIN_ANSWER, PLAIN_ANSWER]);
    assert!(failures(&headless, &identity).is_empty());
    assert_eq!(finished_turns(&headless), 1);
}

#[test]
fn a_message_pi_refuses_shows_pis_own_reason() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (_, identity) = new_pi_chat(&mut headless);
    // The person took their endpoint out of Pi after they made the chat.
    let models = ProviderDoubles::pi_models(&headless.hosted().home);
    seeddesk_atomic_file::write(&models, r#"{"providers": {}}"#).unwrap();
    send_opening(&mut headless, "Fresh");
    await_submission(
        &mut headless,
        &identity,
        "Pi's refusal to be reported",
        |headless| !failures(headless, &identity).is_empty(),
    );
    headless.run_until("the refused message to be held back", |headless| {
        failures(headless, &identity).len() == 2
    });
    // Pi's reason comes first, and then what every provider's refused message
    // is followed by: how the person goes on.
    let failures = failures(&headless, &identity);
    assert!(
        failures[0].contains("No API key found for the selected model."),
        "{failures:?}"
    );
    assert!(failures[1].contains("Write again"), "{failures:?}");
    assert!(answers(&headless, &identity).is_empty());
    assert_eq!(finished_turns(&headless), 0);
}

/// An extension of the person's can take a message for itself. Pi then starts
/// no run, and nothing else ever ends the turn.
#[test]
fn a_message_an_extension_of_pi_takes_leaves_the_chat_ready_for_the_next() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (index, identity) = new_pi_chat(&mut headless);
    send_opening(&mut headless, "PI_HANDLED");
    await_submission(
        &mut headless,
        &identity,
        "the message nobody answers to be over",
        |headless| {
            pi_records(headless, "prompt").len() == 1
                && !headless.mutator.chats[index].agent_is_running()
        },
    );
    assert!(answers(&headless, &identity).is_empty());
    say_in_chat(&mut headless, &identity, "Fresh");
    await_answer(&mut headless, index, &identity, PLAIN_ANSWER);
    assert!(failures(&headless, &identity).is_empty());
}

#[test]
fn a_stopped_answer_ends_and_the_next_message_is_answered() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (index, identity) = new_pi_chat(&mut headless);
    let mut stream = headless.hosted().hold_pi("stream");
    send_opening(&mut headless, "PI_STREAM");
    stream.wait(&mut headless, &identity);
    headless.run_until("the beginning of the answer", |headless| {
        headless.mutator.chats[index].agent_is_running()
            && answers(headless, &identity)
                .iter()
                .any(|text| text.starts_with("Begin"))
    });

    headless.mutator.stop_active_agent();
    headless.run_until_shutdown("the stopped Pi to be gone", |headless| {
        !headless.mutator.chats[index].agent_is_running()
            && provider_process_matching(headless, &identity, "fake_pi.py").is_none()
    });
    drop(stream);
    assert!(
        failures(&headless, &identity).is_empty(),
        "what the person stopped was reported as a failure"
    );
    assert_eq!(finished_turns(&headless), 0);

    // The stopped chat's host starts again for the message on the session's
    // clock, which this wait moves.
    headless.focus();
    headless.type_text("Again");
    headless.press_key(Keysym::Return, None);
    headless.run_until_time_passes(
        "the message after the stop to be answered",
        Duration::from_millis(500),
        |headless| {
            answers(headless, &identity)
                .iter()
                .any(|text| text == PLAIN_ANSWER)
        },
    );
    assert!(failures(&headless, &identity).is_empty());
    let startups = pi_records(&headless, "startup");
    assert_eq!(
        startups.last().expect("Pi started")["session"],
        startups[0]["session"],
        "the chat went on in another conversation"
    );
}

#[test]
fn a_restarted_host_takes_up_the_same_pi_session() {
    seeddesk_test_seal::seal_test!();
    set_session("seeddesk-session-before");
    let mut headless = open_pi_window();
    let (index, identity) = new_pi_chat(&mut headless);
    prepare_opening(&mut headless, "Fresh");
    send_and_await(&mut headless, index, PLAIN_ANSWER);

    let mut headless = headless.restart_hosted("seeddesk-session-after");
    let index = select(&mut headless, &identity);
    headless.focus();
    headless.type_text("PI_RECALL");
    // Only the conversation Pi itself keeps can tell it this.
    send_and_await(&mut headless, index, "Your first message was Fresh.");
    let startups = pi_records(&headless, "startup");
    assert_eq!(startups.len(), 2, "{startups:?}");
    assert_eq!(startups[0]["session"], startups[1]["session"]);
    assert_eq!(startups[0]["resumed"], false);
    assert_eq!(startups[1]["resumed"], true);
}

/// Pi is told how a Mutator chat works, and when each message was sent, and
/// reaches the person through the tool server SeedDesk declares to it.
#[test]
fn pi_has_the_mutators_instructions_and_asks_the_person_through_its_tools() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (_, identity) = new_pi_chat(&mut headless);
    let question = serde_json::json!({
        "questions": [{
            "question": "Keep the existing checks?",
            "options": [{"label": "Keep them (Recommended)"}, {"label": "Add more"}]
        }]
    });
    let tool = crate::question_routing::ASK_TOOL;
    send_opening(&mut headless, &format!("PI_CALL_TOOL {tool} {question}"));
    await_submission(
        &mut headless,
        &identity,
        "the question and the end of Pi's answer",
        |headless| {
            !question_book(headless, &identity).is_empty()
                && answers(headless, &identity) == ["The tool answered."]
        },
    );
    assert_eq!(question_book(&headless, &identity).len(), 1);

    let observations = ProviderDoubles::observations(&headless.hosted().home, Backend::Pi);
    let called = fs::read_to_string(observations.join(format!("seeddesk-mutator-tool-{tool}")))
        .expect("the double recorded the tool's answer");
    let called: serde_json::Value = serde_json::from_str(&called).expect("a whole record");
    assert_eq!(called["tool_result"]["call"]["is_error"], false, "{called}");
    let instructions = fs::read_to_string(observations.join("seeddesk-fake-pi-instructions"))
        .expect("the double recorded its instructions");
    assert!(
        instructions.contains("SeedDesk Mutator acceptance contract v1"),
        "Pi was told: {instructions:?}"
    );
    assert_eq!(
        headless.hosted().provider_send_times_of(Backend::Pi),
        ["[Sent 2026-01-01 12:00:00 +00:00]"]
    );
}

#[test]
fn what_pi_thinks_is_progress_and_no_answer() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    let (index, identity) = new_pi_chat(&mut headless);
    prepare_opening(&mut headless, "PI_THINKING");
    send_and_await(&mut headless, index, "Hello!");
    assert_eq!(answers(&headless, &identity), ["Hello!"]);
    let notes = notes(&headless, &identity);
    assert!(
        notes
            .iter()
            .any(|text| text.contains("I should greet back.")),
        "{notes:?}"
    );
}

/// Pi writes its session down only with the first message, so until then the
/// choice has to outlive every provider a changed setting replaces.
#[test]
fn the_model_picked_for_a_new_chat_survives_a_setting_change_before_its_first_message() {
    seeddesk_test_seal::seal_test!();
    let mut headless = open_pi_window();
    open_picker(&mut headless);
    let field = headless
        .mutator
        .picker_layout()
        .pi_model_field
        .expect("the Pi provider tile carries a model dropdown");
    // Pi's default and its two models, once Pi has named them.
    headless.run_until("the dropdown of Pi's models", |headless| {
        let list = headless.mutator.picker_pi_model_list_layout();
        if list.is_none() {
            headless.click_area(field);
        }
        list.is_some_and(|list| list.rows.len() == 3)
    });
    let list = headless
        .mutator
        .picker_pi_model_list_layout()
        .expect("the dropdown is open");
    headless.click_area(list.rows[2].1);
    let (index, identity) = create_pi_chat(&mut headless);

    headless.draw();
    press_settings(&mut headless);
    headless.run_until("Settings to show the Pi model", |headless| {
        headless
            .mutator
            .active_chat_settings_menu()
            .is_some_and(|menu| {
                chat_settings_menu_layout(&menu, headless.mutator.width, headless.mutator.height)
                    .pi_model
                    .is_some()
            })
    });
    let before = provider_process_matching(&headless, &identity, "fake_pi.py");
    let store = headless.mutator.chat_store.clone();
    store
        .write_coordinator_setting(
            &identity,
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: [PickerChoice::Single(pi_model()).key().to_owned()].into(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    headless.run_until_time_passes("the changed setting to be applied", STEP, |_| {
        before.is_none_or(|provider| !runs(provider))
            && matches!(store.read_subagent_handoff(&identity), Ok(None))
    });

    headless.mutator.close_chat_settings_menu();
    headless.draw();
    headless.focus();
    let message_field = crate::message_field_area(
        headless.mutator.sidebar_width,
        headless.mutator.width as i32,
        headless.mutator.height as i32,
        headless.mutator.field_rows(),
    );
    headless.click_area(message_field);
    prepare_opening(&mut headless, "Fresh");
    send_and_await(&mut headless, index, PLAIN_ANSWER);
    let prompts = pi_records(&headless, "prompt");
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(
        prompts[0]["model"],
        "seeddesk-local/seeddesk-local-model-two"
    );
}
