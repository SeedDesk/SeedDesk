//! Tests header Settings card (Subagents and Coordinator sections, whose widenings only the chat's
//! own host writes); set SEEDDESK_APP_FRAME_DIR to save rendered PNG frames.

use super::hosted::{new_codex_chat, projection};
use super::*;
use crate::events::mpsc;
use crate::frontend::headless::{HeadlessMutator, Lane, ProviderDoubles};
use crate::frontend::pi_models::PiModelPlace;
use crate::{ChatHostPiModelWire, PiModelShown, PiModelStanding};

const CHAT: &str = "0000000000000000000000000000c0d1";

fn window_with_chat(agent: ChatAgent) -> (HeadlessMutator, usize) {
    let mut window = HeadlessMutator::open();
    window.mutator.settings.enabled_providers = Backend::ALL.into();
    let created = crate::tests_prelude::test_created_record_for_agent(CHAT, now_unix_ms(), agent);
    let index = window.store_recorded_chat(&created, &[]);
    window.mutator.active_chat = Some(index);
    window.draw();
    (window, index)
}

fn target_area(window: &HeadlessMutator, target: ClickTarget) -> Area {
    let (width, height) = (
        i32::try_from(window.mutator.width).unwrap(),
        i32::try_from(window.mutator.height).unwrap(),
    );
    window
        .mutator
        .widget_target_geometry(target, (0.0, 0.0), width, height)
        .2
}

fn open_settings(window: &mut HeadlessMutator) -> ChatSettingsMenu {
    // A narrow header keeps Settings in the panel its compact control opens.
    if let Some(toggle) = window.mutator.header_toggle_area_now() {
        if !window.mutator.header_panel_shown() {
            window.click_area(toggle);
        }
    }
    let control = target_area(window, ClickTarget::ChatSettings);
    window.click_area(control);
    window.settle_filesystem();
    window
        .mutator
        .active_chat_settings_menu()
        .expect("the Settings control raised its card")
}

fn layout(window: &HeadlessMutator) -> ChatSettingsLayout {
    let menu = window
        .mutator
        .active_chat_settings_menu()
        .expect("the Settings card stands");
    chat_settings_menu_layout(&menu, window.mutator.width, window.mutator.height)
}

fn toggle(window: &HeadlessMutator, choice: PickerChoice) -> Area {
    layout(window)
        .model_toggles
        .into_iter()
        .find(|(toggled, _)| *toggled == choice)
        .map(|(_, area)| area)
        .expect("the card offers a toggle for the choice")
}

fn stored(window: &HeadlessMutator) -> Option<CoordinatorSetting> {
    window
        .mutator
        .chat_store
        .read_coordinator_setting(CHAT)
        .unwrap()
}

fn disconnected_coordinator_window() -> (HeadlessMutator, usize) {
    let mut window = HeadlessMutator::open_with_guardian_and_providers();
    let index = window.store_started_chat(CHAT, "Earlier conversation");
    window.mutator.active_chat = Some(index);
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    window.draw();
    (window, index)
}

fn finish_coordinator_start(
    window: &mut HeadlessMutator,
    start: FrontendGuardianOperationRequest,
    decision: CoordinatorDecisionWire,
    change: CoordinatorChange,
) {
    assert_eq!(
        start.operation,
        FrontendGuardianOperation::Start {
            purpose: FrontendHostStartPurpose::CoordinatorDecision,
            prior_incarnation_inactive: true,
        }
    );
    assert!(FrontendHostStartPurpose::CoordinatorDecision.defers_the_provider());
    assert!(window.guardian_request().is_none(), "only one start");
    assert!(
        window.host_request().is_none(),
        "nothing sent to the old host"
    );
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().pressed,
        Some(decision.clone())
    );
    window.answer_guardian(
        start,
        test_host_descriptor(CHAT, "i-replacement.sock", std::process::id()),
    );
    // A person's decision goes ahead of routine status queries in the lane.
    let (request, held) = coordinator_request(window).expect("the held press reached the new host");
    let probe = window.host_request().expect("observe the replacement");
    assert!(matches!(
        probe.command,
        ChatHostWireCommand::Snapshot { .. }
    ));
    assert_eq!(request.host.ipc_socket_name, "i-replacement.sock");
    assert_eq!(held, decision);
    carry_out(window, request, change);
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().pressed,
        None
    );
    assert!(
        window.host_request().is_none(),
        "the press was applied once"
    );
    assert_eq!(window.mutator.notice, None);
}

#[test]
fn a_coordinator_press_starts_a_host_for_a_disconnected_or_inactive_chat() {
    seeddesk_test_seal::seal_test!();
    for owner_active in [true, false] {
        for allowing in [false, true] {
            let (mut window, index) = disconnected_coordinator_window();
            let own = PickerChoice::of_agent(window.mutator.chats[index].chat.agent);
            if allowing {
                window
                    .mutator
                    .chat_store
                    .change_coordinator_setting(
                        CHAT,
                        &CoordinatorChange::SwitchOn {
                            own: own.key().to_owned(),
                        },
                    )
                    .unwrap();
                window.mutator.chats[index].chat.coordinator = stored(&window);
            }
            window.mutator.chats[index].shared.owner_active = owner_active;
            window.mutator.chats[index].shared.liveness = if owner_active {
                SharedLiveness::Dormant
            } else {
                SharedLiveness::Unknown
            };
            open_settings(&mut window);
            let (area, decision, change) = if allowing {
                (
                    toggle(&window, PickerChoice::Mixed),
                    CoordinatorDecisionWire::Allow {
                        key: COORDINATOR_MIXED_KEY.to_owned(),
                    },
                    CoordinatorChange::Allow {
                        key: COORDINATOR_MIXED_KEY.to_owned(),
                    },
                )
            } else {
                (
                    layout(&window).switch,
                    CoordinatorDecisionWire::SwitchOn,
                    CoordinatorChange::SwitchOn {
                        own: own.key().to_owned(),
                    },
                )
            };
            window.click_area(area);
            let start = window
                .guardian_request()
                .expect("take up the disconnected chat");
            finish_coordinator_start(&mut window, start, decision, change);
            let setting = stored(&window).unwrap();
            assert!(setting.enabled);
            assert_eq!(setting.allows(COORDINATOR_MIXED_KEY), allowing);
        }
    }
}

#[test]
fn an_unsent_coordinator_press_recovers_a_stale_host_and_reaches_its_replacement() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = disconnected_coordinator_window();
    // The host vanished before this window's first observation after restart.
    window.mutator.chats[index].shared.liveness = SharedLiveness::Unknown;
    open_settings(&mut window);
    window.click_area(layout(&window).switch);
    let (request, _) = coordinator_request(&mut window).expect("try the recorded endpoint");
    assert!(window.guardian_request().is_none());
    window.execute_host_operation(request); // The saved socket no longer exists.
    assert_eq!(stored(&window), None, "no widening was sent");
    let start = window
        .guardian_request()
        .expect("the unsent press starts a replacement");
    let own = PickerChoice::of_agent(window.mutator.chats[index].chat.agent);
    finish_coordinator_start(
        &mut window,
        start,
        CoordinatorDecisionWire::SwitchOn,
        CoordinatorChange::SwitchOn {
            own: own.key().to_owned(),
        },
    );
    assert!(stored(&window).unwrap().enabled);
}

#[test]
fn a_lost_coordinator_reply_does_not_restart_or_replay_the_press() {
    seeddesk_test_seal::seal_test!();
    let (mut window, _) = disconnected_coordinator_window();
    open_settings(&mut window);
    window.click_area(layout(&window).switch);
    let (request, _) = coordinator_request(&mut window).unwrap();
    fail_host_operation(
        &mut window,
        request,
        false,
        "the host's reply was lost after sending",
    );
    assert!(window.guardian_request().is_none());
    assert!(window.host_request().is_none());
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().pressed,
        None
    );
    assert!(
        window.mutator.notice.is_some(),
        "an uncertain result remains visible"
    );
}

#[test]
fn an_unsent_coordinator_press_uses_an_already_attached_replacement() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = disconnected_coordinator_window();
    open_settings(&mut window);
    window.click_area(layout(&window).switch);
    let (request, _) = coordinator_request(&mut window).unwrap();
    let replacement = test_host_descriptor(CHAT, "i-replacement.sock", std::process::id());
    window
        .mutator
        .attach_local_chat_host(index, replacement.clone(), true)
        .unwrap();
    window.execute_host_operation(request);
    assert!(
        window.guardian_request().is_none(),
        "the replacement already owns the chat"
    );
    assert!(!matches!(
        window.mutator.chats[index].shared.liveness,
        SharedLiveness::Dormant
    ));
    let (retried, _) =
        coordinator_request(&mut window).expect("send the unsent press to the replacement");
    assert_eq!(retried.host, replacement);
    let own = PickerChoice::of_agent(window.mutator.chats[index].chat.agent);
    carry_out(
        &mut window,
        retried,
        CoordinatorChange::SwitchOn {
            own: own.key().to_owned(),
        },
    );
    assert!(stored(&window).unwrap().enabled);
}

