use super::*;
use crate::flake_hunt::{Attempt, HuntState, LaneState, RunningRecord};

fn claim(job: &str, chat: &str, state: ClaimState, automatic: bool) -> Claim {
    Claim {
        schema: 1,
        job: job.to_owned(),
        hunt_id: None,
        proposed_source: None,
        handled_through: 0,
        state,
        chat: Some(chat.to_owned()),
        automatic,
        landed_oid: (state == ClaimState::Landed).then(|| "a".repeat(40)),
        settled_unix_ms: 1,
        attention: (!automatic && state == ClaimState::Investigating)
            .then(|| "The agent asked you a question.".to_owned()),
        attempts: vec![Attempt {
            chat: chat.to_owned(),
            report: "hunt#0001".to_owned(),
            started_unix_ms: 1_000,
            outcome: String::new(),
        }],
        handled: vec!["hunt#0001".to_owned()],
        preparation: None,
    }
}

fn lane(streak: u32, runs: u32, failures: u32, status: &str) -> LaneState {
    LaneState {
        streak,
        runs,
        failures,
        status: status.to_owned(),
        family: "tests".to_owned(),
        ..LaneState::default()
    }
}

fn running_view(claims: Vec<Claim>) -> HuntView {
    let mut state = HuntState {
        hunt_id: "hunt".to_owned(),
        head: Some("b".repeat(40)),
        phase: "hunting".to_owned(),
        started_at: 0.0,
        ..HuntState::default()
    };
    state
        .lanes
        .insert("tests-steady".to_owned(), lane(7, 7, 0, "idle"));
    state
        .lanes
        .insert("tests-flaky".to_owned(), lane(0, 4, 1, "parked"));
    state
        .lanes
        .insert("vm-desktop".to_owned(), lane(2, 2, 0, "running"));
    state.running.insert(
        "vm-desktop".to_owned(),
        RunningRecord {
            run: 3,
            family: "vm".to_owned(),
            started_at: 0.0,
            stuck_report: Some(2),
            scheduler_state: Some("running".to_owned()),
        },
    );
    state.counters.passed = 13;
    state.counters.failed = 1;
    HuntView {
        status: HuntStatus::Running,
        state: Some(state),
        reports: Vec::new(),
        claims,
        supervisor_alive: true,
        chats: BTreeMap::new(),
    }
}

fn layout_of(view: Option<&HuntView>, control: Option<&str>) -> FlakeHuntLayout {
    layout_with(
        &FlakeHuntPanel::default(),
        view,
        &FlakeHuntFreshness::default(),
        control,
        1400,
        2000,
    )
}

fn layout_with(
    panel: &FlakeHuntPanel,
    view: Option<&HuntView>,
    freshness: &FlakeHuntFreshness,
    control: Option<&str>,
    width: u32,
    height: u32,
) -> FlakeHuntLayout {
    flake_hunt_layout(
        panel,
        view,
        freshness,
        &BTreeMap::from([("c".repeat(32), "Flake: tests-flaky".to_owned())]),
        control,
        230,
        width,
        height,
        60,
    )
}

fn texts(layout: &FlakeHuntLayout) -> Vec<String> {
    layout
        .tiles
        .iter()
        .flat_map(|tile| [tile.value.clone(), tile.caption.clone()])
        .chain(layout.mode.iter().map(|(_, text)| text.clone()))
        .chain(layout.rows.iter().map(|row| row.text.clone()))
        .chain(layout.buttons.iter().map(|(_, _, label)| label.clone()))
        .collect()
}

fn actions(layout: &FlakeHuntLayout) -> Vec<FlakeHuntAction> {
    layout
        .buttons
        .iter()
        .map(|(action, _, _)| *action)
        .collect()
}

