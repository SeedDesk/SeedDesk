//! Behaviour that lives on the frontend struct itself, checked on a real
//! window with no display. `frontend/headless.rs` describes the harness.

use super::*;
use crate::frontend::auxiliary::OpenedWebAddress;
use crate::frontend::headless::{
    accepted_host_command, colors_match, HeadlessMutator, IssuedActivationToken, Lane,
    DESK_WINDOW_SIZE,
};
use crate::harness_wishlist::{Contributor, Entry, Judgement, Source, WishlistStore};
use crate::{WishlistAction, WishlistOrder};

const FLAKE_CHAT: &str = "00000000000000000000000000000f1a";

fn ctrl_mod() -> Modifiers {
    Modifiers {
        ctrl: true,
        ..Modifiers::default()
    }
}

fn shift_mod() -> Modifiers {
    Modifiers {
        shift: true,
        ..Modifiers::default()
    }
}

fn open_focused_chat(identity: &str) -> (HeadlessMutator, usize) {
    let mut headless = HeadlessMutator::open();
    let index = headless.store_chat(identity);
    headless.mutator.select_chat(index);
    headless.focus();
    (headless, index)
}

fn run_and_deliver(window: &mut HeadlessMutator, lane: Lane) -> String {
    let key = window.run(lane);
    assert_eq!(window.deliver(lane), key);
    key
}

fn deliver_clipboard_read(window: &mut HeadlessMutator) {
    run_and_deliver(window, Lane::Pastes);
    window.mutator.poll_pastes();
}

fn wishlist_id(number: usize) -> String {
    format!("{number:032x}")
}

fn wishlist_ids(numbers: &[usize]) -> Vec<String> {
    numbers.iter().copied().map(wishlist_id).collect()
}

fn wishlist_entry(number: usize, title: &str, supporters: usize) -> Entry {
    Entry {
        id: wishlist_id(number),
        title: title.to_owned(),
        problem: "A task met this gap in the harness.".to_owned(),
        improvement: "Close the gap so the next task can check instead of read.".to_owned(),
        benefit: "The task would have been verified by a test.".to_owned(),
        creator: "a".repeat(32),
        creator_source: Source::Chat,
        created_unix_ms: 1_760_000_000_000 + number as u64 * 86_400_000,
        endorsements: (0..supporters)
            .map(|supporter| Judgement {
                chat: format!("{:032x}", 1_000 + number * 100 + supporter),
                reason: "It met the same gap.".to_owned(),
                created_unix_ms: 1_760_217_600_000 + (number * 100 + supporter) as u64,
                source: Source::Chat,
            })
            .collect(),
        objections: Vec::new(),
        comments: Vec::new(),
        preparation: None,
    }
}

fn seeded_wishlist() -> Vec<Entry> {
    vec![
        wishlist_entry(1, "Explain a fixture's setup failure", 2),
        wishlist_entry(2, "Compare a UI gesture across revisions", 0),
        wishlist_entry(3, "Inspect the test currently running", 1),
    ]
}

fn wishlist_store(headless: &HeadlessMutator) -> WishlistStore {
    WishlistStore::open(&headless.mutator.chat_store.shared_state_directory)
        .expect("open the test repository's wishlist")
}

fn wishlist_panel(headless: &HeadlessMutator) -> (WishlistOrder, Vec<String>) {
    let panel = headless.mutator.wishlist.as_ref().expect("wishlist open");
    (
        panel.order,
        panel.entries.iter().map(|entry| entry.id.clone()).collect(),
    )
}

#[track_caller]
fn wishlist_control(headless: &HeadlessMutator, action: WishlistAction) -> (Area, String) {
    headless
        .mutator
        .wishlist_layout()
        .expect("wishlist open")
        .buttons
        .into_iter()
        .find(|(offered, _, _)| *offered == action)
        .map(|(_, area, label)| (area, label))
        .unwrap_or_else(|| panic!("the open wishlist offers {action:?}"))
}

#[track_caller]
fn click_wishlist_control(headless: &mut HeadlessMutator, action: WishlistAction) -> String {
    let (area, label) = wishlist_control(headless, action);
    headless.click_area(area);
    headless.settle_filesystem();
    label
}

#[track_caller]
fn open_wishlist_from_the_sidebar(headless: &mut HeadlessMutator) {
    headless.turn_on_maintainer_mode();
    headless.click_area(crate::wishlist_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
    assert!(headless.mutator.wishlist.is_some());
}

#[track_caller]
fn open_wishlist_with_entries(headless: &mut HeadlessMutator, entries: &[Entry]) -> WishlistStore {
    let store = wishlist_store(headless);
    store.replace_for_test(entries).expect("seed the wishlist");
    headless.focus();
    open_wishlist_from_the_sidebar(headless);
    store
}

#[track_caller]
fn open_seeded_wishlist(headless: &mut HeadlessMutator) -> WishlistStore {
    open_wishlist_with_entries(headless, &seeded_wishlist())
}

#[track_caller]
fn open_wishlist_selected(with_providers: bool, row: usize) -> (HeadlessMutator, WishlistStore) {
    let mut headless = if with_providers {
        HeadlessMutator::open_with_providers()
    } else {
        HeadlessMutator::open()
    };
    let store = open_seeded_wishlist(&mut headless);
    click_wishlist_control(&mut headless, WishlistAction::Select(row));
    (headless, store)
}

#[track_caller]
fn open_wishlist_create_picker(row: usize) -> (HeadlessMutator, WishlistStore) {
    let (mut headless, store) = open_wishlist_selected(true, row);
    click_wishlist_control(&mut headless, WishlistAction::Create);
    (headless, store)
}

fn assert_wishlist_save_journaled(outcome: &str, priority: u8) {
    let line = crate::recorded_diagnostics()
        .into_iter()
        .rev()
        .find(|line| line.starts_with("mutator_wishlist_chat_saved "))
        .expect("the save leaves its journal line");
    let (message, kept_at) = crate::portals::safe_mutator_journal_message(line.trim_end())
        .expect("the safe journal keeps the save's numbers");
    let fields: Vec<_> = message
        .split_ascii_whitespace()
        .map(|field| field.split_once('=').map_or(field, |(name, _)| name))
        .collect();
    assert_eq!(
        fields,
        [
            "mutator_wishlist_chat_saved",
            "elapsed_ms",
            "outcome",
            "queue_ms"
        ]
    );
    assert!(
        message.contains(&format!(" outcome={outcome} ")),
        "{message}"
    );
    assert_eq!(kept_at, priority);
}

fn copy_from_picture_menu(headless: &mut HeadlessMutator) {
    let menu = headless
        .mutator
        .picture_menu
        .clone()
        .expect("picture menu open");
    let (_, copy) =
        crate::picture_menu_layout(&menu, headless.mutator.width, headless.mutator.height)
            .items
            .into_iter()
            .find(|(item, _)| *item == crate::PictureMenuItem::Copy)
            .expect("the picture menu offers Copy picture");
    headless.click_area(copy);
    headless.settle_filesystem();
    headless.settle();
    assert!(headless.mutator.picture_menu.is_none());
}

fn admit_picture_copy(headless: &mut HeadlessMutator, index: usize, picture: &Path) {
    headless.mutator.picture_menu = Some(PictureMenu {
        chat: headless.mutator.chats[index].identity().to_owned(),
        picture: picture.to_owned(),
        linked: false,
        at: (200, 200),
    });
    headless.mutator.act_on_picture_menu(PictureMenuItem::Copy);
}

fn drawn_transcript_line(headless: &HeadlessMutator, text: &str) -> ((f64, f64), (f64, f64)) {
    let mutator = &headless.mutator;
    let index = mutator.active_chat.expect("a chat is open");
    let chat = &mutator.chats[index].chat;
    let width = i32::try_from(mutator.width).unwrap();
    let layout = layout_transcript(
        &mutator.font,
        chat,
        mutator.sidebar_width,
        width,
        mutator.question_transcript_height(),
        mutator.transcript_top(),
        mutator.thinking_step.is_some(),
        chat_background_tasks_block(&mutator.chats[index]),
        mutator.field_rows(),
        mutator.scale,
    );
    let placed = placed_transcript_lines(
        &layout,
        mutator.sidebar_width,
        width,
        layout.offset_from_end(chat.scroll),
    );
    let line = placed
        .iter()
        .find(|placed| placed.line.text == text)
        .unwrap_or_else(|| panic!("the conversation draws no line reading {text:?}"));
    let y = f64::from(line.top + line.line.height / 2);
    (
        (f64::from(line.left) + 1.0, y),
        (f64::from(line.left + line.line.width) + 4.0, y),
    )
}

fn message_field_edge(headless: &HeadlessMutator) -> (f64, f64) {
    let m = &headless.mutator;
    middle(crate::message_field_edge_band(
        m.sidebar_width,
        i32::try_from(m.width).unwrap(),
        i32::try_from(m.height).unwrap(),
        m.field_rows(),
        m.active_chat_is_mixed(),
    ))
}

fn drawn_message_field_top(headless: &mut HeadlessMutator) -> i32 {
    headless.draw();
    let frame = headless.window_frame();
    let m = &headless.mutator;
    let field = crate::message_field_area(
        m.sidebar_width,
        i32::try_from(m.width).unwrap(),
        i32::try_from(m.height).unwrap(),
        m.field_rows(),
    );
    let column = Area {
        x: field.x + field.width - 40,
        y: 0,
        width: 4,
        height: i32::try_from(m.height).unwrap(),
    };
    frame
        .bounds(Some(column), |color| {
            colors_match(color, themed(|p| p.transcript.message_field_focused), 0)
                || colors_match(color, themed(|p| p.transcript.message_field), 0)
        })
        .expect("the message field is drawn")
        .y
}

fn drawn_input_band_top(headless: &mut HeadlessMutator, field_top: i32) -> i32 {
    headless.draw();
    let column = Area {
        x: headless.mutator.sidebar_width + 10,
        y: field_top - 40,
        width: 4,
        height: 40,
    };
    headless
        .window_frame()
        .bounds(Some(column), |color| {
            colors_match(color, themed(|p| p.transcript.message_field_band), 0)
        })
        .expect("the band the message field stands in is drawn")
        .y
}

fn headless_with_blank_lines() -> (HeadlessMutator, usize) {
    let (mut headless, index) = open_focused_chat("00000000000000000000000000000eda");
    headless.type_text("first");
    headless.hold_modifiers(shift_mod());
    for _ in 0..3 {
        headless.press_key(Keysym::Return, None);
    }
    headless.hold_modifiers(Modifiers::default());
    headless.type_text("last");
    headless.draw();
    assert_eq!(
        headless.mutator.chats[index].chat.input.text(),
        "first\n\n\nlast"
    );
    (headless, index)
}

fn drawn_draft_line_edge(headless: &HeadlessMutator, line: i32) -> (f64, f64) {
    let height = i32::try_from(headless.mutator.height).unwrap();
    (
        f64::from(headless.mutator.sidebar_width + INPUT_TEXT_LEFT + 60),
        f64::from(
            crate::message_field_text_top(height, headless.mutator.field_rows())
                + line * crate::input_line_height(),
        ),
    )
}

fn general_switch_reader(id: crate::SettingId, shared_state_directory: &Path) -> Option<bool> {
    match id {
        crate::SettingId::RootCodeStopsAutomaticMerges => Some(
            seeddesk_workflow::preview_closure::root_code_stops_automatic_merges(
                shared_state_directory,
            ),
        ),
        crate::SettingId::PushLandedWorkToOrigin => Some(
            seeddesk_workflow::origin_push::pushes_landed_work(shared_state_directory),
        ),
        _ => None,
    }
}

fn exited_auxiliary_window() -> Result<Child> {
    Command::new("/bin/true")
        .process_group(0)
        .spawn()
        .context("start the separate-window stand-in")
}

fn press_on_nothing(headless: &mut HeadlessMutator) -> u32 {
    headless.draw();
    let nothing = (
        f64::from(DESK_WINDOW_SIZE.0) * 0.75,
        f64::from(DESK_WINDOW_SIZE.1) * 0.6,
    );
    assert_eq!(headless.mutator.click_target(nothing), None);
    headless.click(nothing);
    let serial = headless.mutator.last_input_serial;
    assert_ne!(serial, 0);
    serial
}

fn reap_stand_ins(headless: &mut HeadlessMutator) {
    for child in &mut headless.mutator.auxiliary_children {
        let _ = child.wait();
    }
}

fn opened_web_addresses() -> Vec<OpenedWebAddress> {
    crate::frontend::auxiliary::OPENED_WEB_ADDRESSES.with(|opened| opened.take())
}

fn opened_with(address: &str, token: Option<&str>) -> OpenedWebAddress {
    OpenedWebAddress {
        address: address.to_owned(),
        activation_token: token.map(str::to_owned),
    }
}

fn web_link_on_screen(headless: &mut HeadlessMutator) -> (f64, f64) {
    link_on_screen(headless, markdown::LinkKind::Web)
}

fn link_on_screen(headless: &mut HeadlessMutator, kind: markdown::LinkKind) -> (f64, f64) {
    headless.draw();
    let (width, height) = DESK_WINDOW_SIZE;
    (0..height)
        .step_by(2)
        .flat_map(|y| {
            (0..width)
                .step_by(4)
                .map(move |x| (f64::from(x) + 0.5, f64::from(y) + 0.5))
        })
        .find(|&pos| {
            matches!(
                headless.mutator.click_target(pos),
                Some(ClickTarget::TranscriptLink(_))
            ) && headless
                .mutator
                .transcript_hit(pos)
                .link
                .is_some_and(|link| link.kind == kind)
        })
        .unwrap_or_else(|| panic!("the open chat shows its {kind:?} link"))
}

fn flake_check(name: &str, standing: FlakeCheckStanding) -> FlakeCheckWire {
    FlakeCheckWire {
        identity: format!("root:{name}"),
        name: name.to_owned(),
        tier: "root".to_owned(),
        container: "seeddesk-mutator".to_owned(),
        fingerprint: format!("{name}-v1"),
        standing,
        passed_runs: 0,
        job: None,
        path: None,
    }
}

fn flake_gate_fixture() -> FlakeGateWire {
    FlakeGateWire {
        required_repetitions: 5,
        checks: vec![
            flake_check("focus_follows_keyboard", FlakeCheckStanding::Outstanding),
            flake_check(
                "a_row_lights_under_the_pointer",
                FlakeCheckStanding::Failed {
                    attempted: 2,
                    passed: 1,
                    detail: "the pointer never reported the press".to_owned(),
                },
            ),
            flake_check("an_established_test", FlakeCheckStanding::Repeated),
        ],
        omitted: 0,
        running: None,
    }
}

fn chat_owing_the_flake_gate(headless: &mut HeadlessMutator, gate: FlakeGateWire) -> usize {
    let index = headless.store_chat(FLAKE_CHAT);
    headless.mutator.select_chat(index);
    headless.attach_host(index);
    let entry = &mut headless.mutator.chats[index];
    entry.shared.liveness = live_ready_liveness();
    entry.shared.flake_gate = Some(gate);
    index
}

fn sign_off_standing_when_a_diagnostic_request_arrives(
    headless: &mut HeadlessMutator,
) -> (usize, DiagnosticConsentWire) {
    let index = chat_owing_the_flake_gate(headless, flake_gate_fixture());
    headless.focus();
    headless.mutator.open_flake_gate();
    headless
        .mutator
        .begin_flake_sign_off(None, FlakeSignOffScope::Tests);
    headless.draw();
    assert!(headless.mutator.flake_sign_off_is_presented());
    while headless.host_request().is_some() {}

    let request = test_diagnostic_consent_wire();
    headless.mutator.chats[index].shared.pending_diagnostic = Some(request.clone());
    headless.mutator.frames.invalidate();
    headless.draw();
    assert_eq!(
        headless.mutator.selected_approval_card(),
        Some(ApprovalCard::FlakeSignOff)
    );
    assert!(headless.mutator.active_pending_diagnostic().is_none());
    assert_eq!(headless.mutator.presented_diagnostic_consent, None);
    (index, request)
}

fn catalog_job_id(headless: &HeadlessMutator, job: usize) -> String {
    let Some(Ok(catalog)) = &headless.mutator.test_jobs.as_ref().unwrap().catalog else {
        panic!("the catalog was read");
    };
    catalog.jobs[job].id.clone()
}

fn drawn_lines(headless: &HeadlessMutator) -> Vec<String> {
    headless
        .mutator
        .shown_text
        .shown
        .lines()
        .iter()
        .map(|line| line.text.to_string())
        .collect()
}

pub(super) fn window_awaiting_confirmation(
    session: &str,
    window: u64,
    epoch: u64,
) -> seeddesk_core::window_access::WindowSessionStatus {
    use seeddesk_core::window_access::{WindowGeometry, WindowInfo, WindowSessionStatus};
    WindowSessionStatus {
        session: session.to_owned(),
        epoch,
        phase: "confirmation".to_owned(),
        windows: Vec::new(),
        pending: Some(WindowInfo {
            window,
            title: "Terminal".to_owned(),
            geometry: WindowGeometry {
                epoch,
                origin_x: 0,
                origin_y: 0,
                width: 400,
                height: 300,
                scale_percent: 100,
            },
            hidden: false,
            input_ready: false,
            input: Default::default(),
        }),
        detail: None,
        held_keys: Vec::new(),
        held_buttons: Vec::new(),
        input_paused: false,
        badge_presses: 0,
        label: String::new(),
        tint: 0,
    }
}

fn sdscheduler_status_json(active: Value, queues: Value, machines: Value) -> Value {
    serde_json::json!({
        "done": true,
        "protocol_version": 1,
        "slots": 4,
        "draining": false,
        "active": active,
        "waiting": [],
        "queues": queues,
        "runs": [],
        "machines": machines
    })
}

fn idle_sdscheduler_status_json() -> Value {
    sdscheduler_status_json(
        serde_json::json!([]),
        serde_json::json!({}),
        serde_json::json!([{"runner": "local", "running": 0, "state": "online"}]),
    )
}

fn open_test_jobs_on_fixture(headless: &mut HeadlessMutator, extra: usize) {
    headless.mutator.open_test_jobs();
    headless.mutator.next_test_jobs_refresh =
        seeddesk_core::clock::behaviour() + Duration::from_secs(3600);
    let mut panel = crate::test_jobs_with_chat_runs(crate::test_jobs_fixture(), extra);
    panel.tab = crate::TestJobsTab::Running;
    *headless.mutator.test_jobs = Some(panel);
    headless.draw();
}

fn test_jobs_shown(layout: &crate::TestJobsLayout) -> String {
    let lines: Vec<_> = layout
        .lines
        .iter()
        .map(|(area, line)| format!("{area:?} {}", line.describe()))
        .collect();
    format!(
        "{lines:#?}\n{:?}\n{:?}\nmost scroll {}",
        layout.buttons,
        layout.tiles.len(),
        layout.max_scroll
    )
}

fn fresh_test_jobs_shown(headless: &HeadlessMutator) -> String {
    let m = &headless.mutator;
    test_jobs_shown(&crate::test_jobs_layout(
        m.test_jobs.as_ref().unwrap(),
        &m.test_jobs_chat_title(),
        &m.font,
        m.sidebar_width,
        m.width,
        m.content_page_height(),
        m.content_top(),
    ))
}

fn lane_named(window: &HeadlessMutator, name: &str) -> Lane {
    let queued = window.queued();
    queued
        .iter()
        .find(|q| q.lane.name() == name)
        .unwrap_or_else(|| panic!("no lane named {name}: {queued:?}"))
        .lane
}

fn queued_in(window: &HeadlessMutator, lane: Lane) -> crate::frontend::headless::Queued {
    window
        .queued()
        .into_iter()
        .find(|q| q.lane == lane)
        .expect("the window lists every lane")
}

#[test]
#[should_panic(expected = "runs only sealed off from the host")]
fn a_headless_window_refuses_to_open_in_an_unsealed_test() {
    let _ = HeadlessMutator::open();
}

#[test]
fn headless_window_lifecycle_input_selection_and_field_scrolling() {
    seeddesk_test_seal::seal_test!();

    {
        let mut h = HeadlessMutator::open();
        assert_eq!((h.mutator.width, h.mutator.height), DESK_WINDOW_SIZE);
        let presented = |h: &HeadlessMutator| {
            !h.mutator.frames.is_dirty() && !h.mutator.frames.callback_pending()
        };
        h.draw();
        assert!(presented(&h));
        h.resize(1100, 700);
        h.draw();
        assert!(presented(&h));
        for _ in 0..(MAX_MUTATOR_FRAME_BUFFERS * 2) {
            h.mutator.frames.invalidate();
            h.draw();
            assert!(presented(&h));
        }
        assert!(h.mutator.buffers.len() <= MAX_MUTATOR_FRAME_BUFFERS);
        assert_eq!(h.mutator.last_render_error, None);
    }

    {
        const MAIN: &str = "11111111111111111111111111111111";
        let id = "000000000000000000000000000000ac";
        let (mut h, idx) = open_focused_chat(id);
        h.settle_filesystem();
        h.mutator.next_usage_refresh =
            seeddesk_core::clock::behaviour() + Duration::from_secs(24 * 60 * 60);
        let model = h.mutator.chats[idx].chat.agent.model().unwrap();
        let provider = crate::AccountProvider::of(model.backend().unwrap()).unwrap();
        let mut listed = crate::ProviderAccounts::new(provider.label());
        listed.accounts[0].name = Some("Second".into());
        let mut main = crate::ProviderAccount::default_account(provider.label());
        main.id = MAIN.into();
        main.name = Some("Main".into());
        listed.accounts.push(main);
        h.mutator.settings.accounts.get_mut(provider).accounts = listed.clone();
        let control = |h: &HeadlessMutator| {
            h.mutator
                .prepared_fleet_control(PreparedControl::Account { line: 0 })
                .map(|c| c.shown)
        };
        assert_eq!(control(&h), None);
        h.mutator.chats[idx].chat.prepared = vec!["Take this task on".into()];
        h.mutator.frames.invalidate();
        let area = control(&h).unwrap();
        h.click_area(area);
        let menu = h.mutator.active_account_menu().unwrap();
        assert_eq!(
            menu.choices
                .iter()
                .map(|(_, l)| l.as_str())
                .collect::<Vec<_>>(),
            ["Auto", "Second", "Main"]
        );
        let rows = crate::account_menu_layout(menu, h.mutator.width, h.mutator.height);
        let (main_row, auto_row) = (rows.items[2].1, rows.items[0].1);
        h.click_area(main_row);
        assert!(h.mutator.account_menu.is_none());
        let chat = &h.mutator.chats[idx].chat;
        assert_eq!(chat.start_accounts.account(model), Some(MAIN));
        assert_eq!(
            crate::prepared_account_offers(chat, &h.mutator.settings.accounts)[0]
                .as_ref()
                .map(|o| o.label.as_str()),
            Some("Main")
        );
        h.settle_filesystem();
        assert_eq!(
            h.mutator
                .chat_store
                .read_chat_start_accounts(id)
                .account(model),
            Some(MAIN)
        );
        h.mutator.settings.accounts.get_mut(provider).accounts = listed.clone();
        h.click_area(area);
        assert!(h.mutator.active_account_menu().is_some());
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.account_menu.is_none());
        assert_eq!(
            h.mutator.chats[idx].chat.start_accounts.account(model),
            Some(MAIN)
        );
        h.mutator.settings.accounts.get_mut(provider).accounts = listed;
        h.click_area(area);
        h.click_area(auto_row);
        assert_eq!(
            h.mutator.chats[idx].chat.start_accounts.account(model),
            None
        );
        h.settle_filesystem();
        assert!(!h.mutator.chat_store.start_accounts_path(id).exists());
    }

    {
        let (mut h, _) = open_focused_chat("000000000000000000000000000000e5");
        let resting_notice = h.mutator.notice.clone();
        h.ctrl_key(Keysym::f);
        assert!(h.mutator.find.is_some());
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.find.is_none() && !h.mutator.exit);
        for _ in 1..=4 {
            h.press_key(Keysym::Escape, None);
            assert!(!h.mutator.exit && h.mutator.notice == resting_notice);
        }
        h.ctrl_key(Keysym::f);
        assert!(h.mutator.find.is_some());
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.find.is_none() && !h.mutator.exit);
        h.click_area(window_control_area(h.mutator.width, WindowControl::Close));
        h.settle_filesystem();
        h.settle_draft_store();
        assert!(h.mutator.exit);
    }

    {
        let mut h = HeadlessMutator::open();
        let idx = h.store_chat("00000000000000000000000000000051");
        h.mutator.select_chat(idx);
        h.attach_host(idx);
        h.mutator.chats[idx].chat.input =
            Editor::with_text("and this is what I wrote after".to_owned());
        h.mutator.chats[idx].shared.pending_submission = Some(pending_submission(
            "7a7a7a7a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
            "look at the printing service",
        ));
        h.mutator.stop_active_agent();
        let req = h.host_request().unwrap();
        assert!(matches!(req.command, ChatHostWireCommand::Stop));
        let reply = accepted_host_command(&req, "stopped");
        h.answer_host(req, reply);
        h.mutator.poll_frontend_host_operations();
        assert!(h.mutator.chats[idx].shared.pending_submission.is_none());
        assert_eq!(
            h.mutator.chats[idx].chat.input.text(),
            "look at the printing service\n\nand this is what I wrote after"
        );
        assert!(h.mutator.notice.is_none());
        h.mutator.dispatch_durable_submissions();
        assert!(h.host_request().is_none());
    }

    {
        let (mut h, idx) = HeadlessMutator::open_live_chat("000000000000000000000000000005a9");
        h.mutator.chats[idx].chat.status = ChatStatus::Ready;
        h.mutator.chats[idx].shared.prompt_suggestion = Some("run the tests".to_owned());
        assert_eq!(
            h.mutator.chats[idx].offered_prompt_suggestion(),
            Some("run the tests")
        );
        h.press_key(Keysym::Right, None);
        assert_eq!(h.mutator.chats[idx].chat.input.text(), "run the tests");
        assert_eq!(
            h.mutator.chats[idx].chat.input.caret(),
            "run the tests".len()
        );
        assert_eq!(h.mutator.chats[idx].offered_prompt_suggestion(), None);
        h.press_key(Keysym::Right, None);
        assert_eq!(h.mutator.chats[idx].chat.input.text(), "run the tests");
        h.mutator.undo_input();
        assert_eq!(h.mutator.chats[idx].chat.input.text(), "");
        h.press_key(Keysym::Tab, None);
        assert_eq!(h.mutator.chats[idx].chat.input.text(), "run the tests");
        h.mutator.chats[idx].chat.input = Editor::default();
        h.mutator.chats[idx].chat.status = ChatStatus::Streaming;
        assert_eq!(h.mutator.chats[idx].offered_prompt_suggestion(), None);
        h.press_key(Keysym::Tab, None);
        h.press_key(Keysym::Right, None);
        assert_eq!(h.mutator.chats[idx].chat.input.text(), "");
    }

    {
        let (mut h, idx) = open_focused_chat("00000000000000000000000000000f1d");
        let answer = "The passage worth keeping";
        h.mutator.chats[idx]
            .chat
            .messages
            .push(test_message(Speaker::Agent, answer));
        h.mutator.chats[idx].chat.invalidate_layout();
        h.ctrl_key(Keysym::f);
        assert!(h.mutator.find.is_some());
        h.type_text("passage");
        let (from, to) = drawn_transcript_line(&h, answer);
        h.sweep(from, to);
        assert!(h.mutator.chats[idx]
            .chat
            .selection
            .is_some_and(|s| !s.is_empty()));
        h.hold_modifiers(ctrl_mod());
        h.press_key(Keysym::c, None);
        assert_eq!(h.copied_text().as_deref(), Some(answer));
        h.press_key(Keysym::a, None);
        h.press_key(Keysym::c, None);
        assert_eq!(h.copied_text().as_deref(), Some("passage"));
        h.hold_modifiers(Modifiers::default());
        h.sweep(from, to);
        assert_eq!(
            h.mutator
                .find
                .as_ref()
                .and_then(|f| f.query.selected_text()),
            None
        );
        h.ctrl_key(Keysym::c);
        assert_eq!(h.copied_text().as_deref(), Some(answer));
    }

    {
        let (mut h, idx) = open_focused_chat("00000000000000000000000000000d0c");
        let answer = "Wonderful words follow here";
        h.mutator.chats[idx]
            .chat
            .messages
            .push(test_message(Speaker::Agent, answer));
        h.mutator.chats[idx].chat.invalidate_layout();
        let (start, end) = drawn_transcript_line(&h, answer);
        let inside = (start.0 + 3.0, start.1);
        assert_eq!(h.mutator.chats[idx].chat.scroll, TranscriptScroll::Newest);
        h.double_click(inside);
        h.ctrl_key(Keysym::c);
        assert_eq!(h.copied_text().as_deref(), Some("Wonderful"));
        assert!(matches!(
            h.mutator.chats[idx].chat.scroll,
            TranscriptScroll::Held { .. }
        ));
        h.double_sweep(inside, start);
        h.ctrl_key(Keysym::c);
        assert_eq!(h.copied_text().as_deref(), Some("Wonderful"));
        h.double_sweep(inside, end);
        h.ctrl_key(Keysym::c);
        assert_eq!(h.copied_text().as_deref(), Some(answer));
        h.click(inside);
        assert_eq!(h.mutator.chats[idx].chat.selection, None);
    }

    {
        let (mut h, idx) = open_focused_chat("00000000000000000000000000000ed9");
        let height = i32::try_from(h.mutator.height).unwrap();
        let line = f64::from(crate::input_line_height());
        assert_eq!(h.mutator.field_rows(), 1);
        let resting_top = drawn_message_field_top(&mut h);
        assert_eq!(resting_top, crate::message_field_top(height, 1));
        let t_bottom = |h: &HeadlessMutator| {
            transcript_band(
                h.mutator.question_transcript_height(),
                h.mutator.transcript_top(),
                false,
                h.mutator.field_rows(),
            )
            .1
        };
        let resting_t = t_bottom(&h);
        let edge = message_field_edge(&h);
        h.point_at(edge);
        assert_eq!(h.mutator.standing_cursor, Some(Shape::NsResize));
        h.point_at((edge.0, edge.1 + 20.0));
        assert_eq!(h.mutator.standing_cursor, Some(Shape::Default));
        h.point_at((edge.0, edge.1 - 60.0));
        assert_eq!(h.mutator.standing_cursor, Some(Shape::Default));

        let band_top = drawn_input_band_top(&mut h, resting_top);
        assert_eq!(band_top, resting_top - crate::INPUT_BAND_MARGIN);
        let corner = (f64::from(h.mutator.sidebar_width + 10), f64::from(band_top));
        h.point_at(corner);
        assert_eq!(h.mutator.standing_cursor, Some(Shape::NsResize));
        h.point_at((corner.0, corner.1 - 1.0));
        assert_eq!(h.mutator.standing_cursor, Some(Shape::Default));
        h.sweep(corner, (corner.0, corner.1 - line));
        assert_eq!(h.mutator.field_rows(), 2);
        h.sweep((corner.0, corner.1 - line), corner);
        assert_eq!(h.mutator.field_rows(), 1);

        h.sweep(edge, (edge.0, edge.1 - 5.0 * line));
        assert_eq!(
            (h.mutator.dragged_field_rows, h.mutator.field_rows()),
            (6, 6)
        );
        let raised_top = drawn_message_field_top(&mut h);
        assert_eq!(raised_top, crate::message_field_top(height, 6));
        assert_eq!(resting_t - t_bottom(&h), resting_top - raised_top);
        assert_eq!(h.mutator.standing_cursor, Some(Shape::NsResize));
        assert!(
            h.mutator.chats[idx].chat.input.text().is_empty()
                && h.mutator.chats[idx].chat.input.selection().is_none()
        );

        h.mutator.chats[idx].chat.input = Editor::with_text("a\nb\nc".to_owned());
        assert_eq!(h.mutator.field_rows(), 6);
        h.mutator.chats[idx].chat.input = Editor::with_text(["line"; 12].join("\n"));
        assert_eq!(h.mutator.field_rows(), 6);
        assert!(h.mutator.field_scrolls());

        let edge = message_field_edge(&h);
        h.sweep(edge, (edge.0, edge.1 + 4.0 * line));
        assert_eq!(
            (h.mutator.field_rows(), h.mutator.dragged_field_rows),
            (INPUT_MAX_ROWS, 1)
        );
        h.mutator.chats[idx].chat.input = Editor::default();
        assert_eq!(h.mutator.field_rows(), 1);

        let edge = message_field_edge(&h);
        h.sweep(edge, (edge.0, -2_000.0));
        let room =
            crate::message_field_room(h.mutator.sidebar_width, h.mutator.width, height, false);
        assert_eq!(
            (h.mutator.dragged_field_rows, h.mutator.field_rows()),
            (room, room)
        );
        assert_eq!(
            drawn_message_field_top(&mut h),
            crate::message_field_top(height, room)
        );
        let other = h.store_chat("00000000000000000000000000000eda");
        h.mutator.select_chat(other);
        assert_eq!(h.mutator.field_rows(), room);
    }

    {
        let (mut h, idx) = open_focused_chat("00000000000000000000000000000edb");
        h.mutator.chats[idx].chat.input = Editor::with_text(["line"; 40].join("\n"));
        h.draw();
        assert!(h.mutator.field_scrolls());
        let caret = h.mutator.chats[idx].chat.input.caret();
        let bar = h.mutator.scrollbar(ScrollBand::MessageField).unwrap();
        let (start, span) = bar.thumb().unwrap();
        let col = f64::from(bar.x + scrollbar_width() / 2);
        let below = f64::from(bar.track_top + start + span + (bar.track_height - start - span) / 2);
        assert_eq!(
            h.mutator.click_target((col, below)),
            Some(ClickTarget::Scrollbar(ScrollBand::MessageField))
        );
        h.click((col, below));
        assert_eq!(
            i64::try_from(h.mutator.chats[idx].chat.input_scroll).unwrap(),
            (bar.held() + bar.visible).min(bar.travel())
        );
        let bar = h.mutator.scrollbar(ScrollBand::MessageField).unwrap();
        let (start, span) = bar.thumb().unwrap();
        h.sweep(
            (col, f64::from(bar.track_top + start + span / 2)),
            (col, f64::from(bar.track_top + bar.track_height + 40)),
        );
        assert_eq!(
            i64::try_from(h.mutator.chats[idx].chat.input_scroll).unwrap(),
            bar.travel()
        );
        let bar = h.mutator.scrollbar(ScrollBand::MessageField).unwrap();
        let (start, span) = bar.thumb().unwrap();
        h.sweep(
            (col, f64::from(bar.track_top + start + span / 2)),
            (col, f64::from(bar.track_top - 40)),
        );
        assert_eq!(h.mutator.chats[idx].chat.input_scroll, 0);
        assert_eq!(h.mutator.chats[idx].chat.input.caret(), caret);
        assert!(h.mutator.chats[idx].chat.input.selection().is_none());
        h.keep_frame("message-field-scrollbar");
        assert_eq!(h.mutator.last_render_error, None);
    }

    {
        let mut w = HeadlessMutator::open();
        w.draw();
        let free = (
            f64::from(w.mutator.sidebar_width) + 48.0,
            f64::from(crate::header_height(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH)) / 2.0,
        );
        assert!(
            crate::header_drag_area(w.mutator.sidebar_width, w.mutator.width)
                .contains(free.0, free.1)
        );
        w.click(free);
        assert!(w.window_requests().is_empty());
        w.double_click(free);
        assert_eq!(w.window_requests(), ["set_maximized"]);
        w.configure_maximized(true);
        w.double_click(free);
        assert_eq!(w.window_requests(), ["set_maximized", "unset_maximized"]);
        w.configure_maximized(false);
        w.sweep(free, free);
        assert_eq!(w.window_requests().len(), 2);
        w.sweep(free, (free.0 + 80.0, free.1 + 30.0));
        assert_eq!(w.window_requests().last().copied(), Some("move"));
    }

    for (pressed, released, expected) in [
        (-1.0, 1.0, "first\nmiddle\n\nlast"),
        (1.0, -1.0, "first\n\nmiddle\nlast"),
        (-1.0, 4.0, "first\nmiddle\n\nlast"),
    ] {
        let (mut h, idx) = headless_with_blank_lines();
        let edge = drawn_draft_line_edge(&h, 2);
        h.sweep((edge.0, edge.1 + pressed), (edge.0, edge.1 + released));
        assert_eq!(h.mutator.chats[idx].chat.input.selection(), None);
        h.type_text("middle");
        assert_eq!(h.mutator.chats[idx].chat.input.text(), expected);
    }
    {
        let (mut h, idx) = headless_with_blank_lines();
        let edge = drawn_draft_line_edge(&h, 2);
        h.double_click((edge.0, edge.1 + 6.0));
        h.type_text("middle");
        assert_eq!(
            h.mutator.chats[idx].chat.input.text(),
            "first\n\nmiddle\nlast"
        );
    }
    {
        let (mut h, idx) = headless_with_blank_lines();
        let line = f64::from(crate::input_line_height());
        let from = drawn_draft_line_edge(&h, 1);
        let from = (from.0, from.1 + line / 2.0);
        let marked = |h: &mut HeadlessMutator, row: i32| {
            h.draw();
            let edge = drawn_draft_line_edge(h, row);
            let band = Area {
                x: h.mutator.sidebar_width + INPUT_TEXT_LEFT,
                y: edge.1 as i32,
                width: 60,
                height: crate::input_line_height(),
            };
            h.window_frame()
                .bounds(Some(band), |c| {
                    colors_match(c, themed(|p| p.window.selection), 0)
                })
                .is_some()
        };
        for row in 0..4 {
            assert!(!marked(&mut h, row));
        }
        h.sweep(from, (from.0, from.1 + line));
        assert_eq!(h.mutator.chats[idx].chat.input.selection(), Some(6..7));
        for row in 0..4 {
            assert_eq!(marked(&mut h, row), row == 1, "row {row}");
        }
    }
}