fn coordinator_request(
    window: &mut HeadlessMutator,
) -> Option<(FrontendHostOperationRequest, CoordinatorDecisionWire)> {
    let request = window.host_request()?;
    let ChatHostWireCommand::CoordinatorDecision { decision } = &request.command else {
        panic!("the window asked its host for {:?}", request.command);
    };
    let decision = decision.clone();
    Some((request, decision))
}

fn carry_out(
    window: &mut HeadlessMutator,
    request: FrontendHostOperationRequest,
    change: CoordinatorChange,
) {
    window
        .mutator
        .chat_store
        .change_coordinator_setting(CHAT, &change)
        .unwrap();
    accept_host_command_and_poll(window, request, "done");
    window.settle_filesystem();
}

/// Coordinator model toggles must match the New chat picker's choices, order, headings, and Mixed
/// option for any enabled providers; both read PickerGrid::offering, catching one-sided filters.
#[test]
fn the_coordinator_toggles_are_exactly_the_new_chat_pickers_choices() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ALL[0]));
    window.mutator.chats[index].chat.coordinator = Some(CoordinatorSetting {
        enabled: true,
        inherit_subagent_limits: false,
        allowed: BTreeSet::new(),
        set_by: CoordinatorSetter::Person,
    });
    let enabled_sets: [BTreeSet<Backend>; 5] = [
        Backend::ALL.into(),
        [Backend::Codex, Backend::Claude].into(),
        [Backend::Gemini].into(),
        [Backend::Claude].into(),
        BTreeSet::new(),
    ];
    for enabled in enabled_sets {
        window.mutator.settings.enabled_providers = enabled.clone();
        window.mutator.open_chat_settings_menu();
        let card = layout(&window);
        let picker = window.mutator.picker_layout();
        assert_eq!(
            card.model_toggles
                .iter()
                .map(|&(choice, _)| choice)
                .collect::<Vec<_>>(),
            picker
                .options
                .iter()
                .map(|&(choice, _)| choice)
                .collect::<Vec<_>>(),
            "the toggles for {enabled:?} are the picker's tiles"
        );
        assert_eq!(
            card.model_headings
                .iter()
                .map(|&(heading, _)| heading)
                .collect::<Vec<_>>(),
            picker
                .row_headings
                .iter()
                .map(|&(heading, _, _)| heading)
                .collect::<Vec<_>>(),
            "the toggles for {enabled:?} stand under the picker's headings"
        );
        assert_eq!(
            card.model_toggles.last().map(|&(choice, _)| choice),
            Some(PickerChoice::Mixed)
        );
    }
    window.mutator.settings.enabled_providers = Backend::ALL.into();
    window.mutator.open_chat_settings_menu();
    window.keep_frame("coordinator-every-model");
}

/// Enabling coordinator mode waits for the chat's own host and initially allows only the chat's own
/// model; allowing another model also waits for the host, whereas disallowing or switching off
/// writes immediately.
#[test]
fn widening_waits_for_the_chats_host_and_narrowing_does_not() {
    seeddesk_test_seal::seal_test!();
    let model = AgentModel::ALL[0];
    let own = PickerChoice::Single(model);
    let (mut window, index) = window_with_chat(ChatAgent::chosen(model));
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    let menu = open_settings(&mut window);
    assert_eq!(
        menu.models, None,
        "a chat nobody switched on offers no models"
    );
    window.keep_frame("coordinator-off");

    window.click_area(layout(&window).switch);
    window.settle_filesystem();
    let (request, decision) =
        coordinator_request(&mut window).expect("the switch reached the chat's host");
    assert_eq!(decision, CoordinatorDecisionWire::SwitchOn);
    assert_eq!(stored(&window), None, "the window wrote no widening");
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().pressed,
        Some(CoordinatorDecisionWire::SwitchOn)
    );
    window.keep_frame("coordinator-switch-being-confirmed");
    carry_out(
        &mut window,
        request,
        CoordinatorChange::SwitchOn {
            own: own.key().to_owned(),
        },
    );
    let setting = window.mutator.chats[index]
        .chat
        .coordinator
        .clone()
        .expect("the window read back what its host wrote");
    assert!(setting.enabled);
    assert_eq!(
        setting.allowed,
        BTreeSet::from([own.key().to_owned()]),
        "the first switch allows the chat's own model alone"
    );
    let menu = window.mutator.active_chat_settings_menu().unwrap();
    assert_eq!(menu.pressed, None);
    assert_eq!(menu.models, Some(window.mutator.picker_grid()));
    window.keep_frame("coordinator-on");

    window.click_area(toggle(&window, PickerChoice::Mixed));
    window.settle_filesystem();
    let (request, decision) =
        coordinator_request(&mut window).expect("the toggle reached the chat's host");
    assert_eq!(
        decision,
        CoordinatorDecisionWire::Allow {
            key: COORDINATOR_MIXED_KEY.to_owned()
        }
    );
    assert!(!stored(&window)
        .unwrap()
        .allowed
        .contains(COORDINATOR_MIXED_KEY));
    carry_out(
        &mut window,
        request,
        CoordinatorChange::Allow {
            key: COORDINATOR_MIXED_KEY.to_owned(),
        },
    );
    assert!(window.mutator.chats[index]
        .chat
        .coordinator
        .as_ref()
        .unwrap()
        .allows(COORDINATOR_MIXED_KEY));

    window.click_area(toggle(&window, own));
    window.settle_filesystem();
    assert!(coordinator_request(&mut window).is_none());
    assert_eq!(
        stored(&window).unwrap().allowed,
        BTreeSet::from([COORDINATOR_MIXED_KEY.to_owned()])
    );
    window.click_area(layout(&window).switch);
    window.settle_filesystem();
    assert!(coordinator_request(&mut window).is_none());
    let off = stored(&window).unwrap();
    assert!(!off.enabled);
    assert_eq!(
        off.allowed,
        BTreeSet::from([COORDINATOR_MIXED_KEY.to_owned()]),
        "switching off keeps the models for the next time"
    );
    assert_eq!(window.mutator.chats[index].chat.coordinator, Some(off));
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().models,
        None
    );
}

/// A coordinator press on a busy chat retries indefinitely (well past Take Over or VM budgets) with
/// the card staying in waiting state and no status-band error until the chat accepts it.
#[test]
fn a_coordinator_press_waits_for_a_busy_chat_however_long_it_stays_busy() {
    seeddesk_test_seal::seal_test!();
    let model = AgentModel::ALL[0];
    let own = PickerChoice::Single(model);
    let (mut window, index) = window_with_chat(ChatAgent::chosen(model));
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    open_settings(&mut window);
    window.click_area(layout(&window).switch);
    window.settle_filesystem();

    let step = Duration::from_millis(250);
    let mut waited = Duration::ZERO;
    let mut refusals = 0;
    while waited <= BUSY_DECISION_RETRY_BUDGET * 4 {
        if let Some((request, decision)) = coordinator_request(&mut window) {
            assert_eq!(decision, CoordinatorDecisionWire::SwitchOn);
            refusals += 1;
            let refusal = super::decisions::busy(&request);
            answer_host_and_poll(&mut window, request, refusal);
            continue;
        }
        assert_eq!(
            window.mutator.notice, None,
            "the press was given up on after {waited:?}"
        );
        assert_eq!(
            window.mutator.active_chat_settings_menu().unwrap().pressed,
            Some(CoordinatorDecisionWire::SwitchOn),
            "the card stopped marking the press after {waited:?}"
        );
        window.advance(step);
        waited += step;
        window.mutator.poll_frontend_host_operations();
    }
    assert!(refusals > 2, "offered {refusals} times");
    assert_eq!(stored(&window), None);

    let (request, decision) = loop {
        if let Some(offered) = coordinator_request(&mut window) {
            break offered;
        }
        window.advance(step);
        window.mutator.poll_frontend_host_operations();
    };
    assert_eq!(decision, CoordinatorDecisionWire::SwitchOn);
    carry_out(
        &mut window,
        request,
        CoordinatorChange::SwitchOn {
            own: own.key().to_owned(),
        },
    );
    assert!(window.mutator.chats[index]
        .chat
        .coordinator
        .as_ref()
        .is_some_and(|setting| setting.enabled));
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().pressed,
        None
    );
    assert!(window.mutator.chats[index].shared.busy_decisions.is_empty());
    assert_eq!(window.mutator.notice, None);
}