#[test]
fn an_explore_hunt_shows_saved_reports_and_parked_jobs_without_promising_repairs() {
    let mut view = running_view(Vec::new());
    view.state.as_mut().unwrap().options.mode = crate::flake_hunt::HuntMode::ExploreOnly;
    view.state
        .as_mut()
        .unwrap()
        .lanes
        .get_mut("tests-flaky")
        .unwrap()
        .last_report = 4;
    view.reports.push(crate::flake_hunt::Report {
        mode: crate::flake_hunt::HuntMode::ExploreOnly,
        repair_model: None,
        key: "hunt#0004".to_owned(),
        number: 4,
        kind: crate::flake_hunt::ReportKind::Failure,
        job: Some("tests-flaky".to_owned()),
        reason: "an assertion failed".to_owned(),
        commit: "b".repeat(40),
        check_names: Vec::new(),
        queued_unix_ms: 1,
        text_path: std::path::PathBuf::new(),
        runner: None,
        group: String::new(),
    });
    let layout = layout_of(Some(&view), None);
    let text = texts(&layout);
    assert_eq!(
        layout.mode.as_ref().map(|(_, text)| text.as_str()),
        Some("Saves reports only; starts no repair chats")
    );
    assert_eq!(
        (
            layout.tiles[1].value.as_str(),
            layout.tiles[1].caption.as_str()
        ),
        ("1", "report saved")
    );
    assert!(text.contains(&"Saved reports".to_owned()));
    assert!(
        text.contains(&"#4 · tests-flaky · an assertion failed".to_owned()),
        "{text:?}"
    );
    assert!(text
        .iter()
        .any(|row| row.ends_with("parked; saved report #4")));
    assert!(!text
        .iter()
        .any(|row| row.contains("waiting for its repair")));
    assert!(!text
        .iter()
        .any(|row| row.contains("waits for a repair chat")));
}

#[test]
fn a_hunt_nobody_started_offers_start_and_says_what_it_does() {
    let view = HuntView {
        status: HuntStatus::NeverStarted,
        state: None,
        reports: Vec::new(),
        claims: Vec::new(),
        supervisor_alive: false,
        chats: BTreeMap::new(),
    };
    let panel = FlakeHuntPanel {
        repair_model: Some(AgentModel::ALL[0]),
        ..FlakeHuntPanel::default()
    };
    let layout = layout_with(
        &panel,
        Some(&view),
        &FlakeHuntFreshness::default(),
        None,
        1400,
        2000,
    );
    assert_eq!(
        actions(&layout),
        vec![
            FlakeHuntAction::Start,
            FlakeHuntAction::ChooseModel,
            FlakeHuntAction::StartWithoutRepairs
        ]
    );
    let text = texts(&layout);
    assert_eq!(
        layout.tiles.len(),
        1,
        "a hunt with no state has only its status"
    );
    assert_eq!(layout.tiles[0].value, "Not running");
    assert!(text.contains(&format!(
        "Repairs with {} ▾",
        AgentModel::ALL[0].full_label()
    )));
    assert!(text
        .iter()
        .any(|text| text.starts_with("Runs every test job over and over")));
    assert!(
        !text
            .iter()
            .any(|text| text == "Repair chats" || text == "Jobs"),
        "no empty sections: {text:?}"
    );
    let layout = layout_of(Some(&view), None);
    assert!(texts(&layout).contains(&"Choose a repair model ▾".to_owned()));
}