#[test]
fn wishlist_panel_order_refresh_scrolling_comments_and_deletion() {
    seeddesk_test_seal::seal_test!();

    {
        let mut w = HeadlessMutator::open();
        let mut entries = seeded_wishlist();
        entries[0].problem = "Synthetic café paragraph for scrolling. ".repeat(80);
        wishlist_store(&w).replace_for_test(&entries).unwrap();
        w.focus();
        open_wishlist_from_the_sidebar(&mut w);
        w.settle_filesystem();
        let exec = w.take_disk_queue();
        w.mutator.act_on_wishlist(WishlistAction::Select(0));
        assert!(w.mutator.wishlist_layout().unwrap().detail.is_empty());
        w.mutator.scroll_wishlist(i32::MAX);
        let old = exec.execute_next().unwrap();
        w.resize(700, 600);
        exec.deliver(old);
        w.mutator.poll_filesystem();
        assert!(w.mutator.wishlist_layout().unwrap().detail.is_empty());
        let current = exec.execute_next().unwrap();
        assert!(exec.execute_next().is_none());
        exec.deliver(current);
        w.mutator.poll_filesystem();
        let initial = w.mutator.wishlist_layout().unwrap();
        assert!(initial.max_scroll > 0);
        assert_eq!(
            w.mutator.wishlist.as_ref().unwrap().scroll,
            initial.max_scroll
        );
        w.mutator.scroll_wishlist(-3);
        let scrolled = w.mutator.wishlist_layout().unwrap();
        assert!(std::sync::Arc::ptr_eq(&initial.detail, &scrolled.detail));
        assert!(exec.execute_next().is_none());
        w.mutator.act_on_wishlist(WishlistAction::Select(1));
        let leaving = exec.execute_next().unwrap();
        w.mutator.act_on_wishlist(WishlistAction::Back);
        exec.deliver(leaving);
        w.mutator.poll_filesystem();
        assert!(w.mutator.wishlist.as_ref().unwrap().selected.is_none());
        assert!(w.mutator.wishlist_layout().unwrap().detail.is_empty());
        assert!(exec.execute_next().is_none());
    }

    {
        let mut h = HeadlessMutator::open();
        let entries = seeded_wishlist();
        let store = wishlist_store(&h);
        store.replace_for_test(&entries).unwrap();
        let chats = h.mutator.chat_store.clone();
        for id in [&entries[0].creator, &entries[0].endorsements[0].chat] {
            chats
                .write_coordinator_setting(
                    id,
                    &crate::CoordinatorSetting {
                        enabled: true,
                        inherit_subagent_limits: false,
                        allowed: BTreeSet::new(),
                        set_by: crate::CoordinatorSetter::Person,
                    },
                )
                .unwrap();
        }
        assert!(h.mutator.chats.is_empty());
        h.focus();
        open_wishlist_from_the_sidebar(&mut h);
        let panel = h.mutator.wishlist.as_ref().unwrap();
        assert_eq!(panel.coordinator_endorsements(&panel.entries[0]), 1);
        assert_eq!(panel.entries, entries);
        let layout = h.mutator.wishlist_layout().unwrap();
        assert!(layout.lines.iter().any(|r| r.coordinator_support == 1));
        assert!(layout.tiles.iter().any(|(_, s)| *s == 2));
        chats
            .change_coordinator_setting(
                &entries[0].endorsements[0].chat,
                &crate::CoordinatorChange::SwitchOff,
            )
            .unwrap();
        h.draw();
        assert_eq!(
            h.mutator
                .wishlist
                .as_ref()
                .unwrap()
                .coordinator_endorsements(&entries[0]),
            1
        );
        click_wishlist_control(&mut h, WishlistAction::Refresh);
        assert!(h
            .mutator
            .wishlist_layout()
            .unwrap()
            .lines
            .iter()
            .all(|r| r.coordinator_support == 0));
        assert_eq!(store.entries().unwrap(), entries);
    }

    {
        let mut h = HeadlessMutator::open();
        let chat = h.store_chat("0000000000000000000000000000c0de");
        let store = open_seeded_wishlist(&mut h);
        assert_eq!(
            wishlist_panel(&h),
            (WishlistOrder::OldestFirst, wishlist_ids(&[1, 2, 3]))
        );
        click_wishlist_control(&mut h, WishlistAction::SortBy(WishlistOrder::MostEndorsed));
        assert_eq!(
            wishlist_panel(&h),
            (WishlistOrder::MostEndorsed, wishlist_ids(&[1, 3, 2]))
        );
        h.keep_frame("most-endorsed");
        assert_eq!(h.mutator.last_render_error, None);

        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.wishlist.is_none());
        for supporter in 0..3 {
            store
                .endorse(
                    &wishlist_id(2),
                    Contributor::chat(&format!("{:032x}", 9_000 + supporter)),
                    "This gap slowed my task as well.",
                )
                .unwrap();
        }
        open_wishlist_from_the_sidebar(&mut h);
        assert_eq!(
            wishlist_panel(&h),
            (WishlistOrder::MostEndorsed, wishlist_ids(&[2, 1, 3]))
        );

        let closes: [&dyn Fn(&mut HeadlessMutator); 3] = [
            &|h| {
                h.pick_window_menu(WindowMenuEntry::Settings);
                h.settle_filesystem();
                assert!(h.mutator.settings_open);
            },
            &|h| {
                h.pick_window_menu(WindowMenuEntry::MergeManager);
                h.settle_filesystem();
                assert!(h.mutator.manager_open);
            },
            &|h| {
                h.mutator.select_chat(chat);
                assert_eq!(h.mutator.active_chat, Some(chat));
            },
        ];
        for closing in closes {
            closing(&mut h);
            assert!(h.mutator.wishlist.is_none());
            assert_eq!(h.mutator.wishlist_order, WishlistOrder::MostEndorsed);
            open_wishlist_from_the_sidebar(&mut h);
            assert_eq!(
                wishlist_panel(&h),
                (WishlistOrder::MostEndorsed, wishlist_ids(&[2, 1, 3]))
            );
        }
    }

    {
        let mut h = HeadlessMutator::open();
        let store = open_seeded_wishlist(&mut h);
        click_wishlist_control(&mut h, WishlistAction::SortBy(WishlistOrder::MostEndorsed));
        let row = h
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .position(|e| e.id == wishlist_id(3))
            .unwrap();
        click_wishlist_control(&mut h, WishlistAction::Select(row));
        click_wishlist_control(&mut h, WishlistAction::Back);
        let mut changed = seeded_wishlist();
        changed.push(wishlist_entry(4, "Measure the frontend's frame cost", 5));
        store.replace_for_test(&changed).unwrap();
        h.draw();
        assert_eq!(
            wishlist_panel(&h),
            (WishlistOrder::MostEndorsed, wishlist_ids(&[1, 3, 2]))
        );
        click_wishlist_control(&mut h, WishlistAction::Refresh);
        assert_eq!(
            wishlist_panel(&h),
            (WishlistOrder::MostEndorsed, wishlist_ids(&[4, 1, 3, 2]))
        );
        store.replace_for_test(&changed[1..]).unwrap();
        h.press_key(Keysym::Escape, None);
        open_wishlist_from_the_sidebar(&mut h);
        assert_eq!(
            wishlist_panel(&h),
            (WishlistOrder::MostEndorsed, wishlist_ids(&[4, 3, 2]))
        );
        let panel = h.mutator.wishlist.as_ref().unwrap();
        assert_eq!((panel.selected.as_deref(), panel.scroll), (None, 0));
    }

    {
        let mut h = HeadlessMutator::open();
        let store = open_seeded_wishlist(&mut h);
        assert_eq!(
            click_wishlist_control(&mut h, WishlistAction::DeleteRow(1)),
            "✕"
        );
        assert!(h.mutator.wishlist.as_ref().unwrap().selected.is_none());
        assert_eq!(
            wishlist_panel(&h),
            (WishlistOrder::OldestFirst, wishlist_ids(&[1, 3]))
        );
        assert_eq!(
            store
                .entries()
                .unwrap()
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>(),
            wishlist_ids(&[1, 3])
        );
        assert_eq!(h.mutator.notice, None);
    }

    {
        let mut h = HeadlessMutator::open();
        let entries: Vec<Entry> = (1..=30)
            .map(|n| wishlist_entry(n, &format!("Harness gap {n}"), 0))
            .collect();
        open_wishlist_with_entries(&mut h, &entries);
        let scroll = |h: &HeadlessMutator| h.mutator.wishlist.as_ref().unwrap().scroll;
        let bar = h.mutator.scrollbar(ScrollBand::Wishlist).unwrap();
        let (start, span) = bar.thumb().unwrap();
        let col = f64::from(bar.x + scrollbar_width() / 2);
        let below = f64::from(bar.track_top + start + span + (bar.track_height - start - span) / 2);
        h.click((col, below));
        h.settle_filesystem();
        assert_eq!(scroll(&h), usize::try_from(bar.visible).unwrap());
        assert!(h.mutator.wishlist.as_ref().unwrap().selected.is_none());
        let bar = h.mutator.scrollbar(ScrollBand::Wishlist).unwrap();
        let (start, span) = bar.thumb().unwrap();
        h.sweep(
            (col, f64::from(bar.track_top + start + span / 2)),
            (col, f64::from(bar.track_top + bar.track_height + 40)),
        );
        let layout = h.mutator.wishlist_layout().unwrap();
        assert_eq!(scroll(&h), layout.max_scroll);
        assert!(layout
            .buttons
            .iter()
            .any(|(a, _, _)| *a == WishlistAction::Select(29)));
        let (row, _) = wishlist_control(&h, WishlistAction::Select(layout.max_scroll));
        h.secondary_click(middle(row));
        h.settle_filesystem();
        assert!(h.mutator.wishlist.as_ref().unwrap().menu.is_some());
        assert_eq!(h.mutator.scrollbar(ScrollBand::Wishlist), None);
        h.click((col, f64::from(bar.track_top + 2)));
        h.settle_filesystem();
        assert!(h.mutator.wishlist.as_ref().unwrap().menu.is_none());
        assert_eq!(scroll(&h), layout.max_scroll);

        h.press_key(Keysym::Home, None);
        h.press_key(Keysym::Page_Down, None);
        let scrolled = scroll(&h);
        assert!(scrolled > 0);
        let top = wishlist_panel(&h).1[scrolled].clone();
        let deleted = wishlist_panel(&h).1[scrolled + 1].clone();
        click_wishlist_control(&mut h, WishlistAction::DeleteRow(scrolled + 1));
        assert_eq!(h.mutator.notice, None);
        assert!(!wishlist_panel(&h).1.contains(&deleted));
        assert_eq!(
            (scroll(&h), wishlist_panel(&h).1[scrolled].as_str()),
            (scrolled, top.as_str())
        );
        let next = wishlist_panel(&h).1[scrolled + 1].clone();
        click_wishlist_control(&mut h, WishlistAction::DeleteRow(scrolled));
        assert_eq!(
            (scroll(&h), wishlist_panel(&h).1[scrolled].as_str()),
            (scrolled, next.as_str())
        );
        click_wishlist_control(&mut h, WishlistAction::Select(scrolled + 2));
        assert!(h.mutator.wishlist.as_ref().unwrap().selected.is_some());
        click_wishlist_control(&mut h, WishlistAction::Delete);
        assert_eq!(h.mutator.notice, None);
        assert!(h.mutator.wishlist.as_ref().unwrap().selected.is_none());
        assert_eq!(
            (scroll(&h), wishlist_panel(&h).1[scrolled].as_str()),
            (scrolled, next.as_str())
        );
        h.press_key(Keysym::End, None);
        let end = scroll(&h);
        assert_eq!(end, h.mutator.wishlist_layout().unwrap().max_scroll);
        click_wishlist_control(&mut h, WishlistAction::DeleteRow(end));
        assert_eq!(scroll(&h), end - 1);
        assert_eq!(scroll(&h), h.mutator.wishlist_layout().unwrap().max_scroll);
    }

    {
        let mut h = HeadlessMutator::open();
        let store = open_wishlist_with_entries(
            &mut h,
            &[wishlist_entry(1, "Explain a fixture's setup failure", 20)],
        );
        click_wishlist_control(&mut h, WishlistAction::Select(0));
        let (field, _) = wishlist_control(&h, WishlistAction::CommentField);
        h.click_area(field);
        h.settle_filesystem();
        assert!(h.mutator.wishlist.as_ref().unwrap().comment_focused);
        for (ks, txt) in [
            (Keysym::D, "D"),
            (Keysym::o, "o"),
            (Keysym::e, "e"),
            (Keysym::s, "s"),
            (Keysym::question, "?"),
        ] {
            h.press_key(ks, Some(txt));
        }
        assert_eq!(h.mutator.wishlist.as_ref().unwrap().comment.text(), "Does?");
        h.press_key(Keysym::Return, None);
        h.settle_filesystem();
        let commented = store
            .entries()
            .unwrap()
            .into_iter()
            .find(|e| e.id == wishlist_id(1))
            .unwrap();
        assert_eq!(commented.comments.len(), 1);
        assert_eq!(commented.comments[0].text, "Does?");
        let panel = h.mutator.wishlist.as_ref().unwrap();
        assert_eq!(
            (panel.comment.text(), panel.selected.as_deref()),
            ("", Some(wishlist_id(1).as_str()))
        );
        assert!(
            crate::wishlist_detail_lines(panel.selected_entry().unwrap(), &panel.requests)
                .iter()
                .any(|l| l.text == "Does?")
        );
        assert_eq!(h.mutator.notice, None);
        let layout = h.mutator.wishlist_layout().unwrap();
        assert!(layout.max_scroll > 0 && panel.scroll == layout.max_scroll);
        assert!(
            layout.lines.iter().any(|l| l.text == "Your comment")
                && layout.lines.iter().any(|l| l.text == "Does?")
        );
        h.click_area(field);
        h.settle_filesystem();
        h.press_key(Keysym::Escape, None);
        assert!(
            h.mutator.wishlist.is_some() && !h.mutator.wishlist.as_ref().unwrap().comment_focused
        );
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.wishlist.is_none());
    }

    {
        let paragraph = "The gate ran every code check and then needed a provisioned base \
                         it did not have, so it spent its remaining hour fetching packages \
                         one at a time from a snapshot service that answered slowly and \
                         refused in bursts, and threw all of them away when it failed.";
        let mut entry = wishlist_entry(1, "Retain verified downloads across failures", 4);
        entry.problem = paragraph.to_owned();
        entry.improvement = paragraph.to_owned();
        entry.benefit = paragraph.to_owned();
        for e in &mut entry.endorsements {
            e.reason = paragraph.to_owned();
        }
        entry.objections = vec![Judgement {
            chat: "b".repeat(32),
            reason:
                "The store this asks for already exists and keeps a failed attempt's downloads."
                    .to_owned(),
            created_unix_ms: 1_760_817_600_000,
            source: Source::Chat,
        }];
        let last = entry.objections[0].reason.clone();
        let mut h = HeadlessMutator::open();
        open_wishlist_with_entries(&mut h, std::slice::from_ref(&entry));
        click_wishlist_control(&mut h, WishlistAction::Select(0));
        let draws_last = |h: &HeadlessMutator| {
            h.mutator.wishlist_layout().unwrap().lines.iter().any(|r| {
                let t = r.text.trim();
                !t.is_empty() && last.contains(t)
            })
        };
        assert!(!draws_last(&h));
        h.press_key(Keysym::End, None);
        let ended = h.mutator.wishlist_layout().unwrap();
        assert!(draws_last(&h));
        assert!(ended.buttons.iter().any(|(a, _, l)| matches!(
            a,
            WishlistAction::OpenObjectingChat(_)
        ) && l.contains("objecting")));
        assert!(ended
            .lines
            .iter()
            .any(|r| r.objecting && last.contains(r.text.trim())));
    }
}

#[test]
fn wishlist_creation_retirement_clipboard_enrichment_and_foreign_selection() {
    seeddesk_test_seal::seal_test!();

    {
        let (mut h, _) = open_wishlist_selected(true, 1);
        let chosen = h
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .selected
            .clone()
            .unwrap();
        click_wishlist_control(&mut h, WishlistAction::Create);
        assert!(h.mutator.picker.is_some());
        assert_eq!(h.mutator.wishlist_picker_entry, Some(chosen));
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.picker.is_none() && h.mutator.wishlist_picker_entry.is_none());
        h.click_area(crate::new_chat_button_area(h.mutator.sidebar_width));
        h.settle_filesystem();
        assert!(h.mutator.picker.is_some() && h.mutator.wishlist_picker_entry.is_none());
    }

    {
        let mut h = HeadlessMutator::open();
        let chat = h.store_chat("0000000000000000000000000000c0de");
        let store = open_seeded_wishlist(&mut h);
        let (row, _) = wishlist_control(&h, WishlistAction::Select(0));
        h.secondary_click(middle(row));
        h.settle_filesystem();
        let menu = h.mutator.wishlist.as_ref().unwrap().menu.clone().unwrap();
        assert_eq!(menu.entry, wishlist_id(1));
        let (_, copy) = crate::wishlist_menu_layout(&menu, h.mutator.width, h.mutator.height)
            .items
            .into_iter()
            .find(|(item, _)| *item == crate::WishlistMenuItem::Copy)
            .unwrap();
        h.click_area(copy);
        h.settle_filesystem();
        assert!(h.mutator.wishlist.as_ref().unwrap().menu.is_none());
        assert_eq!(
            h.copied_text().unwrap(),
            format!("seeddesk-wishlist:{}", wishlist_id(1))
        );

        let copied_context = seeded_wishlist()[0].reference_context();
        let mut changed = seeded_wishlist();
        changed[0].title = "Changed after Copy".to_owned();
        changed[0].problem = "A later problem".to_owned();
        store.replace_for_test(&changed).unwrap();
        store.delete(&wishlist_id(1)).unwrap();

        h.press_key(Keysym::Escape, None);
        h.mutator.select_chat(chat);
        h.mutator.paste_clipboard();
        deliver_clipboard_read(&mut h);
        let entry = &h.mutator.chats[chat].chat;
        assert_eq!(entry.pictures.len(), 1);
        let reference = entry.pictures[0].wishlist.as_ref().unwrap();
        assert_eq!(
            (&reference.id, &reference.context, reference.title.as_str()),
            (
                &wishlist_id(1),
                &copied_context,
                "Explain a fixture's setup failure"
            )
        );
        assert!(!entry.input.text().contains("seeddesk-wishlist:"));
        let message = crate::resolve_pictures(entry.input.text(), &entry.pictures);
        assert!(
            message.contains("Explain a fixture's setup failure")
                && message.contains("A task met this gap in the harness.")
                && message.contains("harness wishlist entry")
        );
        assert_eq!(
            crate::resolve_pictures(entry.input.text(), &entry.pictures),
            message
        );
    }

    {
        let (mut h, _) = open_wishlist_selected(false, 0);
        let first = h
            .mutator
            .wishlist_layout()
            .unwrap()
            .lines
            .into_iter()
            .find(|r| r.source.is_some())
            .unwrap();
        h.sweep(
            (f64::from(first.area.x) + 1.0, f64::from(first.area.y) + 4.0),
            (
                f64::from(first.area.x + first.area.width),
                f64::from(first.area.y) + 4.0,
            ),
        );
        assert!(h.mutator.wishlist.as_ref().unwrap().selection.is_some());
        h.hold_modifiers(ctrl_mod());
        h.press_key(Keysym::c, None);
        assert_eq!(
            h.copied_text().as_deref(),
            Some("Explain a fixture's setup failure")
        );
        h.press_key(Keysym::a, None);
        h.press_key(Keysym::c, None);
        let whole = h.copied_text().unwrap();
        h.hold_modifiers(Modifiers::default());
        assert!(
            whole.starts_with("Explain a fixture's setup failure")
                && whole.contains("Close the gap so the next task can check instead of read.")
                && whole.contains("A task met this gap in the harness.")
        );
    }

    {
        let (mut h, _) = open_wishlist_create_picker(0);
        h.mutator.choose_agent(crate::PickerChoice::ALL[0]);
        let idx = h.mutator.active_chat.unwrap();
        let id = h.mutator.chats[idx].identity().to_owned();
        assert_eq!(
            h.mutator.chats[idx].shared.liveness,
            SharedLiveness::NewChatPending
        );
        let checkpoint = h.mutator.current_draft_checkpoint().unwrap();
        assert!(checkpoint
            .chats
            .get(&id)
            .is_none_or(|d| d.provisional.is_none()));
        h.settle_filesystem();
        assert!(!h.mutator.wishlist_rows.contains(&id));
    }

    {
        let (mut h, store) = open_wishlist_selected(true, 0);
        let entry = h
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .selected_entry()
            .cloned()
            .unwrap();
        assert_eq!(
            click_wishlist_control(&mut h, WishlistAction::Create),
            "Create chat…"
        );
        let listed = h.mutator.chats.len();
        h.mutator.choose_agent(crate::PickerChoice::ALL[0]);
        assert!(h.mutator.wishlist.is_none());
        let idx = h.mutator.active_chat.unwrap();
        let opening = crate::sanitize_prepared_message(&entry.opening());
        let shown = &h.mutator.chats[idx];
        assert_eq!(h.mutator.chats.len(), listed + 1);
        assert_eq!(shown.shared.liveness, SharedLiveness::NewChatPending);
        assert_eq!(shown.chat.prepared, std::slice::from_ref(&opening));
        assert_eq!(
            shown.chat.custom_name,
            Some(crate::sanitize_chat_name(&entry.title))
        );
        let id = shown.identity().to_owned();
        assert!(matches!(
            h.mutator.start_prepared_conversation(idx),
            super::super::children::PreparedStartAdmission::Deferred
        ));
        assert_eq!(
            h.mutator.chats[idx].chat.prepared,
            std::slice::from_ref(&opening)
        );
        assert!(h
            .mutator
            .notice
            .take()
            .is_some_and(|n| n.contains("still being saved")));
        h.settle_filesystem();
        let idx = h.mutator.active_chat.unwrap();
        let saved = &h.mutator.chats[idx];
        assert_eq!(saved.identity(), id);
        assert!(!saved.shared.liveness.is_settling());
        assert_eq!(saved.chat.prepared, [opening]);
        assert_eq!(
            (h.mutator.chats.len(), &h.mutator.notice),
            (listed + 1, &None)
        );
        let prep = store
            .entries()
            .unwrap()
            .into_iter()
            .find(|s| s.id == entry.id)
            .and_then(|s| s.preparation)
            .unwrap();
        assert_eq!((prep.identity.as_str(), prep.created), (id.as_str(), true));
        assert_wishlist_save_journaled("succeeded", 6);

        let underway = store
            .entries()
            .unwrap()
            .into_iter()
            .find(|e| e.id == wishlist_id(1))
            .unwrap();
        assert!(underway.chat_is_underway());
        open_wishlist_from_the_sidebar(&mut h);
        let row = h
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .position(|e| e.id == wishlist_id(1))
            .unwrap();
        click_wishlist_control(&mut h, WishlistAction::Select(row));
        assert_eq!(
            wishlist_control(&h, WishlistAction::Create).1,
            "Open its chat"
        );

        let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
        snapshot.proposals = vec![test_proposal(
            &format!("mutator/{}/chat-9", "f".repeat(32)),
            ProposalStatus::Integrated {
                integration_oid: "a".repeat(40),
            },
        )];
        h.mutator.queue_manager_storage(&snapshot);
        h.finish_manager_storage();
        assert_eq!(store.entries().unwrap().len(), 3);

        snapshot.proposals = vec![test_proposal(
            &format!("mutator/{id}/chat-1"),
            ProposalStatus::Integrated {
                integration_oid: "a".repeat(40),
            },
        )];
        h.mutator.queue_manager_storage(&snapshot);
        h.finish_manager_storage();
        assert_eq!(
            store
                .entries()
                .unwrap()
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>(),
            wishlist_ids(&[2, 3])
        );

        h.mutator
            .create_wishlist_chat(&wishlist_id(2), crate::PickerChoice::ALL[0].agent(), None);
        h.settle_filesystem();
        let second = store
            .entries()
            .unwrap()
            .into_iter()
            .find(|e| e.id == wishlist_id(2))
            .and_then(|e| e.preparation.map(|p| p.identity))
            .unwrap();
        let landed = h
            .mutator
            .chats
            .iter()
            .position(|e| e.identity() == second)
            .unwrap();
        h.mutator.chats[landed].chat.merged = Some("c".repeat(40));
        snapshot.proposals.clear();
        h.mutator.queue_manager_storage(&snapshot);
        h.finish_manager_storage();
        assert_eq!(
            store
                .entries()
                .unwrap()
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>(),
            wishlist_ids(&[3])
        );
    }

    {
        let (mut h, store) = open_wishlist_selected(true, 0);
        let chosen = h
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .selected
            .clone()
            .unwrap();
        click_wishlist_control(&mut h, WishlistAction::Create);
        store
            .replace_for_test(
                &seeded_wishlist()
                    .into_iter()
                    .filter(|e| e.id != chosen)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        let listed = h.mutator.chats.len();
        h.mutator.choose_agent(crate::PickerChoice::ALL[0]);
        assert_eq!(h.mutator.chats.len(), listed + 1);
        h.settle_filesystem();
        assert_eq!(
            (h.mutator.chats.len(), h.mutator.active_chat),
            (listed, None)
        );
        assert!(h.mutator.wishlist.is_some());
        assert!(h.mutator.notice.as_deref().is_some_and(|n| {
            n.starts_with(
                "Could not finish creating the wishlist chat: That entry was already removed",
            )
        }));
        assert!(h
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .all(|e| e.id != chosen));
        assert_wishlist_save_journaled("failed", 3);
    }

    for malformed in [None, Some("empty"), Some("json")] {
        let (mut w, idx) = open_focused_chat("0000000000000000000000000000c025");
        w.turn_on_maintainer_mode();
        let entry = wishlist_entry(8, "Copied elsewhere", 1);
        let snapshot = wishlist_snapshot(&entry);
        let store = wishlist_store(&w);
        store
            .replace_for_test(std::slice::from_ref(&entry))
            .unwrap();
        w.mutator.copy_wishlist_snapshot(entry.clone());
        let mut bytes = w
            .mutator
            .copy_source
            .as_ref()
            .unwrap()
            .1
            .bytes_for_mime(RICH_WISHLIST_MIME)
            .to_vec();
        w.settle();
        assert!(w
            .window_selection()
            .unwrap()
            .iter()
            .any(|m| m == RICH_WISHLIST_MIME));
        store.delete(&entry.id).unwrap();
        if malformed == Some("empty") {
            let mut doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            doc["snapshot"]["context"] = serde_json::json!("");
            bytes = serde_json::to_vec(&doc).unwrap();
            store
                .replace_for_test(std::slice::from_ref(&entry))
                .unwrap();
        } else if malformed == Some("json") {
            bytes = b"not JSON".to_vec();
            store
                .replace_for_test(std::slice::from_ref(&entry))
                .unwrap();
        }
        let reference = entry.reference();
        w.offer_selection(&[
            (RICH_WISHLIST_MIME, &bytes),
            ("text/plain;charset=utf-8", reference.as_bytes()),
        ]);
        assert!(w.mutator.copy_source.is_none());
        w.mutator.paste_clipboard();
        w.settle();
        assert!(w.mutator.chats[idx].chat.input.text().is_empty());
        deliver_clipboard_read(&mut w);
        assert_eq!(w.selection_reads(), [RICH_WISHLIST_MIME]);
        let chat = &w.mutator.chats[idx].chat;
        if malformed.is_none() {
            assert_eq!(chat.pictures.len(), 1);
            assert_eq!(chat.pictures[0].wishlist.as_ref(), Some(&snapshot));
        } else {
            assert!(chat.pictures.is_empty() && chat.input.text().is_empty());
        }
    }

    {
        let entries = seeded_wishlist();
        let missing = format!("seeddesk-wishlist:{}", wishlist_id(99));
        let text = format!(
            "({}), {} {} {missing} {missing}",
            entries[0].reference(),
            entries[1].reference(),
            entries[0].reference()
        );
        let mut reads = 0;
        let prepared = prepare_wishlist_references(&text, || {
            reads += 1;
            Ok(entries.clone())
        });
        assert_eq!((reads, prepared.entries.len()), (1, 2));
        assert_eq!(prepared.entries[0], wishlist_snapshot(&entries[0]));
        for bad in [
            "ordinary text",
            "seeddesk-wishlist:bad",
            "/absolute/chat/worktree",
            "prefixseeddesk-wishlist:00000000000000000000000000000001",
        ] {
            let prepared = prepare_wishlist_references(bad, || {
                reads += 1;
                Ok(entries.clone())
            });
            assert!(prepared.entries.is_empty());
        }
        assert_eq!(reads, 1);
    }

    for replacement in [false, true] {
        let mut w = HeadlessMutator::open();
        let id = "0000000000000000000000000000c021";
        let at = w.store_chat(id);
        w.mutator.select_chat(at);
        w.turn_on_maintainer_mode();
        wishlist_store(&w)
            .replace_for_test(&seeded_wishlist())
            .unwrap();
        let text = seeded_wishlist()[0].reference();
        w.mutator.deliver_paste(id, &text);
        assert_eq!(w.mutator.chats[at].chat.input.text(), "");
        assert_eq!(w.run(Lane::Pastes), id);
        if replacement {
            w.mutator.begin_chat_rename();
        }
        w.deliver(Lane::Pastes);
        w.mutator.poll_pastes();
        if replacement {
            assert!(
                w.mutator.chats[at].chat.pictures.is_empty()
                    && w.mutator.chats[at].chat.input.text().is_empty()
            );
        } else {
            assert_eq!(w.mutator.chats[at].chat.pictures.len(), 1);
        }
        assert!(!w.mutator.pending_pastes.contains(id));
    }

    {
        let mut w = HeadlessMutator::open();
        w.turn_on_maintainer_mode();
        let id = "0000000000000000000000000000c022";
        let at = w.store_chat(id);
        w.mutator.select_chat(at);
        let shared = w.mutator.chat_store.shared_state_directory.clone();
        wishlist_store(&w)
            .replace_for_test(&seeded_wishlist())
            .unwrap();
        let doc = shared.join("mutator-harness-wishlist-v1/entries.json");
        seeddesk_atomic_file::write(&doc, b"invalid JSON").unwrap();
        let text = seeded_wishlist()[0].reference();
        w.mutator.deliver_paste(id, &text);
        assert_eq!(w.mutator.chats[at].chat.input.text(), "");
        deliver_clipboard_read(&mut w);
        assert_eq!(w.mutator.chats[at].chat.input.text(), text);
        assert!(w.mutator.chats[at].chat.pictures.is_empty());
        assert!(w
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("could not be read"));
        assert_eq!(std::fs::read(doc).unwrap(), b"invalid JSON");
    }

    {
        let mut w = HeadlessMutator::open();
        let id = "0000000000000000000000000000c023";
        let at = w.store_chat(id);
        w.mutator.select_chat(at);
        w.turn_on_maintainer_mode();
        let mut entry = wishlist_entry(8, "Å repeated title", 1);
        let first = wishlist_snapshot(&entry);
        w.mutator.copy_wishlist_snapshot(entry.clone());
        w.settle_filesystem();
        let bytes = w
            .mutator
            .copy_source
            .as_ref()
            .unwrap()
            .1
            .bytes_for_mime(RICH_WISHLIST_MIME)
            .to_vec();
        assert_eq!(
            decode_wishlist_clipboard(&bytes).unwrap().1.entries,
            vec![first.clone()]
        );
        w.mutator.paste_clipboard();
        deliver_clipboard_read(&mut w);
        entry.problem = "A later version, with 漢字.".to_owned();
        let second = wishlist_snapshot(&entry);
        w.mutator.copy_wishlist_snapshot(entry);
        w.settle_filesystem();
        w.mutator.paste_clipboard();
        deliver_clipboard_read(&mut w);
        let pics = &w.mutator.chats[at].chat.pictures;
        assert_eq!(pics.len(), 2);
        assert_eq!(pics[0].wishlist.as_ref().unwrap(), &first);
        assert_eq!(pics[1].wishlist.as_ref().unwrap(), &second);

        let mut other = HeadlessMutator::open();
        other.turn_on_maintainer_mode();
        let target = other.store_chat(id);
        other.mutator.select_chat(target);
        other.mutator.paste_own_wishlist_snapshot(
            id,
            other.mutator.paste_destination(id),
            Arc::new(bytes.clone()),
        );
        deliver_clipboard_read(&mut other);
        assert_eq!(
            other.mutator.chats[target].chat.pictures[0]
                .wishlist
                .as_ref()
                .unwrap(),
            &first
        );

        let mut doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for (field, value) in [
            ("version", serde_json::json!(2)),
            (
                "snapshot",
                serde_json::json!({"id":"invalid","title":"bad","context":"text"}),
            ),
        ] {
            let saved = doc[field].clone();
            doc[field] = value;
            assert!(decode_wishlist_clipboard(&serde_json::to_vec(&doc).unwrap()).is_err());
            doc[field] = saved;
        }
        assert!(decode_wishlist_clipboard(b"not JSON").is_err());
        assert!(decode_wishlist_clipboard(&vec![b' '; 200_000]).is_err());
    }

    {
        let mut w = HeadlessMutator::open();
        let mut entries = seeded_wishlist();
        entries[0].comments.push(crate::harness_wishlist::Comment {
            text: "漢字".repeat(20_000),
            created_unix_ms: crate::now_unix_ms(),
        });
        wishlist_store(&w).replace_for_test(&entries).unwrap();
        w.focus();
        open_wishlist_from_the_sidebar(&mut w);
        w.mutator.wishlist.as_mut().unwrap().selected = Some(wishlist_id(1));
        w.mutator.copy_wishlist_selection();
        w.settle_filesystem();
        let source = &w.mutator.copy_source.as_ref().unwrap().1;
        assert_eq!(source.text().unwrap().as_str(), entries[0].reference());
        let (_, prepared) =
            decode_wishlist_clipboard(source.bytes_for_mime(RICH_WISHLIST_MIME)).unwrap();
        assert_eq!(prepared.entries[0].context, entries[0].reference_context());
        assert!(
            prepared.entries[0].context.len()
                <= crate::harness_wishlist::MAX_REFERENCE_CONTEXT_BYTES
        );
        assert!(prepared.entries[0]
            .context
            .contains("The rest of this entry"));
        w.settle_filesystem();
        let exec = w.take_disk_queue();
        w.mutator
            .filesystem(
                "held-save".into(),
                crate::frontend::filesystem::ProgressLabel::silent(),
                || (),
                |_, _| {},
            )
            .unwrap();
        let held = exec.execute_next().unwrap();
        w.mutator.copy_wishlist_snapshot(entries[1].clone());
        assert!(
            !w.mutator.workers.filesystem.pending("copy-wishlist")
                && w.mutator.pending_picture_copy.is_none()
        );
        assert_eq!(
            w.mutator
                .copy_source
                .as_ref()
                .unwrap()
                .1
                .text()
                .unwrap()
                .as_str(),
            entries[1].reference()
        );
        let at = w.store_chat("0000000000000000000000000000c024");
        w.mutator.select_chat(at);
        w.mutator.paste_clipboard();
        deliver_clipboard_read(&mut w);
        assert_eq!(
            w.mutator.chats[at].chat.pictures[0]
                .wishlist
                .as_ref()
                .unwrap(),
            &wishlist_snapshot(&entries[1])
        );
        assert!(w.mutator.set_clipboard("newer copy".to_owned()));
        exec.deliver(held);
        w.mutator.poll_filesystem();
        assert_eq!(
            w.mutator
                .copy_source
                .as_ref()
                .unwrap()
                .1
                .text()
                .unwrap()
                .as_str(),
            "newer copy"
        );
    }
}