/// A wedged chat host that never replies must not block coordinator presses to other chats over the
/// window's real socket lanes; the other chat's card completes while the first host remains
/// unanswered.
#[test]
fn a_host_that_never_answers_holds_up_no_other_chats_press() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixListener;
    use std::thread;
    seeddesk_test_seal::seal_test!();
    const WEDGED: &str = "00000000000000000000000000000bad";
    let model = AgentModel::ALL[0];
    let own = PickerChoice::Single(model);
    let (mut window, _) = window_with_chat(ChatAgent::chosen(model));
    window
        .mutator
        .chat_store
        .change_coordinator_setting(
            CHAT,
            &CoordinatorChange::SwitchOn {
                own: own.key().to_owned(),
            },
        )
        .unwrap();
    let wedged_chat = crate::tests_prelude::test_created_record_for_agent(
        WEDGED,
        now_unix_ms(),
        ChatAgent::chosen(model),
    );
    window.store_recorded_chat(&wedged_chat, &[]);
    let (coordinator, wedged) = (window.chat_index_of(CHAT), window.chat_index_of(WEDGED));
    window.mutator.chats[coordinator].chat.coordinator = window
        .mutator
        .chat_store
        .read_coordinator_setting(CHAT)
        .unwrap();
    let stand_in = |window: &mut HeadlessMutator, index: usize, socket: &str| {
        window.attach_host(index);
        window.mutator.chats[index].shared.owner_active = true;
        window.mutator.chats[index]
            .shared
            .host
            .as_mut()
            .unwrap()
            .ipc_socket_name = socket.to_owned();
        UnixListener::bind(window.mutator.chat_store.directory.join(socket)).unwrap()
    };
    let wedged_socket = stand_in(&mut window, wedged, "i-wedged.sock");
    let coordinator_socket = stand_in(&mut window, coordinator, "i-coordinator.sock");

    // The wedged chat's host reads what it is asked and answers nothing until
    // the test has seen the other chat's press carried out.
    let (read, wedged_read) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel::<()>(1);
    let wedged_host = thread::spawn(move || {
        let (stream, _) = wedged_socket.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        read.send(()).unwrap();
        let _ = released.recv();
    });
    let store = window.mutator.chat_store.clone();
    let coordinator_host = thread::spawn(move || loop {
        let (mut stream, _) = coordinator_socket.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let request: crate::host::wire::ChatHostWireRequest = serde_json::from_str(&line).unwrap();
        let pressed = matches!(
            &request.command,
            ChatHostWireCommand::CoordinatorDecision {
                decision: CoordinatorDecisionWire::Allow { key },
            } if key == COORDINATOR_MIXED_KEY
        );
        let response = if pressed {
            store
                .change_coordinator_setting(
                    CHAT,
                    &CoordinatorChange::Allow {
                        key: COORDINATOR_MIXED_KEY.to_owned(),
                    },
                )
                .unwrap();
            test_wire_command_ok(
                Some(&request.request_id),
                &request.guardian_epoch,
                1,
                "done",
            )
        } else {
            crate::chat_host_error_response(
                Some(request.request_id),
                &request.guardian_epoch,
                0,
                "this stand-in answers only the press",
            )
        };
        let mut encoded = serde_json::to_vec(&response).unwrap();
        encoded.push(b'\n');
        stream.write_all(&encoded).unwrap();
        if pressed {
            return;
        }
    });
    let results = window.serve_host_operations();
    // The results up to the one `wanted` picks, and that one. The window may
    // ask its chats how they stand meanwhile; those answers are not why the
    // test waits.
    let until = |wanted: &dyn Fn(&FrontendHostOperationResult) -> bool| {
        let mut before = Vec::new();
        loop {
            let result = results
                .recv_timeout(fixture_completion_budget())
                .expect("the window's lanes answered");
            if wanted(&result) {
                return (before, result);
            }
            before.push(result.identity);
        }
    };
    window
        .mutator
        .request_private_chat_host(wedged, test_snapshot_command())
        .unwrap();
    wedged_read
        .recv_timeout(fixture_completion_budget())
        .expect("the wedged host took its request");

    window.mutator.active_chat = Some(coordinator);
    window.draw();
    open_settings(&mut window);
    window.click_area(toggle(&window, PickerChoice::Mixed));
    window.settle_filesystem();
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().pressed,
        Some(CoordinatorDecisionWire::Allow {
            key: COORDINATOR_MIXED_KEY.to_owned()
        })
    );
    let (before, answered) = until(&|result| {
        matches!(
            result.command,
            ChatHostWireCommand::CoordinatorDecision { .. }
        )
    });
    assert!(
        !before.iter().any(|identity| identity == WEDGED),
        "the press came back while the wedged chat's host still holds its request"
    );
    assert_eq!(answered.identity, CHAT);
    window.finish_host_operation(answered);
    window.settle_filesystem();
    assert_eq!(
        window.mutator.active_chat_settings_menu().unwrap().pressed,
        None,
        "the card no longer says it is waiting for the chat"
    );
    assert!(window.mutator.chats[coordinator]
        .chat
        .coordinator
        .as_ref()
        .unwrap()
        .allows(COORDINATOR_MIXED_KEY));
    coordinator_host.join().unwrap();

    release.send(()).unwrap();
    until(&|result| result.identity == WEDGED);
    wedged_host.join().unwrap();
}

#[test]
fn a_change_another_window_makes_reaches_this_one_and_marks_the_row() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ALL[0]));
    let observe = |window: &mut HeadlessMutator, serial: u64| {
        let query = window.mutator.chat_sidecar_query(index);
        observe_sidecar_queries(window, serial, vec![query], BTreeSet::new(), true);
    };
    let marked = |window: &mut HeadlessMutator| {
        chat_row_has_color(window, index, crate::chat_coordinator_color())
    };
    assert!(!marked(&mut window));
    window
        .mutator
        .chat_store
        .change_coordinator_setting(
            CHAT,
            &CoordinatorChange::SwitchOn {
                own: COORDINATOR_MIXED_KEY.to_owned(),
            },
        )
        .unwrap();
    observe(&mut window, 1);
    assert_eq!(
        window.mutator.chats[index].chat.coordinator,
        stored(&window)
    );
    assert!(marked(&mut window), "the row says Coordinator");
    window.keep_frame("coordinator-row");
    window
        .mutator
        .chat_store
        .change_coordinator_setting(CHAT, &CoordinatorChange::SwitchOff)
        .unwrap();
    observe(&mut window, 2);
    assert!(
        !window.mutator.chats[index]
            .chat
            .coordinator
            .as_ref()
            .unwrap()
            .enabled
    );
    assert!(
        !marked(&mut window),
        "a chat switched off is no coordinator"
    );
}

/// A chat whose provider takes no subagent limit is offered the Settings card
/// like every chat. Its Subagents section has no choices and says why. Its
/// Coordinator switch stands all the same.
#[test]
fn a_chat_without_a_subagent_limit_says_why_it_has_none() {
    seeddesk_test_seal::seal_test!();
    let agent = ChatAgent::chosen(AgentModel::GeminiNeon);
    let (mut window, _) = window_with_chat(agent);
    let menu = open_settings(&mut window);
    assert!(!menu.subagent_choices);
    let card = layout(&window);
    assert!(card.subagent_chips.is_empty());
    assert!(
        card.card
            .contains(f64::from(card.switch.x + 1), f64::from(card.switch.y + 1)),
        "the Coordinator switch stands on the card"
    );
    assert_eq!(
        subagent_limit_unavailable_explanation(agent),
        "Gemini's CLI takes no subagent limit, so this chat has none to choose."
    );
    window.keep_frame("no-subagent-limit-card");
    let below_title = (
        f64::from(card.subagents.x + 10),
        f64::from(card.subagents.y + card.subagents.height - 4),
    );
    assert_eq!(
        window.mutator.click_target(below_title),
        Some(ClickTarget::ChatSettingsCard)
    );
}

#[test]
fn a_subagent_limit_is_chosen_through_the_settings_control() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ClaudeOpus));
    open_settings(&mut window);
    let twenty = SUBAGENT_LIMIT_CHOICES
        .iter()
        .position(|limit| *limit == Some(20))
        .unwrap();
    let chip = layout(&window)
        .subagent_chips
        .into_iter()
        .find(|(choice, _)| *choice == twenty)
        .unwrap()
        .1;
    window.click_area(chip);
    window.settle_filesystem();
    assert_eq!(
        window
            .mutator
            .chat_store
            .read_subagent_limit(CHAT)
            .unwrap()
            .limit,
        Some(20)
    );
    assert_eq!(
        window.mutator.chats[index].chat.subagent_limit.limit,
        Some(20)
    );
    assert!(window.mutator.active_chat_settings_menu().is_some());
    window.keep_frame("subagents-20");
    window.focus();
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.active_chat_settings_menu().is_none());
}