#[test]
fn a_running_hunt_offers_stop_reset_failed_jobs_and_opens_its_repair_chats() {
    let chat = "c".repeat(32);
    let view = running_view(vec![claim(
        "tests-flaky",
        &chat,
        ClaimState::Investigating,
        true,
    )]);
    let layout = layout_of(Some(&view), None);
    let actions = actions(&layout);
    assert!(actions.contains(&FlakeHuntAction::Stop));
    assert!(actions.contains(&FlakeHuntAction::ResetStreaks));
    assert!(!actions.contains(&FlakeHuntAction::Start));
    assert!(!actions.contains(&FlakeHuntAction::ChooseModel));
    assert_eq!(
        layout.mode.as_ref().map(|(_, text)| text.as_str()),
        Some("Repairs automatically")
    );
    let open = layout
        .buttons
        .iter()
        .find(|(action, _, _)| matches!(action, FlakeHuntAction::OpenChat(_)))
        .expect("the repair chat's row opens it");
    assert_eq!(open.2, "tests-flaky · repairing · Flake: tests-flaky ↗");
    let FlakeHuntAction::OpenChat(index) = open.0 else {
        unreachable!()
    };
    assert_eq!(layout.chat(index), Some(chat));
    let link = layout
        .rows
        .iter()
        .find(|row| row.area == open.1)
        .expect("the chat's row is drawn where it is pressed");
    assert!(link
        .cells
        .iter()
        .any(|cell| cell.style == FlakeHuntRowStyle::Link && cell.text == "Flake: tests-flaky ↗"));
    // Only the job that failed carries its own Reset; Reset streaks starts
    // every job over.
    let resets = layout
        .buttons
        .iter()
        .filter_map(|(action, _, _)| match action {
            FlakeHuntAction::ResetJob(job) => layout.job(*job),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(resets, vec!["tests-flaky"]);
    let tiles = layout
        .tiles
        .iter()
        .map(|tile| (tile.value.as_str(), tile.caption.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        tiles,
        vec![
            ("Running", tiles[0].1),
            ("1", "repair chat at work"),
            ("1 of 3", "jobs failed"),
            ("0", "lowest streak"),
        ]
    );
    assert!(tiles[0].1.starts_with("for "));
    let rows = texts(&layout);
    for row in [
        "Job · Streak · Runs · Failed · Status",
        "tests-flaky · 0 · 4 · 1 · waiting for its repair",
        "vm-desktop · 2 · 2 · 0 · running, looks stuck",
        "tests-steady · 7 · 7 · 0 · waiting to run",
    ] {
        assert!(rows.contains(&row.to_owned()), "{row} in {rows:?}");
    }
    // The table reads down: the job that failed first, then the least proven.
    let order = |job: &str| rows.iter().position(|row| row.starts_with(job)).unwrap();
    assert!(order("tests-flaky ·") < order("vm-desktop ·"));
    assert!(order("vm-desktop ·") < order("tests-steady ·"));
}

#[test]
fn a_chat_left_for_the_person_says_why_in_the_failure_colour() {
    let view = running_view(vec![claim(
        "tests-flaky",
        &"c".repeat(32),
        ClaimState::Investigating,
        false,
    )]);
    let layout = layout_of(Some(&view), None);
    let attention = layout
        .rows
        .iter()
        .find(|row| row.text == "The agent asked you a question.")
        .expect("the reason is shown");
    assert_eq!(attention.style, FlakeHuntRowStyle::Attention);
    let row = layout
        .rows
        .iter()
        .find(|row| row.text.starts_with("tests-flaky · yours now ·"))
        .expect("the chat's row says it is the person's now");
    assert!(row
        .cells
        .iter()
        .any(|cell| cell.text == "yours now" && cell.style == FlakeHuntRowStyle::Attention));
}

#[test]
fn a_control_in_flight_offers_nothing_to_press_and_says_what_it_is_doing() {
    let view = running_view(Vec::new());
    let layout = layout_of(Some(&view), Some("reset"));
    assert!(layout.buttons.iter().all(|(action, _, _)| !matches!(
        action,
        FlakeHuntAction::Start
            | FlakeHuntAction::StartWithoutRepairs
            | FlakeHuntAction::ChooseModel
            | FlakeHuntAction::Stop
            | FlakeHuntAction::ResetStreaks
            | FlakeHuntAction::ResetJob(_)
    )));
    assert_eq!(
        layout.rows[0].text,
        "Resetting every streak: stopping this hunt and starting a fresh one…"
    );
}

#[test]
fn the_tables_columns_line_up_and_stay_clear_of_the_reset_controls() {
    for width in [900, 1400] {
        let layout = layout_with(
            &FlakeHuntPanel::default(),
            Some(&running_view(Vec::new())),
            &FlakeHuntFreshness::default(),
            None,
            width,
            2000,
        );
        let table = layout
            .rows
            .iter()
            .filter(|row| row.cells.len() == 5)
            .collect::<Vec<_>>();
        assert_eq!(table.len(), 4, "the column heads and three jobs");
        assert!(table[0].band, "the column heads wear the band");
        assert!(!table[1].band && table[2].band && !table[3].band);
        for row in &table {
            for (cell, head) in row.cells.iter().zip(&table[0].cells) {
                assert_eq!(
                    (cell.area.x, cell.area.width),
                    (head.area.x, head.area.width)
                );
            }
            for pair in row.cells.windows(2) {
                assert!(pair[0].area.x + pair[0].area.width <= pair[1].area.x);
            }
        }
        let reset = layout
            .buttons
            .iter()
            .find(|(action, _, _)| matches!(action, FlakeHuntAction::ResetJob(_)))
            .unwrap()
            .1;
        let last = table[1].cells.last().unwrap().area;
        assert!(last.x + last.width <= reset.x, "{width}");
    }
}

#[test]
fn narrow_pages_put_the_tiles_two_abreast() {
    let view = running_view(Vec::new());
    for (width, across) in [(1400, 4), (900, 2)] {
        let layout = layout_with(
            &FlakeHuntPanel::default(),
            Some(&view),
            &FlakeHuntFreshness::default(),
            None,
            width,
            2000,
        );
        assert_eq!(layout.tiles.len(), 4);
        let first_row = layout
            .tiles
            .iter()
            .filter(|tile| tile.area.y == layout.tiles[0].area.y)
            .count();
        assert_eq!(first_row, across, "{width}");
        let controls = layout.buttons[0].1;
        for tile in &layout.tiles {
            assert!(tile.area.y + tile.area.height <= controls.y);
            assert!(tile.area.x + tile.area.width <= 230 + 22 + (width as i32 - 230 - 44));
        }
    }
}

#[test]
fn the_sidebar_button_says_whether_it_runs_and_how_many_repairs_are_under_way() {
    let lines = |view: Option<&HuntView>| flake_hunt_row_status(view).lines();
    assert_eq!(
        flake_hunt_row_status(None),
        FlakeHuntRowStatus::default(),
        "a repository that never hunted reports a hunt that is not running"
    );
    assert_eq!(lines(None), ["not running", "stopped"]);
    let mut view = running_view(Vec::new());
    assert_eq!(lines(Some(&view)), ["running", "running"]);
    view.claims = vec![
        claim(
            "tests-flaky",
            &"c".repeat(32),
            ClaimState::Investigating,
            true,
        ),
        claim("tests-other", &"d".repeat(32), ClaimState::Landed, false),
    ];
    assert_eq!(
        flake_hunt_row_status(Some(&view)),
        FlakeHuntRowStatus {
            running: true,
            repairing: 1
        }
    );
    assert_eq!(
        lines(Some(&view)),
        ["running · 1 repairing", "1 repairing"],
        "a narrow button leaves \"running\" to its lit disc"
    );
    view.status = HuntStatus::Stopped;
    assert_eq!(lines(Some(&view)), ["1 repairing", "1 repairing"]);
    view.claims.clear();
    assert_eq!(lines(Some(&view)), ["not running", "stopped"]);
}

/// Merge Manager stands above Flake hunt and Release Gate, with the compact
/// arrangement retained in short windows.
#[test]
fn the_sidebar_status_buttons_share_their_rows_at_every_height() {
    for height in [480_u32, 539, 540, 600, 720, 760, 800, 1080] {
        let row = crate::manager_row_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, height);
        let hunt = crate::flake_hunt_button_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, height);
        let manager =
            crate::merge_manager_button_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, height, true);
        let gate = crate::release_gate_row_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, height);
        let beside_hunt = if crate::release_gate_shares_the_archive_row(height) {
            assert_eq!(manager.y, row.y);
            manager
        } else {
            assert_eq!((manager.x, manager.width), (row.x, row.width));
            assert_eq!(
                manager.y + manager.height + crate::RELEASE_GATE_ROW_GAP,
                row.y
            );
            gate
        };
        assert_eq!((hunt.x, hunt.y, beside_hunt.y), (row.x, row.y, row.y));
        assert_eq!(beside_hunt.x + beside_hunt.width, row.x + row.width);
        assert!(
            hunt.x + hunt.width < beside_hunt.x,
            "the two buttons never overlap"
        );
        for (area, target) in [
            (hunt, ClickTarget::FlakeHuntRow),
            (manager, ClickTarget::MergeManager),
            (gate, ClickTarget::ReleaseGateRow),
        ] {
            assert_eq!(
                crate::sidebar_target(
                    (f64::from(area.x + 5), f64::from(area.y + 5)),
                    crate::frontend::DEFAULT_SIDEBAR_WIDTH,
                    height,
                    0,
                    &[],
                    false
                ),
                Some(target),
                "{height}"
            );
        }
        assert_eq!(
            crate::sidebar_chat_capacity(
                crate::usage_adjusted_height(height, crate::Backend::ACCOUNT_BACKED.len(), true),
                false
            ),
            crate::sidebar_chat_capacity(height, false),
            "the button takes no room from the chat list: {height}"
        );
    }
    assert_eq!(
        crate::sidebar_row_halves(crate::manager_row_area(260, 760))
            .map(|half| (half.x, half.width)),
        crate::sidebar_row_halves(crate::wishlist_row_area(260, true))
            .map(|half| (half.x, half.width)),
        "the pair splits its row exactly as Harness wishlist and Test Jobs do"
    );
}