#[test]
fn candidate_preview_shift_override_and_restart_reload_controls() {
    use std::os::unix::process::ExitStatusExt;
    seeddesk_test_seal::seal_test!();

    {
        let mut h = HeadlessMutator::open();
        let idx = h.store_chat("000000000000000000000000000005f7");
        h.mutator.select_chat(idx);
        h.attach_host(idx);
        let offer_override = |h: &mut HeadlessMutator| {
            let s = &mut h.mutator.chats[idx].shared;
            s.blocked_try_reason =
                Some("This SeedDesk session runs a different desktop build.".to_owned());
            s.unreviewed_candidate_action = Some(CandidateAction::MergeUnreviewed);
        };
        offer_override(&mut h);
        let control = header_action_area(h.mutator.sidebar_width, h.mutator.width);
        h.focus();
        h.draw();
        h.click_area(control);
        h.settle_filesystem();
        assert!(h.host_request().is_none());

        h.draw();
        h.hold_modifiers(shift_mod());
        assert!(h.mutator.frames.is_dirty());
        h.click_area(control);
        assert!(
            h.host_request().is_none(),
            "the untested offer is not painted yet"
        );
        h.draw();
        h.click_area(control);
        h.settle_filesystem();
        let req = h.host_request().unwrap();
        assert!(matches!(
            req.command,
            ChatHostWireCommand::Candidate {
                action: CandidateAction::MergeUnreviewed,
                request: CandidateRequest::UnreviewedMerge,
                ..
            }
        ));
        let reply = accepted_host_command(&req, "queued");
        h.answer_host(req, reply);
        h.mutator.poll_frontend_host_operations();

        offer_override(&mut h);
        h.blur();
        h.click_area(control);
        h.settle_filesystem();
        assert!(h.host_request().is_none());

        let s = &mut h.mutator.chats[idx].shared;
        s.blocked_try_reason = None;
        s.unreviewed_candidate_action = None;
        h.focus();
        h.hold_modifiers(Modifiers::default());
        h.draw();
        h.hold_modifiers(shift_mod());
        assert!(!h.mutator.frames.is_dirty());
    }

    {
        let (mut h, idx) = HeadlessMutator::open_live_chat("000000000000000000000000000005f8");
        let s = &mut h.mutator.chats[idx].shared;
        s.candidate_action = Some(CandidateAction::Try);
        s.unreviewed_candidate_action = Some(CandidateAction::MergeUnreviewed);
        let control = header_action_area(h.mutator.sidebar_width, h.mutator.width);
        h.draw();
        h.hold_modifiers(shift_mod());
        assert!(h.mutator.frames.is_dirty());
        h.draw();
        // The same label now sends an ordinary merge. A press on the
        // Shift override must not authorize that different request.
        h.press_and_hold(middle(control));
        h.mutator.chats[idx].shared.candidate_action = Some(CandidateAction::MergeUnreviewed);
        h.let_go(middle(control));
        h.settle_filesystem();
        assert!(h.host_request().is_none());
        h.mutator.chats[idx].shared.candidate_action = Some(CandidateAction::Try);
        h.mutator.frames.invalidate();
        h.draw();
        h.click_area(control);
        h.settle_filesystem();
        let req = h.host_request().unwrap();
        assert!(matches!(
            req.command,
            ChatHostWireCommand::Candidate {
                action: CandidateAction::MergeUnreviewed,
                request: CandidateRequest::UnreviewedMerge,
                ..
            }
        ));
    }

    {
        let (mut h, idx) = HeadlessMutator::open_live_chat("000000000000000000000000000005f9");
        let s = &mut h.mutator.chats[idx].shared;
        s.candidate_action = Some(CandidateAction::Try);
        s.unreviewed_candidate_action = Some(CandidateAction::MergeUnreviewed);
        s.preview_build_required = true;
        s.blocked_try_reason = Some(crate::BUILD_PREVIEW_DETAIL.to_owned());
        let control = header_action_area(h.mutator.sidebar_width, h.mutator.width);
        let strip = header_candidate_advisory_area(h.mutator.sidebar_width, h.mutator.width);
        h.draw();
        assert_eq!(h.mutator.chats[idx].candidate_advisory(), None);
        assert_ne!(
            h.mutator.click_target(middle(strip)),
            Some(ClickTarget::CandidateAdvisory)
        );
        assert!(!h.mutator.build_preview_tooltip_shown());
        h.point_at(middle(control));
        assert!(h.mutator.build_preview_tooltip_shown());
        h.hold_modifiers(shift_mod());
        h.draw();
        assert!(!h.mutator.build_preview_tooltip_shown());
        h.hold_modifiers(Modifiers::default());
        h.draw();
        assert!(h.mutator.build_preview_tooltip_shown());
        let s = &mut h.mutator.chats[idx].shared;
        s.preview_build_required = false;
        s.blocked_try_reason = Some("1 app is above the 64 MiB warning level.".to_owned());
        h.draw();
        assert!(h.mutator.chats[idx].candidate_advisory().is_some());
        assert_eq!(
            h.mutator.click_target(middle(strip)),
            Some(ClickTarget::CandidateAdvisory)
        );
        assert!(!h.mutator.build_preview_tooltip_shown());
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.workers.restart_probe.required = true;
        h.mutator.workers.restart_probe.readiness = Some(RestartReadiness::Missing);
        let control = header_restart_area(h.mutator.sidebar_width, h.mutator.width);
        for reason in [
            "The root package changed. Run sudo make run-fast.",
            "The private unlock policy changed. Run sudo make run-fast.",
            "SeedDesk's account switch is due. Run sudo make run-fast.",
        ] {
            h.mutator.workers.restart_probe.root_work = Some(seeddesk_core::root_work::Status {
                due: true,
                reason: reason.into(),
                ..Default::default()
            });
            assert_eq!(
                h.mutator.restart_control_state(),
                Some(RestartControlState::Blocked)
            );
            assert_eq!(h.mutator.restart_control_tooltip(), Some(reason));
            h.click_area(control);
            assert!(
                !h.mutator.restart_confirmation
                    && h.mutator.restart_build_started.is_none()
                    && !h.mutator.restart_request_pending
            );
        }
        h.mutator.workers.restart_probe.root_work = Some(seeddesk_core::root_work::Status {
            selected: true,
            pending: true,
            reason: "Log out or close the apps SeedDesk opened to activate the installed root component.".into(),
            ..Default::default()
        });
        h.mutator.workers.restart_probe.readiness = Some(RestartReadiness::Kept);
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Ready)
        );
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.workers.restart_probe.next_check =
            seeddesk_core::clock::behaviour() + Duration::from_secs(3600);
        let pair = Some(("broker".into(), "head".into()));
        for broker_required in [false, true] {
            for failure in [false, true] {
                for blocked in [true, false] {
                    let root_work = seeddesk_core::root_work::Status {
                        selected: true,
                        due: blocked && !failure,
                        policy_due: blocked && !failure,
                        error: blocked && failure,
                        reason: if blocked {
                            "Run sudo make run-fast.".into()
                        } else {
                            String::new()
                        },
                        ..Default::default()
                    };
                    h.mutator
                        .workers
                        .restart_probe_sender
                        .send(RestartProbeResult {
                            response: Ok(RestartProbeAnswer {
                                reload: None,
                                root_work,
                                broker_required,
                                readiness: Some(RestartReadiness::Kept),
                                computed_for: pair.clone(),
                            }),
                        })
                        .unwrap();
                    run_and_deliver(&mut h, Lane::RestartProbe);
                    h.mutator.refresh_restart_requirement();
                    assert_eq!(
                        h.mutator.workers.restart_probe.broker_required,
                        broker_required
                    );
                    assert_eq!(
                        h.window_title(),
                        if blocked || broker_required {
                            "Mutator — SeedDesk restart required!"
                        } else {
                            "Mutator"
                        }
                    );
                    assert_eq!(
                        h.mutator.restart_control_state(),
                        if blocked {
                            Some(RestartControlState::Blocked)
                        } else if broker_required {
                            Some(RestartControlState::Ready)
                        } else {
                            None
                        }
                    );
                    if !blocked && !broker_required {
                        h.mutator.press_restart_control();
                        assert!(
                            !h.mutator.restart_confirmation && !h.mutator.restart_request_pending
                        );
                    }
                }
            }
        }
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.workers.restart_probe.required = true;
        h.mutator.restart_request_pending = true;
        for selected in [false, true] {
            h.mutator.workers.restart_probe.root_work = Some(seeddesk_core::root_work::Status {
                selected,
                ..Default::default()
            });
            assert_eq!(
                h.mutator.restart_control_state().unwrap().label(),
                "Restarting…"
            );
            assert!(!h
                .mutator
                .restart_control_tooltip()
                .unwrap()
                .contains("authorization"));
        }
        h.mutator.notice = Some(crate::frontend::notice::Notice::raw(
            "old confirmation".into(),
        ));
        h.mutator
            .workers
            .restart_request_sender
            .send(super::super::restart::RestartRequestResult {
                outcome: Ok(std::process::ExitStatus::from_raw(0)),
            })
            .unwrap();
        run_and_deliver(&mut h, Lane::RestartRequest);
        h.mutator.poll_restart_request();
        assert!(!h.mutator.restart_request_pending && h.mutator.notice.is_none());
        assert_eq!(
            h.mutator.workers.restart_probe.next_check,
            seeddesk_core::clock::behaviour()
        );

        h.mutator.restart_request_pending = true;
        h.mutator
            .workers
            .restart_request_sender
            .send(super::super::restart::RestartRequestResult {
                outcome: Ok(std::process::ExitStatus::from_raw(126 << 8)),
            })
            .unwrap();
        run_and_deliver(&mut h, Lane::RestartRequest);
        h.mutator.poll_restart_request();
        assert!(h
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("could not restart, and the running version was left in place"));
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.workers.restart_probe.required = true;
        let control = header_restart_area(h.mutator.sidebar_width, h.mutator.width);
        let centre = middle(control);

        h.mutator.workers.restart_probe.readiness = Some(RestartReadiness::Kept);
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Ready)
        );
        assert_eq!(
            h.mutator.click_target(centre),
            Some(ClickTarget::RestartSeedDesk)
        );
        let tip = h.mutator.restart_control_tooltip().unwrap();
        assert!(tip.contains("build kept") && tip.contains("Every running app closes"));

        h.mutator.workers.restart_probe.readiness = Some(RestartReadiness::Missing);
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::ReadyAfterBuild)
        );
        assert_eq!(
            RestartControlState::ReadyAfterBuild.label(),
            "Build and restart"
        );
        assert!(h
            .mutator
            .restart_control_tooltip()
            .unwrap()
            .contains("builds its runtime first"));
        h.click_area(control);
        h.settle_filesystem();
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::ConfirmingWithBuild)
        );
        let notice = h.mutator.notice.clone().unwrap();
        assert!(
            notice.contains("builds its runtime first")
                && notice.contains("closes every running app")
        );
        h.mutator.cancel_restart_confirmation();
        assert!(h.mutator.notice.is_none());

        h.mutator.workers.restart_probe.readiness = Some(RestartReadiness::Uncommitted);
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Blocked)
        );
        assert!(!RestartControlState::Blocked.is_actionable());
        assert_eq!(
            h.mutator.click_target(centre),
            Some(ClickTarget::BlockedRestart)
        );
        let tip = h.mutator.restart_control_tooltip().unwrap();
        assert!(tip.contains("uncommitted changes") && tip.contains("Commit or discard"));
        h.click_area(control);
        h.settle_filesystem();
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Blocked)
        );
        assert!(h.mutator.notice.is_none());

        h.mutator.workers.restart_probe.readiness = None;
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Ready)
        );

        h.mutator.workers.restart_probe.required = false;
        assert_eq!(h.mutator.restart_control_state(), None);
        assert_eq!(h.mutator.click_target(centre), None);
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.workers.restart_probe.required = true;
        h.mutator.workers.restart_probe.readiness = Some(RestartReadiness::Missing);
        assert!(h.mutator.restart_build_progress().is_none());
        h.mutator.restart_build_started = Some(seeddesk_core::clock::behaviour());
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Building)
        );
        let prog = h.mutator.restart_build_progress().unwrap();
        assert!(prog.contains("Building the canonical runtime") && prog.contains("running for"));
        assert!(h.mutator.notice.is_none());
        h.mutator.press_restart_control();
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Building)
        );
        assert!(!h.mutator.restart_confirmation);
        h.mutator
            .workers
            .restart_build_sender
            .send(RestartBuildResult {
                outcome: Err(
                    "The canonical runtime build failed. It ended with: no such file".to_owned(),
                ),
            })
            .unwrap();
        run_and_deliver(&mut h, Lane::RestartBuild);
        h.mutator.poll_restart_build();
        assert!(h.mutator.restart_build_started.is_none() && !h.mutator.restart_request_pending);
        assert!(h
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("no such file"));
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::ReadyAfterBuild)
        );
    }

    {
        let mut h = HeadlessMutator::open();
        assert!(h.mutator.restart_control_state().is_none());
        h.mutator.workers.restart_probe.reload.available = Some(crate::CanonicalReload {
            candidate_id: "a".repeat(64),
            build_id: "b".repeat(40),
        });
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::ReloadReady)
        );
        assert_eq!(
            h.mutator.restart_control_state().unwrap().label(),
            "Reload SeedDesk"
        );
        let centre = middle(header_restart_area(
            h.mutator.sidebar_width,
            h.mutator.width,
        ));
        assert_eq!(
            h.mutator.click_target(centre),
            Some(ClickTarget::RestartSeedDesk)
        );
        let tip = h.mutator.restart_control_tooltip().unwrap();
        assert!(
            tip.contains("future launches")
                && tip.contains("including Mutator")
                && tip.contains("active preview")
        );
        h.mutator.workers.restart_probe.required = true;
        h.mutator.workers.restart_probe.readiness = Some(RestartReadiness::Kept);
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Ready)
        );
        h.mutator.workers.restart_probe.root_work = Some(seeddesk_core::root_work::Status {
            due: true,
            reason: "Run sudo make run-fast.".into(),
            ..Default::default()
        });
        assert_eq!(
            h.mutator.restart_control_state(),
            Some(RestartControlState::Blocked)
        );
        assert_eq!(
            h.mutator.click_target(centre),
            Some(ClickTarget::BlockedRestart)
        );
        assert_eq!(
            h.mutator.restart_control_tooltip(),
            Some("Run sudo make run-fast.")
        );
        assert!(!RestartControlState::Reloading.is_actionable());
    }
}