/// Switching a new chat's coordinator mode on starts its host, without a
/// model, for the press, and that host writes the setting. A replaced window
/// shows the same setting, and narrowing it there is written by the window.
#[test]
fn the_chats_own_host_writes_a_switch_that_survives_a_replaced_window() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let (index, identity) = new_codex_chat(&mut headless);
    assert!(
        headless.mutator.chats[index].shared.host.is_none(),
        "a new chat has a host before its first message"
    );
    let own = PickerChoice::of_agent(headless.mutator.chats[index].chat.agent);
    open_settings(&mut headless);
    let switch = layout(&headless).switch;
    headless.click_area(switch);
    super::hosted::await_person_decision(
        &mut headless,
        &identity,
        "the new chat's host to switch it on",
        |headless| {
            headless.mutator.chats[index]
                .chat
                .coordinator
                .as_ref()
                .is_some_and(|setting| setting.enabled)
        },
    );
    let written = headless
        .mutator
        .chat_store
        .read_coordinator_setting(&identity)
        .unwrap()
        .expect("the host wrote the setting");
    assert_eq!(written.allowed, BTreeSet::from([own.key().to_owned()]));
    assert_eq!(written.set_by, CoordinatorSetter::Person);

    let mut headless = headless.replace_hosted_window();
    headless.run_until("the new window to reopen the chat", |headless| {
        headless
            .mutator
            .active_chat
            .is_some_and(|index| headless.mutator.chats[index].identity() == identity)
    });
    let index = headless.mutator.active_chat.expect("the chat is open");
    assert_eq!(
        headless.mutator.chats[index].chat.coordinator.as_ref(),
        Some(&written),
        "the replaced window shows the same setting"
    );
    open_settings(&mut headless);
    let own_toggle = toggle(&headless, own);
    headless.click_area(own_toggle);
    headless.run_until("the narrowing to be written", |headless| {
        headless
            .mutator
            .chat_store
            .read_coordinator_setting(&identity)
            .unwrap()
            .is_some_and(|setting| !setting.allows(own.key()))
    });
}

#[test]
fn coordinator_choices_scroll_and_keyboard_navigation_reveals_the_last_model() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ClaudeOpus));
    window.mutator.chats[index].chat.coordinator = Some(CoordinatorSetting {
        enabled: true,
        inherit_subagent_limits: false,
        set_by: CoordinatorSetter::Person,
        allowed: std::collections::BTreeSet::new(),
    });
    window.resize(640, 480);
    open_settings(&mut window);
    let initial = layout(&window);
    assert!(initial.card.y + initial.card.height <= 480);
    assert!(initial.scrollbar.thumb().is_some());
    window.focus();
    let count = window.mutator.ring_controls().len();
    for _ in 0..count {
        window.press_key(Keysym::Tab, None);
    }
    let shown = layout(&window);
    assert!(shown.scrollbar.offset > 0);
    let last = shown.model_toggles.last().unwrap().1;
    assert!(
        last.y >= shown.viewport.y
            && last.y + last.height <= shown.viewport.y + shown.viewport.height
    );
    assert!(chat_settings_menu_target(
        &window.mutator.active_chat_settings_menu().unwrap(),
        (last.x as f64 + 1.0, last.y as f64 + 1.0),
        640,
        480
    )
    .is_some());
}

#[test]
fn inheritance_is_off_by_default_and_only_coordinators_offer_its_switch() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ClaudeOpus));
    window.resize(1400, 900);
    open_settings(&mut window);
    assert!(layout(&window).inherit_subagent_limits.is_none());
    assert!(!window
        .mutator
        .ring_controls()
        .iter()
        .any(|control| control.target == ClickTarget::InheritSubagentLimits));
    window.mutator.chats[index].chat.coordinator = window
        .mutator
        .chat_store
        .change_coordinator_setting(
            CHAT,
            &CoordinatorChange::SwitchOn {
                own: COORDINATOR_MIXED_KEY.into(),
            },
        )
        .unwrap();
    let menu = window.mutator.active_chat_settings_menu().unwrap();
    assert!(!menu.shown.inherits_subagent_limits());
    assert!(window
        .mutator
        .ring_controls()
        .iter()
        .any(|control| control.target == ClickTarget::InheritSubagentLimits));
    let area = layout(&window).inherit_subagent_limits.unwrap();
    assert_eq!(
        window
            .mutator
            .click_target((f64::from(area.x + 1), f64::from(area.y + 1))),
        Some(ClickTarget::InheritSubagentLimits)
    );
    window.click_area(area);
    window.settle_filesystem();
    assert!(stored(&window).unwrap().inherit_subagent_limits);
    assert!(window
        .mutator
        .active_chat_settings_menu()
        .unwrap()
        .shown
        .inherits_subagent_limits());
    assert!(
        window.host_request().is_none(),
        "the switch changes no model authority"
    );
    window.keep_frame("inherit-subagent-limits-on");
    let switch = layout(&window).switch;
    window.click_area(switch);
    window.settle_filesystem();
    assert!(layout(&window).inherit_subagent_limits.is_none());
    assert!(
        stored(&window).unwrap().inherit_subagent_limits,
        "switching coordinator mode off keeps the policy"
    );
    window.mutator.chats[index].chat.coordinator = window
        .mutator
        .chat_store
        .change_coordinator_setting(
            CHAT,
            &CoordinatorChange::SwitchOn {
                own: COORDINATOR_MIXED_KEY.into(),
            },
        )
        .unwrap();
    window.click_area(layout(&window).inherit_subagent_limits.unwrap());
    window.settle_filesystem();
    assert!(!stored(&window).unwrap().inherit_subagent_limits);
}

fn keep_going_stored(window: &HeadlessMutator) -> crate::KeepGoingSetting {
    window.mutator.chat_store.read_keep_going(CHAT).unwrap()
}

fn keep_going_control(
    window: &HeadlessMutator,
    control: crate::frontend::keep_going::KeepGoingControl,
) -> Area {
    window.mutator.keep_going_target_geometry(control).2
}

/// Switching Keep Going on asks for the goal first; Cancel and a blank goal
/// store nothing, and a written goal switches it on, all written by the
/// window itself without asking the chat's host.
#[test]
fn keep_going_is_switched_on_with_a_goal_written_on_its_own_card() {
    use crate::frontend::keep_going::KeepGoingControl;
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ClaudeOpus));
    window.resize(1400, 900);
    window.focus();
    open_settings(&mut window);
    assert!(!keep_going_stored(&window).enabled);
    window.keep_frame("keep-going-off");
    let switch = layout(&window).keep_going_switch;
    assert_eq!(
        window
            .mutator
            .click_target((f64::from(switch.x + 1), f64::from(switch.y + 1))),
        Some(ClickTarget::KeepGoingSwitch)
    );
    window.click_area(switch);
    assert!(window.mutator.keep_going_dialog.is_some());
    assert!(
        window.mutator.active_chat_settings_menu().is_none(),
        "the goal card takes the Settings card's place"
    );

    window.click_area(keep_going_control(&window, KeepGoingControl::Cancel));
    window.settle_filesystem();
    assert!(window.mutator.keep_going_dialog.is_none());
    assert_eq!(
        keep_going_stored(&window),
        crate::KeepGoingSetting::default()
    );

    open_settings(&mut window);
    window.click_area(layout(&window).keep_going_switch);
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(window
        .mutator
        .keep_going_dialog
        .as_ref()
        .is_some_and(|dialog| dialog.error.is_some()));
    assert!(!keep_going_stored(&window).enabled);

    window.type_text("Make the app start faster.");
    window.hold_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    window.press_key(Keysym::Return, Some("\r"));
    window.hold_modifiers(Modifiers::default());
    window.type_text("Keep the tests green.");
    window.keep_frame("keep-going-goal-card");
    window.click_area(keep_going_control(&window, KeepGoingControl::Confirm));
    window.settle_filesystem();
    assert!(window.mutator.keep_going_dialog.is_none());
    let stored = keep_going_stored(&window);
    assert!(stored.enabled, "{stored:?}");
    assert!(
        stored.goal.contains("Make the app start faster.")
            && stored.goal.contains("Keep the tests green."),
        "{stored:?}"
    );
    assert_eq!(window.mutator.chats[index].chat.keep_going, stored);
    assert!(
        window.host_request().is_none(),
        "the window writes Keep Going itself"
    );
    open_settings(&mut window);
    let menu = window.mutator.active_chat_settings_menu().unwrap();
    assert!(menu.shown.keeps_going());
    window.keep_frame("keep-going-on");
}

#[test]
fn keep_going_changes_its_goal_and_switches_off_keeping_it() {
    use crate::frontend::keep_going::KeepGoingControl;
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ClaudeOpus));
    window.resize(1400, 900);
    window.mutator.chats[index].chat.keep_going = window
        .mutator
        .chat_store
        .change_keep_going(
            CHAT,
            &crate::KeepGoingChange::SwitchOn {
                goal: "Make it faster.".to_owned(),
            },
        )
        .unwrap();
    window.focus();
    open_settings(&mut window);
    let change = layout(&window)
        .change_goal
        .expect("a chat that keeps going offers to change its goal");
    window.click_area(change);
    let dialog = window.mutator.keep_going_dialog.as_ref().unwrap();
    assert!(dialog.changing);
    assert_eq!(dialog.editor.text(), "Make it faster.");
    window.press_key(Keysym::End, None);
    window.type_text(" Use less memory too.");
    window.click_area(keep_going_control(&window, KeepGoingControl::Confirm));
    window.settle_filesystem();
    assert_eq!(
        keep_going_stored(&window).goal,
        "Make it faster. Use less memory too."
    );

    open_settings(&mut window);
    window.click_area(layout(&window).keep_going_switch);
    window.settle_filesystem();
    assert!(window.mutator.keep_going_dialog.is_none());
    let stored = keep_going_stored(&window);
    assert!(!stored.enabled);
    assert_eq!(stored.goal, "Make it faster. Use less memory too.");
    assert!(!window.mutator.chats[index].chat.keep_going.enabled);

    window.click_area(layout(&window).keep_going_switch);
    assert_eq!(
        window
            .mutator
            .keep_going_dialog
            .as_ref()
            .unwrap()
            .editor
            .text(),
        "Make it faster. Use less memory too."
    );
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.keep_going_dialog.is_none());
}