/// At the width a new window opens with, the pinned buttons are named and
/// report their usual states without a word cut off. Merge Manager's full
/// row spells its whole name.
#[test]
fn the_sidebar_status_buttons_read_whole_at_the_default_width() {
    let font = crate::tests_prelude::test_font();
    let (label, status) = (
        crate::manager_row_label_size(),
        crate::manager_row_status_size(),
    );
    let hunt = crate::flake_hunt_button_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, 760);
    let manager =
        crate::merge_manager_button_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, 760, true);
    let fits =
        |text: &str, room: i32, size: f32| crate::text_width(&font, text, size) <= room as f32;
    assert!(fits(
        "Flake hunt",
        crate::manager_row_label_room(hunt),
        label
    ));
    let gate = crate::release_gate_row_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, 760);
    assert!(fits(
        crate::RELEASE_GATE_SHORT_LABEL,
        crate::manager_row_label_room(gate) - 4,
        label
    ));
    let square = crate::release_gate_row_area(
        crate::frontend::DEFAULT_SIDEBAR_WIDTH,
        crate::RELEASE_GATE_OWN_ROW_FROM - 1,
    );
    assert!(
        fits(crate::RELEASE_GATE_SHORT_LABEL, square.width - 2, status),
        "a short window's square holds the whole short name"
    );
    assert_eq!(
        crate::fit_text_forms(
            &font,
            &crate::MERGE_MANAGER_BUTTON_LABELS,
            crate::manager_row_label_room(manager),
            label
        ),
        "Merge Manager"
    );
    for state in [
        FlakeHuntRowStatus::default(),
        FlakeHuntRowStatus {
            running: true,
            repairing: 0,
        },
        FlakeHuntRowStatus {
            running: true,
            repairing: 3,
        },
    ] {
        let [_, short] = state.lines();
        assert!(
            fits(&short, crate::manager_row_status_room(hunt), status),
            "{short}"
        );
    }
    for count in [0, 1, 12] {
        let short = crate::remaining_merges_count(count);
        assert!(
            fits(&short, crate::manager_row_status_room(manager), status),
            "{short}"
        );
    }
    let wide = crate::merge_manager_button_area(560, 760, true);
    assert_eq!(
        crate::fit_text_forms(
            &font,
            &crate::MERGE_MANAGER_BUTTON_LABELS,
            crate::manager_row_label_room(wide),
            label
        ),
        "Merge Manager",
        "a wide sidebar spells the whole name"
    );
    assert_eq!(
        crate::fit_text_forms(
            &font,
            &["not running", "stopped"],
            crate::manager_row_status_room(wide),
            status
        ),
        "not running",
        "and the whole status"
    );
}