#[test]
fn row_menu_auto_merge_dormant_merge_and_archive_worktree_checks() {
    seeddesk_test_seal::seal_test!();

    {
        let mut h = HeadlessMutator::open();
        let id = "0000000000000000000000000000f1a9";
        let chat = h.store_chat(id);
        h.focus();
        h.draw();
        let on_row = h.chat_row_center(chat);
        for (marked, label) in [(true, "Priority chat"), (false, "Normal priority")] {
            h.secondary_click(on_row);
            h.settle_filesystem();
            let menu = h.mutator.chat_menu.clone().unwrap();
            assert_eq!(menu.chat, id);
            let (item, area) = crate::chat_menu_layout(&menu, h.mutator.width, h.mutator.height)
                .items
                .into_iter()
                .find(|(item, _)| matches!(item, crate::ChatMenuItem::Priority(_)))
                .unwrap();
            assert_eq!(
                (item, item.label()),
                (crate::ChatMenuItem::Priority(marked), label)
            );
            h.click_area(area);
            h.settle_filesystem();
            assert!(h.mutator.chat_menu.is_none());
            assert_eq!(h.mutator.chats[chat].chat.high_priority, marked);
            assert_eq!(h.mutator.chat_store.read_chat_high_priority(id), marked);
            assert_eq!(h.mutator.notice, None);
            h.draw();
            assert_eq!(h.mutator.last_render_error, None);
        }
    }

    {
        let mut h = HeadlessMutator::open();
        let id = "0000000000000000000000000000ca4a";
        let chat = h.store_chat(id);
        h.mutator
            .chat_store
            .write_chat_high_priority(id, true)
            .unwrap();
        h.mutator.chats[chat].chat.high_priority = true;
        h.focus();
        h.draw();
        let on_row = h.chat_row_center(chat);
        for (side, label) in [(true, "Move to side queue"), (false, "Move to main queue")] {
            h.secondary_click(on_row);
            h.settle_filesystem();
            let menu = h.mutator.chat_menu.clone().unwrap();
            let (item, area) = crate::chat_menu_layout(&menu, h.mutator.width, h.mutator.height)
                .items
                .into_iter()
                .find(|(item, _)| matches!(item, crate::ChatMenuItem::Queue(_)))
                .unwrap();
            assert_eq!(
                (item, item.label()),
                (crate::ChatMenuItem::Queue(side), label)
            );
            let place = h.mutator.chat_store.read_chat_queue_place(id);
            h.click_area(area);
            h.settle_filesystem();
            assert!(h.mutator.chat_menu.is_none());
            assert_eq!(h.mutator.chats[chat].chat.side_queue, side);
            let store = &h.mutator.chat_store;
            assert_eq!(store.read_chat_side_queue(id), side);
            assert!(store.read_chat_high_priority(id));
            assert_eq!(store.read_chat_queue_place(id), place);
            assert_eq!(h.mutator.notice, None);
            h.draw();
            assert_eq!(h.mutator.last_render_error, None);
        }
    }

    {
        let mut h = HeadlessMutator::open();
        let id = "0000000000000000000000000000a0e6";
        let chat = h.store_chat(id);
        h.attach_host(chat);
        h.mutator.merge_manager.socket_path = Some(PathBuf::from("/merge-manager.sock"));
        let offer = |h: &mut HeadlessMutator, rev: char, ordinary: bool| {
            let s = &mut h.mutator.chats[chat].shared;
            s.workspace_head_oid = rev.to_string().repeat(40);
            s.root_code_changes =
                seeddesk_workflow::preview_closure::RootCodeChanges::Known { paths: Vec::new() };
            if ordinary {
                s.candidate_action = Some(CandidateAction::Try);
                s.unreviewed_candidate_action = None;
            } else {
                s.candidate_action = None;
                s.unreviewed_candidate_action = Some(CandidateAction::MergeUnreviewed);
            }
        };
        let merged = |h: &mut HeadlessMutator| {
            h.mutator.models_changed();
            h.mutator.poll_frontend_host_operations();
            h.settle_filesystem();
            let req = h.host_request()?;
            let ChatHostWireCommand::Candidate {
                action,
                request: kind,
                ..
            } = &req.command
            else {
                panic!("unexpected {:?}", req.command);
            };
            assert_eq!(
                (*action, *kind),
                (
                    CandidateAction::MergeUnreviewed,
                    CandidateRequest::AutomaticMerge
                )
            );
            let reply = accepted_host_command(&req, "queued");
            h.answer_host(req, reply);
            h.mutator.poll_frontend_host_operations();
            Some(())
        };
        offer(&mut h, 'a', true);
        assert!(merged(&mut h).is_none());
        h.focus();
        h.draw();
        let on_row = h.chat_row_center(chat);
        h.take_chat_menu_item(on_row, crate::ChatMenuItem::AutoMerge(true));
        assert!(
            h.mutator.chats[chat].chat.auto_merge && h.mutator.chat_store.read_chat_auto_merge(id)
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        offer(&mut h, 'a', true);
        assert!(merged(&mut h).is_some());
        offer(&mut h, 'a', true);
        assert!(merged(&mut h).is_none());
        offer(&mut h, 'b', false);
        assert!(merged(&mut h).is_some());
        offer(&mut h, 'c', true);
        h.mutator.merge_manager.socket_path = None;
        assert!(merged(&mut h).is_none());
        h.mutator.merge_manager.socket_path = Some(PathBuf::from("/merge-manager.sock"));
        assert!(merged(&mut h).is_some());
        h.mutator.set_chat_auto_merge(chat, false);
        h.settle_filesystem();
        assert!(!h.mutator.chat_store.read_chat_auto_merge(id));
        offer(&mut h, 'd', true);
        assert!(merged(&mut h).is_none());
        assert_eq!(h.mutator.notice, None);
    }

    {
        let mut h = HeadlessMutator::open();
        let (id, kept_empty, unkept_empty) = (
            "0000000000000000000000000000ce01",
            "0000000000000000000000000000ce02",
            "0000000000000000000000000000ce03",
        );
        for c in [id, kept_empty, unkept_empty] {
            h.store_chat(c);
        }
        h.focus();
        h.draw();
        let press = |h: &mut HeadlessMutator, item: crate::ChatMenuItem| {
            let chat = h.chat_index_of(id);
            let on_row = h.chat_row_center(chat);
            h.take_chat_menu_item(on_row, item);
        };
        press(&mut h, crate::ChatMenuItem::KeepWorktree(true));
        let chat = h.chat_index_of(id);
        assert!(
            h.mutator.chats[chat].chat.keep_worktree
                && h.mutator.chat_store.read_chat_keep_worktree(id)
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.mutator.chats[chat].shared.workspace_present = true;
        assert!(!h.mutator.chats[chat].workspace_is_unreclaimed());
        h.attach_host(chat);
        h.mutator.chats[chat].shared.workspace_dirty = true;
        assert!(!h
            .mutator
            .chat_archive_concerns(chat)
            .contains(&crate::ArchiveConcern::Uncommitted));

        press(&mut h, crate::ChatMenuItem::KeepWorktree(false));
        let chat = h.chat_index_of(id);
        assert!(
            !h.mutator.chats[chat].chat.keep_worktree
                && !h.mutator.chat_store.read_chat_keep_worktree(id)
        );
        h.mutator.chats[chat].shared.workspace_present = true;
        h.mutator.chats[chat].shared.workspace_dirty = true;
        assert!(h.mutator.chats[chat].workspace_is_unreclaimed());
        assert!(h
            .mutator
            .chat_archive_concerns(chat)
            .contains(&crate::ArchiveConcern::Uncommitted));

        let kept = h.chat_index_of(kept_empty);
        h.mutator.set_chat_keep_worktree(kept, true);
        h.settle_filesystem();
        for c in [kept_empty, unkept_empty] {
            let i = h.chat_index_of(c);
            h.mutator.set_chat_archived(i, true);
            h.settle_filesystem();
        }
        let kept_chat = &h.mutator.chats[h.chat_index_of(kept_empty)].chat;
        assert!(kept_chat.archived && !kept_chat.deleting);
        assert!(h.mutator.chats[h.chat_index_of(unkept_empty)].chat.deleting);
    }

    {
        let mut h = HeadlessMutator::open();
        let id = "0000000000000000000000000000a0e8";
        let chat = h.store_started_chat(id, "look at the gate runners");
        h.attach_host(chat);
        h.mutator.chats[chat].chat.status = ChatStatus::Ready;
        h.mutator.active_chat = None;
        while h.host_request().is_some() {}
        assert_eq!(h.mutator.chat_archive_concerns(chat), Vec::new());

        h.mutator.press_archive_control(chat);
        assert!(h.mutator.window_question.is_none());
        h.settle_filesystem();
        assert!(h.mutator.chat_store.read_chat_archived(id));
        let note = std::iter::from_fn(|| h.host_request())
            .find(|r| matches!(&r.command, ChatHostWireCommand::SystemNote { text } if text == "Archived by the person."))
            .unwrap();
        let mut gone = note.clone();
        gone.request_id = uuid::Uuid::new_v4().hyphenated().to_string();
        h.finish_host_operation(FrontendHostOperationResult {
            window_control_token: note.window_control_token,
            identity: note.identity.clone(),
            host: note.host.clone(),
            connect_unreachable: true,
            request_id: note.request_id.clone(),
            command: note.command.clone(),
            response: Err(anyhow::anyhow!("connect to the chat host: no such file")),
        });
        let refusal = crate::chat_host_error_response(
            Some(gone.request_id.clone()),
            &gone.host.guardian_epoch,
            1,
            "The report could not be saved to chat history.",
        );
        h.answer_host(gone, refusal);
        h.mutator.poll_frontend_host_operations();
        assert_eq!(h.mutator.notice.as_deref(), None);
        let chat = h.mutator.chats.index_of(id).unwrap();
        assert!(h.mutator.chats[chat].chat.archived);

        h.mutator
            .request_private_chat_host(
                chat,
                ChatHostWireCommand::Failure {
                    text: "The merge could not be queued.".to_owned(),
                },
            )
            .unwrap();
        let failure = std::iter::from_fn(|| h.host_request())
            .find(|r| matches!(r.command, ChatHostWireCommand::Failure { .. }))
            .unwrap();
        let refusal = crate::chat_host_error_response(
            Some(failure.request_id.clone()),
            &failure.host.guardian_epoch,
            1,
            "The report could not be saved to chat history.",
        );
        h.answer_host(failure, refusal);
        h.mutator.poll_frontend_host_operations();
        assert_eq!(
            h.mutator.notice.as_deref(),
            Some("The merge could not be queued.")
        );
    }

    {
        // The chats are worktrees of the repository the window is over, as
        // every chat a window lists is.
        let (tmp, repo) = test_repository();
        let mut h = HeadlessMutator::open_in(tmp, repo.clone());
        let idx_of = |h: &HeadlessMutator, id: &str| h.mutator.chats.index_of(id).unwrap();
        let add_backed =
            |h: &mut HeadlessMutator, ws: &ChatWorkspace, id: &str, msg: &str| -> usize {
                let mut created = test_created_record(id, now_unix_ms());
                if let TranscriptRecord::Created {
                    worktree,
                    branch,
                    base_branch,
                    base_oid,
                    worktrees_on_demand,
                    ..
                } = &mut created
                {
                    *worktree = ws.directory.clone();
                    *branch = ws.branch.clone();
                    *base_branch = ws.base_branch.clone();
                    *base_oid = ws.base_oid.clone();
                    *worktrees_on_demand = ws.layout == WorkspaceLayout::Workspace;
                }
                h.store_recorded_chat(
                    &created,
                    &[TranscriptRecord::User {
                        item: Some("user:opening".to_owned()),
                        text: msg.to_owned(),
                        at_unix_ms: Some(now_unix_ms()),
                    }],
                )
            };

        let dirty_ws = ChatWorkspace::create(&repo, 301).unwrap();
        seeddesk_atomic_file::write(dirty_ws.path.join("wip.txt"), "unsaved work\n").unwrap();
        let dirty_id = "0000000000000000000000000000a301";
        let dirty = add_backed(&mut h, &dirty_ws, dirty_id, "dirty hostless chat");
        assert!(h.mutator.chats[dirty].shared.host.is_none());
        h.mutator.press_archive_control(dirty);
        assert!(h.mutator.workers.filesystem.carried_label().is_none());
        assert!(h.mutator.window_question.is_none() && !h.mutator.chats[dirty].chat.archived);
        h.settle_filesystem();
        let Some(WindowQuestion::Archive(conf)) = h.mutator.window_question.as_ref() else {
            panic!("expected archive confirmation");
        };
        assert_eq!(
            (conf.chats[0].chat.as_str(), &conf.chats[0].concerns),
            (dirty_id, &vec![crate::ArchiveConcern::Uncommitted])
        );
        assert!(
            !h.mutator.chats[idx_of(&h, dirty_id)].chat.archived
                && !h.mutator.chat_store.read_chat_archived(dirty_id)
        );
        h.mutator.decline_window_question();
        assert!(
            h.mutator.window_question.is_none()
                && !h.mutator.chats[idx_of(&h, dirty_id)].chat.archived
        );
        h.mutator.press_archive_control(idx_of(&h, dirty_id));
        h.settle_filesystem();
        assert_eq!(
            h.mutator.window_question.as_ref().and_then(|q| match q {
                WindowQuestion::Archive(c) =>
                    Some((c.chats[0].chat.as_str(), &c.chats[0].concerns)),
                WindowQuestion::LetWrite(_) => None,
            }),
            Some((dirty_id, &vec![crate::ArchiveConcern::Uncommitted]))
        );
        h.mutator.confirm_archive_confirmation();
        h.settle_filesystem();
        assert!(h.mutator.window_question.is_none());
        assert!(
            h.mutator.chats[idx_of(&h, dirty_id)].chat.archived
                && h.mutator.chat_store.read_chat_archived(dirty_id)
        );

        let stopped_ws = ChatWorkspace::create(&repo, 302).unwrap();
        seeddesk_atomic_file::write(stopped_ws.path.join("after-stop.txt"), "kept edit\n").unwrap();
        let stopped_id = "0000000000000000000000000000a302";
        let stopped = add_backed(&mut h, &stopped_ws, stopped_id, "stopped dirty chat");
        h.mutator.select_chat(stopped);
        h.attach_host(stopped);
        h.mutator.chats[stopped].chat.status = ChatStatus::Streaming;
        h.mutator.chats[stopped].shared.workspace_dirty = true;
        while h.host_request().is_some() {}
        h.mutator.stop_active_agent();
        let stop_req = h.host_request().unwrap();
        assert!(matches!(stop_req.command, ChatHostWireCommand::Stop));
        let reply = accepted_host_command(&stop_req, "stopped");
        h.answer_host(stop_req, reply);
        h.mutator.poll_frontend_host_operations();
        let stopped = idx_of(&h, stopped_id);
        assert!(
            h.mutator.chats[stopped].shared.host.is_none()
                && !h.mutator.chats[stopped].shared.host_snapshot_answered
                && !h.mutator.chats[stopped].workspace_holds_uncommitted_work()
        );
        h.mutator.press_archive_control(stopped);
        h.settle_filesystem();
        let Some(WindowQuestion::Archive(conf)) = h.mutator.window_question.as_ref() else {
            panic!("expected archive confirmation");
        };
        assert_eq!(
            (conf.chats[0].chat.as_str(), &conf.chats[0].concerns),
            (stopped_id, &vec![crate::ArchiveConcern::Uncommitted])
        );
        assert!(
            !h.mutator.chats[idx_of(&h, stopped_id)].chat.archived
                && !h.mutator.chat_store.read_chat_archived(stopped_id)
        );
        h.mutator.confirm_archive_confirmation();
        h.settle_filesystem();
        assert!(
            h.mutator.chats[idx_of(&h, stopped_id)].chat.archived
                && h.mutator.chat_store.read_chat_archived(stopped_id)
        );

        let unans_ws = ChatWorkspace::create(&repo, 303).unwrap();
        seeddesk_atomic_file::write(unans_ws.path.join("unseen.txt"), "pending\n").unwrap();
        let unans_id = "0000000000000000000000000000a303";
        let unans = add_backed(&mut h, &unans_ws, unans_id, "unanswered host chat");
        h.attach_host(unans);
        h.mutator.chats[unans].shared.host_revision = 0;
        h.mutator.chats[unans].shared.host_snapshot_answered = false;
        h.mutator.chats[unans].shared.workspace_dirty = false;
        h.mutator.press_archive_control(unans);
        h.settle_filesystem();
        let Some(WindowQuestion::Archive(conf)) = h.mutator.window_question.as_ref() else {
            panic!("expected archive confirmation");
        };
        assert_eq!(
            (conf.chats[0].chat.as_str(), &conf.chats[0].concerns),
            (unans_id, &vec![crate::ArchiveConcern::Uncommitted])
        );
        assert!(!h.mutator.chat_store.read_chat_archived(unans_id));
        h.mutator.decline_window_question();

        let clean_ws = ChatWorkspace::create(&repo, 304).unwrap();
        let clean_id = "0000000000000000000000000000a304";
        let clean = add_backed(&mut h, &clean_ws, clean_id, "clean hostless chat");
        assert!(h.mutator.chats[clean].shared.host.is_none());
        h.mutator.press_archive_control(clean);
        h.settle_filesystem();
        assert!(h.mutator.window_question.is_none());
        assert!(
            h.mutator.chats[idx_of(&h, clean_id)].chat.archived
                && h.mutator.chat_store.read_chat_archived(clean_id)
        );

        let kept_ws = ChatWorkspace::create(&repo, 305).unwrap();
        seeddesk_atomic_file::write(kept_ws.path.join("kept.txt"), "kept on archive\n").unwrap();
        let kept_id = "0000000000000000000000000000a305";
        let kept = add_backed(&mut h, &kept_ws, kept_id, "kept dirty chat");
        h.mutator.chats[kept].chat.keep_worktree = true;
        h.mutator.press_archive_control(kept);
        assert!(!h
            .mutator
            .workers
            .filesystem
            .pending(&format!("archive-check:{kept_id}")));
        assert!(h.mutator.window_question.is_none());
        h.settle_filesystem();
        assert!(
            h.mutator.chats[idx_of(&h, kept_id)].chat.archived
                && h.mutator.chat_store.read_chat_archived(kept_id)
        );

        let raced_ws = ChatWorkspace::create(&repo, 306).unwrap();
        seeddesk_atomic_file::write(raced_ws.path.join("raced.txt"), "raced\n").unwrap();
        let raced_id = "0000000000000000000000000000a306";
        let raced = add_backed(&mut h, &raced_ws, raced_id, "raced dirty chat");
        h.mutator.press_archive_control(raced);
        assert!(h
            .mutator
            .workers
            .filesystem
            .pending(&format!("archive-check:{raced_id}")));
        h.mutator.chats[raced].chat.archived = true;
        h.settle_filesystem();
        assert!(h.mutator.window_question.is_none());

        let head = checkout_git_stdout(&repo, &["rev-parse", "HEAD"], "read base head")
            .unwrap()
            .trim()
            .to_owned();
        let nested_id = "0000000000000000000000000000a307";
        let nested_ws = ChatWorkspace::create_workspace_with_identity(
            &repo, 307, nested_id, "main", &head, None,
        )
        .unwrap()
        .open_worktree_at(&head, "main", &head)
        .unwrap();
        let app = nested_ws.directory.join("sample-app");
        fs::create_dir_all(&app).unwrap();
        run_git(&app, &["init", "-q"]);
        run_git(&app, &["config", "user.name", "Test"]);
        run_git(&app, &["config", "user.email", "test@example.invalid"]);
        seeddesk_atomic_file::write(app.join("README.md"), "app\n").unwrap();
        run_git(&app, &["add", "README.md"]);
        run_git(&app, &["commit", "-q", "-m", "initial app"]);
        seeddesk_atomic_file::write(app.join("wip.txt"), "uncommitted app edit\n").unwrap();
        let nested = add_backed(
            &mut h,
            &nested_ws,
            nested_id,
            "workspace chat with dirty app checkout",
        );
        assert_eq!(
            h.mutator.chats[nested].shared.directory,
            nested_ws.directory
        );
        assert_eq!(
            h.mutator.chats[nested].shared.worktree,
            nested_ws.directory.join(crate::SEEDDESK_REPOSITORY_NAME)
        );
        // A repository the agent made in the chat's folder is kept by
        // archiving with everything else saved there, so its uncommitted edit
        // is nothing archiving would discard and nothing to ask about.
        h.mutator.press_archive_control(nested);
        h.settle_filesystem();
        assert!(h.mutator.window_question.is_none());
        assert!(h.mutator.chat_store.read_chat_archived(nested_id));
        assert_eq!(
            fs::read_to_string(app.join("wip.txt")).unwrap(),
            "uncommitted app edit\n"
        );
    }

    {
        let mut h = HeadlessMutator::open();
        let id = "0000000000000000000000000000a0e7";
        let chat = h.store_started_chat(id, "merge it once the gate passes");
        h.attach_host(chat);
        h.mutator.merge_manager.socket_path = Some(PathBuf::from("/merge-manager.sock"));
        h.report_idle_merge_manager();
        let proposal_chat = format!("mutator/{id}/chat-1");
        let calls = |h: &mut HeadlessMutator| {
            h.settle_attention();
            let called = h.mutator.attention_chats().contains(&chat);
            assert_eq!(
                crate::attention_level(h.mutator.chat_attention_states().into_iter())
                    != AttentionLevel::Quiet,
                called
            );
            called
        };
        let account = |h: &mut HeadlessMutator,
                       status: ChatStatus,
                       fenced: bool,
                       head: char,
                       offer: Option<CandidateAction>| {
            let e = &mut h.mutator.chats[chat];
            e.chat.status = status;
            e.shared.host_revision = 1;
            e.shared.liveness = SharedLiveness::Live {
                status: "ready".to_owned(),
                accepts_handover: !fenced,
                submission_fenced: fenced,
            };
            e.shared.workspace_head_oid = head.to_string().repeat(40);
            e.shared.root_code_changes =
                seeddesk_workflow::preview_closure::RootCodeChanges::Known { paths: Vec::new() };
            e.shared.candidate_action = offer;
            e.shared.unreviewed_candidate_action = None;
        };
        let press = |h: &mut HeadlessMutator| {
            h.mutator.models_changed();
            h.mutator.poll_frontend_host_operations();
            h.settle_filesystem();
            let req = std::iter::from_fn(|| h.host_request())
                .find(|r| !matches!(r.command, ChatHostWireCommand::Snapshot { .. }))
                .unwrap();
            assert!(matches!(
                req.command,
                ChatHostWireCommand::Candidate {
                    action: CandidateAction::MergeUnreviewed,
                    request: CandidateRequest::AutomaticMerge,
                    ..
                }
            ));
            req
        };

        account(&mut h, ChatStatus::Ready, true, 'c', None);
        assert!(calls(&mut h));
        account(&mut h, ChatStatus::Ready, false, 'c', None);
        assert!(calls(&mut h));
        account(&mut h, ChatStatus::Streaming, false, 'b', None);
        h.mutator.set_chat_auto_merge(chat, true);
        h.settle_filesystem();
        assert!(h.mutator.chats[chat].chat.auto_merge && !calls(&mut h));
        account(&mut h, ChatStatus::Ready, true, 'c', None);
        assert!(!calls(&mut h));
        account(
            &mut h,
            ChatStatus::Ready,
            false,
            'c',
            Some(CandidateAction::Try),
        );
        assert!(!calls(&mut h));
        let req = press(&mut h);
        assert!(!calls(&mut h));
        let reply = accepted_host_command(&req, "queued");
        h.answer_host(req, reply);
        h.mutator.poll_frontend_host_operations();
        assert!(!calls(&mut h));
        h.report_merge_manager_holding(vec![test_proposal(&proposal_chat, ProposalStatus::Queued)]);
        assert!(!calls(&mut h));
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.report_merge_manager_holding(vec![test_proposal(
            &proposal_chat,
            ProposalStatus::Blocked {
                reason: "the merge manager stopped this proposal".to_owned(),
            },
        )]);
        assert!(calls(&mut h));
        account(
            &mut h,
            ChatStatus::Ready,
            false,
            'd',
            Some(CandidateAction::Try),
        );
        assert!(!calls(&mut h));
        let req = press(&mut h);
        assert!(!calls(&mut h));
        let refusal = ChatHostWireResponse {
            version: CHAT_HOST_PROTOCOL_VERSION,
            request_id: Some(req.request_id.clone()),
            guardian_epoch: req.host.guardian_epoch.clone(),
            revision: 1,
            ok: false,
            retryable: false,
            error: Some("the merge was refused".to_owned()),
            payload: None,
        };
        h.answer_host(req, refusal);
        h.mutator.poll_frontend_host_operations();
        assert!(calls(&mut h));
        account(&mut h, ChatStatus::Streaming, false, 'e', None);
        assert!(!calls(&mut h));
        account(&mut h, ChatStatus::Ready, true, 'e', None);
        assert!(!calls(&mut h));
        account(&mut h, ChatStatus::Ready, false, 'e', None);
        assert!(calls(&mut h));
        h.mutator.merge_manager.socket_path = None;
        account(&mut h, ChatStatus::Ready, true, 'f', None);
        assert!(calls(&mut h));
    }

    {
        let mut h = HeadlessMutator::open();
        let chat = h.store_chat("0000000000000000000000000000d0e5");
        h.focus();
        h.draw();
        assert_eq!(
            crate::chat_operation_route(
                h.mutator.chats[chat].shared.host.is_some(),
                h.mutator.chats[chat].shared.owner_active,
                &h.mutator.chats[chat].shared.liveness,
            ),
            crate::ChatOperationRoute::ResumeLocally
        );
        h.secondary_click(h.chat_row_center(chat));
        let menu = h.mutator.chat_menu.clone().unwrap();
        let area = crate::chat_menu_layout(&menu, h.mutator.width, h.mutator.height)
            .area_of(crate::ChatMenuItem::Merge(crate::MergeSource::Canonical))
            .unwrap();
        h.click_area(area);
        assert!(h.host_request().is_none());
        let op = h.mutator.chats[chat]
            .shared
            .pending_host_operations
            .get(&crate::FrontendHostOperationKind::Merge)
            .unwrap();
        assert!(!op.in_flight && op.next_retry.is_some());
        assert_eq!(
            op.merge,
            Some(ChatHostWireCommand::Merge {
                source: crate::MergeSource::Canonical
            })
        );
        assert!(h
            .mutator
            .notice
            .as_deref()
            .is_some_and(|n| n.starts_with("The held merge is still waiting")));
    }
}

#[test]
fn scheduler_queue_place_lending_and_repair_chat_lifecycle() {
    use crate::frontend::merge_repair::chat_is_at_rest;
    use crate::landing_wait::{LandingWaitWire, Until, WaitedChat, WakeOn};
    use crate::questions::QUESTION_REPLY_ITEM_PREFIX;
    use crate::MutatorRepairBinding;
    use seeddesk_workflow::merge_manager_protocol::{
        GitOperationKind, ManagerSnapshot, RecordedRepairBackend, RepairChatBinding, RepairModel,
        RepairRecord, RepairStatus,
    };
    seeddesk_test_seal::seal_test!();

    let make_repair = |id: &str, op_id: &str, status: RepairStatus, result: &str| RepairRecord {
        operation_id: op_id.to_owned(),
        operation: GitOperationKind::ValidationFailure,
        proposal_id: None,
        backend: RecordedRepairBackend::Claude,
        model: RepairModel::ClaudeOpus,
        exhausted_terminal_models: Vec::new(),
        unknown_usage_terminal_failures: Vec::new(),
        clean_validation_retry: false,
        returned_results: 0,
        failure: None,
        before_oid: "a".repeat(40),
        target_oid: "a".repeat(40),
        resulting_oid: Some(result.to_owned()),
        status,
        attempt: 1,
        created_unix_ms: 1,
        repair_chat: Some(RepairChatBinding {
            chat_id: format!("mutator/{id}/chat-1"),
            worktree: PathBuf::from(format!("/worktrees/{id}")),
            base_oid: "a".repeat(40),
            repositories: Vec::new(),
        }),
        instruction_id: None,
        notice: None,
        repositories: Vec::new(),
    };

    {
        let mut h = HeadlessMutator::open();
        let (waiter, between, waited) = (
            "0000000000000000000000000000b001",
            "0000000000000000000000000000b002",
            "0000000000000000000000000000b003",
        );
        for id in [waiter, between, waited] {
            h.store_chat(id);
        }
        let publish = |h: &mut HeadlessMutator| {
            h.mutator.publish_queue_places();
            h.settle_filesystem();
        };
        publish(&mut h);
        let store = h.mutator.chat_store.clone();
        let own = [waiter, between, waited].map(|id| store.read_chat_queue_place(id));
        assert!(own[0] < own[1] && own[1] < own[2]);
        let idx = h
            .mutator
            .chats
            .iter()
            .position(|e| e.identity() == waiter)
            .unwrap();
        h.mutator.chats[idx].chat.high_priority = true;
        let mut wait = LandingWaitWire {
            coordinator: false,
            children: false,
            wake_on: WakeOn::All,
            until: Until::Landed,
            parked: false,
            chats: vec![WaitedChat::waiting(waited)],
        };
        h.mutator.chats[idx].shared.landing_wait = Some(wait.clone());
        publish(&mut h);
        assert_eq!(
            (
                store.read_chat_queue_place(waited),
                store.read_chat_lent_class(waited)
            ),
            (own[2], None)
        );

        wait.parked = true;
        h.mutator.chats[idx].shared.landing_wait = Some(wait);
        publish(&mut h);
        assert_eq!(store.read_chat_queue_place(waited), own[0]);
        assert_eq!(
            store.read_chat_lent_class(waited),
            Some(CHAT_LENT_HIGH_PRIORITY_MARK)
        );
        assert!(!store.read_chat_high_priority(waited));
        assert_eq!(
            (
                store.read_chat_queue_place(waiter),
                store.read_chat_queue_place(between),
                store.read_chat_lent_class(between)
            ),
            (own[0], own[1], None)
        );

        h.mutator.chats[idx].shared.landing_wait = None;
        publish(&mut h);
        assert_eq!(
            (
                store.read_chat_queue_place(waited),
                store.read_chat_lent_class(waited)
            ),
            (own[2], None)
        );
        assert_eq!(h.mutator.notice, None);
    }

    {
        let mut h = HeadlessMutator::open();
        let ids = [
            "0000000000000000000000000000a001",
            "0000000000000000000000000000a002",
            "0000000000000000000000000000a003",
        ];
        for id in ids {
            h.store_chat(id);
        }
        let publish = |h: &mut HeadlessMutator| {
            h.mutator.publish_queue_places();
            h.settle_filesystem();
            let store = &h.mutator.chat_store;
            let listed: Vec<_> = h
                .mutator
                .visible_chats()
                .iter()
                .map(|&i| store.read_chat_queue_place(h.mutator.chats[i].identity()))
                .collect();
            let expected: Vec<_> = (0..listed.len()).map(|p| u32::try_from(p).ok()).collect();
            assert_eq!(listed, expected);
            ids.map(|id| store.read_chat_queue_place(id))
        };
        let first = publish(&mut h);
        assert!(first[0] < first[1] && first[1] < first[2]);
        let last = h
            .mutator
            .chats
            .iter()
            .position(|e| e.identity() == ids[2])
            .unwrap();
        let top = h.mutator.visible_chats()[0];
        h.mutator
            .rearrange_chats(|c| move_range_in_list(c, last, 1, top));
        let moved = publish(&mut h);
        assert_eq!(moved[2], Some(0));
        assert!(moved[2] < moved[0] && moved[0] < moved[1]);
        h.mutator
            .chat_store
            .write_chat_high_priority(ids[0], true)
            .unwrap();
        let arch = h
            .mutator
            .chats
            .iter()
            .position(|e| e.identity() == ids[1])
            .unwrap();
        h.mutator.chats[arch].chat.archived = true;
        let after = publish(&mut h);
        assert_eq!((after[1], after[2]), (None, Some(0)));
        assert!(h.mutator.chat_store.read_chat_high_priority(ids[0]));
        assert_eq!(h.mutator.notice, None);
    }

    {
        let mut h = HeadlessMutator::open();
        let (repair_id, other_id) = (
            "0000000000000000000000000000a001",
            "0000000000000000000000000000a002",
        );
        h.store_chat(repair_id);
        h.store_chat(other_id);
        h.mutator
            .chat_store
            .write_chat_carries_merge_repair(other_id, true)
            .unwrap();
        let repairing = ManagerPhase::RepairingInChat {
            repositories: Vec::new(),
            operation_id: "repair-1".to_owned(),
            operation: GitOperationKind::ValidationFailure,
            proposal_id: None,
            base_oid: "a".repeat(40),
            incoming_oid: None,
            validation_output_path: None,
            model: RepairModel::ClaudeOpus,
            attempt: 1,
            instruction_id: None,
            notice: None,
            repair_chat: Some(RepairChatBinding {
                repositories: Vec::new(),
                chat_id: format!("mutator/{repair_id}/chat-1"),
                worktree: PathBuf::from("/worktrees/chat-1"),
                base_oid: "a".repeat(40),
            }),
        };
        let drive = |h: &mut HeadlessMutator, phase: ManagerPhase| {
            h.mutator.merge_manager_model.snapshot = Some(Arc::new(test_manager_snapshot(phase)));
            h.mutator.drive_merge_repair();
            h.settle_filesystem();
            [repair_id, other_id].map(|id| h.mutator.chat_store.read_chat_carries_merge_repair(id))
        };
        assert_eq!(drive(&mut h, repairing.clone()), [false, true]);
        h.mutator.merge_manager.socket_path = Some(PathBuf::from("/merge-manager.sock"));
        assert_eq!(drive(&mut h, repairing.clone()), [true, false]);
        h.mutator
            .chat_store
            .write_chat_high_priority(repair_id, true)
            .unwrap();
        assert_eq!(drive(&mut h, ManagerPhase::Idle), [false, false]);
        assert!(h.mutator.chat_store.read_chat_high_priority(repair_id));
        assert_eq!(drive(&mut h, repairing), [true, false]);
        assert_eq!(h.mutator.notice, None);
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.merge_manager.socket_path = Some(PathBuf::from("/merge-manager.sock"));
        let (untouched, spoken, answered_id, read) = (
            "0000000000000000000000000000b001",
            "0000000000000000000000000000b002",
            "0000000000000000000000000000b003",
            "0000000000000000000000000000b004",
        );
        let now = now_unix_ms();
        let instruction = TranscriptRecord::Instruction {
            item: Some("seeddesk:merge-repair-instruction-v1:instruction-1".to_owned()),
            text: "The Merge Manager's authoritative gate failed; repair it.".to_owned(),
            at_unix_ms: Some(now),
            solo_catch_up: false,
        };
        for (id, by_person) in [
            (untouched, None),
            (
                spoken,
                Some(TranscriptRecord::User {
                    item: Some("user:1".to_owned()),
                    text: "Look at the VM log first.".to_owned(),
                    at_unix_ms: Some(now),
                }),
            ),
            (
                answered_id,
                Some(TranscriptRecord::Notice {
                    item: format!("{QUESTION_REPLY_ITEM_PREFIX}card-1"),
                    text: "Use the newer log.\nAnswered".to_owned(),
                    at_unix_ms: Some(now),
                }),
            ),
            (read, None),
        ] {
            let mut created = test_created_record(id, now);
            if let TranscriptRecord::Created { repair, .. } = &mut created {
                *repair = Some(Box::new(MutatorRepairBinding {
                    operation_id: format!("repair-{id}"),
                    base_oid: "a".repeat(40),
                    diff_sha256: None,
                }));
            }
            let recs: Vec<_> = std::iter::once(instruction.clone())
                .chain(by_person)
                .collect();
            h.store_recorded_chat(&created, &recs);
        }
        let idx = |h: &HeadlessMutator, id: &str| {
            h.mutator
                .chats
                .iter()
                .position(|e| e.identity() == id)
                .unwrap()
        };
        for id in [spoken, answered_id] {
            assert!(h.mutator.chats[idx(&h, id)].chat.person_has_written());
        }
        for id in [untouched, read] {
            assert!(!h.mutator.chats[idx(&h, id)].chat.person_has_written());
        }
        let read_idx = idx(&h, read);
        h.mutator.select_chat(read_idx);

        let validating = |result: &str| {
            let mut snap = test_manager_snapshot(ManagerPhase::Validating {
                oid: result.to_owned(),
                attempt: 1,
                started_unix_ms: 1,
                output_path: PathBuf::from("/state/validation/gate.log"),
                failures_since_merge: 1,
            });
            snap.integration.oid = Some(result.to_owned());
            snap
        };
        let drive = |h: &mut HeadlessMutator, snap: &ManagerSnapshot| {
            h.mutator.merge_manager_model.snapshot = Some(Arc::new(snap.clone()));
            h.mutator.drive_merge_repair();
            h.settle_filesystem();
            [untouched, spoken, answered_id, read]
                .map(|id| h.mutator.chat_store.read_chat_archived(id))
        };

        let result = "b".repeat(40);
        let mut snap = validating(&result);
        snap.repairs = [untouched, spoken, answered_id, read]
            .map(|id| {
                make_repair(
                    id,
                    &format!("repair-{id}"),
                    RepairStatus::AwaitingEdits,
                    &result,
                )
            })
            .to_vec();
        assert_eq!(drive(&mut h, &snap), [false; 4]);
        for r in &mut snap.repairs {
            r.status = RepairStatus::Approved;
        }
        assert_eq!(drive(&mut h, &snap), [true, false, false, false]);
        assert!(h.mutator.chats[idx(&h, untouched)].chat.archived);
        h.mutator.transition_active_chat(None);
        assert_eq!(drive(&mut h, &snap), [true, false, false, true]);

        let follow_up = make_repair(
            untouched,
            "repair-follow-up",
            RepairStatus::AwaitingEdits,
            &result,
        );
        let ManagerPhase::RepairingInChat {
            operation,
            proposal_id,
            incoming_oid,
            validation_output_path,
            model,
            attempt,
            instruction_id,
            notice,
            ..
        } = test_repairing_phase()
        else {
            unreachable!()
        };
        snap.phase = ManagerPhase::RepairingInChat {
            operation_id: follow_up.operation_id.clone(),
            operation,
            proposal_id,
            base_oid: result.clone(),
            incoming_oid,
            validation_output_path,
            model,
            attempt,
            instruction_id,
            notice,
            repair_chat: follow_up.repair_chat.clone(),
            repositories: Vec::new(),
        };
        snap.repairs.push(follow_up);
        assert_eq!(drive(&mut h, &snap), [false, false, false, true]);

        let second = "c".repeat(40);
        let repairs = snap.repairs;
        snap = validating(&second);
        snap.repairs = repairs;
        let last = snap.repairs.last_mut().unwrap();
        last.status = RepairStatus::Approved;
        last.resulting_oid = Some(second);
        assert_eq!(drive(&mut h, &snap), [true, false, false, true]);

        let u_idx = idx(&h, untouched);
        h.mutator.set_chat_archived(u_idx, false);
        assert_eq!(drive(&mut h, &snap), [false, false, false, true]);
        assert_eq!(h.mutator.notice, None);
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.merge_manager.socket_path = Some(PathBuf::from("/merge-manager.sock"));
        let (untouched, spoken) = (
            "0000000000000000000000000000d001",
            "0000000000000000000000000000d002",
        );
        let now = now_unix_ms();
        for (id, by_person) in [
            (untouched, None),
            (
                spoken,
                Some(TranscriptRecord::User {
                    item: Some("user:1".to_owned()),
                    text: "Look at the VM log first.".to_owned(),
                    at_unix_ms: Some(now),
                }),
            ),
        ] {
            let mut created = test_created_record(id, now);
            if let TranscriptRecord::Created { repair, .. } = &mut created {
                *repair = Some(Box::new(MutatorRepairBinding {
                    operation_id: format!("repair-{id}"),
                    base_oid: "a".repeat(40),
                    diff_sha256: None,
                }));
            }
            let recs: Vec<_> = std::iter::once(TranscriptRecord::Instruction {
                item: Some(format!(
                    "seeddesk:merge-repair-instruction-v1:instruction-{id}"
                )),
                text: "The Merge Manager's authoritative gate failed; repair it.".to_owned(),
                at_unix_ms: Some(now),
                solo_catch_up: false,
            })
            .chain(by_person)
            .collect();
            h.store_recorded_chat(&created, &recs);
        }
        let idx = |h: &HeadlessMutator, id: &str| {
            h.mutator
                .chats
                .iter()
                .position(|e| e.identity() == id)
                .unwrap()
        };
        for id in [untouched, spoken] {
            let at = idx(&h, id);
            h.attach_host(at);
            h.mutator.chats[at].chat.status = ChatStatus::Ready;
            h.mutator.chats[at].shared.host_retirement_safe = true;
            assert!(h.mutator.chats[at].chat.has_agent_input());
        }
        let result = "b".repeat(40);
        let calls = |h: &mut HeadlessMutator, status: RepairStatus| {
            let mut snap = test_manager_snapshot(ManagerPhase::Idle);
            snap.repairs = vec![
                make_repair(untouched, &format!("repair-{untouched}"), status, &result),
                make_repair(
                    spoken,
                    &format!("repair-{spoken}"),
                    RepairStatus::AwaitingEdits,
                    &result,
                ),
            ];
            h.mutator.merge_manager_model.snapshot = Some(Arc::new(snap));
            h.settle_attention();
            let waiting = h.mutator.attention_chats();
            let states = h.mutator.chat_attention_states();
            let alone = states[idx(&*h, untouched)];
            assert_eq!(
                crate::attention_level([alone].into_iter()) != AttentionLevel::Quiet,
                crate::chat_wants_attention(alone)
            );
            [untouched, spoken].map(|id| waiting.contains(&idx(&*h, id)))
        };
        assert_eq!(calls(&mut h, RepairStatus::AwaitingEdits), [false, true]);
        assert_eq!(calls(&mut h, RepairStatus::Approved), [false, true]);
        assert_eq!(calls(&mut h, RepairStatus::AwaitingApproval), [true, true]);
        assert_eq!(calls(&mut h, RepairStatus::AwaitingDecision), [true, true]);

        let at = idx(&h, untouched);
        for (fenced, expected_rest) in [(true, false), (false, true)] {
            h.mutator.chats[at].shared.liveness = SharedLiveness::Live {
                status: "ready".to_owned(),
                accepts_handover: !fenced,
                submission_fenced: fenced,
            };
            assert_eq!(chat_is_at_rest(&h.mutator.chats[at]), expected_rest);
        }
        assert_eq!(h.mutator.notice, None);
    }
}

#[test]
fn store_observation_external_requests_and_archived_summary() {
    seeddesk_test_seal::seal_test!();

    {
        let (tmp, repo) = test_repository();
        let identity_file = tmp.path().join("os-release");
        seeddesk_atomic_file::write(
            &identity_file,
            "ID=seeddesk-fixture-unknown\nVERSION_ID=1\n",
        )
        .unwrap();
        seeddesk_core::host_profiles::harness::with_os_release(&identity_file, || {
            let Err(profile_error) = seeddesk_core::host_profiles::current() else {
                panic!("the injected distribution has no profile");
            };
            assert!(profile_error
                .to_string()
                .contains("host distribution unsupported"));
            let repair =
                seeddesk_core::host_repairs::repair(&["acceptance-virtual-machine"], false);
            assert!(
                repair.contains("host distribution unsupported") && !repair.contains("sudo apt")
            );

            let mut h = HeadlessMutator::open_in(tmp, repo);
            let first = h.store_chat(&format!("{:032x}", 0xd157a0));
            h.mutator.select_chat(first);
            h.focus();
            h.type_text("my draft");

            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let out = Command::new("python3")
                .args(["-I", "-B"])
                .arg(source.join("scripts/host_requirements.py"))
                .arg("--root")
                .arg(&source)
                .arg("--os-release")
                .arg(&identity_file)
                .arg("gate")
                .output()
                .unwrap();
            let refusal = String::from_utf8(out.stderr).unwrap();
            assert_eq!(out.status.code(), Some(78));
            assert!(
                refusal.contains("host distribution unsupported")
                    && refusal.contains("seeddesk-fixture-unknown")
            );
            let mut cond = seeddesk_workflow::gate_checkpoint::HostConditionOutput::default();
            cond.observe(refusal.as_bytes());
            assert!(cond.observed);
            let event = GateLifecycleEvent::Finished {
                attempt_id: "0123456789abcdef0123456789abcdef".to_owned(),
                elapsed: Duration::ZERO,
                succeeded: false,
                host_unusable: cond.observed,
                app_size_advisories: Vec::new(),
                jobs: None,
                app_work: Vec::new(),
            };
            let TranscriptRecord::Notice { item, text, .. } = event.transcript_record() else {
                panic!("a gate result is a transcript notice");
            };
            assert!(text.contains("reported host condition") && !text.contains("Free disk space"));
            let chat = &mut h.mutator.chats[first].chat;
            chat.messages.push(ChatMessage {
                speaker: Speaker::System,
                text: format!("{text}\n\n{refusal}"),
                item_id: Some(item),
                model: None,
                at_unix_ms: None,
            });
            chat.invalidate_layout();
            h.type_text(" still editable");
            assert_eq!(
                h.mutator.chats[first].chat.input.text(),
                "my draft still editable"
            );
            let second = h.store_chat(&format!("{:032x}", 0xd157a1));
            h.mutator.select_chat(second);
            assert_eq!(
                (h.mutator.chats.len(), h.mutator.active_chat, h.mutator.exit),
                (2, Some(second), false)
            );
            h.draw();
            assert!(h.mutator.last_render_error.is_none());
        });
    }

    {
        let mut h = HeadlessMutator::open();
        let repo = h.mutator.project_root.clone();
        let store = h.mutator.chat_store.clone();
        let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(&repo).unwrap();
        let id = "fedcba9876543210fedcba9876543210";
        create_dormant_prepared_chat_idempotent(
            &repo,
            &store,
            17,
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            "Update SeedDesk's Cargo dependencies.".to_owned(),
            id,
            &base_oid,
            &base_branch,
            Some(PreparedChatOrigin::CommandLine),
        )
        .unwrap();
        let peer = independently_reopened_chat_store(&store);
        assert!(peer.take_chat_changes().iter().any(|c| c == id));
        assert!(!h.mutator.chats.iter().any(|e| e.identity() == id));
        let serial = 41;
        h.mutator.workers.chat_store_observation_pending = Some(serial);
        h.mutator
            .workers
            .chat_store_observation_sender
            .try_send(ChatStoreObservationResult {
                serial,
                sidecars: Vec::new(),
                awaited: Vec::new(),
                discoveries: Vec::new(),
                noticed: vec![id.to_owned()],
                selection_requested: None,
                launch_restart_requested: None,
                launch_restart_withdrawn: None,
                scan_error: None,
                discovery_cursor: None,
                discovery_traversal_finished: false,
                listed_archived: None,
            })
            .unwrap();
        run_and_deliver(&mut h, Lane::StoreObservation);
        h.mutator.poll_chat_store_observation();
        assert!(h.mutator.awaited_chats.contains_key(id));
        h.read_awaited_chats();
        assert!(h.mutator.chats.iter().any(|e| e.identity() == id));
        assert!(h.mutator.awaited_chats.is_empty());

        let id2 = "fedcba9876543210fedcba9876543211";
        create_dormant_prepared_chat_idempotent(
            &repo,
            &store,
            18,
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            "Update SeedDesk's Cargo dependencies.".to_owned(),
            id2,
            &base_oid,
            &base_branch,
            Some(PreparedChatOrigin::CommandLine),
        )
        .unwrap();
        store.request_chat_selection(id2);
        let peer2 = independently_reopened_chat_store(&store);
        let noticed = peer2.take_chat_changes();
        let selection_requested = peer2.take_chat_selection_request(&noticed);
        assert_eq!(selection_requested.as_deref(), Some(id2));
        let serial2 = 42;
        h.mutator.workers.chat_store_observation_pending = Some(serial2);
        h.mutator
            .workers
            .chat_store_observation_sender
            .try_send(ChatStoreObservationResult {
                serial: serial2,
                sidecars: Vec::new(),
                awaited: Vec::new(),
                discoveries: Vec::new(),
                noticed,
                selection_requested,
                launch_restart_requested: None,
                launch_restart_withdrawn: None,
                scan_error: None,
                discovery_cursor: None,
                discovery_traversal_finished: false,
                listed_archived: None,
            })
            .unwrap();
        run_and_deliver(&mut h, Lane::StoreObservation);
        h.mutator.poll_chat_store_observation();
        h.mutator.open_requested_chat();
        assert!(h.mutator.active_chat.is_none() && h.mutator.requested_chat_selection.is_some());
        h.read_awaited_chats();
        h.mutator.open_requested_chat();
        assert_eq!(h.mutator.active_entry().map(|e| e.identity()), Some(id2));
        assert!(h.mutator.requested_chat_selection.is_none());
    }

    {
        let mut h = HeadlessMutator::open();
        h.observe_store();
        let store = h.mutator.chat_store.clone();
        let burst = crate::frontend::MAX_AWAITED_CHATS;
        let ids: Vec<String> = (0..burst)
            .map(|i| format!("{:032x}", 0xa3a1_0000_u64 + i as u64))
            .collect();
        let (present, missing) = ids.split_at(burst - 1);
        for id in present {
            drop(store.create_recorder(&test_created_record(id, 7)).unwrap());
        }
        h.mutator
            .note_store_changes(crate::events::store::StoreChanges {
                chats: ids.iter().cloned().collect(),
                ..Default::default()
            });
        assert_eq!(h.mutator.awaited_chats.len(), burst);
        let listed = |h: &HeadlessMutator| {
            present
                .iter()
                .filter(|id| h.mutator.chats.index_of(id).is_some())
                .count()
        };
        h.mutator.poll_awaited_chats();
        assert_eq!(
            (
                listed(&h),
                h.mutator.awaited_chats.len(),
                h.mutator.awaited_chat_reads().len()
            ),
            (0, burst, burst)
        );
        assert!(h.mutator.workers.chat_store_observation_pending.is_none());
        h.mutator.request_chat_store_observation();
        assert!(h.mutator.workers.chat_store_observation_pending.is_some());
        h.run(Lane::StoreObservation);
        for id in present {
            fs::remove_file(store.log_path(id)).unwrap();
        }
        h.deliver(Lane::StoreObservation);
        h.mutator.poll_chat_store_observation();
        assert_eq!(listed(&h), present.len());
        assert_eq!(
            h.mutator.awaited_chats.keys().cloned().collect::<Vec<_>>(),
            missing
        );
        let now = seeddesk_core::clock::Watchdog::named("mutator.awaited_chat").now();
        *h.mutator.awaited_chats.get_mut(&missing[0]).unwrap() = now;
        h.mutator.poll_awaited_chats();
        assert!(h.mutator.awaited_chats.is_empty() && h.mutator.awaited_chat_reads().is_empty());
    }

    {
        let mut h = HeadlessMutator::open();
        h.mutator.chat_catalog_pass = ChatCatalogPass::default();
        let before = h.mutator.chats.len();
        h.store_chat("0000000000000000000000000000c0a1");
        let archived = "0000000000000000000000000000c0a2";
        let store = h.mutator.chat_store.clone();
        drop(
            store
                .create_recorder(&test_created_record(archived, now_unix_ms()))
                .unwrap(),
        );
        store.write_chat_archived(archived, true).unwrap();
        let entry = shared_entry_from_log(
            &store,
            open_chat_log(&store.log_path(archived)).unwrap().unwrap(),
        );
        assert!(entry.chat.archived && h.mutator.adopt_discovered_chat(archived, entry));
        let listed = h.mutator.chats.len();
        assert_eq!(listed, before + 2);
        let summary = h.mutator.chat_catalog_pass.finish(listed).unwrap();
        assert!(
            summary.starts_with(&format!(
                "mutator_chat_catalog_scanned first=true chats={listed} adopted=2 archived=1 "
            )) && summary.ends_with('\n')
        );
        assert_eq!(h.mutator.chat_catalog_pass.finish(listed), None);
        h.mutator.chat_catalog_pass.adopted("codex", true, false);
        assert_eq!(
            h.mutator.chat_catalog_pass.finish(listed).unwrap(),
            format!("mutator_chat_catalog_scanned first=false chats={listed} adopted=1 archived=1 without_workspace=1 backends=codex:1\n")
        );
    }

    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let (req_id, unreq_id) = (
            "0000000000000000000000000000d0a1",
            "0000000000000000000000000000d0a2",
        );
        let store = h.mutator.chat_store.clone();
        let prepare = |h: &mut HeadlessMutator, id: &str, start: bool| {
            if start {
                store.write_chat_command_line_start(id).unwrap();
            }
            let idx = h.store_chat(id);
            let opening = vec!["Implement what we found.".to_owned()];
            store.write_chat_prepared(id, &opening).unwrap();
            h.mutator.chats[idx].chat.prepared = opening;
            idx
        };
        let (idx, other) = (
            prepare(&mut h, req_id, true),
            prepare(&mut h, unreq_id, false),
        );
        let started =
            |h: &HeadlessMutator, i: usize| h.mutator.chats[i].shared.pending_submission.is_some();
        assert!(!h.mutator.settings.terminal_chats_start_mutator_chats);
        h.mutator.follow_terminal_starts();
        h.settle_filesystem();
        assert!(
            !started(&h, idx)
                && !started(&h, other)
                && store.command_line_start_path(req_id).exists()
        );
        h.mutator
            .settings_store
            .set_terminal_chats_start_mutator_chats(true)
            .unwrap();
        h.mutator.settings.terminal_chats_start_mutator_chats = true;
        h.mutator.follow_terminal_starts();
        h.settle_filesystem();
        assert!(
            started(&h, idx)
                && !started(&h, other)
                && !store.command_line_start_path(req_id).exists()
        );
        h.mutator.chats[idx].shared.pending_submission = None;
        h.mutator.terminal_start_follower = Default::default();
        h.mutator.follow_terminal_starts();
        h.settle_filesystem();
        assert!(!started(&h, idx));
    }
}

#[test]
fn general_settings_switches_limits_cpu_target_and_attention_sign() {
    seeddesk_test_seal::seal_test!();

    {
        let (tmp, repo) = test_repository();
        let settings = MutatorSettingsStore::open(&repo).unwrap();
        let shared = settings.path.parent().unwrap().to_path_buf();
        seeddesk_atomic_file::write(
            &settings.path,
            serde_json::to_vec(&serde_json::json!({
                "schema": MUTATOR_SETTINGS_SCHEMA,
                "read_only_mounts": []
            }))
            .unwrap(),
        )
        .unwrap();
        let defaults = SettingsPanel::default();
        let switches = || {
            crate::GENERAL_ROWS.iter().filter_map(|r| match &r.kind {
                crate::RowKind::Switch(f) => Some((r.id, f)),
                crate::RowKind::Stepper(_) => None,
            })
        };
        for (id, field) in switches() {
            assert_eq!(
                (field.saved)(&settings.load().unwrap()),
                (field.shown)(&defaults)
            );
            if let Some(read) = general_switch_reader(id, &shared) {
                assert_eq!(read, (field.shown)(&defaults));
            }
        }
        let mut h = HeadlessMutator::open_in(tmp, repo);
        h.focus();
        h.pick_window_menu(WindowMenuEntry::Settings);
        h.settle_filesystem();
        let snapshot_others = |h: &HeadlessMutator, skip: crate::SettingId| -> Vec<usize> {
            crate::GENERAL_ROWS
                .iter()
                .filter(|r| r.id != skip)
                .map(|r| match &r.kind {
                    crate::RowKind::Switch(o) => (o.shown)(&h.mutator.settings) as usize,
                    crate::RowKind::Stepper(s) => (s.field.shown)(&h.mutator.settings),
                })
                .collect()
        };
        for (id, field) in switches() {
            let before = snapshot_others(&h, id);
            let default = (field.shown)(&h.mutator.settings);
            assert_eq!(default, (field.shown)(&defaults));
            let area = h.mutator.settings_layout_now().general_row(id).row;
            assert_eq!(
                h.mutator
                    .click_target((f64::from(area.x + 2), f64::from(area.y + 2))),
                Some(ClickTarget::SettingsSwitch(id))
            );
            h.click_area(area);
            h.settle_filesystem();
            assert_eq!((field.shown)(&h.mutator.settings), !default);
            assert_eq!((field.saved)(&settings.load().unwrap()), !default);
            if let Some(read) = general_switch_reader(id, &shared) {
                assert_eq!(read, !default);
            }
            if id == crate::SettingId::TerminalChatsStartMutatorChats {
                h.keep_frame("settings-terminal-starts-on");
            }
            h.mutator.settings_open = false;
            h.mutator.select_settings();
            h.settle_filesystem();
            assert_eq!((field.shown)(&h.mutator.settings), !default);
            (field.save)(&settings, default).unwrap();
            h.mutator.next_settings_poll = seeddesk_core::clock::behaviour();
            h.mutator.poll_shared_settings();
            h.settle_filesystem();
            assert_eq!((field.shown)(&h.mutator.settings), default);
            assert_eq!(before, snapshot_others(&h, id));
            assert_eq!(h.mutator.settings.error, None);
        }
    }

    {
        let (tmp, repo) = test_repository();
        crate::tests_prelude::run_git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:SeedDesk/SeedDesk.git",
            ],
        );
        let mut h = HeadlessMutator::open_in(tmp, repo.clone());
        h.focus();
        h.pick_window_menu(WindowMenuEntry::Settings);
        h.settle_filesystem();
        assert!(h.mutator.settings.seeddesk_origin_is_official);
        let push = crate::general_row(crate::SettingId::PushLandedWorkToOrigin);
        assert_eq!(
            push.note_text(&h.mutator.settings),
            Some("settings.push_landed.official")
        );
        let area = h.mutator.settings_layout_now().general_row(push.id).row;
        h.click_area(area);
        h.settle_filesystem();
        assert!(h.mutator.settings.push_landed_work_to_origin);
        h.keep_frame("settings-push-landed-work-official-origin");
        crate::tests_prelude::run_git(
            &repo,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:someone/SeedDesk.git",
            ],
        );
        h.mutator.settings_open = false;
        h.mutator.select_settings();
        h.settle_filesystem();
        assert!(!h.mutator.settings.seeddesk_origin_is_official);
        assert_eq!(
            (
                push.note_text(&h.mutator.settings),
                &h.mutator.settings.error
            ),
            (None, &None)
        );
    }

    {
        let mut h = HeadlessMutator::open();
        h.focus();
        h.pick_window_menu(WindowMenuEntry::Settings);
        h.settle_filesystem();
        h.mutator.settings.mounts = (0..12)
            .map(|i| PathBuf::from(format!("/mount-{i}")))
            .collect();
        let layout = h.mutator.settings_layout_now();
        let furthest = (layout.scrollbar.total - layout.scrollbar.visible).max(0) as usize;
        let first = layout.general[0].row;
        assert!(furthest > (first.y + first.height - layout.viewport.y) as usize);
        let targets: Vec<_> = crate::general_targets().collect();
        assert_eq!(
            targets.len(),
            crate::GENERAL_ROWS
                .iter()
                .map(|r| r.targets().len())
                .sum::<usize>()
        );
        for scroll in 0..=furthest {
            h.mutator.settings.scroll = scroll;
            let ring = h.mutator.ring_controls();
            for target in &targets {
                assert_eq!(
                    ring.iter().filter(|c| c.target == *target).count(),
                    1,
                    "{target:?} @ {scroll}"
                );
            }
        }
        h.mutator.settings.scroll = furthest;
        h.mutator.frames.invalidate();
        h.settle();
        h.press_key(Keysym::F6, None);
        let mut reached = Vec::new();
        for _ in 0..h.mutator.ring_controls().len() * 2 {
            let ctrl = h
                .mutator
                .key_ring
                .as_ref()
                .and_then(|r| r.control.clone())
                .unwrap();
            if targets.contains(&ctrl.target) && !reached.contains(&ctrl.target) {
                let vp = h.mutator.settings_layout_now().viewport;
                assert!(ctrl.area.y >= vp.y && ctrl.area.y + ctrl.area.height <= vp.y + vp.height);
                reached.push(ctrl.target);
            }
            h.press_key(Keysym::Tab, None);
        }
        for target in &targets {
            assert!(reached.contains(target), "missing {target:?}");
        }
    }

    {
        let (tmp, repo) = test_repository();
        let settings = MutatorSettingsStore::open(&repo).unwrap();
        let mut h = HeadlessMutator::open_in(tmp, repo);
        h.focus();
        h.pick_window_menu(WindowMenuEntry::Settings);
        h.settle_filesystem();
        h.mutator.settings_open = false;
        for row in &crate::GENERAL_ROWS {
            match &row.kind {
                crate::RowKind::Switch(f) => {
                    (f.save)(&settings, !(f.shown)(&h.mutator.settings)).unwrap()
                }
                crate::RowKind::Stepper(s) => {
                    let v = (s.field.shown)(&h.mutator.settings);
                    (s.field.save)(&settings, (s.step)(v, false)).unwrap();
                }
            }
        }
        h.mutator.shared_settings_revision = settings.revision();
        h.mutator.select_settings();
        h.settle_filesystem();
        let saved = settings.load().unwrap();
        for row in &crate::GENERAL_ROWS {
            match &row.kind {
                crate::RowKind::Switch(f) => {
                    assert_eq!((f.shown)(&h.mutator.settings), (f.saved)(&saved))
                }
                crate::RowKind::Stepper(s) => assert_eq!(
                    (s.field.shown)(&h.mutator.settings),
                    (s.field.saved)(&saved)
                ),
            }
        }
        assert!(h.mutator.settings.terminal_chats_start_mutator_chats);
        settings.set_cpu_target(Some(40)).unwrap();
        h.mutator.next_settings_poll = seeddesk_core::clock::behaviour();
        h.mutator.poll_shared_settings();
        h.settle_filesystem();
        assert_eq!(
            (
                h.mutator.settings.cpu_target_percent,
                &h.mutator.settings.error
            ),
            (Some(40), &None)
        );
    }

    {
        let (tmp, repo) = test_repository();
        let settings = MutatorSettingsStore::open(&repo).unwrap();
        let shared = settings.path.parent().unwrap().to_path_buf();
        let limit = || crate::read_live_chat_host_limit(&shared).unwrap();
        assert_eq!(limit(), crate::DEFAULT_LIVE_CHAT_HOST_LIMIT);
        let mut h = HeadlessMutator::open_in(tmp, repo);
        h.focus();
        h.pick_window_menu(WindowMenuEntry::Settings);
        h.settle_filesystem();
        assert_eq!(
            h.mutator.settings.live_chat_host_limit,
            crate::DEFAULT_LIVE_CHAT_HOST_LIMIT
        );
        let layout = h.mutator.settings_layout_now();
        let stop = layout
            .general_row(crate::SettingId::RootCodeStopsAutomaticMerges)
            .row;
        let row = layout.general_row(crate::SettingId::LiveChatHostLimit);
        assert!(row.row.y >= stop.y + stop.height && row.row.y + row.row.height <= layout.spend.y);
        assert!(
            row.lower.x + row.lower.width <= row.value.x
                && row.value.x + row.value.width <= row.raise.x
                && row.raise.x + row.raise.width <= row.row.x + row.row.width
        );
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.keep_frame("live-chat-limit");

        let lower = |h: &HeadlessMutator| {
            h.mutator
                .ring_controls()
                .into_iter()
                .find(|c| {
                    c.target
                        == ClickTarget::SettingsStep(
                            crate::SettingId::LiveChatHostLimit,
                            crate::StepDirection::Lower,
                        )
                })
                .unwrap()
        };
        assert_eq!(lower(&h).label, "Fewer chats running at once, now 256");
        h.click_area(lower(&h).area);
        h.settle_filesystem();
        assert_eq!(
            (h.mutator.settings.live_chat_host_limit, limit()),
            (192, 192)
        );
        let raise = h
            .mutator
            .settings_layout_now()
            .general_row(crate::SettingId::LiveChatHostLimit)
            .raise;
        assert_eq!(
            h.mutator
                .click_target((f64::from(raise.x + 2), f64::from(raise.y + 2))),
            Some(ClickTarget::SettingsStep(
                crate::SettingId::LiveChatHostLimit,
                crate::StepDirection::Raise
            ))
        );
        h.click_area(raise);
        h.settle_filesystem();
        h.click_area(raise);
        h.settle_filesystem();
        assert_eq!(limit(), 384);
        assert!(
            h.mutator.settings.root_code_stops_automatic_merges
                && h.mutator.settings.build_previews_on_demand
        );
        settings.set_live_chat_host_limit(1).unwrap();
        h.mutator.next_settings_poll = seeddesk_core::clock::behaviour();
        h.mutator.poll_shared_settings();
        h.settle_filesystem();
        assert_eq!(h.mutator.settings.live_chat_host_limit, 1);
        h.click_area(lower(&h).area);
        h.settle_filesystem();
        assert_eq!(limit(), 1);
        seeddesk_atomic_file::write(
            &settings.path,
            r#"{"schema":1,"read_only_mounts":[],"live_chat_host_limit":300}"#,
        )
        .unwrap();
        h.mutator.settings_open = false;
        h.mutator.select_settings();
        h.settle_filesystem();
        assert_eq!(h.mutator.settings.live_chat_host_limit, 300);
        h.click_area(lower(&h).area);
        h.settle_filesystem();
        assert_eq!((limit(), &h.mutator.settings.error), (256, &None));
    }

    {
        let (tmp, repo) = test_repository();
        let settings = MutatorSettingsStore::open(&repo).unwrap();
        settings.set_cpu_target(Some(40)).unwrap();
        let mut h = HeadlessMutator::open_in(tmp, repo);
        h.focus();
        h.pick_window_menu(WindowMenuEntry::Settings);
        h.settle_filesystem();
        assert_eq!(h.mutator.settings.cpu_target_percent, Some(40));
        let layout = h.mutator.settings_layout_now();
        let row_y = f64::from(layout.cpu_target.y + layout.cpu_target.height / 2);
        let at = |pct: u8| (f64::from(layout.cpu_target_knob_x(pct)), row_y);
        assert_eq!(
            h.mutator.click_target(at(60)),
            Some(ClickTarget::SettingsCpuTarget)
        );
        h.click(at(60));
        h.settle_filesystem();
        assert_eq!(
            (
                h.mutator.settings.cpu_target_percent,
                settings.load().unwrap().cpu_target_percent
            ),
            (Some(60), Some(60))
        );
        h.sweep(at(60), at(90));
        h.settle_filesystem();
        assert_eq!(
            (
                settings.load().unwrap().cpu_target_percent,
                &h.mutator.settings.error
            ),
            (Some(90), &None)
        );
        assert_eq!(
            h.mutator.click_target((
                f64::from(layout.cpu_target_default.x + 2),
                f64::from(layout.cpu_target_default.y + 2)
            )),
            Some(ClickTarget::SettingsCpuTargetDefault)
        );
        h.click_area(layout.cpu_target_default);
        h.settle_filesystem();
        assert_eq!(
            (
                h.mutator.settings.cpu_target_percent,
                settings.load().unwrap().cpu_target_percent
            ),
            (None, None)
        );
    }

    {
        let (tmp, repo) = test_repository();
        let settings = MutatorSettingsStore::open(&repo).unwrap();
        settings
            .set_attention_silence(AttentionSilence::UntilEnabled)
            .unwrap();
        let mut h = HeadlessMutator::open_in(tmp, repo);
        h.focus();
        let centre = middle(attention_badge_area(h.mutator.width));
        assert_eq!(h.mutator.attention_sign(), Some(AttentionSign::Disabled));
        assert_eq!(
            h.mutator.click_target(centre),
            Some(ClickTarget::AttentionBadge)
        );
        h.secondary_click(centre);
        h.settle_filesystem();
        assert_eq!(h.mutator.attention_sign(), Some(AttentionSign::Quiet));
        h.mutator.pointer_position = Some(centre);
        assert!(h.mutator.hovered_attention_badge());

        let chat = h.store_started_chat("0000000000000000000000000000a5e1", "look at this");
        h.settle_attention();
        assert_eq!(h.mutator.attention_chats(), [chat]);
        h.mutator.publish_attention_events();
        let pub_ev = |h: &HeadlessMutator| h.mutator.attention_events.published().unwrap();
        assert_eq!(
            (pub_ev(&h).waiting, h.mutator.attention_sign()),
            (1, Some(AttentionSign::Waiting))
        );
        h.secondary_click(centre);
        h.settle_filesystem();
        assert_eq!(
            h.mutator.attention_sign(),
            Some(AttentionSign::WaitingSilenced)
        );
        assert!(matches!(
            settings.load().unwrap().attention_silence(),
            AttentionSilence::Temporary(_)
        ));
        assert_eq!((pub_ev(&h).waiting, pub_ev(&h).eligible), (0, 1));
        h.secondary_click(centre);
        h.settle_filesystem();
        assert_eq!(
            h.mutator.attention_sign(),
            Some(AttentionSign::WaitingDisabled)
        );
        assert_eq!(
            settings.load().unwrap().attention_silence(),
            AttentionSilence::UntilEnabled
        );
        assert_eq!(
            (
                settings.load().unwrap().attention_silenced_until_unix_ms,
                pub_ev(&h).waiting
            ),
            (None, 0)
        );
        h.click(centre);
        h.settle_filesystem();
        assert_eq!(
            (
                h.mutator.active_chat,
                settings.load().unwrap().attention_silence()
            ),
            (Some(chat), AttentionSilence::UntilEnabled)
        );
        h.secondary_click(centre);
        h.settle_filesystem();
        assert_eq!(
            (h.mutator.attention_sign(), pub_ev(&h).waiting),
            (Some(AttentionSign::Waiting), 1)
        );

        settings
            .set_attention_silence(AttentionSilence::UntilEnabled)
            .unwrap();
        h.mutator.readiness.settings = true;
        h.mutator.next_settings_poll = seeddesk_core::clock::behaviour();
        h.mutator.poll_shared_settings();
        h.settle_filesystem();
        assert_eq!(
            (h.mutator.attention_sign(), pub_ev(&h).waiting),
            (Some(AttentionSign::WaitingDisabled), 0)
        );

        h.mutator.attention_silence =
            AttentionSilence::Temporary(now_unix_ms().saturating_add(60_000));
        assert!(h.mutator.attention_silence_deadline().is_some());
        h.mutator.attention_silence = AttentionSilence::Temporary(now_unix_ms().saturating_sub(1));
        h.mutator.poll_shared_settings();
        assert_eq!(
            (
                h.mutator.attention_silence,
                h.mutator.attention_sign(),
                pub_ev(&h).waiting
            ),
            (AttentionSilence::Enabled, Some(AttentionSign::Waiting), 1)
        );
    }

    {
        let mut h = HeadlessMutator::open();
        let chat = h.store_started_chat("0000000000000000000000000000a5e2", "look at this");
        let half = crate::ATTENTION_SETTLE / 2;
        let observe = |h: &mut HeadlessMutator| {
            h.mutator.settle_attention();
            h.mutator.publish_attention_events();
            let p = h.mutator.attention_events.published().unwrap();
            (
                h.mutator.attention_sign(),
                h.mutator.attention_chats(),
                (p.waiting, p.eligible),
            )
        };
        let quiet = (Some(AttentionSign::Quiet), Vec::new(), (0, 1));
        assert_eq!(observe(&mut h), quiet);
        h.advance(half);
        h.mutator.chats[chat].chat.input =
            seeddesk_ui::text_edit::Editor::with_text("on it".to_owned());
        observe(&mut h);
        h.mutator.chats[chat].chat.input = seeddesk_ui::text_edit::Editor::default();
        assert_eq!(observe(&mut h), quiet);
        h.advance(half);
        assert_eq!(observe(&mut h), quiet);
        h.advance(half);
        assert_eq!(
            observe(&mut h),
            (Some(AttentionSign::Waiting), vec![chat], (1, 1))
        );
    }

    {
        let mut h = HeadlessMutator::open();
        let chat = h.store_started_chat("0000000000000000000000000000a5e3", "look at this");
        let obs = |h: &HeadlessMutator| h.mutator.attention_observed.map(|(_, at)| at);
        let tick = Duration::from_millis(10);
        h.mutator.settle_attention_if_changed(false);
        let first = obs(&h);
        assert!(first.is_some());
        h.advance(tick);
        h.mutator.settle_attention_if_changed(false);
        assert_eq!(obs(&h), first);
        h.mutator.frames.invalidate();
        h.mutator.settle_attention_if_changed(false);
        let framed = obs(&h);
        assert_ne!(framed, first);
        h.advance(tick);
        h.mutator.settle_attention_if_changed(true);
        let modelled = obs(&h);
        assert_ne!(modelled, framed);
        h.advance(tick);
        h.mutator.settle_attention_if_changed(false);
        assert_eq!(obs(&h), modelled);
        h.advance(Duration::from_secs(1));
        h.mutator.settle_attention_if_changed(false);
        assert_ne!(obs(&h), modelled);
        h.advance(crate::ATTENTION_SETTLE);
        h.mutator.settle_attention_if_changed(false);
        assert_eq!(h.mutator.attention_chats(), vec![chat]);
    }
}