/// Files/folders Settings card validates paths (keeping the card open on refusal), defaults new
/// entries to read-only, upgrades to read-write unless protected, and removes entries directly from
/// the window without asking the host.
#[test]
fn files_and_folders_are_added_switched_and_removed_on_the_settings_card() {
    use crate::frontend::keep_going::{FieldCardPurpose, KeepGoingControl};
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ClaudeOpus));
    window.resize(1400, 900);
    window.focus();
    let home = crate::agent_home_directory().unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    let data = tempfile::Builder::new()
        .prefix("shared")
        .tempdir_in(&home)
        .unwrap();
    let folder = std::fs::canonicalize(data.path()).unwrap().join("project");
    std::fs::create_dir(&folder).unwrap();
    let stored = |window: &HeadlessMutator| {
        window
            .mutator
            .chat_store
            .read_path_access(CHAT)
            .unwrap()
            .grants
    };

    open_settings(&mut window);
    assert!(layout(&window).path_rows.is_empty());
    window.keep_frame("paths-empty");
    let add = layout(&window).add_path;
    assert_eq!(
        window
            .mutator
            .click_target((f64::from(add.x + 2), f64::from(add.y + 2))),
        Some(ClickTarget::AddChatPath)
    );
    window.click_area(add);
    assert_eq!(
        window.mutator.keep_going_dialog.as_ref().unwrap().purpose,
        FieldCardPurpose::Path
    );
    window.type_text(&format!("{}/missing", folder.display()));
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(window
        .mutator
        .keep_going_dialog
        .as_ref()
        .is_some_and(|dialog| dialog.error.is_some()));
    assert!(stored(&window).is_empty());
    window.press_key(Keysym::Escape, None);

    open_settings(&mut window);
    window.click_area(layout(&window).add_path);
    window.type_text(&folder.display().to_string());
    window.keep_frame("paths-card");
    window.click_area(keep_going_control(&window, KeepGoingControl::Confirm));
    window.settle_filesystem();
    assert!(window.mutator.keep_going_dialog.is_none());
    let reads = crate::PathGrant {
        path: folder.clone(),
        kind: crate::PathKind::Directory,
        access: crate::PathAccess::Read,
        granted_by: crate::PathGrantSetter::Person,
    };
    assert_eq!(stored(&window), vec![reads.clone()]);
    assert_eq!(
        window.mutator.chats[index].chat.path_access.grants,
        stored(&window)
    );

    open_settings(&mut window);
    let rows = layout(&window).path_rows;
    assert_eq!(rows.len(), 1);
    window.keep_frame("paths-one");
    window.click_area(rows[0].access);
    window.settle_filesystem();
    assert_eq!(stored(&window)[0].access, crate::PathAccess::ReadWrite);
    window.click_area(layout(&window).path_rows[0].access);
    window.settle_filesystem();
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);

    // A folder holding keys can be read, but never written.
    window.click_area(layout(&window).add_path);
    window.type_text("~/.ssh");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    open_settings(&mut window);
    let rows = layout(&window).path_rows;
    assert_eq!(rows.len(), 2);
    window.mutator.notice = None;
    window.click_area(rows[1].access);
    window.settle_filesystem();
    assert_eq!(stored(&window)[1].access, crate::PathAccess::Read);
    assert!(window.mutator.notice.is_some(), "the refusal is said");

    window.click_area(layout(&window).path_rows[0].remove);
    window.settle_filesystem();
    let left = stored(&window);
    assert_eq!(left.len(), 1);
    assert_ne!(left[0].path, folder);
    assert_eq!(window.mutator.chats[index].chat.path_access.grants, left);
    assert!(
        window.host_request().is_none(),
        "the window writes files and folders itself"
    );
}

/// Switching a hidden folder such as `~/.config/kitty` to Read & write raises
/// the protected write question without changing the stored access first;
/// only a deliberate press or Enter held a whole second after a frame has
/// shown the card stores Read & write.
#[test]
fn switching_a_hidden_folder_to_read_write_asks_and_requires_deliberate_confirmation() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(AgentModel::ClaudeOpus));
    window.resize(1400, 900);
    window.focus();
    let home = crate::agent_home_directory().unwrap();
    let kitty_raw = home.join(".config").join("kitty");
    std::fs::create_dir_all(&kitty_raw).unwrap();
    let kitty = std::fs::canonicalize(&kitty_raw).unwrap();
    let stored = |window: &HeadlessMutator| {
        window
            .mutator
            .chat_store
            .read_path_access(CHAT)
            .unwrap()
            .grants
    };
    let question_layout = |window: &HeadlessMutator| {
        archive_confirmation_layout(
            &window.mutator.font,
            window
                .mutator
                .window_question
                .as_ref()
                .expect("a window question stands"),
            window.mutator.width,
            window.mutator.height,
        )
    };
    let raise_question = |window: &mut HeadlessMutator| {
        window.draw();
        let access_button = layout(window).path_rows[0].access;
        window.click_area(access_button);
        window.settle_filesystem();
        assert!(matches!(
            window.mutator.window_question,
            Some(WindowQuestion::LetWrite(ref q)) if q.chat == CHAT && q.path == kitty && q.link.is_none()
        ));
        assert!(window.mutator.active_chat_settings_menu().is_none());
    };

    // Adding the entry starts it read only without asking.
    open_settings(&mut window);
    window.click_area(layout(&window).add_path);
    window.type_text("~/.config/kitty");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(window.mutator.window_question.is_none());
    assert_eq!(stored(&window).len(), 1);
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);

    // Pressing Read & write raises the question and stores nothing.
    open_settings(&mut window);
    raise_question(&mut window);
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);
    assert!(
        !window.mutator.card_presented(),
        "no frame has shown the card yet"
    );

    // A click on Allow before a frame has shown the card does nothing.
    let q_layout = question_layout(&window);
    assert_eq!(
        window.mutator.click_target(middle(q_layout.archive)),
        Some(ClickTarget::AllowPathWriting)
    );
    window.click_area(q_layout.archive);
    window.settle_filesystem();
    assert!(window.mutator.window_question.is_some());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);

    // After a frame shows the card, Escape keeps it read only and brings back
    // the Settings card.
    window.draw();
    assert!(window.mutator.card_presented());
    window.press_key(Keysym::Escape, None);
    assert!(window.mutator.window_question.is_none());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);
    assert!(window.mutator.active_chat_settings_menu().is_some());

    // Keep read only also leaves it read only with the Settings card back.
    raise_question(&mut window);
    window.draw();
    let q_layout = question_layout(&window);
    assert_eq!(
        window.mutator.click_target(middle(q_layout.cancel)),
        Some(ClickTarget::DeclineWindowQuestion)
    );
    window.click_area(q_layout.cancel);
    assert!(window.mutator.window_question.is_none());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);
    assert!(window.mutator.active_chat_settings_menu().is_some());

    // A press beside the card also leaves it read only with the Settings card back.
    raise_question(&mut window);
    window.draw();
    let beside = (4.0, f64::from(window.mutator.height) - 4.0);
    assert_eq!(
        window.mutator.click_target(beside),
        Some(ClickTarget::DismissWindowQuestion)
    );
    window.click(beside);
    assert!(window.mutator.window_question.is_none());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);
    assert!(window.mutator.active_chat_settings_menu().is_some());

    // Short Enter, Space and a screen reader's press on Allow all do nothing.
    raise_question(&mut window);
    window.draw();
    assert!(window.mutator.card_presented());
    window.press_key(Keysym::Tab, None);
    walk_ring_to(&mut window, ClickTarget::AllowPathWriting);
    window.press_key(Keysym::Return, None);
    window.press_key(Keysym::space, Some(" "));
    window.settle_filesystem();
    assert!(window.mutator.window_question.is_some());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);

    let q_layout = question_layout(&window);
    let reader_target = reader_target_at(&window, middle(q_layout.archive));
    assert!(!window
        .mutator
        .reader_press(&reader_target, &seeddesk_ui::accessibility::Action::Press));
    window.settle_filesystem();
    assert!(window.mutator.window_question.is_some());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);

    // A deliberate click on Allow stores Read & write and returns the Settings card.
    window.click_area(q_layout.archive);
    window.settle_filesystem();
    assert!(window.mutator.window_question.is_none());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::ReadWrite);
    assert!(window.mutator.active_chat_settings_menu().is_some());

    // Switching back to Read only asks nothing.
    window.draw();
    let access_button = layout(&window).path_rows[0].access;
    window.click_area(access_button);
    window.settle_filesystem();
    assert!(window.mutator.window_question.is_none());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);

    // In a second round, Enter held a whole second on Allow stores Read & write.
    raise_question(&mut window);
    window.draw();
    assert!(window.mutator.card_presented());
    window.press_key(Keysym::Tab, None);
    walk_ring_to(&mut window, ClickTarget::AllowPathWriting);
    window.hold_key(Keysym::Return, None);
    window.hold_for(Duration::from_millis(1100), Duration::from_millis(20));
    window.release_key();
    window.settle_filesystem();
    assert!(window.mutator.window_question.is_none());
    assert_eq!(stored(&window)[0].access, crate::PathAccess::ReadWrite);
    assert!(window.mutator.active_chat_settings_menu().is_some());

    // A chat archived by another route drops a standing write question.
    window.draw();
    let access_button = layout(&window).path_rows[0].access;
    window.click_area(access_button);
    window.settle_filesystem();
    assert_eq!(stored(&window)[0].access, crate::PathAccess::Read);
    raise_question(&mut window);
    window.mutator.chats[index].chat.archived = true;
    window.mutator.reconcile_window_question();
    assert!(window.mutator.window_question.is_none());
}