#[test]
fn a_long_panel_scrolls_and_keeps_its_head_in_place() {
    let mut view = running_view(Vec::new());
    let state = view.state.as_mut().unwrap();
    for index in 0..200 {
        state
            .lanes
            .insert(format!("tests-{index:03}"), lane(1, 1, 0, "idle"));
    }
    let layout = layout_of(Some(&view), None);
    assert!(layout.max_scroll > 0);
    let scrolled = layout_with(
        &FlakeHuntPanel {
            scroll: usize::MAX,
            ..FlakeHuntPanel::default()
        },
        Some(&view),
        &FlakeHuntFreshness::default(),
        None,
        1400,
        2000,
    );
    assert_eq!(scrolled.tiles, layout.tiles, "the tiles stay put");
    let control = |layout: &FlakeHuntLayout, wanted| {
        layout
            .buttons
            .iter()
            .find(|(action, _, _)| *action == wanted)
            .map(|(_, area, _)| *area)
    };
    assert_eq!(
        control(&scrolled, FlakeHuntAction::Stop),
        control(&layout, FlakeHuntAction::Stop),
        "and so do the controls"
    );
    assert_ne!(scrolled.rows.first(), layout.rows.first());
    assert_eq!(
        scrolled.rows.last().map(|row| row.text.as_str()),
        Some("tests-steady · 7 · 7 · 0 · waiting to run"),
        "the longest streak stands last"
    );
}