/// File links launch a helper that inspects the file before choosing Notepad or File Explorer, so
/// the activation token cannot name an application upfront. The desktop must allow File Explorer to
/// redeem an unnamed token and come to the front.
#[test]
fn a_file_link_token_can_bring_file_explorer_to_the_front() {
    seeddesk_test_seal::seal_test!();
    let mut h = HeadlessMutator::open();
    let chat = h.store_chat("00000000000000000000000000000062");
    h.mutator.transition_active_chat(Some(chat));
    h.mutator.chats[chat].chat = answered("[Watch the short](/tmp/Wurzel/short.mp4)");
    let link = link_on_screen(&mut h, markdown::LinkKind::Source);
    crate::frontend::auxiliary::STARTED_AUXILIARY_WINDOWS.with(|started| started.take());
    h.click(link);
    let press = h.mutator.last_input_serial;
    assert_ne!(press, 0);
    h.settle();
    let started =
        crate::frontend::auxiliary::STARTED_AUXILIARY_WINDOWS.with(|started| started.take());
    assert_eq!(
        started,
        [(
            NOTEPAD_REVIEW_ARGUMENT.to_owned(),
            serde_json::json!({"file": {"path": "/tmp/Wurzel/short.mp4", "line": null}})
        )]
    );
    let issued = h.issued_activation_tokens();
    assert_eq!(issued.len(), 1, "{issued:?}");
    assert_eq!(issued[0].serial, Some(press));
    assert_eq!(issued[0].app_id, None);
    reap_stand_ins(&mut h);
}

#[test]
fn separate_windows_and_web_address_activation_tokens() {
    seeddesk_test_seal::seal_test!();

    {
        let mut h = HeadlessMutator::open();
        let press = press_on_nothing(&mut h);
        let seat = h
            .mutator
            .last_input_seat
            .as_ref()
            .unwrap()
            .id()
            .protocol_id();
        let surface = h.mutator.window.wl_surface().id().protocol_id();
        let handed = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let opened = Arc::new(Mutex::new(Vec::<bool>::new()));
        h.mutator.open_auxiliary_window(
            {
                let handed = Arc::clone(&handed);
                move |token| {
                    handed.lock().unwrap().push(token.map(str::to_owned));
                    exited_auxiliary_window()
                }
            },
            {
                let opened = Arc::clone(&opened);
                move |_, res| opened.lock().unwrap().push(res.is_ok())
            },
        );
        assert!(
            handed.lock().unwrap().is_empty() && h.mutator.pending_auxiliary_windows.len() == 1
        );
        h.settle();
        assert_eq!(
            *handed.lock().unwrap(),
            [Some("desk-activation-1".to_owned())]
        );
        assert_eq!(*opened.lock().unwrap(), [true]);
        assert!(h.mutator.pending_auxiliary_windows.is_empty());
        h.settle();
        assert_eq!(
            h.issued_activation_tokens(),
            [IssuedActivationToken {
                token: "desk-activation-1".to_owned(),
                serial: Some(press),
                seat: Some(seat),
                surface: Some(surface),
                app_id: Some(MUTATOR_CLIENT_APP_ID.to_owned()),
                destroyed: true,
            }]
        );
        reap_stand_ins(&mut h);
    }

    {
        let mut h = HeadlessMutator::open();
        assert_eq!(h.mutator.last_input_serial, 0);
        let handed = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let opened = Arc::new(Mutex::new(Vec::<bool>::new()));
        h.mutator.open_auxiliary_window(
            {
                let handed = Arc::clone(&handed);
                move |token| {
                    handed.lock().unwrap().push(token.map(str::to_owned));
                    exited_auxiliary_window()
                }
            },
            {
                let opened = Arc::clone(&opened);
                move |_, res| opened.lock().unwrap().push(res.is_ok())
            },
        );
        assert_eq!(*handed.lock().unwrap(), [None]);
        assert_eq!(*opened.lock().unwrap(), [true]);
        h.settle();
        assert!(h.issued_activation_tokens().is_empty());
        reap_stand_ins(&mut h);
    }

    {
        let mut h = HeadlessMutator::open();
        h.focus();
        assert!(h.mutator.last_input_seat.is_none());
        h.press_key(Keysym::Shift_L, None);
        let kbd_seat = h
            .mutator
            .keyboard
            .as_ref()
            .and_then(|k| {
                k.data::<smithay_client_toolkit::seat::keyboard::KeyboardData<Mutator, ()>>()
                    .map(|d| d.seat().clone())
            })
            .unwrap();
        assert_ne!(h.mutator.last_input_serial, 0);
        assert_eq!(h.mutator.last_input_seat, Some(kbd_seat));
    }

    {
        let mut h = HeadlessMutator::open();
        press_on_nothing(&mut h);
        let started = Arc::new(AtomicUsize::new(0));
        let refusals = Arc::new(Mutex::new(Vec::<String>::new()));
        for _ in 0..=MAX_AUXILIARY_WINDOWS {
            h.mutator.open_auxiliary_window(
                {
                    let started = Arc::clone(&started);
                    move |_| {
                        started.fetch_add(1, Ordering::Relaxed);
                        exited_auxiliary_window()
                    }
                },
                {
                    let refusals = Arc::clone(&refusals);
                    move |_, res| {
                        if let Err(err) = res {
                            refusals.lock().unwrap().push(format!("{err:#}"));
                        }
                    }
                },
            );
        }
        assert_eq!(
            (
                started.load(Ordering::Relaxed),
                refusals.lock().unwrap().len()
            ),
            (0, 1)
        );
        assert!(refusals.lock().unwrap()[0].contains("already open"));
        h.settle();
        assert_eq!(
            (
                started.load(Ordering::Relaxed),
                h.issued_activation_tokens().len()
            ),
            (MAX_AUXILIARY_WINDOWS, MAX_AUXILIARY_WINDOWS)
        );
        reap_stand_ins(&mut h);
    }

    {
        let mut h = HeadlessMutator::open();
        let chat = h.store_chat("00000000000000000000000000000061");
        h.mutator.transition_active_chat(Some(chat));
        h.mutator.chats[chat].chat =
            answered("Read [the terms](https://example.com/terms) before signing in.");
        let link = web_link_on_screen(&mut h);
        opened_web_addresses();
        h.click(link);
        let press = h.mutator.last_input_serial;
        assert_ne!(press, 0);
        let seat = h
            .mutator
            .last_input_seat
            .as_ref()
            .unwrap()
            .id()
            .protocol_id();
        let surface = h.mutator.window.wl_surface().id().protocol_id();
        assert_eq!(
            opened_web_addresses(),
            [opened_with(
                "https://example.com/terms",
                Some("desk-activation-1")
            )]
        );
        assert!(h.mutator.pending_web_addresses.is_empty());
        h.settle();
        assert_eq!(
            h.issued_activation_tokens(),
            [IssuedActivationToken {
                token: "desk-activation-1".to_owned(),
                serial: Some(press),
                seat: Some(seat),
                surface: Some(surface),
                app_id: None,
                destroyed: true,
            }]
        );
    }

    {
        let mut h = HeadlessMutator::open();
        opened_web_addresses();
        assert_eq!(h.mutator.last_input_serial, 0);
        h.mutator
            .open_web_address("https://example.com/", |_, err| {
                panic!("unexpected: {err:#}")
            })
            .unwrap();
        assert_eq!(
            opened_web_addresses(),
            [opened_with("https://example.com/", None)]
        );
        h.settle();
        assert!(h.issued_activation_tokens().is_empty());

        press_on_nothing(&mut h);
        h.mutator
            .open_web_address("https://example.com/", |_, err| {
                panic!("unexpected: {err:#}")
            })
            .unwrap();
        assert!(opened_web_addresses().is_empty() && h.mutator.pending_web_addresses.len() == 1);
        h.settle();
        assert_eq!(
            opened_web_addresses(),
            [opened_with(
                "https://example.com/",
                Some("desk-activation-1")
            )]
        );
        assert!(h.mutator.pending_web_addresses.is_empty());

        assert!(h
            .mutator
            .open_web_address("file:///etc/passwd", |_, _| panic!("refused"))
            .unwrap_err()
            .to_string()
            .contains("only http and https addresses are opened"));
        assert!(h.mutator.pending_web_addresses.is_empty() && opened_web_addresses().is_empty());
    }
}