fn pi_model() -> AgentModel {
    AgentModel::first_offered(Backend::Pi)
}

fn pi_wire(id: &str, name: &str) -> ChatHostPiModelWire {
    ChatHostPiModelWire {
        provider: "seeddesk-local".to_owned(),
        id: id.to_owned(),
        name: name.to_owned(),
    }
}

fn pi_shown(window: &HeadlessMutator) -> PiModelShown {
    window
        .mutator
        .active_chat_settings_menu()
        .expect("the Settings card stands")
        .shown
        .pi_model
        .expect("a Pi chat's card always has its model section")
}

fn recorded_pi_model(window: &HeadlessMutator, identity: &str) -> Option<String> {
    window
        .mutator
        .chat_store
        .read_pi_model_setting(identity)
        .unwrap()
        .map(|setting| setting.id)
}

/// A window whose picker and Settings cards have the Pi double to ask.
fn window_with_pi() -> HeadlessMutator {
    let (temporary, repository) = test_repository_with_providers();
    let executables = ProviderDoubles::prepare(&temporary.path().join("home"), &[Backend::Pi]);
    let mut window = HeadlessMutator::open_with_guardian(temporary, repository);
    window.mutator.executables = executables;
    window.settle_filesystem();
    window.focus();
    window
}

fn press(window: &mut HeadlessMutator, keysym: Keysym) {
    let text = (keysym == Keysym::space).then_some(" ");
    window.press_key(keysym, text);
}

fn picker_list(window: &HeadlessMutator) -> Option<crate::PiModelListState> {
    window.mutator.picker_pi_model_list
}

/// The section names the running Pi's model and choices; picking another asks
/// the chat's host to switch Pi, with the pointer and with the keyboard alone.
#[test]
fn a_running_pi_switches_its_model_from_settings_through_the_host() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(pi_model()));
    window.focus();
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    let first = pi_wire("seeddesk-local-model", "SeedDesk Local Model");
    let second = pi_wire("seeddesk-local-model-two", "SeedDesk Local Model Two");
    window.mutator.chats[index].shared.pi_models = Some(crate::ChatHostPiModelsWire {
        current: Some(first.clone()),
        models: vec![first, second],
    });
    window.draw();
    let asked = |window: &mut HeadlessMutator| {
        std::iter::from_fn(|| window.host_request())
            .map(|request| request.command)
            .find(|command| matches!(command, ChatHostWireCommand::SetPiModel { .. }))
    };
    let switch = ChatHostWireCommand::SetPiModel {
        provider: "seeddesk-local".to_owned(),
        model_id: "seeddesk-local-model-two".to_owned(),
    };

    open_settings(&mut window);
    assert_eq!(pi_shown(&window).standing, PiModelStanding::Running);
    let card = layout(&window).card;
    let section = layout(&window)
        .pi_model
        .expect("a Pi chat's Settings card offers the Pi model field");
    assert!(window
        .mutator
        .chat_settings_pi_model_list_layout()
        .is_none());
    window.click_area(section.field);
    assert_eq!(
        layout(&window).card,
        card,
        "opening the list must not change the card's height"
    );
    let list = window
        .mutator
        .chat_settings_pi_model_list_layout()
        .expect("the list hangs below its field");
    assert_eq!(list.rows.len(), 2);
    window.click_area(list.rows[1].1);
    assert_eq!(asked(&mut window), Some(switch.clone()));
    assert!(window
        .mutator
        .chat_settings_pi_model_list_layout()
        .is_none());
    window.keep_frame("pi-model-dropdown");

    // Tab reaches the field first, Space opens its list, and the list takes
    // the keys that would otherwise scroll the card or walk its controls.
    press(&mut window, Keysym::Tab);
    press(&mut window, Keysym::space);
    let highlighted = |window: &HeadlessMutator| {
        window
            .mutator
            .active_chat_settings_menu()
            .expect("the card stays open")
            .pi_model_list
            .map(|list| list.highlighted)
    };
    assert_eq!(highlighted(&window), Some(0));
    press(&mut window, Keysym::End);
    assert_eq!(highlighted(&window), Some(1));
    press(&mut window, Keysym::Home);
    assert_eq!(highlighted(&window), Some(0));
    press(&mut window, Keysym::Escape);
    assert_eq!(highlighted(&window), None, "Escape puts only the list away");
    press(&mut window, Keysym::space);
    press(&mut window, Keysym::Down);
    press(&mut window, Keysym::Return);
    assert_eq!(asked(&mut window), Some(switch));
}

/// Settings on a chat Pi has not started in reads Pi's own list and records the
/// choice; it starts neither the chat's host nor Pi.
#[test]
fn a_new_pi_chat_chooses_its_model_in_settings_and_nothing_starts() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_with_pi();
    let created = crate::tests_prelude::test_created_record_for_agent(
        CHAT,
        now_unix_ms(),
        ChatAgent::chosen(pi_model()),
    );
    let index = window.store_recorded_chat(&created, &[]);
    window.mutator.active_chat = Some(index);
    window.draw();

    open_settings(&mut window);
    assert_eq!(pi_shown(&window).field_text(), "Reading Pi’s models…");
    let reading = layout(&window);
    window.finish(Lane::PiModels);
    let listed = layout(&window);
    assert_eq!(
        (reading.card, reading.keep_going_switch, reading.switch),
        (listed.card, listed.keep_going_switch, listed.switch),
        "the list arriving moves nothing on the card"
    );
    assert_eq!(pi_shown(&window).field_text(), "Pi default");
    assert_eq!(
        pi_shown(&window).explanation(),
        "Changes this chat’s model. Pi starts on it with your first message."
    );

    let field = listed.pi_model.unwrap().field;
    window.click_area(field);
    let list = window
        .mutator
        .chat_settings_pi_model_list_layout()
        .expect("the list hangs below its field");
    assert_eq!(list.rows.len(), 3, "Pi's default and its two models");
    window.click_area(list.rows[2].1);
    window.settle_filesystem();
    assert_eq!(
        recorded_pi_model(&window, CHAT).as_deref(),
        Some("seeddesk-local-model-two")
    );
    let (width, height) = (window.mutator.width as i32, window.mutator.height as i32);
    assert_eq!(
        window
            .mutator
            .widget_target_geometry(ClickTarget::PiModelToggle, (0.0, 0.0), width, height)
            .0,
        "Pi model: seeddesk-local-model-two · seeddesk-local"
    );

    // Another opening shows the recorded choice, and the default can be taken
    // back.
    window.mutator.close_chat_settings_menu();
    open_settings(&mut window);
    window.finish(Lane::PiModels);
    assert_eq!(pi_shown(&window).selected_row(), Some(2));
    window.click_area(field);
    press(&mut window, Keysym::Home);
    press(&mut window, Keysym::Return);
    window.settle_filesystem();
    assert_eq!(recorded_pi_model(&window, CHAT), None);

    assert!(window.guardian_request().is_none(), "no host was started");
    assert!(window.host_request().is_none());
    assert!(!window.mutator.chats[index].shared.host_start_pending);
}

/// A Pi that answered here and is not running now has nobody to ask.
#[test]
fn a_pi_chat_at_rest_says_when_its_model_can_be_changed() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index) = window_with_chat(ChatAgent::chosen(pi_model()));
    window.mutator.chats[index].chat.core.has_agent_input_ever = true;
    window.mutator.chats[index].chat.core.has_answered_ever = true;
    open_settings(&mut window);
    let shown = pi_shown(&window);
    assert_eq!(shown.standing, PiModelStanding::NotRunning);
    assert_eq!(
        shown.explanation(),
        "Send a message to start Pi; then you can change this chat’s model here."
    );
    let field = layout(&window).pi_model.unwrap().field;
    window.click_area(field);
    assert!(window
        .mutator
        .chat_settings_pi_model_list_layout()
        .is_none());
    assert!(window.host_request().is_none());
}