#[test]
fn a_long_panel_shows_a_scrollbar_clear_of_its_rows_and_controls() {
    let short = layout_of(Some(&running_view(Vec::new())), None);
    assert_eq!(
        short.scrollbar.thumb(),
        None,
        "a body that fits its panel shows no scrollbar"
    );

    let mut view = running_view(Vec::new());
    let state = view.state.as_mut().unwrap();
    for index in 0..200 {
        state
            .lanes
            .insert(format!("tests-{index:03}"), lane(1, 1, 1, "parked"));
    }
    for scroll in [0, 40, usize::MAX] {
        let layout = layout_with(
            &FlakeHuntPanel {
                scroll,
                ..FlakeHuntPanel::default()
            },
            Some(&view),
            &FlakeHuntFreshness::default(),
            None,
            1400,
            2000,
        );
        let bar = layout.scrollbar;
        assert!(
            bar.thumb().is_some(),
            "a body longer than its panel shows a scrollbar"
        );
        assert_eq!(
            bar.total, layout.total as i64,
            "the bar counts the body's lines"
        );
        assert_eq!(
            bar.visible,
            (layout.total - layout.max_scroll) as i64,
            "the thumb carried to the track's end reaches the furthest the body scrolls"
        );
        assert_eq!(bar.held(), scroll.min(layout.max_scroll) as i64);
        let grip = bar.grip_area();
        let first = layout.rows.first().unwrap().area;
        let last = layout.rows.last().unwrap().area;
        assert!(
            grip.y <= first.y && last.y + last.height <= grip.y + grip.height,
            "the track runs beside every row the body shows"
        );
        for row in &layout.rows {
            assert!(
                row.area.x + row.area.width <= grip.x,
                "{:?} reaches into the scrollbar's grip",
                row.text
            );
        }
        for (action, area, _) in &layout.buttons {
            let beside = area.y < grip.y + grip.height && grip.y < area.y + area.height;
            assert!(
                !beside || area.x + area.width <= grip.x,
                "{action:?} reaches into the scrollbar's grip"
            );
        }
    }
}

#[test]
fn durations_read_as_a_person_says_them() {
    assert_eq!(flake_hunt_duration_text(30), "less than a minute");
    assert_eq!(flake_hunt_duration_text(60), "1 minute");
    assert_eq!(flake_hunt_duration_text(600), "10 minutes");
    assert_eq!(flake_hunt_duration_text(3 * 3600 + 5 * 60), "3 h 05 min");
}

#[test]
fn a_chat_repairing_jobs_one_check_flagged_together_counts_once() {
    let chat = "c".repeat(32);
    let view = running_view(vec![
        claim("tests-flaky", &chat, ClaimState::Investigating, true),
        claim("tests-other", &chat, ClaimState::Investigating, true),
    ]);
    assert_eq!(flake_hunt_row_status(Some(&view)).repairing, 1);
    let layout = layout_of(Some(&view), None);
    assert_eq!(
        (
            layout.tiles[1].value.as_str(),
            layout.tiles[1].caption.as_str()
        ),
        ("1", "repair chat at work")
    );
    // Each job keeps its own row, and both open the one chat.
    let texts = texts(&layout);
    for job in ["tests-flaky", "tests-other"] {
        let row = format!("{job} · repairing · Flake: tests-flaky ↗");
        assert!(texts.contains(&row), "{row} in {texts:?}");
    }
}