#[test]
fn flake_gate_panel_sign_off_cards_diagnostic_ordering_and_scrollbar() {
    seeddesk_test_seal::seal_test!();

    assert_eq!(
        flake_standing_color(&FlakeCheckStanding::Repeated),
        canon_color()
    );
    for (kind, speaker) in [
        (GateBubbleKind::FlakeRunning, "Flake Gate"),
        (GateBubbleKind::FlakePassed, "Flake Gate"),
        (GateBubbleKind::FlakeFailed, "Flake Gate"),
        (GateBubbleKind::FlakeRequired, "Authoritative gate"),
        (GateBubbleKind::Failed, "Authoritative gate"),
    ] {
        assert_eq!(kind.speaker_label(), speaker, "{kind:?}");
    }
    assert_eq!(
        GateBubbleKind::FlakeRequired.palette(),
        GateBubbleKind::SucceededWithWarnings.palette()
    );
    assert_eq!(
        GateBubbleKind::FlakeFailed.palette(),
        GateBubbleKind::Failed.palette()
    );

    {
        let mut h = HeadlessMutator::open();
        let mut gate = flake_gate_fixture();
        gate.running = Some(FlakeGateRunWire {
            elapsed_millis: 2_472_000,
            queued: false,
            check: Some("root:focus_follows_keyboard".to_owned()),
            repetition: Some(3),
            profile: Some("narrow-paced".to_owned()),
            tests_done: 1,
            tests_total: 7,
            failures: 0,
            finish_unix_ms: None,
        });
        let idx = chat_owing_the_flake_gate(&mut h, gate);
        let (line, color) = h.mutator.chats[idx].status_line(now_unix_ms());
        assert_eq!(
            line,
            "Flake Gate · focus_follows_keyboard · run 3 of 5 · test 2 of 7 · running for 41m 12s"
        );
        assert_eq!(color, themed(|p| p.status.running));
        let finish = now_unix_ms() + 3_600_000;
        h.mutator.chats[idx]
            .shared
            .flake_gate
            .as_mut()
            .unwrap()
            .running
            .as_mut()
            .unwrap()
            .finish_unix_ms = Some(finish);
        assert_eq!(
            h.mutator.chats[idx].status_line(now_unix_ms()).0,
            format!("Flake Gate · focus_follows_keyboard · run 3 of 5 · test 2 of 7 · ETA: {} · running for 41m 12s", clock_of(finish))
        );
        h.mutator.chats[idx]
            .shared
            .flake_gate
            .as_mut()
            .unwrap()
            .running = None;
        let (line, color) = h.mutator.chats[idx].status_line(now_unix_ms());
        assert_eq!(
            (line.as_str(), color),
            (
                "Flake Gate required · 2 tests still to repeat",
                flake_gate_required_color()
            )
        );
        assert_ne!(color, themed(|p| p.status.running));
    }

    {
        let mut h = HeadlessMutator::open();
        let idx = chat_owing_the_flake_gate(&mut h, flake_gate_fixture());
        assert_eq!(
            chat_flake_gate_mark(&h.mutator.chats[idx]),
            Some(FlakeGateMark::Required)
        );
        h.mutator.chats[idx]
            .shared
            .flake_gate
            .as_mut()
            .unwrap()
            .running = Some(FlakeGateRunWire {
            elapsed_millis: 1_000,
            queued: false,
            check: None,
            repetition: Some(1),
            profile: None,
            tests_done: 3,
            tests_total: 7,
            failures: 0,
            finish_unix_ms: None,
        });
        assert_eq!(
            chat_flake_gate_mark(&h.mutator.chats[idx]),
            Some(FlakeGateMark::Running {
                tests_done: 3,
                tests_total: 7
            })
        );
        h.mutator.chats[idx].shared.host = None;
        assert_eq!(
            chat_flake_gate_mark(&h.mutator.chats[idx]),
            Some(FlakeGateMark::Required)
        );
    }

    {
        let mut h = HeadlessMutator::open();
        let idx = chat_owing_the_flake_gate(&mut h, flake_gate_fixture());
        h.draw();
        let area = h.mutator.flake_gate_status_area().unwrap();
        h.click_area(area);
        assert_eq!(
            h.mutator.flake_gate_panel.as_ref().map(|p| p.chat.as_str()),
            Some(FLAKE_CHAT)
        );
        assert_eq!(
            flake_gate_rows(h.mutator.chats[idx].flake_gate().unwrap()),
            vec![
                FlakeGateRow::Section(FlakeGateSection::Remaining(2)),
                FlakeGateRow::Check(0),
                FlakeGateRow::Check(1),
                FlakeGateRow::Section(FlakeGateSection::Established(1)),
                FlakeGateRow::Check(2),
            ]
        );
        h.focus();
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.flake_gate_panel.is_none());

        assert!(h.mutator.chats[idx]
            .status_line(now_unix_ms())
            .0
            .starts_with("Flake Gate"));
        assert!(h.mutator.flake_gate_status_area().is_some());
        h.mutator.chats[idx].chat.status = ChatStatus::Streaming;
        assert!(!h.mutator.chats[idx]
            .status_line(now_unix_ms())
            .0
            .starts_with("Flake Gate"));
        assert!(h.mutator.flake_gate_status_area().is_none());
        assert!(h.mutator.chats[idx].flake_gate_is_required());
        assert_eq!(
            chat_flake_gate_mark(&h.mutator.chats[idx]),
            Some(FlakeGateMark::Required)
        );
    }

    {
        let mut h = HeadlessMutator::open();
        let idx = chat_owing_the_flake_gate(&mut h, flake_gate_fixture());
        h.mutator.open_flake_gate();

        h.mutator
            .begin_flake_sign_off(Some(1), FlakeSignOffScope::Tests);
        let req = h.mutator.pending_flake_sign_off.clone().unwrap();
        assert_eq!(
            req.targets
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["a_row_lights_under_the_pointer"]
        );
        assert_eq!(
            flake_sign_off_question(req.targets.len(), req.scope),
            "Sign off 1 test without repeating it?"
        );

        h.mutator.cancel_flake_sign_off();
        h.mutator
            .begin_flake_sign_off(None, FlakeSignOffScope::Tests);
        let req = h.mutator.pending_flake_sign_off.clone().unwrap();
        assert_eq!(
            req.targets
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["focus_follows_keyboard", "a_row_lights_under_the_pointer"]
        );
        assert_eq!(
            req.digest,
            flake_sign_off_digest(FLAKE_CHAT, &req.targets, FlakeSignOffScope::Tests)
        );

        h.mutator.confirm_flake_sign_off();
        assert_eq!(
            h.mutator.notice.as_deref(),
            Some("Nothing was signed off: wait for the card to appear, then click Sign off.")
        );
        assert!(h.host_request().is_none() && h.mutator.pending_flake_sign_off.is_some());

        h.mutator.presented_flake_sign_off = Some(req.digest.clone());
        h.mutator.chats[idx]
            .shared
            .flake_gate
            .as_mut()
            .unwrap()
            .checks[0]
            .fingerprint = "focus_follows_keyboard-v2".to_owned();
        h.mutator.confirm_flake_sign_off();
        assert_eq!(
            h.mutator.notice.as_deref(),
            Some("Nothing was signed off: these tests changed while the card was open. Open the Flake Gate panel again.")
        );
        assert!(h.host_request().is_none() && h.mutator.pending_flake_sign_off.is_none());

        h.mutator
            .begin_flake_sign_off(Some(0), FlakeSignOffScope::Tests);
        let req = h.mutator.pending_flake_sign_off.clone().unwrap();
        h.mutator.presented_flake_sign_off = Some(req.digest.clone());
        h.mutator.confirm_flake_sign_off();
        let sent = h.host_request().unwrap();
        let ChatHostWireCommand::FlakeSignOff { targets, scope } = sent.command else {
            panic!("{:?}", sent.command);
        };
        assert_eq!((targets, scope), (req.targets, FlakeSignOffScope::Tests));
        assert!(h.mutator.pending_flake_sign_off.is_none());
    }

    {
        let mut h = HeadlessMutator::open();
        let (idx, diag) = sign_off_standing_when_a_diagnostic_request_arrives(&mut h);
        let sign_off = h.mutator.pending_flake_sign_off.clone().unwrap();
        let (w, ht) = (h.mutator.width, h.mutator.height);
        for ks in [Keysym::r, Keysym::d] {
            h.press_key(ks, None);
        }
        assert!(h.host_request().is_none());
        let pressed = middle(diagnostic_consent_layout(w, ht).share);
        assert!(flake_sign_off_layout(w, ht)
            .sign_off
            .contains(pressed.0, pressed.1));
        h.click(pressed);
        let sent = h.host_request().unwrap();
        let ChatHostWireCommand::FlakeSignOff { targets, scope } = sent.command else {
            panic!("{:?}", sent.command);
        };
        assert_eq!(
            (targets, scope),
            (sign_off.targets, FlakeSignOffScope::Tests)
        );
        assert!(h.host_request().is_none());
        assert_eq!(h.mutator.chats[idx].shared.pending_diagnostic, Some(diag));
    }

    {
        let mut h = HeadlessMutator::open();
        let (idx, diag) = sign_off_standing_when_a_diagnostic_request_arrives(&mut h);
        let (w, ht) = (h.mutator.width, h.mutator.height);
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.pending_flake_sign_off.is_none());
        assert_eq!(
            h.mutator.selected_approval_card(),
            Some(ApprovalCard::Diagnostic)
        );
        assert!(!h.mutator.active_diagnostic_consent_is_presented());
        let pressed = middle(diagnostic_consent_layout(w, ht).share);
        h.click(pressed);
        h.mutator.share_active_diagnostic();
        assert!(h.host_request().is_none());
        assert_eq!(
            h.mutator.notice.as_deref(),
            Some("Nothing was shared: wait for the permission card to appear, then click Share once.")
        );
        h.mutator
            .begin_flake_sign_off(None, FlakeSignOffScope::Tests);
        assert!(h.mutator.pending_flake_sign_off.is_none());
        h.draw();
        assert!(h.mutator.active_diagnostic_consent_is_presented());
        h.click(pressed);
        let sent = h.host_request().unwrap();
        let ChatHostWireCommand::DiagnosticDecision {
            diagnostic_request_id,
            digest,
            decision,
        } = sent.command
        else {
            panic!("{:?}", sent.command);
        };
        assert_eq!(
            (
                diagnostic_request_id,
                digest,
                decision,
                sent.identity.as_str()
            ),
            (
                diag.request_id,
                diag.digest,
                DiagnosticDecisionWire::ShareOnce,
                h.mutator.chats[idx].identity()
            )
        );
    }

    {
        let mut h = HeadlessMutator::open();
        chat_owing_the_flake_gate(&mut h, flake_gate_fixture());
        h.mutator.open_flake_gate();
        h.draw();
        let layout = flake_gate_layout(h.mutator.sidebar_width, h.mutator.width, h.mutator.height);
        h.click_area(layout.sign_off_one_pass);
        let req = h.mutator.pending_flake_sign_off.clone().unwrap();
        assert_eq!(req.scope, FlakeSignOffScope::OnePass);
        assert_eq!(
            req.targets
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["focus_follows_keyboard", "a_row_lights_under_the_pointer"]
        );
        assert_eq!(
            flake_sign_off_question(req.targets.len(), req.scope),
            "Sign off one pass of 2 tests?"
        );
        assert_ne!(
            req.digest,
            flake_sign_off_digest(FLAKE_CHAT, &req.targets, FlakeSignOffScope::Tests)
        );
        h.mutator.send_flake_sign_off(FLAKE_CHAT);
        let sent = h.host_request().unwrap();
        let ChatHostWireCommand::FlakeSignOff { targets, scope } = sent.command else {
            panic!("{:?}", sent.command);
        };
        assert_eq!((scope, targets), (FlakeSignOffScope::OnePass, req.targets));
    }

    {
        let original = seeddesk_ui::appearance::current();
        let mut largest = original.clone();
        largest.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
        seeddesk_ui::appearance::adopt(largest);
        for scope in [FlakeSignOffScope::Tests, FlakeSignOffScope::OnePass] {
            let mut w = HeadlessMutator::open();
            let mut gate = flake_gate_fixture();
            gate.checks = (0..500)
                .map(|i| {
                    flake_check(
                        &format!("suite-{i:03}/a-complete-frozen-test-name-that-wraps-across-several-lines"),
                        FlakeCheckStanding::Outstanding,
                    )
                })
                .collect();
            chat_owing_the_flake_gate(&mut w, gate);
            w.focus();
            w.resize(640, 480);
            w.mutator.open_flake_gate();
            w.mutator.begin_flake_sign_off(None, scope);
            let req = w.mutator.pending_flake_sign_off.clone().unwrap();
            assert_eq!(req.targets.len(), 500);
            w.draw();
            let bar = w.mutator.scrollbar(ScrollBand::FlakeSignOff).unwrap();
            let maximum = (bar.total - bar.visible).max(0);
            assert!(maximum > 0);
            let notches = maximum / i64::from(seeddesk_ui::appearance::metric(36)) + 2;
            assert!(notches <= 64);
            w.wheel(
                (f64::from(bar.x - 24), f64::from(bar.track_top + 20)),
                notches as i32,
            );
            let offset = |w: &HeadlessMutator| {
                w.mutator
                    .scrollbar(ScrollBand::FlakeSignOff)
                    .unwrap()
                    .offset
            };
            assert_eq!(offset(&w), maximum);
            assert!(w.host_request().is_none());
            w.press_key(Keysym::Home, None);
            assert_eq!(offset(&w), 0);
            let bar = w.mutator.scrollbar(ScrollBand::FlakeSignOff).unwrap();
            let (tt, th) = bar.thumb().unwrap();
            let start = (
                f64::from(bar.x + scrollbar_width() / 2),
                f64::from(bar.track_top + tt + th / 2),
            );
            let end = (start.0, f64::from(bar.track_top + bar.track_height));
            w.press_and_hold(start);
            w.carry(start, end);
            w.let_go(end);
            assert_eq!(offset(&w), maximum);
            w.press_key(Keysym::Home, None);
            for _ in 0..32 {
                if offset(&w) == maximum {
                    break;
                }
                let bar = w.mutator.scrollbar(ScrollBand::FlakeSignOff).unwrap();
                w.click((
                    f64::from(bar.x),
                    f64::from(bar.track_top + bar.track_height - 1),
                ));
            }
            assert_eq!(offset(&w), maximum);
            w.press_key(Keysym::Home, None);
            w.press_key(Keysym::Page_Down, None);
            assert!(offset(&w) > 0);
            w.press_key(Keysym::End, None);
            assert_eq!(offset(&w), maximum);
            w.press_key(Keysym::Return, None);
            assert_eq!(w.mutator.pending_flake_sign_off, Some(req.clone()));
            assert!(w.host_request().is_none());
            w.draw();
            w.click_area(flake_sign_off_layout(640, 480).sign_off);
            let sent = w.host_request().unwrap();
            let ChatHostWireCommand::FlakeSignOff {
                targets,
                scope: sent_scope,
            } = sent.command
            else {
                panic!("{:?}", sent.command);
            };
            assert_eq!((targets, sent_scope), (req.targets, scope));
            assert!(w.mutator.pending_flake_sign_off.is_none() && w.host_request().is_none());
        }

        let mut w = HeadlessMutator::open();
        chat_owing_the_flake_gate(&mut w, flake_gate_fixture());
        w.mutator.preferred_sidebar_width = 230;
        w.resize(640, 480);
        w.focus();
        w.mutator.open_flake_gate();
        w.draw();
        let card = flake_gate_layout(230, 640, 480).card;
        let point = w.mutator.header_point_area_now();
        let press = middle(point);
        assert!(card.contains(press.0, press.1));
        assert_ne!(
            w.mutator.resolve_click_target(press),
            Some(ClickTarget::PointAtWidget)
        );
        w.click_area(point);
        assert!(
            w.mutator.widget_pick.is_none()
                && w.mutator.pending_flake_sign_off.is_none()
                && w.mutator.active_flake_gate().is_some()
        );
        seeddesk_ui::appearance::adopt(original);
    }

    {
        let mut h = HeadlessMutator::open();
        let gate = FlakeGateWire {
            checks: (0..6)
                .map(|i| flake_check(&format!("check-{i}"), FlakeCheckStanding::Outstanding))
                .collect(),
            ..flake_gate_fixture()
        };
        chat_owing_the_flake_gate(&mut h, gate);
        h.resize(640, 480);
        h.mutator.open_flake_gate();
        h.draw();
        let (panel, gate) = h.mutator.active_flake_gate().unwrap();
        let rows = flake_gate_rows(gate);
        let layout = flake_gate_layout(h.mutator.sidebar_width, 640, 480);
        let hidden = rows
            .iter()
            .position(|r| *r == FlakeGateRow::Check(4))
            .unwrap();
        let area = layout.row_area(&rows, panel.scroll, hidden);
        assert!(layout
            .visible_row_area(&rows, panel.scroll, hidden)
            .is_none());
        assert!(h.mutator.flake_sign_off_row_area(4).is_none());
        h.click_area(layout.sign_off_area(area));
        assert!(h.mutator.pending_flake_sign_off.is_none());
        h.mutator.flake_gate_panel.as_mut().unwrap().scroll = hidden;
        h.draw();
        let visible = h.mutator.flake_sign_off_row_area(4).unwrap();
        h.click_area(visible);
        let req = h.mutator.pending_flake_sign_off.as_ref().unwrap();
        assert_eq!(
            (req.targets.len(), req.targets[0].name.as_str()),
            (1, "check-4")
        );
        let mut boundary = layout;
        boundary.list.height = area.y + area.height - boundary.list.y;
        assert!(boundary.visible_row_area(&rows, 0, hidden).is_some());
        boundary.list.height -= 1;
        assert!(boundary.visible_row_area(&rows, 0, hidden).is_none());
        assert!(boundary
            .visible_row_area(&rows, hidden, hidden - 1)
            .is_none());
        boundary.list.height = 0;
        assert!(boundary.visible_row_area(&rows, hidden, hidden).is_none());
    }

    {
        let mut h = HeadlessMutator::open();
        let gate = FlakeGateWire {
            checks: (0..30)
                .map(|i| flake_check(&format!("check-{i}"), FlakeCheckStanding::Outstanding))
                .collect(),
            ..flake_gate_fixture()
        };
        chat_owing_the_flake_gate(&mut h, gate);
        h.resize(640, 480);
        h.mutator.open_flake_gate();
        h.draw();
        let scroll = |h: &HeadlessMutator| h.mutator.flake_gate_panel.as_ref().unwrap().scroll;
        let bar = h.mutator.scrollbar(ScrollBand::FlakeGate).unwrap();
        let (start, span) = bar.thumb().unwrap();
        {
            let (panel, gate) = h.mutator.active_flake_gate().unwrap();
            let rows = flake_gate_rows(gate);
            let layout = flake_gate_layout(h.mutator.sidebar_width, 640, 480);
            for row in panel.scroll..rows.len() {
                let Some(area) = layout.visible_row_area(&rows, panel.scroll, row) else {
                    break;
                };
                assert!(
                    area.x + area.width <= bar.grip_area().x
                        && layout.sign_off_area(area).x + layout.sign_off_area(area).width
                            <= bar.grip_area().x
                );
            }
        }
        let col = f64::from(bar.x + scrollbar_width() / 2);
        let below = f64::from(bar.track_top + start + span + (bar.track_height - start - span) / 2);
        h.click((col, below));
        assert_eq!(scroll(&h), usize::try_from(bar.visible).unwrap());
        assert!(h.mutator.pending_flake_sign_off.is_none());
        let bar = h.mutator.scrollbar(ScrollBand::FlakeGate).unwrap();
        let (start, span) = bar.thumb().unwrap();
        h.sweep(
            (col, f64::from(bar.track_top + start + span / 2)),
            (col, f64::from(bar.track_top + bar.track_height + 40)),
        );
        assert_eq!(scroll(&h), usize::try_from(bar.travel()).unwrap());
        let bar = h.mutator.scrollbar(ScrollBand::FlakeGate).unwrap();
        let (start, span) = bar.thumb().unwrap();
        h.sweep(
            (col, f64::from(bar.track_top + start + span / 2)),
            (col, f64::from(bar.track_top - 40)),
        );
        assert_eq!(scroll(&h), 0);
        assert!(
            h.mutator.active_flake_gate().is_some() && h.mutator.pending_flake_sign_off.is_none()
        );
        h.keep_frame("flake-gate-scrollbar");
        assert_eq!(h.mutator.last_render_error, None);
    }
}

#[test]
fn a_long_flake_hunt_and_panel_interactions() {
    seeddesk_test_seal::seal_test!();

    let mut h = HeadlessMutator::open();
    h.focus();
    h.turn_on_maintainer_mode();
    let row = crate::flake_hunt_button_area(h.mutator.sidebar_width, h.mutator.height);
    assert!(row.y > crate::chat_list_top(true));
    let manager = crate::merge_manager_button_area(
        h.mutator.sidebar_width,
        h.mutator.height,
        h.mutator.settings.maintainer_mode,
    );
    assert!(manager.y + manager.height < row.y && row.x == manager.x);
    h.click_area(row);
    h.settle_filesystem();
    assert!(h.mutator.flake_hunt.is_some());
    h.draw();
    assert_eq!(h.mutator.last_render_error, None);
    h.mutator.read_flake_hunt_now();
    assert_eq!(
        h.mutator.flake_hunt_view.as_ref().map(|v| v.status),
        Some(crate::flake_hunt::HuntStatus::NeverStarted)
    );
    assert!(h
        .mutator
        .flake_hunt_layout()
        .unwrap()
        .buttons
        .iter()
        .any(|(a, _, l)| *a == crate::FlakeHuntAction::Start && l == "Start hunt"));
    assert!(!h
        .mutator
        .chat_store
        .shared_state_directory
        .join(crate::flake_hunt::HUNT_DIRECTORY)
        .exists());
    h.press_key(Keysym::Escape, None);
    assert!(h.mutator.flake_hunt.is_none());
    h.click_area(row);
    h.settle_filesystem();
    assert!(h.mutator.flake_hunt.is_some());
    h.mutator.select_settings();
    assert!(h.mutator.flake_hunt.is_none());

    h.click_area(row);
    h.settle_filesystem();
    assert!(h.mutator.flake_hunt.is_some());
    let mut state = crate::flake_hunt::HuntState {
        hunt_id: "hunt".to_owned(),
        head: Some("b".repeat(40)),
        phase: "hunting".to_owned(),
        ..crate::flake_hunt::HuntState::default()
    };
    for i in 0..80 {
        state.lanes.insert(
            format!("tests-{i:03}"),
            crate::flake_hunt::LaneState {
                streak: 1,
                runs: 1,
                status: "idle".to_owned(),
                family: "tests".to_owned(),
                ..crate::flake_hunt::LaneState::default()
            },
        );
    }
    h.mutator.flake_hunt_view = Some(crate::flake_hunt::HuntView {
        status: crate::flake_hunt::HuntStatus::Running,
        state: Some(state),
        reports: Vec::new(),
        claims: Vec::new(),
        supervisor_alive: true,
        chats: std::collections::BTreeMap::new(),
    });
    h.keep_frame("running");
    assert_eq!(h.mutator.last_render_error, None);
    let scroll = |h: &HeadlessMutator| h.mutator.flake_hunt.as_ref().unwrap().scroll;
    let bar = h.mutator.scrollbar(ScrollBand::FlakeHunt).unwrap();
    let (start, span) = bar.thumb().unwrap();
    let col = f64::from(bar.x + scrollbar_width() / 2);
    let below = f64::from(bar.track_top + start + span + (bar.track_height - start - span) / 2);
    h.click((col, below));
    h.settle_filesystem();
    assert_eq!(scroll(&h), usize::try_from(bar.visible).unwrap());
    assert_eq!(h.mutator.notice, None);
    let bar = h.mutator.scrollbar(ScrollBand::FlakeHunt).unwrap();
    let (start, span) = bar.thumb().unwrap();
    h.sweep(
        (col, f64::from(bar.track_top + start + span / 2)),
        (col, f64::from(bar.track_top + bar.track_height + 40)),
    );
    h.settle_filesystem();
    let layout = h.mutator.flake_hunt_layout().unwrap();
    assert_eq!(scroll(&h), layout.max_scroll);
    assert!(layout.rows.iter().any(|r| r.text.starts_with("tests-079 ")));
    assert_eq!(h.mutator.notice, None);
    h.keep_frame("scrolled-to-the-last-job");
    assert_eq!(h.mutator.last_render_error, None);
}