/// Both places say plainly that Pi's models are being read, could not be read,
/// or are none, and a press on the field asks Pi again.
#[test]
fn a_failed_or_empty_pi_model_list_is_explained_and_can_be_read_again() {
    seeddesk_test_seal::seal_test!();
    // The window's providers are not installed, so listing them fails.
    let (mut window, _) = window_with_chat(ChatAgent::chosen(pi_model()));
    open_settings(&mut window);
    window.finish(Lane::PiModels);
    assert_eq!(
        pi_shown(&window).field_text(),
        "Pi’s models could not be read"
    );
    assert_eq!(
        pi_shown(&window).explanation(),
        "Pi could not list its models. Press the field to try again."
    );
    let field = layout(&window).pi_model.unwrap().field;
    window.click_area(field);
    assert!(window
        .mutator
        .chat_settings_pi_model_list_layout()
        .is_none());
    assert_eq!(pi_shown(&window).field_text(), "Reading Pi’s models…");
    window.finish(Lane::PiModels);
    assert_eq!(
        pi_shown(&window).field_text(),
        "Pi’s models could not be read"
    );

    window.mutator.adopt_pi_models(Ok(Vec::new()));
    assert_eq!(pi_shown(&window).field_text(), "Pi offers no models");
    window.mutator.close_chat_settings_menu();
    window.mutator.open_picker();
    let picker = |window: &HeadlessMutator| {
        window
            .mutator
            .pi_model_shown(PiModelPlace::Picker)
            .expect("the picker's Pi tile carries its model field")
    };
    assert_eq!(picker(&window).field_text(), "Reading Pi’s models…");
    window.finish(Lane::PiModels);
    assert_eq!(
        picker(&window).field_text(),
        "Pi’s models could not be read"
    );
    window.draw();
    window.keep_frame("pi-models-unreadable");

    // A list read earlier outlives a later reading that fails.
    window
        .mutator
        .adopt_pi_models(Ok(vec![pi_wire("one", "One")]));
    window.mutator.read_pi_models();
    window.finish(Lane::PiModels);
    assert_eq!(picker(&window).rows(), 2);
    assert_eq!(picker(&window).field_text(), "Pi default");
}

/// On a real host and Pi double, the model chosen in Settings before the first
/// message starts Pi, and a later choice switches the Pi that runs then.
#[test]
fn a_hosted_new_pi_chat_starts_on_the_model_chosen_in_settings() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted_with(temporary, repository, &[Backend::Pi]);
    headless.focus();
    headless.click_area(crate::new_chat_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
    let pi_choice = headless
        .mutator
        .picker_layout()
        .options
        .into_iter()
        .find(|(choice, _)| *choice == PickerChoice::Single(pi_model()))
        .expect("the picker offers Pi")
        .1;
    headless.click_area(pi_choice);
    headless.run_until("the new Pi chat to be saved", new_pi_chat_is_saved);
    let index = headless.mutator.active_chat.expect("the Pi chat is open");
    let identity = headless.mutator.chats[index].identity().to_owned();

    open_settings(&mut headless);
    headless.run_until("Pi's own model list", |headless| {
        pi_shown(headless).rows() == 3
    });
    headless
        .mutator
        .choose_pi_model(PiModelPlace::ChatSettings, 2);
    headless.run_until("the choice to be recorded", |headless| {
        pi_shown(headless).selected_row() == Some(2)
    });
    let shared = &headless.mutator.chats[index].shared;
    assert!(
        shared.host.is_none() && !shared.host_start_pending,
        "choosing a model starts nothing"
    );
    assert_eq!(pi_commands(&headless), Vec::<serde_json::Value>::new());

    headless.mutator.close_chat_settings_menu();
    send_first_message(&mut headless, &identity, index);
    let commands = pi_commands(&headless);
    assert_eq!(
        started_pi_model(&commands),
        ("seeddesk-local", "seeddesk-local-model-two")
    );
    assert!(
        !commands
            .iter()
            .any(|command| command["type"] == "set_model"),
        "Pi starts directly on the chosen model: {commands:?}"
    );

    // Pi answered, so its own session keeps the model from here on.
    open_settings(&mut headless);
    headless.run_until("the running Pi's models", |headless| {
        pi_shown(headless).standing == PiModelStanding::Running
    });
    headless
        .mutator
        .choose_pi_model(PiModelPlace::ChatSettings, 0);
    headless.run_until("Pi to confirm the chosen model", |headless| {
        pi_shown(headless)
            .model
            .is_some_and(|model| model.id == "seeddesk-local-model")
    });
    assert!(pi_commands(&headless)
        .iter()
        .any(|command| command["type"] == "set_model"
            && command["modelId"] == "seeddesk-local-model"));
    assert_eq!(
        recorded_pi_model(&headless, &identity).as_deref(),
        Some("seeddesk-local-model-two")
    );
}

fn new_pi_chat_is_saved(headless: &mut HeadlessMutator) -> bool {
    headless.mutator.active_chat.is_some_and(|index| {
        headless.mutator.chats[index].chat.agent == ChatAgent::chosen(pi_model())
            && !headless.mutator.chats[index].shared.liveness.is_settling()
            && headless.mutator.workers.filesystem.is_idle()
    })
}

/// Everything the Pi double was started with and told, oldest first.
fn pi_commands(headless: &HeadlessMutator) -> Vec<serde_json::Value> {
    headless
        .hosted()
        .provider_input_log_of(Backend::Pi)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The provider and model Pi's command line named.
fn started_pi_model(commands: &[serde_json::Value]) -> (&str, &str) {
    let arguments = commands
        .iter()
        .find(|command| command["type"] == "startup")
        .expect("Pi recorded its startup arguments")["arguments"]
        .as_array()
        .expect("startup arguments are a list")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>();
    let value = |name: &str| {
        let at = arguments
            .iter()
            .position(|argument| *argument == name)
            .unwrap_or_else(|| panic!("Pi was started without {name}: {arguments:?}"));
        arguments[at + 1]
    };
    (value("--provider"), value("--model"))
}

fn send_first_message(headless: &mut HeadlessMutator, identity: &str, index: usize) {
    headless.draw();
    headless.focus();
    let field = crate::message_field_area(
        headless.mutator.sidebar_width,
        headless.mutator.width as i32,
        headless.mutator.height as i32,
        headless.mutator.field_rows(),
    );
    headless.click_area(field);
    headless.type_text("Fresh");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    headless.press_key(Keysym::Return, None);
    headless.run_until("the first Pi answer", |headless| {
        projection(headless, identity)
            .iter()
            .any(|(speaker, text)| *speaker == Speaker::Agent && text == "Hello from fake Pi")
            && !headless.mutator.chats[index].agent_is_running()
    });
}

fn pi_tile(window: &HeadlessMutator) -> Area {
    window
        .mutator
        .picker_layout()
        .options
        .into_iter()
        .find(|(choice, _)| *choice == PickerChoice::Single(pi_model()))
        .expect("the picker offers Pi")
        .1
}

/// The New Chat and New App pickers share one provider card. Choosing a model in
/// its Pi tile chooses Pi, for that chat and for no later one.
#[test]
fn a_model_chosen_in_a_picker_makes_a_pi_chat_on_it_and_goes_no_further() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_with_pi();
    window.click_area(crate::new_chat_button_area(window.mutator.sidebar_width));
    assert!(
        window.mutator.workers.filesystem.is_idle(),
        "listing Pi's models keeps nothing else waiting"
    );
    window.finish(Lane::PiModels);
    let tile = pi_tile(&window);
    let field = window
        .mutator
        .picker_layout()
        .pi_model_field
        .expect("the Pi tile carries a model field");
    assert!(
        field.x >= tile.x
            && field.y >= tile.y
            && field.x + field.width <= tile.x + tile.width
            && field.y + field.height <= tile.y + tile.height,
        "the model field stands inside the Pi tile: {field:?} in {tile:?}"
    );
    let pi = Some(PickerChoice::Single(pi_model()));
    assert_ne!(window.mutator.picker, pi);
    window.click_area(field);
    let list = window
        .mutator
        .picker_pi_model_list_layout()
        .expect("the list hangs below its field");
    assert_eq!(list.rows.len(), 3, "Pi's default and its two models");
    window.click_area(list.rows[2].1);
    assert_eq!(window.mutator.picker, pi, "the model's choice is Pi's too");
    assert_eq!(picker_list(&window), None);
    press(&mut window, Keysym::Return);
    window.settle_filesystem();
    let new_chat = window.mutator.active_chat.expect("the new Pi chat opened");
    let identity = window.mutator.chats[new_chat].identity().to_owned();
    assert_eq!(
        window.mutator.chats[new_chat].chat.agent,
        ChatAgent::chosen(pi_model())
    );
    assert_eq!(
        recorded_pi_model(&window, &identity).as_deref(),
        Some("seeddesk-local-model-two")
    );

    // New App starts from Pi's default again, and Create follows the list
    // without a press on any tile.
    window.click_area(crate::new_app_button_area(window.mutator.sidebar_width));
    window.settle_filesystem();
    window.finish(Lane::PiModels);
    assert_eq!(window.mutator.picker_pi_model, None);
    assert_ne!(window.mutator.picker, pi);
    let layout = window.mutator.picker_layout();
    let form = layout.form.expect("the New App form stands");
    window.click_area(form.title);
    window.type_text("Focus timer");
    window.click_area(form.description);
    window.type_text("Count down and ring once.");
    window.click_area(layout.pi_model_field.unwrap());
    let list = window.mutator.picker_pi_model_list_layout().unwrap();
    window.click_area(list.rows[1].1);
    window.click_area(form.create);
    window.settle_filesystem();
    window.settle_filesystem();
    let app_chat = window.mutator.active_chat.expect("the new app chat opened");
    let identity = window.mutator.chats[app_chat].identity().to_owned();
    assert_eq!(
        window.mutator.chats[app_chat].chat.agent,
        ChatAgent::chosen(pi_model())
    );
    assert_eq!(
        recorded_pi_model(&window, &identity).as_deref(),
        Some("seeddesk-local-model")
    );

    // An ordinary press on the tile now makes a chat on Pi's default.
    window.mutator.open_picker();
    window.finish(Lane::PiModels);
    window.click((f64::from(tile.x + tile.width / 2), f64::from(tile.y + 10)));
    window.settle_filesystem();
    let plain = window.mutator.active_chat.unwrap();
    let identity = window.mutator.chats[plain].identity().to_owned();
    assert_ne!(plain, app_chat);
    assert_eq!(recorded_pi_model(&window, &identity), None);
}