#[test]
fn a_repair_that_did_not_hold_says_so_beside_its_state() {
    let mut landed = claim("tests-flaky", &"c".repeat(32), ClaimState::Landed, true);
    landed.attempts[0].outcome = "Landed in an earlier commit".to_owned();
    landed.attempts.push(crate::flake_hunt::Attempt {
        chat: "c".repeat(32),
        report: "hunt#0002".to_owned(),
        started_unix_ms: 2_000,
        outcome: "Landed in this commit".to_owned(),
    });
    assert_eq!(landed.repairs_that_did_not_hold(), 1);
    let layout = layout_of(Some(&running_view(vec![landed])), None);
    let rows = texts(&layout);
    let row = rows
        .iter()
        .position(|row| row == "tests-flaky · fixed in aaaaaaaaa · Flake: tests-flaky ↗")
        .unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(rows[row + 1], "1 earlier repair did not hold");
}

#[test]
fn failed_reads_freeze_the_observation_and_keep_the_first_failure_time() {
    let view = running_view(Vec::new());
    let mut freshness = FlakeHuntFreshness::default();
    assert!(!freshness.success(180_000));
    assert!(freshness.failed(240_000, "The hunt state file is malformed"));
    assert!(freshness.failed(300_000, "The repair claim file could not be read"));
    assert_eq!(freshness.failure.as_ref().unwrap().0, 240_000);
    let lines = body_lines(
        Some(&view),
        &freshness,
        &BTreeMap::new(),
        None,
        &mut Vec::new(),
        &mut Vec::new(),
    );
    assert!(lines[0].joined().contains("Showing what was seen"));
    assert!(lines[0].joined().contains("claim file"));
    assert_eq!(lines[0].style, FlakeHuntRowStyle::Attention);
    assert!(freshness.success(360_000));
    assert!(freshness.failure.is_none());
    assert!(freshness.warning(360_000).is_none());
}

#[test]
fn a_first_read_failure_has_an_explanation_instead_of_endless_reading() {
    let mut freshness = FlakeHuntFreshness::default();
    freshness.failed(100, "The hunt state file could not be read");
    let lines = body_lines(
        None,
        &freshness,
        &BTreeMap::new(),
        None,
        &mut Vec::new(),
        &mut Vec::new(),
    );
    assert_eq!(lines[0].joined(), "Could not read the flake hunt.");
    assert!(lines[1].joined().ends_with("Trying again by itself."));
}

#[test]
fn an_exceptional_refresh_warning_protects_the_actions_it_moves() {
    for width in [720, 1400] {
        let mut view = running_view(Vec::new());
        // Reset controls in the body, which the warning moves down.
        view.state
            .as_mut()
            .unwrap()
            .lanes
            .insert("tests-other".to_owned(), lane(0, 3, 1, "parked"));
        let mut freshness = FlakeHuntFreshness::default();
        freshness.success(180_000);
        let panel = FlakeHuntPanel::default();
        let healthy = layout_with(&panel, Some(&view), &freshness, None, width, 1000);
        freshness.failed(240_000, "The hunt state file could not be read");
        let mut failed = layout_with(&panel, Some(&view), &freshness, None, width, 1000);
        let now = seeddesk_core::clock::behaviour();
        let mut guard = seeddesk_ui::moved_controls::MovedControls::default();
        guard.observe(
            false,
            healthy
                .buttons
                .iter()
                .map(|(action, area, _)| (*action, *area)),
            now,
        );
        guard.observe(
            true,
            failed
                .buttons
                .iter()
                .map(|(action, area, _)| (*action, *area)),
            now,
        );
        failed.inactive = guard.inactive_rects(now).copied().collect();
        assert!(!failed.inactive.is_empty());
        for (_, area, _) in &failed.buttons {
            if failed.inactive.contains(area) {
                assert!(failed
                    .action_at((f64::from(area.x + 1), f64::from(area.y + 1)))
                    .is_none());
            }
        }
        assert_eq!(
            guard
                .inactive_rects(now + seeddesk_ui::appearance::TARGET_SETTLE)
                .count(),
            0
        );
    }
}