#[test]
fn test_jobs_pages_layout_caching_scheduler_status_and_history() {
    use crate::events::mpsc;
    use crate::test_jobs::history::{self, JobKey, Query};
    use crate::test_jobs::Snapshot;
    use seeddesk_workflow::sdscheduler_ipc::{ActiveRequestStatus, OverallStatus};
    use std::sync::{atomic::AtomicBool, Arc};
    seeddesk_test_seal::seal_test!();

    {
        let mut h = HeadlessMutator::open();
        let shared = h.mutator.chat_store.shared_state_directory.clone();
        let key = JobKey::of("tests-history-fixture");
        crate::test_jobs::publish_test_run_index(
            &shared,
            "store",
            &[crate::test_jobs::new_test_run_row(
                "old-run",
                "tests-history-fixture",
                "local",
                2000,
                1.0,
            )],
            &[],
            serde_json::Value::Null,
        );
        let old_query = Query::new("tests-history-fixture".to_owned());
        let old_data = history::prepare(
            &shared,
            &old_query,
            &[],
            now_unix_ms(),
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        assert_eq!(old_data.prepared.total, 0);
        let (tx, rx) = mpsc::sync_channel(1);
        let mut panel = crate::TestJobsPanel {
            tab: crate::TestJobsTab::Jobs,
            ..Default::default()
        };
        panel
            .details
            .insert(key, crate::TestJobDetail::new(old_query.job.clone()));
        panel.history_read = Some(crate::TestJobsHistoryRead {
            key,
            query: old_query,
            receiver: rx,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        *h.mutator.test_jobs = Some(panel);
        h.mutator.next_test_jobs_refresh =
            seeddesk_core::clock::behaviour() + Duration::from_secs(3600);
        h.mutator.act_on_test_jobs(crate::TestJobsAction::History(
            key,
            crate::HistoryAction::Range(0),
        ));
        assert!(h.mutator.test_jobs_layout().is_some());
        assert!(h.mutator.test_jobs.as_ref().unwrap().details[&key]
            .query
            .days
            .is_none());
        tx.send(Ok(old_data)).unwrap();
        h.mutator.poll_test_jobs();
        let reading = h
            .mutator
            .test_jobs
            .as_mut()
            .unwrap()
            .history_read
            .take()
            .unwrap();
        assert!(reading.query.days.is_none());
        let res = reading.receiver.recv().unwrap();
        assert_eq!(res.as_ref().unwrap().prepared.total, 1);
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(res).unwrap();
        h.mutator.test_jobs.as_mut().unwrap().history_read = Some(crate::TestJobsHistoryRead {
            key,
            query: reading.query.clone(),
            receiver: rx,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        h.mutator.poll_test_jobs();
        assert_eq!(
            h.mutator.test_jobs.as_ref().unwrap().details[&key]
                .prepared()
                .unwrap()
                .total,
            1
        );
    }

    {
        let mut h = HeadlessMutator::open();
        let root = h.mutator.project_root.clone();
        for (path, text) in [
            (
                "TestJobDefinitions.json",
                r#"{"hub_files": [], "groups": {}, "jobs": [
                    {"id": "build-rust-mutator", "kind": "build", "command": "true", "description": "Builds the Mutator.", "skip_hashing": true},
                    {"id": "tests-mutator-ui", "kind": "tests", "command": "true", "description": "Runs the tests of the Mutator's views.", "depends_on": ["build-rust-mutator"]}
                ]}"#,
            ),
            (
                "panel/tjm.json",
                r#"{"view.rs": {"jobs": ["tests-mutator-ui"]}, "notes.md": {"jobs": []}}"#,
            ),
            ("panel/view.rs", "// a view\n"),
            ("panel/notes.md", "Notes.\n"),
            ("panel/scratch.rs", "// untracked\n"),
        ] {
            let p = root.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(p, text).unwrap();
        }
        crate::tests_prelude::run_git(
            &root,
            &[
                "add",
                "TestJobDefinitions.json",
                "panel/tjm.json",
                "panel/view.rs",
                "panel/notes.md",
            ],
        );
        h.focus();
        h.click_area(crate::test_jobs_button_area(
            h.mutator.sidebar_width,
            h.mutator.settings.maintainer_mode,
        ));
        h.settle_filesystem();
        h.draw();
        let ctrl = |h: &HeadlessMutator, want: &dyn Fn(crate::TestJobsAction, &str) -> bool| {
            h.mutator
                .test_jobs_layout()
                .unwrap()
                .buttons
                .iter()
                .find(|(a, _, l)| want(*a, l))
                .map(|(_, area, _)| *area)
                .unwrap()
        };
        let lines = |h: &HeadlessMutator| -> Vec<String> {
            crate::test_jobs_lines(
                h.mutator.test_jobs.as_ref().unwrap(),
                &h.mutator.test_jobs_chat_title(),
                &h.mutator.font,
                crate::test_jobs_page_width(h.mutator.sidebar_width, h.mutator.width),
            )
            .iter()
            .map(crate::TestJobsLine::describe)
            .collect()
        };
        h.click_area(ctrl(&h, &|a, _| {
            a == crate::TestJobsAction::Tab(crate::TestJobsTab::Files)
        }));
        let panel = h.mutator.test_jobs.as_ref().unwrap();
        assert!(panel.catalog_read.is_some() || panel.catalog.is_some());
        h.mutator.finish_test_jobs_catalog_read();
        assert!(matches!(
            h.mutator.test_jobs.as_ref().unwrap().catalog,
            Some(Ok(_))
        ));
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        let text = lines(&h);
        let files: Vec<&String> = text.iter().filter(|l| l.starts_with("> ")).collect();
        assert_eq!(files[..2], ["> panel/view.rs | 2", "> panel/notes.md | 0"]);
        assert!(!text.iter().any(|l| l.contains("scratch.rs")));
        assert!(text.contains(&"> panel/tjm.json | depends on the edit".to_owned()));

        h.click_area(ctrl(&h, &|a, l| {
            matches!(a, crate::TestJobsAction::File(_)) && l == "panel/view.rs"
        }));
        h.draw();
        let text = lines(&h);
        assert!(
            text.contains(&"v panel/view.rs | 2".to_owned())
                && text.contains(
                    &"A change makes 2 jobs pending: 1 its entry names, and 1 those depend on."
                        .to_owned()
                )
        );

        h.click_area(ctrl(&h, &|a, l| {
            matches!(a, crate::TestJobsAction::Definition(_)) && l == "tests-mutator-ui"
        }));
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        let panel = h.mutator.test_jobs.as_ref().unwrap();
        assert_eq!(panel.tab, crate::TestJobsTab::Definitions);
        let Some(Ok(cat)) = &panel.catalog else {
            panic!("catalog")
        };
        let job = cat
            .jobs
            .iter()
            .position(|j| j.id == "tests-mutator-ui")
            .unwrap();
        assert_eq!(panel.highlighted, Some(job));
        let layout = h.mutator.test_jobs_layout().unwrap();
        let hl = layout.highlight.unwrap();
        assert!(layout.lines.iter().any(
            |(a, l)| matches!(l, crate::TestJobsLine::DefinitionTitle(t) if t.job == job)
                && a.y == hl.y
        ));

        h.click_area(ctrl(&h, &|a, l| {
            matches!(a, crate::TestJobsAction::Definition(_)) && l == "build-rust-mutator"
        }));
        assert_eq!(
            h.mutator
                .test_jobs
                .as_ref()
                .unwrap()
                .highlighted
                .map(|j| catalog_job_id(&h, j)),
            Some("build-rust-mutator".to_owned())
        );

        h.click_area(ctrl(&h, &|a, _| {
            a == crate::TestJobsAction::Tab(crate::TestJobsTab::Files)
        }));
        assert!(lines(&h).contains(&"v panel/view.rs | 2".to_owned()));

        h.click_area(ctrl(&h, &|a, _| {
            a == crate::TestJobsAction::SortFilesBy(crate::FileOrder::Path)
        }));
        let text = lines(&h);
        let files: Vec<&String> = text
            .iter()
            .filter(|l| l.starts_with("> ") || l.starts_with("v "))
            .collect();
        let mut sorted = files.clone();
        sorted.sort_by_key(|l| l[2..].split(" | ").next().unwrap().to_owned());
        assert_eq!(files, sorted);
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.test_jobs.is_none());
        h.click_area(crate::test_jobs_button_area(
            h.mutator.sidebar_width,
            h.mutator.settings.maintainer_mode,
        ));
        let panel = h.mutator.test_jobs.as_ref().unwrap();
        assert_eq!(
            (panel.tab, panel.file_order),
            (crate::TestJobsTab::Files, crate::FileOrder::Path)
        );
        h.mutator.poll_test_jobs();
        h.mutator.finish_test_jobs_catalog_read();
        h.settle_filesystem();
        assert!(matches!(
            h.mutator.test_jobs.as_ref().unwrap().catalog,
            Some(Ok(_))
        ));
    }

    {
        let mut w = HeadlessMutator::open();
        let shared = w.mutator.chat_store.shared_state_directory.clone();
        {
            let _offline = crate::test_jobs::serve_test_sdscheduler_status(
                &shared,
                sdscheduler_status_json(
                    serde_json::json!([]),
                    serde_json::json!({}),
                    serde_json::json!([
                        {"runner": "local", "running": 0, "state": "online"},
                        {"runner": "builder", "running": 0, "state": "offline", "reason": "ssh failed"}
                    ]),
                ),
            );
            w.mutator.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
            w.run_until("scheduler warning", |w| {
                w.mutator.poll_test_jobs();
                !w.mutator.test_jobs_health.is_empty()
            });
            assert!(w.mutator.test_jobs.is_none());
            w.draw();
            let btn = crate::ui::view::test_jobs_button_area(
                w.mutator.sidebar_width,
                w.mutator.settings.maintainer_mode,
            );
            assert!(
                w.window_frame().count_color(
                    Some(btn),
                    crate::WorkspaceSpaceWarning::Critical.color(),
                    0
                ) > 0
            );
            w.mutator.open_test_jobs();
            assert_eq!(
                w.mutator.test_jobs.as_ref().unwrap().health,
                ["jobs.health.server"]
            );
            w.mutator.close_test_jobs();
        }
        let _healthy = crate::test_jobs::serve_test_sdscheduler_status(
            &shared,
            sdscheduler_status_json(
                serde_json::json!([]),
                serde_json::json!({}),
                serde_json::json!([
                    {"runner": "local", "running": 0, "state": "online"},
                    {"runner": "builder", "running": 0, "state": "online"}
                ]),
            ),
        );
        w.mutator.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
        w.run_until("recovery clears warning", |w| {
            w.mutator.poll_test_jobs();
            w.mutator.test_jobs_health.is_empty()
        });
    }

    {
        let mut w = HeadlessMutator::open();
        let shared = w.mutator.chat_store.shared_state_directory.clone();
        seeddesk_workflow::sdscheduler_ipc::record_service_stopped(&shared).unwrap();
        w.mutator.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
        w.run_until("stopped warning", |w| {
            w.mutator.poll_test_jobs();
            !w.mutator.test_jobs_health.is_empty()
        });
        w.mutator.open_test_jobs();
        assert_eq!(
            w.mutator.test_jobs.as_ref().unwrap().health,
            ["jobs.health.stopped"]
        );
        let shown = crate::ui::view::panels_localization::text("jobs.health.stopped");
        assert!(
            shown.contains("not running")
                && shown.contains("starts it again")
                && !shown.to_lowercase().contains("server")
        );
        w.mutator.close_test_jobs();
        let _healthy = crate::test_jobs::serve_test_sdscheduler_status(
            &shared,
            idle_sdscheduler_status_json(),
        );
        w.mutator.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
        w.run_until("clears when scheduler returns", |w| {
            w.mutator.poll_test_jobs();
            w.mutator.test_jobs_health.is_empty()
        });
    }

    {
        let mut h = HeadlessMutator::open();
        h.resize(1400, 900);
        open_test_jobs_on_fixture(&mut h, 40);
        let builds = |h: &HeadlessMutator| h.mutator.test_jobs_layout_cache.builds.get();
        let drawn = builds(&h);
        assert!(drawn > 0);
        let (sb, w, ht) = (
            f64::from(h.mutator.sidebar_width),
            f64::from(h.mutator.width),
            f64::from(h.mutator.height),
        );
        let mut controls = 0;
        for step in 0..400_u32 {
            let x = sb + (w - sb) * f64::from(step % 20) / 20.0 + 1.0;
            let y = ht * f64::from(step / 20) / 20.0 + 1.0;
            if matches!(
                h.mutator.click_target((x, y)),
                Some(ClickTarget::TestJobsAction(_))
            ) {
                controls += 1;
            }
        }
        assert!(controls > 0);
        assert!(h
            .mutator
            .window_inventory()
            .controls
            .iter()
            .any(|c| matches!(
                c.target,
                ClickTarget::TestJobsAction(crate::TestJobsAction::Owner(_))
            )));
        h.mutator.refresh_hover_marks();
        assert_eq!(builds(&h), drawn);
        for _ in 0..8 {
            h.mutator.frames.invalidate();
            h.draw();
        }
        assert_eq!(builds(&h), drawn);
        h.mutator.scroll_test_jobs(2);
        h.draw();
        assert_eq!(builds(&h), drawn + 1);
    }

    {
        let mut h = HeadlessMutator::open();
        h.resize(1400, 900);
        let shared = h.mutator.chat_store.shared_state_directory.clone();
        let read = |h: &mut HeadlessMutator| {
            h.mutator.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
            h.mutator.poll_test_jobs();
            h.settle_filesystem();
            h.draw();
        };
        let builds = |h: &HeadlessMutator| h.mutator.test_jobs_layout_cache.builds.get();
        {
            let _server = crate::test_jobs::serve_test_sdscheduler_status(
                &shared,
                serde_json::json!({
                    "done": true, "protocol_version": 1, "slots": 4, "draining": false,
                    "active": [{
                        "id": 1, "worktree": "/tmp/merge-manager", "base": "abc", "commit": "def",
                        "seconds": 12.0, "extra_builds": 0, "jobs": {"running": 0, "waiting": 2},
                        "cancelling": false, "home": "local", "priority": [0, 50],
                        "request_kind": "merge_manager", "queue": "main"
                    }],
                    "waiting": [], "queues": {"main": {"active": 1, "waiting": 0, "cpu": 0.0}},
                    "runs": [], "machines": [{"runner": "local", "running": 0, "state": "online"}]
                }),
            );
            h.mutator.open_test_jobs();
            h.mutator
                .act_on_test_jobs(crate::TestJobsAction::Tab(crate::TestJobsTab::Queue));
            read(&mut h);
            assert_eq!(h.mutator.test_jobs_layout().unwrap().tiles[1].value, "2");
            let laid_out = builds(&h);
            read(&mut h);
            assert_eq!(builds(&h), laid_out);
        }
        let laid_out = builds(&h);
        let _server = crate::test_jobs::serve_test_sdscheduler_status(
            &shared,
            idle_sdscheduler_status_json(),
        );
        read(&mut h);
        assert_eq!(builds(&h), laid_out + 1);
    }

    {
        let mut h = HeadlessMutator::open();
        h.resize(1400, 900);
        let root = h.mutator.project_root.clone();
        seeddesk_atomic_file::write(
            root.join("TestJobDefinitions.json"),
            r#"{"jobs": [{"id": "build-rust-mutator", "kind": "build"}, {"id": "tests-mutator-ui", "kind": "tests"}]}"#,
        )
        .unwrap();
        let shared = h.mutator.chat_store.shared_state_directory.clone();
        let _server = crate::test_jobs::serve_test_sdscheduler_status(
            &shared,
            idle_sdscheduler_status_json(),
        );
        h.mutator.open_test_jobs();
        h.mutator
            .act_on_test_jobs(crate::TestJobsAction::Tab(crate::TestJobsTab::Jobs));
        let read = |h: &mut HeadlessMutator| {
            h.mutator.next_test_jobs_refresh = seeddesk_core::clock::behaviour();
            h.mutator.poll_test_jobs();
            h.settle_filesystem();
            h.draw();
            test_jobs_shown(&h.mutator.test_jobs_layout().unwrap())
        };
        let gap = |h: &HeadlessMutator| {
            h.mutator
                .test_jobs
                .as_ref()
                .and_then(|p| p.snapshot.as_ref())
                .and_then(|s| s.measurements_gap.clone())
        };
        let _ = read(&mut h);
        assert_eq!(
            gap(&h),
            Some(crate::test_jobs::MeasurementsGap::NotPublished)
        );
        crate::test_jobs::publish_test_run_index(
            &shared,
            "store",
            &[
                crate::test_jobs::new_test_run_row(
                    "r1",
                    "build-rust-mutator",
                    "local",
                    1_790_000_000_000,
                    300.0,
                ),
                crate::test_jobs::new_test_run_row(
                    "r2",
                    "build-rust-mutator",
                    "local",
                    1_790_000_100_000,
                    900.0,
                ),
                crate::test_jobs::new_test_run_row(
                    "r3",
                    "tests-mutator-ui",
                    "local",
                    1_790_000_200_000,
                    90.0,
                ),
            ],
            &[],
            serde_json::Value::Null,
        );
        let shown = read(&mut h);
        assert_eq!((gap(&h), &h.mutator.last_render_error), (None, &None));
        assert!(shown.contains("build-rust-mutator | build | 2 | 10 min 00 s / 15 min 00 s"));
        assert!(shown.contains("tests-mutator-ui | tests | 1 | 1 min 30 s / 1 min 30 s"));
    }

    {
        let mut h = HeadlessMutator::open();
        h.resize(1400, 700);
        h.store_started_chat(crate::TEST_JOBS_FIXTURE_CHAT, "Add a Test Jobs overview");
        open_test_jobs_on_fixture(&mut h, 60);
        let kept = |h: &HeadlessMutator| test_jobs_shown(&h.mutator.test_jobs_layout().unwrap());
        let mut shown = kept(&h);
        assert_eq!(shown, fresh_test_jobs_shown(&h));
        let mut changed = |h: &HeadlessMutator, what: &str| {
            let now = kept(h);
            assert_eq!(now, fresh_test_jobs_shown(h), "{what}");
            assert_ne!(now, shown, "{what}");
            shown = now;
        };
        h.mutator.scroll_test_jobs(3);
        changed(&h, "scrolling");
        h.mutator
            .act_on_test_jobs(crate::TestJobsAction::Tab(crate::TestJobsTab::Jobs));
        changed(&h, "another tab");
        h.mutator
            .act_on_test_jobs(crate::TestJobsAction::SortBy(crate::TestJobsOrder::Longest));
        changed(&h, "another order");
        h.mutator
            .act_on_test_jobs(crate::TestJobsAction::Tab(crate::TestJobsTab::Running));
        changed(&h, "Running tab again");
        h.mutator
            .test_jobs
            .as_mut()
            .unwrap()
            .snapshot
            .as_mut()
            .unwrap()
            .fleet
            .as_mut()
            .unwrap()
            .runs
            .retain(|r| r.name.starts_with("tests-extra-"));
        changed(&h, "new reading");
        h.mutator.scroll_test_jobs(-1000);
        changed(&h, "scroll back to top");
        h.resize(1100, 600);
        changed(&h, "another size");
        h.mutator
            .chat_store
            .write_chat_name(crate::TEST_JOBS_FIXTURE_CHAT, "Renamed elsewhere")
            .unwrap();
        h.observe_store();
        changed(&h, "renamed elsewhere");
        assert!(shown.contains("Renamed elsewhere"));
    }

    {
        let mut h = HeadlessMutator::open();
        h.settle_filesystem();
        h.mutator.open_test_jobs();
        h.mutator.reconcile_changed_chat_models();
        let passes = h.mutator.readiness.model_passes;
        h.mutator.poll_test_jobs();
        assert!(h.mutator.workers.filesystem.pending("test-jobs-read"));
        h.settle_filesystem();
        assert!(
            h.mutator.test_jobs.as_ref().unwrap().snapshot.is_some() && !h.mutator.readiness.models
        );
        h.mutator.reconcile_changed_chat_models();
        assert_eq!(h.mutator.readiness.model_passes, passes);
        h.mutator
            .filesystem(
                "a-transaction".to_owned(),
                crate::frontend::filesystem::ProgressLabel::silent(),
                || (),
                |_, ()| {},
            )
            .unwrap();
        h.settle_filesystem();
        assert!(h.mutator.readiness.models);
    }

    {
        let mut h = HeadlessMutator::open();
        let status = OverallStatus {
            protocol_version: 1,
            slots: 2,
            active: vec![ActiveRequestStatus {
                id: 42,
                worktree: "/tmp/wt".to_owned(),
                priority: vec![0, 0],
                queue: "main".to_owned(),
                home: "local".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        *h.mutator.test_jobs = Some(crate::TestJobsPanel {
            tab: crate::TestJobsTab::Scheduler,
            order: crate::TestJobsOrder::MostCpu,
            snapshot: Some(Snapshot {
                scheduler: Some(Ok(status)),
                ..Default::default()
            }),
            ..Default::default()
        });
        h.mutator
            .act_on_test_jobs(crate::TestJobsAction::SchedulerDetail(
                crate::SchedulerSection::Active,
                999,
            ));
        assert!(h
            .mutator
            .test_jobs
            .as_ref()
            .unwrap()
            .scheduler_detail
            .is_none());
        let row = h
            .mutator
            .test_jobs_layout()
            .unwrap()
            .buttons
            .iter()
            .find_map(|(a, area, _)| {
                matches!(
                    a,
                    crate::TestJobsAction::SchedulerDetail(crate::SchedulerSection::Active, 42)
                )
                .then_some(*area)
            })
            .unwrap();
        h.click_area(row);
        let p = h.mutator.test_jobs.as_ref().unwrap();
        assert_eq!(
            (p.scheduler_detail, p.tab, p.order),
            (
                Some((crate::SchedulerSection::Active, 42)),
                crate::TestJobsTab::Scheduler,
                crate::TestJobsOrder::MostCpu
            )
        );
    }
}

#[test]
fn provider_setup_first_screen_usage_and_window_takeover_controls() {
    use seeddesk_core::window_access::{WindowSessionCommand, WindowSessionStatus};
    seeddesk_test_seal::seal_test!();

    {
        let mut h = HeadlessMutator::open();
        let settings = h
            .mutator
            .chat_store
            .shared_state_directory
            .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
        let stored = || match fs::read(&settings) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
                ["enabled_providers"]
                .as_array()
                .is_some_and(|p| !p.is_empty()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => panic!("{e}"),
        };
        assert!(h.mutator.settings.enabled_providers.is_empty() && !stored());
        h.focus();
        h.click_area(crate::new_chat_button_area(h.mutator.sidebar_width));
        h.settle_filesystem();
        assert!(
            h.mutator.picker.is_none()
                && h.mutator.settings_open
                && h.mutator.settings.page == SettingsPage::Providers
        );
        assert_eq!(
            h.mutator.notice.as_deref(),
            Some("New Chat needs an AI provider first. Set up Codex, Claude, Gemini or Pi in Settings → Providers.")
        );
        let codex = crate::provider_button_area(
            h.mutator.sidebar_width,
            i32::try_from(h.mutator.width).unwrap(),
            h.mutator.settings_page_top(),
            Backend::Codex,
            h.mutator.settings.provider_scroll,
        );
        let reported = crate::recorded_diagnostics()
            .into_iter()
            .rev()
            .find_map(|l| {
                l.strip_prefix("mutator_provider_settings_opened ")
                    .map(str::to_owned)
            })
            .unwrap();
        assert!(reported.split_whitespace().any(|f| f
            == format!(
                "codex={},{},{},{}",
                codex.x, codex.y, codex.width, codex.height
            )));
        h.draw();
        assert!(h
            .mutator
            .shown_text
            .shown
            .lines()
            .iter()
            .any(|l| l.text.starts_with("New Chat needs an AI provider first.")));
        assert!(h.mutator.settings.enabled_providers.is_empty() && !stored());
        h.press_key(Keysym::Escape, None);
        h.settle_filesystem();
        assert!(
            !h.mutator.settings_open
                && h.mutator.notice.is_none()
                && h.mutator.picker.is_none()
                && !stored()
        );
    }

    {
        let mut h = HeadlessMutator::open();
        assert!(h.mutator.settings.enabled_providers.is_empty() && h.mutator.usage.is_empty());
        h.focus();
        h.draw();
        let shown = drawn_lines(&h).join(" ");
        assert!(
            shown.contains("The Mutator needs an AI provider before it can start a chat: Codex, Claude, Gemini or Pi. Set one up first.")
                && shown.contains("Set up a provider")
                && !shown.contains("Click (+) New Chat")
        );
        let btn = h.mutator.set_up_provider_area().unwrap();
        assert!(h
            .mutator
            .ring_controls()
            .iter()
            .any(|c| c.target == ClickTarget::SetUpProvider && c.label == "Set up a provider"));
        h.click_area(btn);
        h.settle_filesystem();
        assert!(
            h.mutator.settings_open
                && h.mutator.settings.page == SettingsPage::Providers
                && h.mutator.notice.is_none()
        );
        h.draw();
        assert!(drawn_lines(&h)
            .join(" ")
            .contains("SeedDesk itself needs no provider; the Mutator needs at least one. Setup checks send no prompt."));
        h.press_key(Keysym::Escape, None);
        h.settle_filesystem();
        h.mutator.settings.enabled_providers.insert(Backend::Codex);
        h.draw();
        assert_eq!(h.mutator.set_up_provider_area(), None);
        let shown = drawn_lines(&h).join(" ");
        assert!(
            shown.contains("Click (+) New Chat or press Enter to start one with Codex, Claude, Gemini, or all.")
                && !shown.contains("Set up a provider")
        );
    }

    {
        let mut h = HeadlessMutator::open();
        assert!(h.mutator.settings.enabled_providers.is_empty() && h.mutator.usage.is_empty());
        h.mutator.usage_polling = UsagePolling::Stopped;
        h.mutator
            .settings_store
            .set_provider_enabled(Backend::Claude, true)
            .unwrap();
        h.mutator.poll_usage();
        h.settle_filesystem();
        assert_eq!(
            h.mutator.settings.enabled_providers,
            BTreeSet::from([Backend::Claude])
        );
        assert!(
            !h.mutator.usage.is_empty()
                && h.mutator.usage.iter().all(|r| r.backend == Backend::Claude)
        );
    }

    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let (first, second, third) = (
            h.store_chat("000000000000000000000000000071b1"),
            h.store_chat("000000000000000000000000000071b2"),
            h.store_chat("000000000000000000000000000071b3"),
        );
        let controlling = |session: &str, tint: u8, badge_presses: u64| WindowSessionStatus {
            session: session.to_owned(),
            epoch: 2,
            phase: "active".to_owned(),
            label: "Scene".to_owned(),
            tint,
            badge_presses,
            ..Default::default()
        };
        h.mutator.chats[first].shared.window_control = Some(controlling("one", 0, 0));
        h.mutator.chats[second].shared.window_control = Some(controlling("two", 1, 0));
        assert_eq!(
            (
                h.mutator.window_tint_for(first),
                h.mutator.window_tint_for(third)
            ),
            (0, 2)
        );
        h.mutator.chats[second].shared.window_control = None;
        assert_eq!(h.mutator.window_tint_for(third), 1);
        assert!(crate::chat_row_glyphs(&h.mutator.chats[first], None)
            .contains(&crate::ChatGlyph::WindowControl { tint: 0 }));
        assert!(!crate::chat_row_glyphs(&h.mutator.chats[third], None)
            .iter()
            .any(|g| matches!(g, crate::ChatGlyph::WindowControl { .. })));

        assert!(crate::frontend::polling::window_badge_was_pressed(
            Some(&controlling("one", 0, 0)),
            Some(&controlling("one", 0, 1)),
            Some(0),
        ));
        assert!(!crate::frontend::polling::window_badge_was_pressed(
            Some(&controlling("one", 0, 1)),
            Some(&controlling("one", 0, 1)),
            Some(0),
        ));
        assert!(crate::frontend::polling::window_badge_was_pressed(
            None,
            Some(&controlling("one", 0, 3)),
            Some(2)
        ));
        assert!(!crate::frontend::polling::window_badge_was_pressed(
            None,
            Some(&controlling("one", 0, 3)),
            Some(3)
        ));
        assert!(!crate::frontend::polling::window_badge_was_pressed(
            None,
            Some(&controlling("one", 0, 3)),
            None
        ));
        assert!(!crate::frontend::polling::window_badge_was_pressed(
            Some(&controlling("one", 0, 5)),
            Some(&controlling("other", 0, 0)),
            Some(0),
        ));
    }

    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let chats = ["1", "2"].map(|e| format!("0000000000000000000000000000c0b{e}"));
        for id in &chats {
            let idx = h.store_chat(id);
            h.attach_host(idx);
        }
        let allow = |h: &mut HeadlessMutator, at: usize| {
            let idx = h.mutator.chats.index_of(&chats[at]).unwrap();
            h.mutator.chats[idx].shared.window_control = Some(window_awaiting_confirmation(
                &format!("{:032x}", at + 1),
                at as u64 + 1,
                1,
            ));
            h.mutator.select_chat(idx);
            h.draw();
            h.advance(Duration::from_millis(500));
            h.mutator.press_takeover_action(TakeoverAction::Allow);
            std::iter::from_fn(|| h.host_request())
                .find_map(|r| match r.command {
                    ChatHostWireCommand::WindowControl {
                        request: WindowSessionCommand::Confirm { tint, .. },
                    } => Some(tint),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            (allow(&mut h, 0), allow(&mut h, 1), allow(&mut h, 0)),
            (0, 1, 0)
        );
        let idx = h.mutator.chats.index_of(&chats[0]).unwrap();
        h.deliver_window_control(idx, None, None);
        let third = h.store_chat("0000000000000000000000000000c0b3");
        assert_eq!(h.mutator.window_tint_for(third), 0);
    }

    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let other = h.store_chat("0000000000000000000000000000bad2");
        let pressed = h.store_chat("0000000000000000000000000000bad1");
        h.attach_host(pressed);
        let id = h.mutator.chats[pressed].identity().to_owned();
        let grant = |presses: u64| {
            Some(WindowSessionStatus {
                session: "0000000000000000000000000000aaaa".to_owned(),
                epoch: 2,
                phase: "active".to_owned(),
                label: seeddesk_core::window_access::badge_label("Scene"),
                badge_presses: presses,
                ..Default::default()
            })
        };
        let answers = |h: &mut HeadlessMutator| -> Vec<u64> {
            std::iter::from_fn(|| h.host_request())
                .filter_map(|r| match r.command {
                    ChatHostWireCommand::WindowBadgeAnswered { presses } => {
                        assert_eq!(r.identity, id);
                        Some(presses)
                    }
                    _ => None,
                })
                .collect()
        };
        h.mutator.select_chat(other);
        h.deliver_window_control(pressed, grant(2), Some(1));
        assert_eq!(
            (h.mutator.active_chat, answers(&mut h)),
            (Some(pressed), vec![2])
        );
        h.mutator.select_chat(other);
        h.deliver_window_control(pressed, grant(2), Some(2));
        assert_eq!(
            (h.mutator.active_chat, answers(&mut h)),
            (Some(other), vec![])
        );
        h.deliver_window_control(pressed, grant(3), Some(2));
        assert_eq!(
            (h.mutator.active_chat, answers(&mut h)),
            (Some(pressed), vec![3])
        );
        h.mutator.select_chat(other);
        h.deliver_window_control(pressed, grant(3), Some(2));
        assert_eq!(
            (h.mutator.active_chat, answers(&mut h)),
            (Some(other), vec![3])
        );
        h.mutator.chats[pressed].shared.window_control = None;
        h.deliver_window_control(pressed, None, None);
        assert_eq!(
            (h.mutator.active_chat, answers(&mut h)),
            (Some(other), vec![])
        );
        assert!(h.mutator.notice.is_none());
    }

    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let idx = h.store_chat("000000000000000000000000000071ae");
        h.mutator.select_chat(idx);
        h.focus();
        h.draw();
        assert!(h.mutator.chats[idx].shared.host.is_none());
        let action_present = h.mutator.active_candidate_control_is_visible();
        h.click_area(crate::header_takeover_area(
            h.mutator.sidebar_width,
            h.mutator.width,
            action_present,
            false,
        ));
        let start = h.guardian_request().unwrap();
        match &start.operation {
            FrontendGuardianOperation::Start { purpose, .. } => {
                assert_eq!(*purpose, FrontendHostStartPurpose::WindowControl);
                assert!(purpose.defers_the_provider());
            }
            other => panic!("{other:?}"),
        }
        assert!(h.host_request().is_none());
        let id = h.mutator.chats[idx].identity().to_owned();
        h.answer_guardian(
            start,
            test_host_descriptor(&id, "headless-host", std::process::id()),
        );
        let pick = std::iter::from_fn(|| h.host_request())
            .find(|r| matches!(r.command, ChatHostWireCommand::WindowControl { .. }))
            .unwrap();
        assert!(std::iter::from_fn(|| h.host_request())
            .all(|r| matches!(r.command, ChatHostWireCommand::Snapshot { .. })));
        assert!(matches!(
            &pick.command,
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Pick
            }
        ));
        let accepted = accepted_host_command(&pick, "window-pick");
        h.answer_host(pick, accepted);
        h.mutator.poll_frontend_host_operations();

        let session = "0000000000000000000000000000aaaa";
        let (window, epoch) = (7, 42);
        h.mutator.chats[idx].shared.window_control =
            Some(window_awaiting_confirmation(session, window, epoch));
        h.mutator.frames.invalidate();
        h.draw();
        assert!(h.mutator.window_control_panel_is_open());
        h.advance(Duration::from_millis(500));
        h.press_key(Keysym::Return, None);
        assert!(h.host_request().is_none());
        let allow = crate::takeover_buttons(
            h.mutator.width,
            h.mutator.height,
            h.mutator.chats[idx].shared.window_control.as_ref().unwrap(),
        )
        .into_iter()
        .find_map(|(a, area)| (a == TakeoverAction::Allow).then_some(area))
        .unwrap();
        h.mutator.chats[idx].shared.window_control =
            Some(window_awaiting_confirmation(session, window, epoch + 1));
        h.mutator.frames.invalidate();
        h.draw();
        h.advance(Duration::from_millis(499));
        h.click_area(allow);
        assert!(h.host_request().is_none());
        h.advance(Duration::from_millis(1));
        h.click_area(allow);
        let confirm = h.host_request().unwrap();
        assert_eq!(confirm.identity, id);
        assert!(matches!(
            &confirm.command,
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Confirm { window: 7, label, tint: 0 }
            } if !label.is_empty()
        ));
    }
}

#[test]
fn guardian_health_checks_repair_handovers_and_startup_refusals() {
    use seeddesk_workflow::merge_manager_protocol::{
        ManagerAction, ManagerRequest, ManagerResponse,
    };
    use std::io::{BufRead as _, Write as _};
    seeddesk_test_seal::seal_test!();

    {
        let (tmp, repo) = test_repository();
        let mut h = HeadlessMutator::open_with_guardian(tmp, repo);
        let idx = h.store_chat("0000000000000000000000000000a11e");
        let id = h.mutator.chats[idx].identity().to_owned();
        let host = test_host_descriptor(&id, "i-health-check.sock", std::process::id());
        let shared = &mut h.mutator.chats[idx].shared;
        shared.owner_recorded = true;
        shared.owner_active = true;
        shared.owner_socket = h.mutator.chat_store.directory.join(&host.ipc_socket_name);
        let recover = |sock: &str| FrontendGuardianOperationRequest {
            identity: id.clone(),
            operation: FrontendGuardianOperation::Recover {
                expected_owner_socket_name: sock.to_owned(),
            },
            admitted_at: seeddesk_core::clock::measurement(),
        };
        let fenced = |h: &HeadlessMutator| {
            matches!(
                h.mutator.chats[idx].shared.liveness,
                SharedLiveness::Live {
                    submission_fenced: true,
                    ..
                }
            )
        };
        let probe = |h: &mut HeadlessMutator| {
            h.mutator.chats[idx].shared.probe_requested = true;
            h.mutator.probe_shared_chat_at(idx);
            h.host_request().unwrap()
        };

        h.answer_guardian(recover(&host.ipc_socket_name), host.clone());
        assert!(fenced(&h));
        let req = probe(&mut h);
        assert!(matches!(
            req.command,
            ChatHostWireCommand::Snapshot {
                since_revision: None,
                ..
            }
        ));
        let mut resp = test_snapshot_response(String::new());
        resp.request_id = Some(req.request_id.clone());
        resp.revision = 7;
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = resp.payload.as_mut() else {
            unreachable!()
        };
        snapshot.identity = id.clone();
        snapshot.host_pid = host.host_pid;
        snapshot.revision = 7;
        snapshot.status = "ready".to_owned();
        snapshot.submission_fenced = false;
        h.answer_host(req, resp);
        h.mutator.poll_frontend_host_operations();
        assert!(!fenced(&h) && h.mutator.chats[idx].shared.host_revision == 7);

        h.answer_guardian(recover(&host.ipc_socket_name), host.clone());
        assert!(!fenced(&h));
        let req = probe(&mut h);
        assert!(matches!(
            req.command,
            ChatHostWireCommand::Snapshot {
                since_revision: Some(7),
                ..
            }
        ));
        let mut resp = test_snapshot_response(String::new());
        resp.request_id = Some(req.request_id.clone());
        resp.revision = 7;
        resp.payload = Some(ChatHostWirePayload::NotModified);
        h.answer_host(req, resp);
        h.mutator.poll_frontend_host_operations();
        assert!(!fenced(&h));

        let replacement = test_host_descriptor(&id, "i-health-check-2.sock", 1);
        h.mutator.chats[idx].shared.owner_socket = h
            .mutator
            .chat_store
            .directory
            .join(&replacement.ipc_socket_name);
        h.answer_guardian(recover(&replacement.ipc_socket_name), replacement);
        assert!(fenced(&h) && h.mutator.chats[idx].shared.host_revision == 0);
    }

    {
        let (tmp, repo) = test_repository();
        let mut h = HeadlessMutator::open_with_guardian(tmp, repo);
        let idx = h.store_chat("0000000000000000000000000000a12e");
        let id = h.mutator.chats[idx].identity().to_owned();
        h.mutator.chats[idx].chat.custom_name = Some("Toolchain warning".to_owned());
        let host = test_host_descriptor(&id, "i-health-check.sock", std::process::id());
        let shared = &mut h.mutator.chats[idx].shared;
        shared.owner_recorded = true;
        shared.owner_active = true;
        shared.owner_socket = h.mutator.chat_store.directory.join(&host.ipc_socket_name);
        let recover = || FrontendGuardianOperationRequest {
            identity: id.clone(),
            operation: FrontendGuardianOperation::Recover {
                expected_owner_socket_name: host.ipc_socket_name.clone(),
            },
            admitted_at: seeddesk_core::clock::measurement(),
        };
        h.fail_guardian_recovery(recover(), true);
        assert_eq!(
            (
                &h.mutator.notice,
                &h.mutator.chats[idx].shared.reported_failure
            ),
            (&None, &None)
        );
        h.fail_guardian_recovery(recover(), false);
        let notice = h.mutator.notice.clone().unwrap();
        assert!(notice.contains("“Toolchain warning”") && notice.contains("send it a message"));
        for internal in [id.as_str(), "guardian", "replaced this", "reattach"] {
            assert!(!notice.contains(internal), "{internal:?} in {notice:?}");
        }
        let line = crate::recorded_diagnostics()
            .into_iter()
            .find(|l| l.starts_with("mutator_guardian_recovery_failed ") && l.contains(&id))
            .unwrap();
        assert!(line.contains(" outcome=host_missing "));
        let record = serde_json::json!({
            "MESSAGE": line.trim_end(),
            "__REALTIME_TIMESTAMP": "1770000123455000",
        })
        .to_string();
        let window = crate::ResolvedDiagnosticWindow::resolve(
            crate::DIAGNOSTIC_SAFE_WINDOW_SECONDS,
            crate::DiagnosticWindowEnd::Now {},
            1_770_000_200_000,
        );
        let projected = crate::safe_diagnostic_feed_from_journals(
            b"",
            record.as_bytes(),
            window,
            1_770_000_200_000 - 900_000,
        )
        .unwrap();
        let feed: serde_json::Value = serde_json::from_str(&projected).unwrap();
        assert_eq!(feed["omitted_records"], 0);
        assert_eq!(
            feed["events"][0]["event"],
            "mutator_guardian_recovery_failed"
        );
        assert_eq!(feed["events"][0]["level"], "error");
        assert_eq!(feed["events"][0]["metrics"]["outcome"], "host_missing");
        assert!(!projected.contains(id.as_str()));
    }

    {
        let (tmp, repo) = test_repository();
        let mut h = HeadlessMutator::open_with_guardian(tmp, repo);
        let idx = h.store_chat("0000000000000000000000000000a14e");
        let id = h.mutator.chats[idx].identity().to_owned();
        let host = test_host_descriptor(&id, "i-health-check.sock", std::process::id());
        let shared = &mut h.mutator.chats[idx].shared;
        shared.owner_recorded = true;
        shared.owner_active = true;
        shared.owner_socket = h.mutator.chat_store.directory.join(&host.ipc_socket_name);
        let busy = || {
            anyhow::Error::new(crate::GuardianRequestError::new(
                crate::GuardianRequestFailure::Busy,
                "another guardian lifecycle operation is in progress; retry this chat",
            ))
        };
        h.fail_guardian_recovery_with(
            FrontendGuardianOperationRequest {
                identity: id.clone(),
                operation: FrontendGuardianOperation::Recover {
                    expected_owner_socket_name: host.ipc_socket_name.clone(),
                },
                admitted_at: seeddesk_core::clock::measurement(),
            },
            false,
            busy().context(format!("locate the retained chat host first: {:#}", busy())),
        );
        assert_eq!(
            (
                &h.mutator.notice,
                &h.mutator.chats[idx].shared.reported_failure
            ),
            (&None, &None)
        );
        let lines: Vec<_> = crate::recorded_diagnostics()
            .into_iter()
            .filter(|l| l.contains(&id))
            .collect();
        assert!(lines
            .iter()
            .any(|l| l.starts_with("mutator_guardian_recovery_busy ")));
        assert!(!lines
            .iter()
            .any(|l| l.starts_with("mutator_guardian_recovery_failed ")));
    }

    {
        let (tmp, repo) = test_repository();
        let socket_path = tmp.path().join("merge-manager.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        let base = checkout_git_stdout(&repo, &["rev-parse", "HEAD"], "read base")
            .unwrap()
            .trim()
            .to_owned();
        let mut h = HeadlessMutator::open_with_guardian(tmp, repo);
        h.mutator.merge_manager.socket_path = Some(socket_path);
        let manager = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert!(matches!(
                serde_json::from_str::<ManagerRequest>(&line).unwrap(),
                ManagerRequest::Act {
                    action: ManagerAction::RegisterRepairChat { .. }
                }
            ));
            serde_json::to_writer(
                &mut stream,
                &ManagerResponse::ActionAccepted {
                    proposal_id: None,
                    operation_id: Some("repair-1".to_owned()),
                    message: "registered".to_owned(),
                },
            )
            .unwrap();
            stream.write_all(b"\n").unwrap();
        });
        h.mutator
            .create_merge_repair_chat("repair-1", &base, &[], false, None)
            .unwrap();
        h.settle_filesystem();
        manager.join().unwrap();
        let idx = h
            .mutator
            .chats
            .iter()
            .position(|e| {
                e.chat
                    .repair
                    .as_ref()
                    .is_some_and(|b| b.operation_id == "repair-1")
            })
            .unwrap();
        assert!(h.mutator.notice.is_none() && !h.guardian_was_asked_directly());
        let start = h.guardian_request().unwrap();
        assert_eq!(start.identity, h.mutator.chats[idx].identity());
        assert!(matches!(
            start.operation,
            FrontendGuardianOperation::Start {
                purpose: FrontendHostStartPurpose::NewChat,
                ..
            }
        ));
        assert!(h.guardian_request().is_none());
    }

    {
        let (tmp, repo) = test_repository();
        let mut h = HeadlessMutator::open_with_guardian(tmp, repo);
        let idx = h.store_mixed_chat("0000000000000000000000000000a15e");
        let id = h.mutator.chats[idx].identity().to_owned();
        h.mutator.begin_handover(idx, AgentModel::CodexSol).unwrap();
        h.settle_filesystem();
        assert!(!h.guardian_was_asked_directly());
        let start = h.guardian_request().unwrap();
        assert_eq!(start.identity, id);
        let FrontendGuardianOperation::Start { purpose, .. } = start.operation else {
            panic!("{:?}", start.operation)
        };
        assert_eq!(
            purpose,
            FrontendHostStartPurpose::WholeChatOperation(FrontendHostOperationKind::Handover)
        );
        assert!(!purpose.defers_the_provider());
        h.mutator.dispatch_due_handover_retries();
        assert!(h.guardian_request().is_none() && h.host_request().is_none());
        h.answer_guardian(
            start,
            test_host_descriptor(&id, "i-handover.sock", std::process::id()),
        );
        h.mutator.dispatch_due_handover_retries();
        let handed = std::iter::from_fn(|| h.host_request())
            .find(|r| matches!(r.command, ChatHostWireCommand::Handover { .. }))
            .unwrap();
        let ChatHostWireCommand::Handover { model, .. } = handed.command else {
            unreachable!()
        };
        assert_eq!(model, AgentModel::CodexSol);
    }

    {
        let (tmp, repo) = test_repository();
        let mut h = HeadlessMutator::open_with_guardian(tmp, repo);
        let id = "0000000000000000000000000000a16e";
        let wait = UsageLimitWait {
            model: AgentModel::ClaudeOpus,
            window: UsageLimitWindowKind::Weekly,
            observed_unix_ms: now_unix_ms(),
            message_reset_unix_ms: None,
        };
        let idx = h.store_recorded_chat(
            &test_created_record_for_agent(id, 1, ChatAgent::Mixed),
            &[
                TranscriptRecord::User {
                    item: Some("user:review".to_owned()),
                    text: "Review this project".to_owned(),
                    at_unix_ms: None,
                },
                TranscriptRecord::Notice {
                    item: crate::usage_limit_notice_item(wait),
                    text: "Error: You've hit your weekly limit".to_owned(),
                    at_unix_ms: Some(wait.observed_unix_ms),
                },
            ],
        );
        let cached_total = h.mutator.chats[idx].chat.transcript_messages_total;
        let store = h.mutator.chat_store.clone();
        let owner = test_host_descriptor(id, "i-before-limit-stop.sock", 4242);
        store.write_owner_host(id, &owner, true).unwrap();
        store
            .record_host_stop(
                id,
                &owner,
                "88888888-9999-4aaa-8bbb-cccccccccccc",
                [41; 32],
                true,
            )
            .unwrap();
        crate::host::stop::finish_stopped_host(&store, id).unwrap();
        store
            .open_recorder(id)
            .unwrap()
            .record(&TranscriptRecord::User {
                item: Some("user:take-over".to_owned()),
                text: "Sol, take over and only fix certain findings".to_owned(),
                at_unix_ms: None,
            })
            .unwrap();
        let saved = open_chat_log(&store.log_path(id)).unwrap().unwrap();
        assert!(saved.usage_limit.is_none());
        assert!(saved
            .messages
            .iter()
            .any(|m| m.text == "You cancelled this chat’s pending work."));
        assert_eq!(saved.transcript_messages_total, cached_total + 2);
        h.settle_filesystem();
        h.mutator.begin_handover(idx, AgentModel::CodexSol).unwrap();
        assert!(h.guardian_request().is_none() && h.host_request().is_none());
        assert_eq!(
            h.mutator.chats[idx].chat.transcript_messages_total,
            cached_total
        );
        assert_eq!(
            run_and_deliver(&mut h, Lane::Filesystem),
            format!("handover:{id}")
        );
        h.mutator.poll_filesystem();
        let start = h.guardian_request().unwrap();
        h.answer_guardian(
            start,
            test_host_descriptor(id, "i-after-limit-stop.sock", std::process::id()),
        );
        h.mutator.dispatch_due_handover_retries();
        let handed = std::iter::from_fn(|| h.host_request())
            .find(|r| matches!(r.command, ChatHostWireCommand::Handover { .. }))
            .unwrap();
        let ChatHostWireCommand::Handover { text, model, fed } = handed.command else {
            unreachable!()
        };
        assert_eq!(
            (model, fed),
            (AgentModel::CodexSol, saved.transcript_messages_total)
        );
        assert!(
            text.contains("Review this project")
                && text.contains("Sol, take over and only fix certain findings")
                && !text.contains("You cancelled this chat’s pending work.")
        );
    }

    {
        let (tmp, repo) = test_repository();
        let mut h = HeadlessMutator::open_with_guardian(tmp, repo);
        let id = "0000000000000000000000000000a17e";
        let idx = h.store_mixed_chat(id);
        h.settle_filesystem();
        h.mutator.begin_handover(idx, AgentModel::CodexSol).unwrap();
        assert_eq!(h.run(Lane::Filesystem), format!("handover:{id}"));
        let store = &h.mutator.chat_store;
        let owner = test_host_descriptor(id, "i-later-stop.sock", 4242);
        store.write_owner_host(id, &owner, true).unwrap();
        store
            .record_host_stop(
                id,
                &owner,
                "99999999-aaaa-4bbb-8ccc-dddddddddddd",
                [42; 32],
                true,
            )
            .unwrap();
        h.deliver(Lane::Filesystem);
        h.mutator.poll_filesystem();
        assert!(
            h.guardian_request().is_none()
                && h.host_request().is_none()
                && h.mutator.chats[idx]
                    .shared
                    .pending_host_operations
                    .is_empty()
                && h.mutator.notice.is_none()
        );
    }

    {
        let mut h = HeadlessMutator::open_with_guardian_and_providers();
        let id = "000000000000000000000000000057a7";
        let idx = h.store_chat(id);
        let other = h.store_chat("000000000000000000000000000057a8");
        h.mutator.select_chat(idx);
        h.focus();
        h.type_text("Hello");
        h.press_key(Keysym::Return, None);
        h.settle_filesystem();
        h.press_key(Keysym::Return, None);
        assert!(h.mutator.chats[idx].shared.pending_submission.is_some());
        let next_start = |h: &mut HeadlessMutator| {
            h.settle_filesystem();
            h.mutator.draft_checkpoint = h.mutator.current_draft_checkpoint().unwrap();
            h.mutator.dispatch_durable_submissions();
            h.settle();
            let req = h.guardian_request();
            if let Some(req) = &req {
                assert_eq!(req.identity, id);
                assert!(matches!(
                    req.operation,
                    FrontendGuardianOperation::Start {
                        purpose: FrontendHostStartPurpose::Submission,
                        ..
                    }
                ));
            }
            req
        };
        let first = next_start(&mut h).unwrap();
        h.refuse_guardian(first);
        assert_eq!(h.mutator.chats[idx].shared.startup_refusal, None);
        h.advance(shared_submission_retry_delay(1));
        let second = next_start(&mut h).unwrap();
        let store = h.mutator.chat_store.clone();
        let detail = "/tmp/notes cannot be shared with a chat";
        store
            .write_chat_startup_refusal(
                id,
                crate::ChatStartupRefusalReason::ReadOnlyDirectory,
                Some(detail.to_owned()),
                now_unix_ms(),
            )
            .unwrap();
        h.refuse_guardian(second);
        let explanation = format!(
            "{} ({detail})",
            crate::ChatStartupRefusalReason::ReadOnlyDirectory.explanation()
        );
        assert_eq!(h.mutator.notice.as_deref(), Some(explanation.as_str()));
        assert!(!explanation.contains("exit status"));
        assert_eq!(
            h.mutator.chats[idx].shared.startup_refusal,
            Some(crate::ChatStartupRefusalReason::ReadOnlyDirectory)
        );
        assert!(h.mutator.chats[idx]
            .status_line(now_unix_ms())
            .0
            .starts_with("Could not start"));
        h.mutator.notice = None;
        for _ in 0..24 {
            h.advance(Duration::from_secs(5 * 60));
            assert!(next_start(&mut h).is_none());
        }
        assert!(
            h.mutator.notice.is_none() && h.mutator.chats[idx].shared.pending_submission.is_some()
        );
        h.mutator.select_chat(other);
        h.mutator.select_chat(idx);
        assert_eq!(h.mutator.chats[idx].shared.startup_refusal, None);
        let retried = next_start(&mut h).unwrap();
        h.answer_guardian(
            retried,
            test_host_descriptor(id, "headless-host", std::process::id()),
        );
        assert!(h.mutator.chats[idx].shared.host.is_some());
    }
}