#[test]
fn the_pickers_pi_model_is_chosen_with_the_keyboard_alone() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_with_pi();
    let pi = Some(PickerChoice::Single(pi_model()));
    window.mutator.open_picker();
    window.finish(Lane::PiModels);
    let highlighted = |window: &HeadlessMutator| picker_list(window).map(|list| list.highlighted);

    press(&mut window, Keysym::Tab);
    assert!(window.mutator.picker_pi_field_focused());
    assert_eq!(window.mutator.picker, pi, "Enter would start what is lit");
    press(&mut window, Keysym::space);
    assert_eq!(highlighted(&window), Some(0));
    press(&mut window, Keysym::Down);
    assert_eq!(highlighted(&window), Some(1));
    press(&mut window, Keysym::End);
    assert_eq!(highlighted(&window), Some(2));
    press(&mut window, Keysym::Home);
    assert_eq!(highlighted(&window), Some(0));
    assert_eq!(window.mutator.picker, pi, "no key reached the tiles behind");
    press(&mut window, Keysym::Escape);
    assert_eq!(highlighted(&window), None);
    assert!(
        window.mutator.picker.is_some(),
        "Escape puts only the list away"
    );
    press(&mut window, Keysym::space);
    press(&mut window, Keysym::End);
    press(&mut window, Keysym::Return);
    assert_eq!(highlighted(&window), None);
    assert!(
        window.mutator.picker.is_some(),
        "Enter in the list only chooses"
    );
    press(&mut window, Keysym::Return);
    window.settle_filesystem();
    let chat = window.mutator.active_chat.expect("Enter started the chat");
    let identity = window.mutator.chats[chat].identity().to_owned();
    assert_eq!(
        recorded_pi_model(&window, &identity).as_deref(),
        Some("seeddesk-local-model-two")
    );

    // In New App the field follows the tiles in the form's own Tab order, and
    // passing it changes nothing.
    window.mutator.open_new_app_picker();
    window.settle_filesystem();
    window.finish(Lane::PiModels);
    let first = window.mutator.picker;
    assert_ne!(first, pi);
    window.type_text("Focus timer");
    press(&mut window, Keysym::Tab);
    window.type_text("Count down and ring once.");
    press(&mut window, Keysym::Tab);
    press(&mut window, Keysym::Tab);
    assert!(!window.mutator.picker_pi_field_focused());
    press(&mut window, Keysym::Tab);
    assert!(window.mutator.picker_pi_field_focused());
    press(&mut window, Keysym::Tab);
    assert!(!window.mutator.picker_pi_field_focused());
    press(&mut window, Keysym::ISO_Left_Tab);
    assert!(window.mutator.picker_pi_field_focused());
    assert_eq!(window.mutator.picker, first);
    press(&mut window, Keysym::space);
    press(&mut window, Keysym::Down);
    press(&mut window, Keysym::Return);
    assert_eq!(window.mutator.picker, pi);
    press(&mut window, Keysym::Return);
    window.settle_filesystem();
    window.settle_filesystem();
    let app = window.mutator.active_chat.expect("Enter created the app");
    assert_ne!(app, chat);
    let identity = window.mutator.chats[app].identity().to_owned();
    assert_eq!(
        recorded_pi_model(&window, &identity).as_deref(),
        Some("seeddesk-local-model")
    );
}

#[test]
fn a_long_pi_model_list_scrolls_with_the_keyboards_highlight() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_with_pi();
    window.mutator.open_picker();
    window.finish(Lane::PiModels);
    let many = (0..90)
        .map(|number| pi_wire(&format!("model-{number}"), ""))
        .collect::<Vec<_>>();
    window.mutator.adopt_pi_models(Ok(many));
    press(&mut window, Keysym::Tab);
    press(&mut window, Keysym::space);
    let shown = |window: &HeadlessMutator| {
        let rows = window.mutator.picker_pi_model_list_layout().unwrap().rows;
        (rows.first().unwrap().0, rows.last().unwrap().0)
    };
    let (first, last) = shown(&window);
    assert!(first == 0 && last < 90, "the window clips the list");
    press(&mut window, Keysym::End);
    assert_eq!(shown(&window).1, 90);
    press(&mut window, Keysym::Home);
    assert_eq!(shown(&window), (first, last));
}

/// A chat another path makes, a fleet's model and a hunt's repair have no place
/// for the choice, so the field does not stand there.
#[test]
fn only_pickers_that_keep_a_pi_model_offer_one() {
    seeddesk_test_seal::seal_test!();
    let mut window = window_with_pi();
    let offered = |window: &HeadlessMutator| {
        (
            window.mutator.picker_layout().pi_model_field.is_some(),
            window.mutator.picker_pi_model_shown().is_some(),
        )
    };
    window.mutator.open_picker();
    window.finish(Lane::PiModels);
    assert_eq!(offered(&window), (true, true));
    window.mutator.fleet_target = Some(CHAT.to_owned());
    assert_eq!(offered(&window), (false, false));
    window.mutator.close_picker();
    window.mutator.open_duplicate_picker(CHAT.to_owned());
    assert_eq!(offered(&window), (false, false));
    press(&mut window, Keysym::Tab);
    assert!(!window.mutator.picker_pi_field_focused());
    window.mutator.close_picker();
}

#[test]
fn a_wishlist_chat_keeps_the_pi_model_chosen_for_it() {
    use crate::harness_wishlist::{Contributor, WishlistStore};
    seeddesk_test_seal::seal_test!();
    let mut window = window_with_pi();
    let store = WishlistStore::open(&window.mutator.chat_store.shared_state_directory).unwrap();
    let entry = store
        .add(
            Contributor::chat(&"a".repeat(32)),
            "A",
            "Gap A",
            "Keep A",
            "Help A",
        )
        .unwrap();
    window.mutator.open_picker();
    window.mutator.wishlist_picker_entry = Some(entry.id);
    window.finish(Lane::PiModels);
    window.mutator.choose_pi_model(PiModelPlace::Picker, 2);
    press(&mut window, Keysym::Return);
    window.settle_filesystem();
    let chat = window
        .mutator
        .active_chat
        .expect("the wishlist chat opened");
    let identity = window.mutator.chats[chat].identity().to_owned();
    assert_eq!(
        window.mutator.chats[chat].chat.agent,
        ChatAgent::chosen(pi_model())
    );
    assert_eq!(
        recorded_pi_model(&window, &identity).as_deref(),
        Some("seeddesk-local-model-two")
    );
}

/// On a real host and Pi double, the model picked in the New Chat picker starts
/// the new chat's Pi session; the first prompt reaches that model without a
/// later switch.
#[test]
fn a_hosted_new_pi_chat_uses_the_picker_model_for_its_first_message() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted_with(temporary, repository, &[Backend::Pi]);
    headless.focus();
    headless.click_area(crate::new_chat_button_area(headless.mutator.sidebar_width));
    headless.run_until("the picker to read Pi's models", |headless| {
        headless.mutator.pi_models.models.len() == 2
    });
    let tile = pi_tile(&headless);
    let field = headless
        .mutator
        .picker_layout()
        .pi_model_field
        .expect("the Pi tile carries a model field");
    headless.click_area(field);
    let list = headless
        .mutator
        .picker_pi_model_list_layout()
        .expect("the list hangs below its field");
    assert_eq!(list.rows.len(), 3);
    headless.click_area(list.rows[2].1);
    headless.click((f64::from(tile.x + tile.width / 2), f64::from(tile.y + 10)));
    headless.run_until("the new Pi chat to be saved", new_pi_chat_is_saved);
    let index = headless.mutator.active_chat.expect("the Pi chat is open");
    let identity = headless.mutator.chats[index].identity().to_owned();
    send_first_message(&mut headless, &identity, index);
    let commands = pi_commands(&headless);
    assert_eq!(
        started_pi_model(&commands),
        ("seeddesk-local", "seeddesk-local-model-two")
    );
    assert!(
        !commands
            .iter()
            .any(|command| command["type"] == "set_model"),
        "the new chat starts directly on the chosen model: {commands:?}"
    );
}