#[test]
fn git_unlanded_imports_streaming_trim_and_rename_editing() {
    seeddesk_test_seal::seal_test!();

    for (id, path, stable) in [
        (201, "tools/import.py", false),
        (202, "apps/first-app/src/main.rs", false),
        (203, "src/compositor.rs", true),
    ] {
        let (tmp, repo) = test_repository();
        let ws = ChatWorkspace::create(&repo, id).unwrap();
        run_git(&ws.path, &["checkout", "-q", "-b", "cli", &ws.base_oid]);
        fs::create_dir_all(ws.path.join(path).parent().unwrap()).unwrap();
        commit_file(&ws.path, path, "// CLI import\n", "CLI change");
        run_git(&ws.path, &["checkout", "-q", &ws.branch]);
        run_git(
            &ws.path,
            &["merge", "-q", "--no-ff", "-m", "import CLI work", "cli"],
        );
        run_git(&ws.path, &["branch", "-D", "cli"]);
        let assessment = ws.inspect().unwrap();
        let work = chat_work(&ws.path, &ws.base_oid, &ws.base_branch).unwrap();
        let mut listed: Vec<_> = work.files.iter().map(|f| f.path.clone()).collect();
        listed.sort();
        assert_eq!(listed, assessment.changed_paths);
        let file = work.files.iter().find(|f| f.path == path).unwrap();
        assert!(changed_file_diff(&ws.path, &work.floor, file)
            .unwrap()
            .contains("+// CLI import"));
        let offer = candidate_action_for_state(
            true,
            &assessment,
            BuildReadiness::Ready,
            None,
            None,
            None,
            CandidateRequest::Ordinary,
        )
        .unwrap();
        assert_eq!(
            offer,
            if stable {
                CandidateAction::MergeUnreviewed
            } else {
                CandidateAction::Try
            }
        );

        let mut h = HeadlessMutator::open_in(tmp, repo);
        let idx = h.store_chat("000000000000000000000000000005fa");
        h.mutator.select_chat(idx);
        h.attach_host(idx);
        h.mutator.chats[idx].shared.workspace_head_oid = assessment.head_oid;
        h.mutator.chats[idx].shared.candidate_action = Some(offer);
        h.focus();
        h.draw();
        assert_eq!(h.mutator.last_render_error, None);
        h.click_area(header_action_area(h.mutator.sidebar_width, h.mutator.width));
        h.settle_filesystem();
        let req = h.host_request().unwrap();
        assert!(
            matches!(req.command, ChatHostWireCommand::Candidate { action, request: CandidateRequest::Ordinary, .. } if action == offer)
        );
        let reply = accepted_host_command(&req, "accepted");
        h.answer_host(req, reply);
        h.mutator.poll_frontend_host_operations();

        fs::create_dir_all(ws.path.join("docs")).unwrap();
        commit_file(&ws.path, "docs/cleanup.md", "cleanup\n", "cleanup");
        let assessment = ws.inspect().unwrap();
        let work = chat_work(&ws.path, &ws.base_oid, &ws.base_branch).unwrap();
        let mut listed: Vec<_> = work.files.iter().map(|f| f.path.clone()).collect();
        listed.sort();
        assert_eq!(listed, assessment.changed_paths);
        assert_eq!(
            candidate_action_for_state(
                true,
                &assessment,
                BuildReadiness::Ready,
                None,
                None,
                None,
                CandidateRequest::Ordinary
            ),
            Some(offer)
        );
    }

    {
        let (_tmp, repo) = test_repository();
        let ws = ChatWorkspace::create(&repo, 204).unwrap();
        run_git(&ws.path, &["checkout", "-q", "-b", "cli"]);
        fs::create_dir_all(ws.path.join("tools")).unwrap();
        commit_file(&ws.path, "tools/import.py", "# imported\n", "CLI work");
        run_git(&ws.path, &["checkout", "-q", &ws.branch]);
        run_git(&ws.path, &["merge", "-q", "--ff-only", "cli"]);
        run_git(&ws.path, &["branch", "-D", "cli"]);
        let work = chat_work(&ws.path, &ws.base_oid, &ws.base_branch).unwrap();
        assert_eq!(
            work.files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            ["tools/import.py"]
        );

        let ws2 = ChatWorkspace::create(&repo, 206).unwrap();
        run_git(
            &ws2.path,
            &["checkout", "-q", "-b", "approved", &ws2.base_oid],
        );
        commit_file(
            &ws2.path,
            "src/compositor.rs",
            "// approved broker work\n",
            "approved elsewhere",
        );
        let approved = test_git_stdout(&ws2.path, &["rev-parse", "HEAD"]).unwrap();
        run_git(
            &ws2.path,
            &[
                "update-ref",
                &seeddesk_workflow::chat_range::accounted_reference(approved.trim()).unwrap(),
                approved.trim(),
            ],
        );
        run_git(&ws2.path, &["checkout", "-q", "-b", "cli", &ws2.base_oid]);
        fs::create_dir_all(ws2.path.join("tools")).unwrap();
        commit_file(&ws2.path, "tools/import.py", "# imported\n", "CLI work");
        run_git(
            &ws2.path,
            &["merge", "-q", "--no-ff", "-m", "integration", "approved"],
        );
        run_git(&ws2.path, &["checkout", "-q", &ws2.branch]);
        run_git(
            &ws2.path,
            &["merge", "-q", "--no-ff", "-m", "import", "cli"],
        );
        let assessment = ws2.inspect().unwrap();
        assert_eq!(
            (assessment.changed_paths.as_slice(), assessment.eligibility),
            (
                &["tools/import.py".to_owned()][..],
                HotReloadEligibility::HotReloadable
            )
        );
        let work2 = chat_work(&ws2.path, &ws2.base_oid, &ws2.base_branch).unwrap();
        assert_eq!(
            work2
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            ["tools/import.py"]
        );
    }

    {
        let mut h = HeadlessMutator::open();
        let id = "000000000000000000000000000010ad";
        let now = now_unix_ms();
        let body = "x".repeat(1_000);
        let recs: Vec<_> = (0..400)
            .map(|i| TranscriptRecord::User {
                item: Some(format!("user:{i}")),
                text: format!("message-{i:03} {body}"),
                at_unix_ms: Some(now),
            })
            .collect();
        let idx = h.store_recorded_chat(&test_created_record(id, now), &recs);
        h.mutator.select_chat(idx);
        h.settle_filesystem();
        h.mutator.poll_transcript_restores();
        h.history_read().unwrap().complete();
        h.mutator.poll_transcript_restores();
        let laid_out = |h: &HeadlessMutator| {
            let layouts = h.mutator.chats[idx].chat.transcript_layout_cache.borrow();
            let layout = layouts.retained().unwrap();
            let placeholders = layout
                .blocks
                .iter()
                .filter(|b| b.lines.iter().any(|l| l.text.contains("Loading message")))
                .count();
            (layout.blocks.len(), layout.loading, placeholders)
        };
        h.draw();
        let (messages, loading, placeholders) = laid_out(&h);
        assert!(messages == 400 && loading && placeholders > 0);
        for _ in 0..32 {
            if !laid_out(&h).1 {
                break;
            }
            assert!(h.mutator.frames.is_dirty());
            h.draw();
        }
        assert_eq!(laid_out(&h), (400, false, 0));
    }

    {
        let mut h = HeadlessMutator::open();
        let idx = h.store_chat(&format!("{:032x}", 0x3703));
        h.mutator.select_chat(idx);
        assert!(h.mutator.set_clipboard("previous clipboard".to_owned()));
        let chat = &mut h.mutator.chats[idx].chat;
        chat.apply_record(&TranscriptRecord::Delta {
            item: "answer".to_owned(),
            text: "selected original".to_owned(),
            model: None,
            at_unix_ms: None,
        });
        let mut sel = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        sel.drag_to(TextPosition { line: 0, byte: 8 });
        chat.selection = Some(sel);
        chat.apply_record(&TranscriptRecord::Delta {
            item: "answer".to_owned(),
            text: "unrelated suffix\n".repeat(20_000),
            model: None,
            at_unix_ms: None,
        });
        h.mutator.copy_selection();
        assert!(h.mutator.chats[idx].chat.selection.is_none());
        assert_eq!(
            h.mutator
                .owned_clipboard_text()
                .as_deref()
                .map(String::as_str),
            Some("previous clipboard")
        );
    }

    {
        let id = format!("{:032x}", 0x3803);
        let (mut w, idx) = open_focused_chat(&id);
        w.mutator.begin_chat_rename();
        let full = "n".repeat(MAX_CHAT_RENAME_BYTES);
        w.mutator.rename.as_mut().unwrap().editor = Editor::with_text(full.clone());
        w.type_text("x");
        assert_eq!(w.mutator.rename.as_ref().unwrap().editor.text(), full);
        assert_eq!(
            w.mutator.chats[idx]
                .shared
                .reported_failure
                .as_ref()
                .map(|(t, _)| t.as_str()),
            Some(CHAT_NAME_TOO_LONG_TYPED)
        );
        for text in [CHAT_NAME_TOO_LONG_TYPED, CHAT_NAME_TOO_LONG_PASTED] {
            assert!(
                text.contains("too long")
                    && !text.chars().any(|c| c.is_ascii_digit())
                    && !text.contains("byte")
            );
        }
    }

    {
        let id = format!("{:032x}", 0x3801);
        let (mut w, idx) = open_focused_chat(&id);
        w.mutator.begin_chat_rename();
        w.type_text("my retained name");
        let path = w.mutator.chat_store.name_path(&id);
        fs::create_dir(&path).unwrap();
        w.mutator.commit_chat_rename();
        w.settle_filesystem();
        assert_eq!(
            w.mutator.rename.as_ref().unwrap().editor.text(),
            "my retained name"
        );
        assert!(w
            .mutator
            .notice
            .as_ref()
            .is_some_and(|t| t.contains("Retry")));
        w.mutator.begin_chat_rename();
        assert_eq!(
            w.mutator.rename.as_ref().unwrap().editor.text(),
            "my retained name"
        );
        fs::remove_dir(&path).unwrap();
        w.press_key(Keysym::Return, None);
        w.settle_filesystem();
        assert!(w.mutator.rename.is_none());
        assert_eq!(
            w.mutator.chats[idx].chat.custom_name.as_deref(),
            Some("my retained name")
        );
    }

    {
        let (mut w, _) = open_focused_chat("00000000000000000000000000003802");
        w.settle_filesystem();
        w.mutator.begin_chat_rename();
        w.type_text("kept on admission failure");
        for i in 0..128 {
            w.mutator
                .filesystem(
                    format!("fixture:{i}"),
                    crate::frontend::filesystem::ProgressLabel::silent(),
                    || (),
                    |_, ()| {},
                )
                .unwrap();
        }
        let before = w.mutator.rename.as_ref().unwrap().editor.clone();
        w.mutator.commit_chat_rename();
        assert_eq!(w.mutator.rename.as_ref().unwrap().editor, before);
        assert!(w.mutator.notice.as_deref().unwrap().contains("Retry"));
        w.settle_filesystem();
        w.mutator.commit_chat_rename();
        w.mutator
            .rename
            .as_mut()
            .unwrap()
            .editor
            .insert_str(" plus a newer edit");
        w.settle_filesystem();
        assert!(w
            .mutator
            .rename
            .as_ref()
            .unwrap()
            .editor
            .text()
            .ends_with("plus a newer edit"));
        w.mutator.commit_chat_rename();
        w.mutator.cancel_chat_rename();
        w.settle_filesystem();
        assert!(w.mutator.rename.is_none());
    }
}

#[test]
fn clipboard_pictures_tickets_cancellation_seat_removal_and_undo_redo() {
    seeddesk_test_seal::seal_test!();

    {
        let id = "0000000000000000000000000000f1c7";
        let (mut h, idx) = open_focused_chat(id);
        let attachments = tempfile::tempdir().unwrap();
        let picture = attached_picture(attachments.path(), "agent-picture-1.png");
        let png = fs::read(&picture).unwrap();
        {
            let chat = &mut h.mutator.chats[idx].chat;
            assert!(chat
                .complete_assistant_item("seeddesk-picture:test", &picture.display().to_string()));
            chat.picture_cache
                .borrow_mut()
                .prime(&picture, read_transcript_picture(&picture).unwrap());
        }
        h.draw();
        let (_, _, miniature) = h
            .mutator
            .transcript_inlay_widget(TranscriptInlayKey { block: 0, inlay: 0 })
            .unwrap();
        h.secondary_click(middle(miniature));
        let menu = h.mutator.picture_menu.clone().unwrap();
        assert_eq!((&menu.picture, menu.chat.as_str()), (&picture, id));
        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.picture_menu.is_none());
        h.secondary_click(middle(miniature));
        copy_from_picture_menu(&mut h);
        assert_eq!(h.window_selection(), Some(vec!["image/png".to_owned()]));
        assert_eq!(h.paste_window_selection("image/png"), Some(png.clone()));
        assert_eq!(
            h.paste_window_selection("text/plain;charset=utf-8"),
            Some(Vec::new())
        );

        assert!(h.mutator.set_clipboard("not the picture".to_owned()));
        h.settle();
        assert_ne!(h.window_selection(), Some(vec!["image/png".to_owned()]));
        h.click(middle(miniature));
        h.settle_filesystem();
        assert!(h.mutator.picture_viewer.is_some());
        let card =
            picture_viewer_layout(h.mutator.sidebar_width, h.mutator.width, h.mutator.height).card;
        h.secondary_click(middle(card));
        assert_eq!(
            h.mutator.picture_menu.as_ref().map(|m| &m.picture),
            Some(&picture)
        );
        copy_from_picture_menu(&mut h);
        assert!(h.mutator.picture_viewer.is_some());
        assert_eq!(h.paste_window_selection("image/png"), Some(png.clone()));

        h.press_key(Keysym::Escape, None);
        assert!(h.mutator.picture_viewer.is_none());
        h.ctrl_key(Keysym::v);
        let attached = format!("mutator_clipboard_attachment chat={id} ");
        let checkpointed = format!("mutator_frontend_attachment_checkpointed chat={id} ");
        let matching = |prefix: &str| {
            crate::recorded_diagnostics()
                .into_iter()
                .filter(|l| l.starts_with(prefix))
                .collect::<Vec<_>>()
        };
        h.run_until("copied picture attached and checkpointed", |_| {
            !matching(&attached).is_empty() && !matching(&checkpointed).is_empty()
        });
        let line = matching(&attached).pop().unwrap();
        let path = line
            .split_whitespace()
            .find_map(|f| f.strip_prefix("path="))
            .map(PathBuf::from)
            .unwrap();
        assert!(!path.exists());
        assert_eq!(
            fs::read(crate::attachments::draft_attachment_source(&path).unwrap()).unwrap(),
            png
        );
        assert!(line
            .split_whitespace()
            .any(|f| f.starts_with("drawn=") && f != "drawn=no"));
        assert!(h.selection_reads().is_empty());
    }

    for cut in [false, true] {
        for already_read in [false, true] {
            let (mut h, idx) = open_focused_chat("0000000000000000000000000000f616");
            h.settle_filesystem();
            let attachments = tempfile::tempdir().unwrap();
            let picture = attached_picture(attachments.path(), "superseded.png");
            h.settle_filesystem();
            let exec = h.take_disk_queue();
            admit_picture_copy(&mut h, idx, &picture);
            let read = already_read.then(|| exec.execute_next().unwrap());
            h.mutator.chats[idx].chat.input = Editor::with_text("newer text".into());
            h.mutator.chats[idx].chat.input.select_all();
            if cut {
                h.mutator.cut_selection();
            } else {
                h.mutator.copy_selection();
            }
            assert_eq!(
                h.mutator.chats[idx].chat.input.text(),
                if cut { "" } else { "newer text" }
            );
            exec.deliver(read.unwrap_or_else(|| exec.execute_next().unwrap()));
            h.mutator.poll_filesystem();
            h.settle();
            assert_eq!(
                h.paste_window_selection("text/plain;charset=utf-8"),
                Some(b"newer text".to_vec())
            );
            assert!(h.mutator.pending_picture_copy.is_none());
        }
    }

    {
        let (mut h, idx) = open_focused_chat("0000000000000000000000000000f617");
        h.settle_filesystem();
        let attachments = tempfile::tempdir().unwrap();
        let picture = attached_picture(attachments.path(), "current.png");
        let png = fs::read(&picture).unwrap();
        h.settle_filesystem();
        admit_picture_copy(&mut h, idx, &picture);
        let ticket = h.mutator.pending_picture_copy.clone().unwrap();
        admit_picture_copy(&mut h, idx, &picture);
        h.mutator.copy_selection();
        let device = h.mutator.data_device.take();
        assert!(!h.mutator.set_clipboard("refused".into()));
        assert!(Arc::ptr_eq(
            &ticket,
            h.mutator.pending_picture_copy.as_ref().unwrap()
        ));
        h.mutator.data_device = device;
        run_and_deliver(&mut h, Lane::Filesystem);
        h.mutator.poll_filesystem();
        h.settle();
        assert_eq!(h.paste_window_selection("image/png"), Some(png));

        h.mutator.notice = None;
        admit_picture_copy(&mut h, idx, &attachments.path().join("missing.png"));
        assert!(h.mutator.set_clipboard("latest".into()));
        run_and_deliver(&mut h, Lane::Filesystem);
        h.mutator.poll_filesystem();
        assert!(h.mutator.notice.is_none());
        assert_eq!(
            h.mutator
                .copy_source
                .as_ref()
                .unwrap()
                .1
                .text()
                .unwrap()
                .as_ref(),
            "latest"
        );
        admit_picture_copy(&mut h, idx, &attachments.path().join("missing.png"));
        run_and_deliver(&mut h, Lane::Filesystem);
        h.mutator.poll_filesystem();
        assert!(h
            .mutator
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("Could not copy the picture")));
    }

    {
        let (mut w, idx) = open_focused_chat("0000000000000000000000000000c026");
        w.type_text("hello world ");
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "hello world ");
        w.offer_selection(&[("text/plain;charset=utf-8", "pasted é\ntext".as_bytes())]);
        w.hold_modifiers(ctrl_mod());
        w.press_key(Keysym::v, None);
        deliver_clipboard_read(&mut w);
        assert_eq!(
            w.mutator.chats[idx].chat.input.text(),
            "hello world pasted é\ntext"
        );
        w.press_key(Keysym::z, None);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "hello world ");
        w.press_key(Keysym::y, None);
        assert_eq!(
            w.mutator.chats[idx].chat.input.text(),
            "hello world pasted é\ntext"
        );
        w.press_key(Keysym::z, None);
        w.press_key(Keysym::z, None);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "hello ");
        w.press_key(Keysym::z, None);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "");
        w.hold_modifiers(Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        });
        w.press_key(Keysym::Z, None);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "hello ");
        w.hold_modifiers(Modifiers::default());
        w.type_text("again");
        w.hold_modifiers(ctrl_mod());
        w.press_key(Keysym::y, None);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "hello again");
    }

    for cancel_current in [false, true] {
        let (mut w, idx) = open_focused_chat("0000000000000000000000000000f618");
        w.settle_filesystem();
        assert!(w.mutator.set_clipboard("old".into()));
        let old = w.mutator.copy_source.as_ref().unwrap().0.inner().clone();
        assert!(w.mutator.set_clipboard("current".into()));
        let current = w.mutator.copy_source.as_ref().unwrap().0.inner().clone();
        let dir = tempfile::tempdir().unwrap();
        let picture = attached_picture(dir.path(), "read.png");
        let png = fs::read(&picture).unwrap();
        w.settle_filesystem();
        admit_picture_copy(&mut w, idx, &picture);
        w.run(Lane::Filesystem);
        let queue = w.connection.new_event_queue::<Mutator>();
        smithay_client_toolkit::data_device_manager::data_source::DataSourceHandler::cancelled(
            &mut *w.mutator,
            &w.connection,
            &queue.handle(),
            if cancel_current { &current } else { &old },
        );
        assert_eq!(w.mutator.pending_picture_copy.is_none(), cancel_current);
        w.deliver(Lane::Filesystem);
        w.mutator.poll_filesystem();
        if cancel_current {
            assert!(w.mutator.copy_source.is_none());
        } else {
            w.settle();
            assert_eq!(w.paste_window_selection("image/png"), Some(png));
        }
    }

    {
        let (mut w, idx) = open_focused_chat("0000000000000000000000000000f619");
        w.settle_filesystem();
        assert!(w.mutator.set_clipboard("current".into()));
        let dir = tempfile::tempdir().unwrap();
        let picture = attached_picture(dir.path(), "read.png");
        w.settle_filesystem();
        admit_picture_copy(&mut w, idx, &picture);
        w.run(Lane::Filesystem);
        assert!(w.mutator.pending_picture_copy.is_some());
        let seat = w.mutator.seat_state.seats().next().unwrap();
        let queue = w.connection.new_event_queue::<Mutator>();
        smithay_client_toolkit::seat::SeatHandler::remove_seat(
            &mut *w.mutator,
            &w.connection,
            &queue.handle(),
            seat,
        );
        assert!(w.mutator.pending_picture_copy.is_none());
        w.deliver(Lane::Filesystem);
        w.mutator.poll_filesystem();
        assert!(w.mutator.pending_picture_copy.is_none() && w.mutator.copy_source.is_none());
    }
}

#[test]
fn deterministic_lanes_partial_turns_ordering_and_ownership_guards() {
    use crate::frontend::headless::ManualDraftWorker;
    use crate::frontend::state::{ClipboardPaste, PastedContent};
    seeddesk_test_seal::seal_test!();
    let silent = crate::frontend::filesystem::ProgressLabel::silent;
    fn catch_msg(f: impl FnOnce()) -> String {
        let err =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).expect_err("expected panic");
        err.downcast_ref::<String>().expect("string panic").clone()
    }

    {
        let mut w = HeadlessMutator::open();
        w.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
        let readings = ["usage-read", "settings-read", "template-read"];
        for _ in 0..3 {
            w.whole_turn();
        }
        for r in readings {
            assert!(w.mutator.workers.filesystem.pending(r));
        }
        let q = w.queued();
        assert!(
            q[0].lane == Lane::Filesystem
                && q[0].unapplied >= readings.len()
                && q[0].kept.is_empty()
        );
        assert_eq!(w.run(Lane::Filesystem), "usage-read");
        assert_eq!(w.queued()[0].kept, ["usage-read"]);
        w.whole_turn();
        assert!(w.mutator.workers.filesystem.pending("usage-read"));
        assert_eq!(w.deliver(Lane::Filesystem), "usage-read");
        assert!(
            w.queued()[0].kept.is_empty() && w.mutator.workers.filesystem.pending("usage-read")
        );
        w.whole_turn();
        assert!(
            !w.mutator.workers.filesystem.pending("usage-read")
                && w.mutator.workers.filesystem.pending("settings-read")
        );

        assert!(!w.mutator.workers.filesystem.is_idle());
        w.settle_filesystem();
        assert!(w.mutator.workers.filesystem.is_idle());
        let q = w.queued();
        assert!(q[0].unapplied == 0 && q[0].kept.is_empty());
    }

    {
        let mut w = HeadlessMutator::open();
        let said = catch_msg(|| {
            let _ = w.run(Lane::Filesystem);
        });
        assert!(
            said.contains("nothing waits in lane mutator-filesystem to be run")
                && said.contains(
                    "lane mutator-filesystem: 0 handed over and not applied; answers kept: []"
                )
                && said.contains("mutator-test-desk")
        );
        let said2 = catch_msg(|| {
            let _ = w.deliver(Lane::Filesystem);
        });
        assert!(said2.contains("no answer is kept in lane mutator-filesystem to be delivered"));
    }

    {
        let mut w = HeadlessMutator::open();
        w.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
        let applied: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let rec = |k: &'static str| {
            let a = Arc::clone(&applied);
            move |_: &mut Mutator, ()| a.lock().unwrap().push(k)
        };
        let follow = rec("follow-up");
        let first = rec("first");
        w.mutator
            .filesystem(
                "first".to_owned(),
                silent(),
                || (),
                move |m, ()| {
                    first(m, ());
                    m.filesystem("follow-up".to_owned(), silent(), || (), follow)
                        .unwrap();
                },
            )
            .unwrap();
        w.mutator
            .filesystem("second".to_owned(), silent(), || (), rec("second"))
            .unwrap();
        w.turn();
        assert_eq!(*applied.lock().unwrap(), ["first", "second"]);
        assert!(w.mutator.workers.filesystem.pending("follow-up"));
        w.turn();
        assert_eq!(*applied.lock().unwrap(), ["first", "second", "follow-up"]);
        w.mutator
            .filesystem("third".to_owned(), silent(), || (), rec("third"))
            .unwrap();
        w.whole_turn();
        w.whole_turn();
        assert!(
            w.mutator.workers.filesystem.pending("third") && applied.lock().unwrap().len() == 3
        );
        w.turn();
        assert_eq!(
            *applied.lock().unwrap(),
            ["first", "second", "follow-up", "third"]
        );
        assert!(w.queued()[0].kept.is_empty());

        w.settle_filesystem();
        applied.lock().unwrap().clear();
        let follow2 = rec("follow-up");
        let first2 = Arc::clone(&applied);
        w.mutator
            .filesystem(
                "first".to_owned(),
                silent(),
                || (),
                move |m, ()| {
                    first2.lock().unwrap().push("first");
                    m.filesystem("follow-up".to_owned(), silent(), || (), follow2)
                        .unwrap();
                },
            )
            .unwrap();
        assert_eq!(run_and_deliver(&mut w, Lane::Filesystem), "first");
        w.settle_filesystem();
        assert_eq!(*applied.lock().unwrap(), ["first", "follow-up"]);
        assert!(w.mutator.workers.filesystem.is_idle());
    }

    {
        let mut w = HeadlessMutator::open();
        let lane = lane_named(&w, "mutator-draft-store");
        let id = "d".repeat(32);
        let idx = w.store_chat(&id);
        w.mutator.select_chat(idx);
        w.focus();
        w.finish(lane);
        w.press_key(Keysym::a, Some("kept"));
        w.mutator.poll_frontend_drafts();
        assert!(w.mutator.draft_checkpoint_pending);
        for _ in 0..3 {
            w.mutator.poll_frontend_drafts();
        }
        assert!(w.mutator.draft_checkpoint_pending && queued_in(&w, lane).unapplied == 1);
        assert_eq!(w.run(lane), "checkpoint");
        assert_eq!(queued_in(&w, lane).kept, ["checkpoint"]);
        w.mutator.poll_frontend_drafts();
        assert!(w.mutator.draft_checkpoint_pending);
        assert_eq!(w.deliver(lane), "checkpoint");
        w.mutator.poll_frontend_drafts();
        assert!(!w.mutator.draft_checkpoint_pending);
        assert_eq!(
            crate::read_frontend_draft_file(
                &w.mutator.chat_store,
                &w.mutator.draft_checkpoint.frontend
            )
            .unwrap()
            .chats
            .get(&id)
            .map(|d| d.text.as_str()),
            Some("kept")
        );
    }

    {
        let mut w = HeadlessMutator::open();
        let lane = lane_named(&w, "mutator-chat-storage");
        let id = "0000000000000000000000000000057d";
        let idx = w.store_recorded_chat(&test_created_record(id, 7), &[]);
        w.mutator.active_chat = None;
        let dir = w
            .mutator
            .chat_store
            .shared_state_directory
            .join("measured-chat-workspace");
        fs::create_dir_all(&dir).unwrap();
        seeddesk_atomic_file::write(dir.join("built"), b"output").unwrap();
        w.mutator.chats[idx].shared.directory = dir;
        w.mutator.chats[idx].shared.workspace_present = true;
        w.mutator.chats[idx].shared.storage.refresh_now();
        w.mutator.readiness.storage_dirty = true;
        w.mutator.poll_chat_storage();
        for _ in 0..3 {
            w.mutator.poll_chat_storage();
        }
        assert!(
            w.mutator.workers.chat_storage_pending.is_some() && queued_in(&w, lane).unapplied == 1
        );
        assert_eq!(w.run(lane), id);
        w.mutator.poll_chat_storage();
        assert!(w.mutator.chats[idx].shared.storage.label().is_none());
        assert_eq!(w.deliver(lane), id);
        w.mutator.poll_chat_storage();
        assert!(
            w.mutator.workers.chat_storage_pending.is_none()
                && w.mutator.chats[idx].shared.storage.label().is_some()
        );
    }

    {
        let mut w = HeadlessMutator::open();
        let lane = lane_named(&w, "mutator-changed-files");
        let id = "c".repeat(32);
        let idx = w.store_chat(&id);
        w.mutator.transition_active_chat(Some(idx));
        let wt = w
            .mutator
            .chat_store
            .shared_state_directory
            .join("listed-chat-worktree");
        fs::create_dir_all(&wt).unwrap();
        w.mutator.chats[idx].shared.worktree = wt;
        w.mutator.chats[idx].shared.worktree_open = true;
        w.mutator.open_changed_files();
        for _ in 0..3 {
            w.mutator.poll_changed_files_operations();
        }
        assert!(w.mutator.workers.changed_files_operation_pending.is_some());
        assert!(w.mutator.changed_files.as_ref().is_some_and(|p| p.loading));
        assert_eq!(queued_in(&w, lane).unapplied, 1);
        assert_eq!(run_and_deliver(&mut w, lane), format!("list:{id}"));
        w.mutator.poll_changed_files_operations();
        assert!(
            w.mutator.workers.changed_files_operation_pending.is_none()
                && w.mutator.changed_files.is_none()
        );
        assert!(w.mutator.chats[idx]
            .shared
            .reported_failure
            .as_ref()
            .is_some_and(|(f, _)| f.starts_with("Could not list changed files")));
    }

    {
        let mut w = HeadlessMutator::open();
        let lane = lane_named(&w, "mutator-vm-screen");
        let id = "e".repeat(32);
        w.mutator.vm_screen_window = Some(crate::frontend::auxiliary::VmScreenWindow {
            host: test_host_descriptor(&id, "seeddesk-test-no-such-host", 1),
            panel: crate::frontend::auxiliary::VmScreenPanel::opened(
                id.clone(),
                "A guest".to_owned(),
            ),
        });
        w.mutator
            .request_vm_screen_frame(seeddesk_core::clock::behaviour());
        for _ in 0..3 {
            w.mutator.poll_vm_screen();
        }
        assert!(w
            .mutator
            .vm_screen_window
            .as_ref()
            .unwrap()
            .panel
            .in_flight
            .is_some());
        assert_eq!(queued_in(&w, lane).unapplied, 1);
        assert_eq!(run_and_deliver(&mut w, lane), id);
        w.mutator.poll_vm_screen();
        let panel = &w.mutator.vm_screen_window.as_ref().unwrap().panel;
        assert!(panel.picture.is_none() && panel.failure.is_some());
    }

    {
        let mut w = HeadlessMutator::open();
        let lane = lane_named(&w, "mutator-video-thumbnail");
        let chat = w.store_chat("00000000000000000000000000000056");
        w.mutator.transition_active_chat(Some(chat));
        let att = tempfile::tempdir().unwrap();
        let pic = attached_picture(att.path(), "agent-picture-1.png");
        w.mutator.chats[chat].chat = answered(&format!("Look at {} please", pic.display()));
        w.mutator.frames.invalidate();
        w.draw();
        for _ in 0..4 {
            w.mutator.poll_video_thumbnails();
        }
        assert!(
            w.mutator.workers.video_thumbnail_pending.is_some()
                && queued_in(&w, lane).unapplied == 1
        );
        assert_eq!(run_and_deliver(&mut w, lane), pic.display().to_string());
        w.mutator.poll_video_thumbnails();
        assert!(w.mutator.workers.video_thumbnail_pending.is_none());
    }

    {
        let mut w = HeadlessMutator::open();
        w.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
        w.settle_filesystem();
        w.mutator
            .filesystem("handed-before".to_owned(), silent(), || (), |_, ()| {})
            .unwrap();
        let (fs_q, _exec) = crate::frontend::filesystem::Filesystem::manual();
        w.mutator.workers.filesystem = fs_q;
        let said = catch_msg(|| w.turn());
        assert!(said
            .contains("the window no longer waits for the disk job handed-before its lane holds"));
    }

    {
        let mut w = HeadlessMutator::open();
        w.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
        w.settle_filesystem();
        w.mutator
            .filesystem("waited-for".to_owned(), silent(), || (), |_, ()| {})
            .unwrap();
        let said = catch_msg(|| {
            let _ = w.take_disk_queue();
        });
        assert!(said.contains("the test takes the window's disk queue over while the window waits"));
        w.settle_filesystem();
        let exec = w.take_disk_queue();
        w.mutator
            .filesystem("the-tests".to_owned(), silent(), || (), |_, ()| {})
            .unwrap();
        w.turn();
        assert!(w.mutator.workers.filesystem.pending("the-tests"));
        let ans = exec.execute_next().unwrap();
        assert_eq!(ans.0, "the-tests");
        exec.deliver(ans);
        w.mutator.poll_filesystem();
        assert!(!w.mutator.workers.filesystem.pending("the-tests"));
    }

    {
        let mut w = HeadlessMutator::open();
        let id = "f".repeat(32);
        let idx = w.store_chat(&id);
        w.mutator.select_chat(idx);
        w.finish(Lane::Drafts);
        let pic = seeddesk_core::png::encode_rgba(1, 1, &[10, 20, 30, 255]).unwrap();
        w.mutator
            .deliver_attachment(&id, &CLIPBOARD_IMAGE_KINDS[0], pic, None, None);
        assert!(
            w.mutator.pending_attachment_chats.contains(&id) && !w.mutator.draft_checkpoint_pending
        );
        let said = catch_msg(|| {
            let _ = ManualDraftWorker::install(&mut w);
        });
        assert!(said.contains("the test takes lane mutator-draft-store over while it holds work"));
        assert_eq!(run_and_deliver(&mut w, Lane::Drafts), "stage-attachment");
        let said2 = catch_msg(|| {
            let _ = ManualDraftWorker::install(&mut w);
        });
        assert!(said2.contains("delivered an answer the window has not polled"));
        w.finish(Lane::Drafts);
        assert!(!w.mutator.pending_attachment_chats.contains(&id));
        ManualDraftWorker::install(&mut w);
    }

    {
        let mut w = HeadlessMutator::open();
        let lane = lane_named(&w, "mutator-chat-store-observation");
        w.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
        w.whole_turn();
        let pending = w.mutator.workers.chat_store_observation_pending;
        assert!(pending.is_some());
        for _ in 0..3 {
            w.whole_turn();
        }
        assert_eq!(w.mutator.workers.chat_store_observation_pending, pending);
        let key = w.run(lane);
        assert_eq!(key, format!("observation-{}", pending.unwrap()));
        assert_eq!(queued_in(&w, lane).kept, std::slice::from_ref(&key));
        w.whole_turn();
        assert_eq!(w.mutator.workers.chat_store_observation_pending, pending);
        assert_eq!(w.deliver(lane), key);
        w.mutator.poll_chat_store_observation();
        assert_ne!(w.mutator.workers.chat_store_observation_pending, pending);
    }

    {
        let id = "0000000000000000000000000000a51e";
        let (mut w, idx) = open_focused_chat(id);
        let lane = lane_named(&w, "mutator-clipboard-reader");
        w.offer_selection(&[("text/plain;charset=utf-8", b"pasted words")]);
        w.hold_modifiers(ctrl_mod());
        w.press_key(Keysym::v, None);
        w.hold_modifiers(Modifiers::default());
        for _ in 0..3 {
            w.mutator.poll_pastes();
        }
        assert!(
            w.mutator.pending_pastes.contains(id)
                && w.mutator.chats[idx].chat.input.text().is_empty()
        );
        assert_eq!(w.run(lane), id);
        w.mutator.poll_pastes();
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "");
        assert_eq!(w.deliver(lane), id);
        w.mutator.poll_pastes();
        assert!(
            !w.mutator.pending_pastes.contains(id)
                && w.mutator.chats[idx].chat.input.text() == "pasted words"
        );
    }

    {
        let mut w = HeadlessMutator::open();
        let id = "0000000000000000000000000000057c";
        let idx = w.store_recorded_chat(&test_created_record(id, 7), &[]);
        w.mutator.active_chat = None;
        let dir = w
            .mutator
            .chat_store
            .shared_state_directory
            .join("turned-chat-workspace");
        fs::create_dir_all(&dir).unwrap();
        seeddesk_atomic_file::write(dir.join("built"), b"output").unwrap();
        w.mutator.chats[idx].shared.directory = dir;
        w.mutator.chats[idx].shared.workspace_present = true;
        w.mutator.chats[idx].shared.storage.refresh_now();
        w.mutator.readiness.storage_dirty = true;
        w.mutator.poll_chat_storage();
        assert!(w.mutator.workers.chat_storage_pending.is_some());

        let shown = w.store_chat("00000000000000000000000000000057");
        w.mutator.transition_active_chat(Some(shown));
        let att = tempfile::tempdir().unwrap();
        let pic = attached_picture(att.path(), "agent-picture-1.png");
        w.mutator.chats[shown].chat = answered(&pic.display().to_string());
        w.mutator.frames.invalidate();
        w.draw();
        w.mutator.poll_video_thumbnails();
        assert!(w.mutator.workers.video_thumbnail_pending.is_some());

        let guest = "e".repeat(32);
        w.mutator.vm_screen_window = Some(crate::frontend::auxiliary::VmScreenWindow {
            host: test_host_descriptor(&guest, "seeddesk-test-no-such-host", 1),
            panel: crate::frontend::auxiliary::VmScreenPanel::opened(guest, "A guest".to_owned()),
        });
        w.mutator
            .request_vm_screen_frame(seeddesk_core::clock::behaviour());
        w.turn();
        for lane in [Lane::ChatStorage, Lane::VmScreen, Lane::Thumbnails] {
            assert_eq!(queued_in(&w, lane).unapplied, 0, "{lane:?}");
        }
        assert!(
            w.mutator.workers.chat_storage_receiver.is_ready()
                && w.mutator.workers.vm_screen_receiver.is_ready()
                && w.mutator.workers.video_thumbnail_receiver.is_ready()
                && w.mutator.workers.chat_storage_pending.is_some()
                && w.mutator.workers.video_thumbnail_pending.is_some()
        );
        w.mutator.poll_chat_storage();
        assert!(w
            .mutator
            .workers
            .chat_storage_pending
            .as_ref()
            .is_none_or(|pending| pending.identity != id));
        let measured = w.mutator.chats.index_of(id).unwrap();
        assert!(w.mutator.chats[measured].shared.storage.label().is_some());
        w.mutator.poll_vm_screen();
        assert!(w
            .mutator
            .vm_screen_window
            .as_ref()
            .unwrap()
            .panel
            .failure
            .is_some());
        w.mutator.poll_video_thumbnails();
        assert!(w.mutator.workers.video_thumbnail_pending.is_none());
    }

    {
        let (tmp, root) = test_repository_with_providers();
        let mut w = HeadlessMutator::open_with_recovery(
            tmp,
            root,
            Some("550e8400-e29b-41d4-a716-446655440069".to_owned()),
            Some("permission denied".to_owned()),
        );
        assert!(!w.mutator.draft_ownership_ready);
        let idx = w.store_chat(&"b".repeat(32));
        w.mutator.select_chat(idx);
        w.focus();
        w.press_key(Keysym::a, Some("waiting"));
        w.mutator.poll_frontend_drafts();
        let said = catch_msg(|| {
            let _ = w.run(Lane::Drafts);
        });
        assert!(said.contains("whose recovery ownership is not established"));
    }

    {
        let mut w = HeadlessMutator::open();
        let (first, second) = (
            "0000000000000000000000000000b0a1",
            "0000000000000000000000000000b0a2",
        );
        w.store_chat(first);
        w.store_chat(second);
        let paste = |w: &HeadlessMutator, target: &str| ClipboardPaste {
            wishlist: None,
            destination: w.mutator.paste_destination(target),
            chat_identity: target.to_owned(),
            content: Ok(PastedContent::Text(format!("for {target}"))),
        };
        for arrival in [[first, second], [second, first]] {
            for target in arrival {
                let tx = w.mutator.workers.paste_sender.clone();
                let ans = paste(&w, target);
                std::thread::Builder::new()
                    .name("mutator-clipboard-reader".to_owned())
                    .spawn(move || {
                        let _ = tx.send(ans);
                    })
                    .unwrap()
                    .join()
                    .unwrap();
            }
            assert_eq!(w.run(Lane::Pastes), first);
            assert_eq!(w.deliver(Lane::Pastes), first);
            assert_eq!(w.deliver(Lane::Pastes), second);
        }
        for _ in 0..2 {
            let ans = paste(&w, first);
            w.mutator.workers.paste_sender.send(ans).unwrap();
        }
        let said = catch_msg(|| {
            let _ = w.run(Lane::Pastes);
        });
        assert!(said.contains("two answers under one key"));
    }
}
