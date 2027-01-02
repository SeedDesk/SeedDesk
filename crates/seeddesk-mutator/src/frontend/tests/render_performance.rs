use super::*;
use crate::headless::HeadlessMutator;
use crate::performance::support;

// Keep workload dimensions when a headless fixture enters its sealed process.
struct PerformanceSettings;
impl PerformanceSettings {
    fn environment(&self) -> Vec<(&'static str, std::ffi::OsString)> {
        [
            "SEEDDESK_PERF_SCALE",
            "SEEDDESK_PERF_SAMPLES",
            "SEEDDESK_PERF_SECONDS",
        ]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
        .collect()
    }
}

/// A window's worth of synthetic view, shared by the drawing benchmark and by
/// the damage-tracking proof beside it. Everything it names is inert data;
/// nothing here reaches a provider, a chat store on disk, or the network.
pub(super) fn synthetic_mutator_view<'a>(
    chats: &'a [ChatEntry],
    settings: &'a SettingsPanel,
    manager: &'a MergeManagerModel,
    merges: &'a BTreeSet<String>,
) -> MutatorView<'a> {
    MutatorView {
        manager_operations_pending: [false; 3],
        dependency_approvals_pending: Vec::new(),
        dependency_decline_pending: false,
        filesystem_pending: None,
        flake_hunt: None,
        maintainer_mode: true,
        flake_hunt_row_status: crate::FlakeHuntRowStatus::default(),
        release_gate_open: false,
        release_gate: None,
        chats,
        chat_identities: None,
        sidebar_rows: None,
        tree_spends: None,
        active_chat: Some(0),
        selected_chats: &[],
        multi: None,
        archive_open: false,
        archive_workspaces_only: false,
        archive_arriving: None,
        hovered_chat: None,
        carried_chats: None,
        chat_link_drag: None,
        manager_open: false,
        manager_scroll: 0,
        dependency_first: 0,
        manager_detail: None,
        hovered_manager_event: None,
        held_manager_rows: None,
        merge_manager: manager,
        now_unix_ms: 0,
        settings_open: false,
        settings,
        usage: &[],
        hovered_usage_row: None,
        chat_row_card: None,
        workspace_space: None,
        sidebar_width: DEFAULT_SIDEBAR_WIDTH,
        sidebar_divider_active: false,
        dragged_field_rows: 1,
        question_viewport: None,
        content_viewport: None,
        sidebar_first_visible: 0,
        picker: None,
        security_offer: crate::SecurityOffer::default(),
        duplicating: false,
        fleet_picker: false,
        flake_hunt_picker: false,
        new_app: None,
        new_app_location_hover: None,
        picker_pi_model: None,
        pi_model_list_hovered: None,
        review_pr: None,
        quarantine_card: None,
        wishlist: None,
        test_jobs: None,
        test_jobs_attention: false,
        wishlist_menu_item: None,
        template_dialog: None,
        keep_going_dialog: None,
        vm: None,
        watch_vm: false,
        picture_viewer: None,
        changes_offered: false,
        chat_settings_offered: false,
        changed_files: None,
        flake_gate: None,
        plan_view: None,
        flake_sign_off: None,
        flake_sign_off_presented: false,
        flake_sign_off_scroll: 0,
        chat_menu: None,
        picture_menu: None,
        handover_menu: None,
        text_menu: None,
        usage_menu: None,
        account_menu: None,
        chat_settings_menu: None,
        window_question: None,
        rename: None,
        find: None,
        chat_search: None,
        notice: None,
        diagnostic_consent: None,
        diagnostic_consent_presented: false,
        soak_consent: None,
        soak_consent_presented: false,
        prepared_chat_consent: None,
        prepared_chat_consent_presentation: PreparedChatConsentPresentation::Unpresented,
        prepared_chat_body_scroll: 0,
        focused: false,
        caret_visible: false,
        thinking_step: None,
        chat_reactions: &[],
        restart_control: None,
        restart_tooltip: None,
        restart_progress: None,
        running_generation: RunningGeneration {
            merges,
            unmoved: merges,
        },
        pointing: false,
        header_panel: false,
        window_control: None,
        window_control_open: false,
        window_control_presented: false,
        maximized: false,
        attention: None,
        waiting_count: 0,
        hovered_attention: false,
        hovered_window_control: None,
        hovered_button: None,
        blocked_try_tooltip: None,
        build_preview_tooltip: false,
        unreviewed_merge_held: false,
        candidate_advisory_details: None,
        worktree_opening: false,
        hovered_worktree_path: false,
        worktree_path_selection: None,
        hovered_transcript_jump: None,
        hovered_transcript_mark: None,
        hovered_transcript_inlay: None,
        code_copy: CodeCopyView {
            hovered: None,
            clipboard: None,
        },
        handover_offered: false,
        question_field: None,
        plan_card: None,
    }
}

/// Synthetic chats with enough text, emphasis and titles to exercise the
/// sidebar, the transcript and the header at once.
pub(super) fn synthetic_chats(store: &ChatStore, count: usize) -> Vec<ChatEntry> {
    (0..count)
        .map(|index| {
            let mut entry = prepared_chat_placeholder_entry(
                store,
                Path::new("/synthetic"),
                "source",
                "request",
                format!("{index:032x}"),
                index as u64,
                ChatAgent::chosen(AgentModel::CodexSol),
                None,
                "Synthetic performance fixture",
            );
            entry.chat = answered(
                &"A repeated conversation line with **bold**, *italic*, `code`, and 🎨.\n\n"
                    .repeat(12),
            );
            entry.chat.custom_name = Some(format!("Chat {index}: investigate redraw performance"));
            entry
        })
        .collect()
}

/// Keep the shared synthetic fixture helpers exercised by ordinary runs as well
/// as the opt-in performance workloads below: `synthetic_mutator_view` defaults
/// every optional modal and quarantine card to closed on an ordinary chat.
#[test]
fn synthetic_mutator_view_defaults_quarantine_surfaces_closed() {
    let (_directory, store) = test_chat_store();
    let chats = synthetic_chats(&store, 2);
    let manager = MergeManagerModel::default();
    let settings = SettingsPanel::default();
    let merges = BTreeSet::new();
    let view = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    assert_eq!(view.chats.len(), 2);
    assert_eq!(view.active_chat, Some(0));
    assert!(view.review_pr.is_none());
    assert!(view.quarantine_card.is_none());
}

/// Isolate the geometry and endpoint work used by a conversation drag. This
/// deliberately excludes hover routing, the event queue, painting and Wayland.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_transcript_selection_hit() {
    let font = test_font();
    let count = 32 * support::scale();
    let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
    for index in 0..count {
        chat.messages.push(test_message(
            Speaker::Agent,
            format!("Message {index}: select **these words** and `code`.\n").repeat(32),
        ));
    }
    let snapshot = |chat: &Chat| test_layout_transcript_scaled(&font, chat, 1920, 1046, 2.0);
    let layout = snapshot(&chat);
    chat.scroll = layout.held_at(layout.total_height / 2);
    let layout = snapshot(&chat);
    let placed = placed_transcript_lines(
        &layout,
        DEFAULT_SIDEBAR_WIDTH,
        1920,
        layout.offset_from_end(chat.scroll),
    );
    let first = placed
        .iter()
        .find(|placed| !placed.line.runs.is_empty())
        .unwrap();
    let last = placed
        .iter()
        .rfind(|placed| !placed.line.runs.is_empty())
        .unwrap();
    chat.selection = Some(LineSelection::begin(TextPosition {
        line: first.index,
        byte: 0,
    }));
    let x = (first.left + 100) as f32;
    let targets = [first.top, last.top];
    let builds = chat.transcript_layout_cache.borrow().builds();
    let mut step = 0;
    support::measure(
        || {
            let layout = snapshot(&chat);
            let placed = placed_transcript_lines(
                &layout,
                DEFAULT_SIDEBAR_WIDTH,
                1920,
                layout.offset_from_end(chat.scroll),
            );
            let at =
                transcript_position_at(&placed, x, targets[step % 2], |inlays, character, size| {
                    message_advance(&font, inlays, character, size)
                })
                .unwrap();
            assert!(at.byte > 0, "the measured endpoint must reach text glyphs");
            step += 1;
            chat.selection.as_mut().unwrap().drag_to(at);
            std::hint::black_box(at.line as u64)
        },
        count,
    );
    assert_eq!(chat.transcript_layout_cache.borrow().builds(), builds);
    assert!(!chat.selection.unwrap().is_empty());
}

/// Scroll a held row up and back through the real frontend's reorder path.
/// The retained roster scales; input dispatch, painting and persistence on
/// release are outside this measurement. No provider or stored chat is used.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_sidebar_drag_scroll() {
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    let count = 256 * support::scale();
    headless.mutator.chats = (0..count)
        .map(|index| {
            let mut entry = prepared_chat_placeholder_entry(
                &headless.mutator.chat_store,
                Path::new("/synthetic"),
                "source",
                "request",
                format!("{index:032x}"),
                index as u64,
                ChatAgent::chosen(AgentModel::CodexSol),
                None,
                "Synthetic drag fixture",
            );
            entry.shared.liveness = SharedLiveness::Dormant;
            entry
        })
        .collect();
    let found: Vec<String> = headless
        .mutator
        .chats
        .iter()
        .map(|entry| entry.identity().to_owned())
        .collect();
    headless.mutator.sidebar_first_visible = 2;
    let pressed = (
        f64::from(SIDEBAR_PADDING + 50),
        f64::from(crate::chat_list_row_top(5, 2, false) + chat_row_height() / 2),
    );
    headless.mutator.begin_chat_row_drag(5, pressed);
    let Some(DragTarget::ChatRow(mut drag)) = headless.mutator.pointer_drag else {
        panic!("the synthetic row was picked up");
    };
    drag.action = ChatDragAction::Reorder;
    headless.mutator.pointer_drag = Some(DragTarget::ChatRow(drag));
    support::measure(
        || {
            assert!(headless.mutator.scroll_carried_chats(-1));
            assert!(matches!(
                headless.mutator.pointer_drag,
                Some(DragTarget::ChatRow(ChatDrag { index: 4, .. }))
            ));
            assert!(headless.mutator.scroll_carried_chats(1));
            assert!(matches!(
                headless.mutator.pointer_drag,
                Some(DragTarget::ChatRow(ChatDrag { index: 5, .. }))
            ));
            std::hint::black_box(headless.mutator.chats.len() as u64)
        },
        count,
    );
    assert_eq!(
        headless
            .mutator
            .chats
            .iter()
            .map(ChatEntry::identity)
            .collect::<Vec<_>>(),
        found.iter().map(String::as_str).collect::<Vec<_>>()
    );
}

/// Offline raster benchmark (`mutator.redraw` / `--ignored --nocapture benchmark_mutator_redraw`)
/// drawing synthetic chats; excludes Wayland scheduling/presentation and makes no wall-time
/// assertion.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_mutator_redraw() {
    let (_directory, store) = test_chat_store();
    let font = test_font();
    let count = 8 * support::scale();
    let chats = synthetic_chats(&store, count);
    let manager = MergeManagerModel::default();
    let settings = SettingsPanel::default();
    let merges = BTreeSet::new();
    let (width, height, scale) = (1920, 1046, 2.0);
    let layout = mutator_frame_layout(width, height, scale).unwrap();
    let mut pixels = vec![0; layout.bytes];
    let view = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    let mut canvas = Canvas::over(&mut pixels, layout.width, layout.height, scale);
    support::measure(
        || {
            render_mutator(&mut canvas, width, height, &font, &view);
            std::hint::black_box(&canvas.pixels);
            canvas.pixels.len() as u64
        },
        count,
    );
    assert!(canvas.pixels.iter().any(|byte| *byte != 0));
}

/// Offline multi-pane raster benchmark (`mutator.panes` / `--ignored --nocapture
/// benchmark_mutator_panes`) scaling selected chats (>=2) side by side with one shared input; no
/// wall-time assertion.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_mutator_panes() {
    let (_directory, store) = test_chat_store();
    let font = test_font();
    let count = support::scale().clamp(2, 64);
    let chats = synthetic_chats(&store, count);
    let manager = MergeManagerModel::default();
    let settings = SettingsPanel::default();
    let merges = BTreeSet::new();
    let (width, height, scale) = (1920, 1046, 2.0);
    let layout = mutator_frame_layout(width, height, scale).unwrap();
    let mut pixels = vec![0; layout.bytes];
    let selected: Vec<usize> = (0..count).collect();
    let (top, bottom) = transcript_band(
        i32::try_from(height).unwrap(),
        crate::content_top(),
        false,
        1,
    );
    let grid = crate::chat_pane_grid(
        Area {
            x: DEFAULT_SIDEBAR_WIDTH,
            y: top,
            width: i32::try_from(width).unwrap() - DEFAULT_SIDEBAR_WIDTH,
            height: bottom - top,
        },
        count,
    );
    let panes = selected
        .iter()
        .zip(&grid.panes)
        .map(|(&chat, &pane)| crate::ChatPaneView {
            chat,
            layout: crate::chat_pane_layout(pane, grid.density, false),
            wants_attention: false,
            thinking: None,
        })
        .collect();
    let broadcast = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
    let mut view = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    view.active_chat = None;
    view.selected_chats = &selected;
    view.multi = Some(crate::MultiChatView {
        density: grid.density,
        panes,
        broadcast: &broadcast,
        busy: false,
        placeholder: "Message all selected chats…".to_owned(),
        handover_offered: false,
        hovered_title: None,
    });
    let mut canvas = Canvas::over(&mut pixels, layout.width, layout.height, scale);
    support::measure(
        || {
            render_mutator(&mut canvas, width, height, &font, &view);
            std::hint::black_box(&canvas.pixels);
            canvas.pixels.len() as u64
        },
        count,
    );
    assert!(canvas.pixels.iter().any(|byte| *byte != 0));
}

/// Measures a steady-state caret-blink frame (full frame plan + painting only changed damage),
/// directly comparable to `benchmark_mutator_redraw`; run release tests with `--ignored --nocapture
/// benchmark_mutator_caret_frame`.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_mutator_caret_frame() {
    let (_directory, store) = test_chat_store();
    let font = test_font();
    let count = 8 * support::scale();
    let chats = synthetic_chats(&store, count);
    let manager = MergeManagerModel::default();
    let settings = SettingsPanel::default();
    let merges = BTreeSet::new();
    let (width, height, scale) = (1920, 1046, 2.0);
    let layout = mutator_frame_layout(width, height, scale).unwrap();
    let mut pixels = vec![0; layout.bytes];
    let dark = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    let mut lit = synthetic_mutator_view(&chats, &settings, &manager, &merges);
    lit.caret_visible = true;

    let mut previous = FramePlan::default();
    {
        let mut canvas = Canvas::over(&mut pixels, layout.width, layout.height, scale);
        render_mutator(&mut canvas, width, height, &font, &dark);
    }
    {
        let mut canvas = Canvas::planning(layout.width, layout.height, scale, &mut previous);
        render_mutator(&mut canvas, width, height, &font, &dark);
    }
    let mut current = FramePlan::default();
    let mut step = 0_u64;
    support::measure(
        || {
            let view = if step.is_multiple_of(2) { &lit } else { &dark };
            {
                let mut canvas = Canvas::planning(layout.width, layout.height, scale, &mut current);
                render_mutator(&mut canvas, width, height, &font, view);
            }
            let damage = current
                .damage_since(&previous)
                .expect("both frames are planned at this window's exact size");
            {
                let mut canvas = Canvas::repainting(
                    &mut pixels,
                    layout.width,
                    layout.height,
                    scale,
                    &current,
                    damage,
                );
                render_mutator(&mut canvas, width, height, &font, view);
                assert!(!canvas.diverged(), "the paint left the plan behind");
            }
            mem::swap(&mut previous, &mut current);
            step += 1;
            damage
                .rects()
                .iter()
                .map(|rect| {
                    u64::try_from(rect.width()).unwrap_or(0)
                        * u64::try_from(rect.height()).unwrap_or(0)
                })
                .sum()
        },
        count,
    );
    assert!(step > 0);
}

fn landed_proposals_snapshot() -> seeddesk_workflow::merge_manager_protocol::ManagerSnapshot {
    let mut snapshot =
        test_manager_snapshot(seeddesk_workflow::merge_manager_protocol::ManagerPhase::Idle);
    snapshot.proposals = (0..24)
        .map(|index| {
            test_proposal(
                &format!("mutator/{index:032x}/chat-{index}"),
                seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed {
                    canonical_oid: "c".repeat(40),
                },
            )
        })
        .collect();
    snapshot
}

fn draw_settled(headless: &mut HeadlessMutator) {
    headless.settle();
    headless.mutator.refresh_hover_marks();
    headless.mutator.draw().expect("draw the window");
    headless.settle();
}

/// Benchmarks per-turn/per-frame attention state and merge-indicator computation against a manager
/// snapshot retaining landed proposals (`mutator.attention` / `--ignored --nocapture
/// benchmark_chat_attention_states`).
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_chat_attention_states() {
    let (_directory, store) = test_chat_store();
    let count = 200 * support::scale();
    let chats = synthetic_chats(&store, count);
    let snapshot = landed_proposals_snapshot();
    let merges = BTreeSet::new();
    let running = RunningGeneration {
        merges: &merges,
        unmoved: &merges,
    };
    support::measure(
        || {
            let states = chats_attention_states(&chats, Some(&snapshot), running, true);
            let program = attention_snapshot(states.iter().copied());
            std::hint::black_box(&program);
            states.len() as u64
        },
        count,
    );
}

/// Benchmarks `mutator.turn-polls` following real invalidations and deadlines (never forcing every
/// primitive per tick) across mostly archived chats where 1/16 coordinates 6 children beside landed
/// proposals.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_turn_chat_polls() {
    use crate::{ChildGateMode, ChildSetting};
    use seeddesk_core::clock::{measured_since, measurement, measurement_cpu, CpuClock};
    type Part<'a> = (&'static str, &'a mut dyn FnMut(&mut HeadlessMutator));
    // The sealed copy keeps only the runner's own variables, so the scale
    // and sampling this workload was asked for are handed over explicitly.
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    let count = (300 * support::scale()).min(4_096);
    for index in 0..count {
        let identity = format!("{index:032x}");
        // Write fixture records directly so per-chat creation diagnostics don't exhaust runner
        // output before scale 16.
        let store = &headless.mutator.chat_store;
        let records = [
            test_created_record(&identity, now_unix_ms()),
            test_user_record(
                Some("user:opening"),
                "Synthetic opening",
                Some(now_unix_ms()),
            ),
        ];
        let mut bytes = Vec::new();
        for record in records {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
        }
        seeddesk_atomic_file::write(store.log_path(&identity), bytes).unwrap();
        let loaded = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        let at = headless.mutator.chats.len();
        headless
            .mutator
            .chats
            .push(shared_entry_from_log(store, loaded));
        let entry = &mut headless.mutator.chats[at];
        if (1..=6).contains(&(index % 16)) {
            let coordinator = format!("{:032x}", index - index % 16);
            entry.chat.child = Some(ChildSetting::new(
                &coordinator,
                ChildGateMode::NoGates,
                false,
            ));
        }
        if index % 16 == 0 {
            entry.shared.landing_wait = Some(crate::landing_wait::LandingWaitWire {
                coordinator: false,
                children: true,
                wake_on: crate::landing_wait::WakeOn::All,
                until: crate::landing_wait::Until::Landed,
                parked: true,
                chats: (1..=6)
                    .map(|child| {
                        crate::landing_wait::WaitedChat::waiting(&format!("{:032x}", index + child))
                    })
                    .collect(),
            });
        }
        if index % 8 != 0 {
            entry.chat.archived = true;
        } else if index % 32 == 0 {
            headless.attach_host(at);
        }
    }
    let snapshot = landed_proposals_snapshot();
    headless.mutator.merge_manager_model.snapshot = Some(std::sync::Arc::new(snapshot));
    headless.settle();
    headless.mutator.readiness.catalog = false;
    headless.mutator.readiness.resync = None;
    headless.mutator.readiness.models = false;
    headless.mutator.readiness.tails = crate::events::store::DirtyChats::default();
    headless.mutator.readiness.sidecars = crate::events::store::DirtyChats::default();
    headless.mutator.readiness.notices = crate::events::store::DirtyChats::default();
    headless.mutator.next_shared_poll = None;
    let turn = |mutator: &mut Mutator| {
        mutator.poll_shared_chats();
        mutator.reconcile_changed_chat_models();
    };
    let mut row = 0;
    let parts: [Part<'_>; 12] = [
        ("poll_shared_chats every turn", &mut |headless| {
            headless.mutator.poll_shared_chats()
        }),
        (
            "poll_shared_chats when paced work is due",
            &mut |headless| {
                headless.mutator.next_shared_poll = Some(seeddesk_core::clock::behaviour());
                headless.mutator.poll_shared_chats()
            },
        ),
        ("follow_waits", &mut |headless| {
            headless.mutator.follow_waits()
        }),
        ("follow_questions", &mut |headless| {
            headless.mutator.follow_questions()
        }),
        ("follow_children", &mut |headless| {
            headless.mutator.follow_children()
        }),
        ("publish_queue_places", &mut |headless| {
            headless.mutator.publish_queue_places()
        }),
        ("sync_broadcast_agent", &mut |headless| {
            headless.mutator.sync_broadcast_agent()
        }),
        ("publish_attention_events", &mut |headless| {
            headless.mutator.publish_attention_events()
        }),
        (
            "sidebar_rows, as hit tests and frames ask",
            &mut |headless| {
                std::hint::black_box(headless.mutator.sidebar_rows());
            },
        ),
        (
            "tree_spends, as every sidebar frame asks",
            &mut |headless| {
                std::hint::black_box(tree_spends(&headless.mutator.chats));
            },
        ),
        (
            "chat_attention_states, as every frame asks",
            &mut |headless| {
                std::hint::black_box(headless.mutator.chat_attention_states());
            },
        ),
        ("pointer motion over the sidebar", &mut |headless| {
            row += 1;
            headless.point_at((80.0, 160.0 + f64::from(row % 8) * 40.0));
        }),
    ];
    for _ in 0..16 {
        turn(&mut headless.mutator);
    }
    for (name, part) in parts {
        let calls = 64;
        let cpu = measurement_cpu(CpuClock::Thread);
        let start = measurement();
        for _ in 0..calls {
            part(&mut headless);
        }
        let wall = measured_since(start);
        let cpu = measurement_cpu(CpuClock::Thread)
            .zip(cpu)
            .map(|(after, before)| after.saturating_sub(before));
        eprintln!(
            "turn chat polls over {count} chats: {name}: {:.3} ms wall, {} ms thread CPU per call",
            wall.as_secs_f64() * 1000.0 / f64::from(calls),
            cpu.map_or("unknown".to_owned(), |cpu| format!(
                "{:.3}",
                cpu.as_secs_f64() * 1000.0 / f64::from(calls)
            )),
        );
    }
    headless.dispatch_notifications();
    headless.mutator.readiness.catalog = false;
    headless.mutator.readiness.resync = None;
    headless.mutator.readiness.models = false;
    headless.mutator.readiness.tails = crate::events::store::DirtyChats::default();
    headless.mutator.readiness.sidecars = crate::events::store::DirtyChats::default();
    headless.mutator.next_shared_poll = None;
    support::measure(
        || {
            turn(&mut headless.mutator);
            headless.mutator.chats.len() as u64
        },
        count,
    );
}

/// Benchmarks `mutator.ui-turn-polls` across `host_poll`, `shared_chat_poll`, `storage_poll`, and
/// `workspace_manager_poll` over mixed archived/active/animated chats, reporting isolated,
/// presentation-invalidated, and post-model-change slice costs.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_ui_turn_polls() {
    use crate::frontend::headless::HeadlessMutator;
    use crate::{ChildGateMode, ChildSetting};
    use seeddesk_core::clock::{measured_since, measurement, measurement_cpu, CpuClock};
    type Part<'a> = (&'static str, &'a mut dyn FnMut(&mut HeadlessMutator));
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    let count = (300 * support::scale()).min(4_096);
    for index in 0..count {
        let identity = format!("{index:032x}");
        let store = &headless.mutator.chat_store;
        let records = [
            test_created_record(&identity, now_unix_ms()),
            TranscriptRecord::User {
                item: Some("user:opening".into()),
                text: "Synthetic opening".into(),
                at_unix_ms: Some(now_unix_ms()),
            },
        ];
        let mut bytes = Vec::new();
        for record in records {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
        }
        seeddesk_atomic_file::write(store.log_path(&identity), bytes).unwrap();
        let loaded = open_chat_log(&store.log_path(&identity)).unwrap().unwrap();
        let at = headless.mutator.chats.len();
        headless
            .mutator
            .chats
            .push(shared_entry_from_log(store, loaded));
        let entry = &mut headless.mutator.chats[at];
        if (1..=6).contains(&(index % 16)) {
            let coordinator = format!("{:032x}", index - index % 16);
            entry.chat.child = Some(ChildSetting::new(
                &coordinator,
                ChildGateMode::NoGates,
                false,
            ));
        }
        if index % 8 != 0 {
            entry.chat.archived = true;
            if index % 64 == 1 {
                entry.chat.keep_worktree = true;
                entry.shared.workspace_present = true;
            } else {
                entry.shared.workspace_present = false;
            }
            entry.shared.liveness = SharedLiveness::Dormant;
            entry.shared.storage.stop_refreshing();
            entry.chat.trim_retained_transcript_to(1, 0);
            entry.chat.release_inactive_projection();
            entry.shared.settled_workspace_cleanup = Some(WorkspaceCleanupInputs::of(entry));
        } else {
            entry.shared.workspace_present = false;
            entry.shared.storage.stop_refreshing();
            if index % 32 == 0 {
                headless.attach_host(at);
            }
        }
    }
    headless.focus();
    headless.mutator.active_chat = Some(0);
    headless.mutator.chats[0].chat.status = ChatStatus::Streaming;
    let mut snapshot =
        test_manager_snapshot(seeddesk_workflow::merge_manager_protocol::ManagerPhase::Idle);
    snapshot.proposals = (0..24)
        .map(|index| {
            test_proposal(
                &format!("mutator/{index:032x}/chat-{index}"),
                seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed {
                    canonical_oid: "c".repeat(40),
                },
            )
        })
        .collect();
    headless.mutator.merge_manager_model.snapshot = Some(std::sync::Arc::new(snapshot));
    headless.settle();
    let far = seeddesk_core::clock::behaviour() + Duration::from_secs(3600);
    headless.mutator.readiness.catalog = false;
    headless.mutator.readiness.resync = None;
    headless.mutator.readiness.models = false;
    headless.mutator.readiness.manager = false;
    headless.mutator.readiness.retries = false;
    headless.mutator.readiness.hunt = false;
    headless.mutator.readiness.storage_dirty = false;
    headless.mutator.readiness.tails = crate::events::store::DirtyChats::default();
    headless.mutator.readiness.sidecars = crate::events::store::DirtyChats::default();
    headless.mutator.readiness.notices = crate::events::store::DirtyChats::default();
    headless.mutator.next_shared_poll = None;
    headless.mutator.next_workspace_refresh = far;
    headless.mutator.next_gate_progress_refresh = far;
    headless.mutator.next_test_jobs_refresh = far;
    headless.mutator.workers.restart_probe.next_check = far;
    headless.mutator.workers.active_generation.next_check = far;
    headless.mutator.workers.workspace_space.stop();
    headless.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
    headless.mutator.animate_thinking();
    headless.mutator.settle_attention_if_changed(true);
    headless.mutator.frames.clear();
    let timeout_ms = headless
        .mutator
        .next_dispatch_timeout()
        .map_or(-1.0, |d| d.as_secs_f64() * 1000.0);
    eprintln!(
        "ui turn polls over {count} chats ({} maintained): idle next_dispatch_timeout={timeout_ms:.3} ms",
        headless.mutator.chats.maintenance_indices().len(),
    );
    let parts: [Part<'_>; 6] = [
        ("host_poll (idle)", &mut |headless| {
            headless.mutator.run_host_poll()
        }),
        ("shared_chat_poll (idle)", &mut |headless| {
            headless.mutator.run_shared_chat_poll()
        }),
        ("shared_chat_poll (after blink_caret)", &mut |headless| {
            let shown = crate::ui::paint::caret_is_visible(seeddesk_core::clock::behaviour_since(
                headless.mutator.caret_origin,
            ));
            headless.mutator.caret_shown = !shown;
            headless.mutator.blink_caret();
            headless.mutator.run_shared_chat_poll();
        }),
        ("storage_poll (idle)", &mut |headless| {
            headless.mutator.run_storage_poll()
        }),
        ("workspace_manager_poll (idle)", &mut |headless| {
            headless.mutator.run_workspace_manager_poll()
        }),
        (
            "workspace_manager_poll (models_changed sweep)",
            &mut |headless| {
                headless.mutator.readiness.manager = true;
                for _ in 0..64 {
                    headless.mutator.run_workspace_manager_poll();
                    if !headless.mutator.readiness.manager {
                        break;
                    }
                }
            },
        ),
    ];
    for (name, part) in parts {
        let calls = 64;
        let cpu = measurement_cpu(CpuClock::Thread);
        let start = measurement();
        for _ in 0..calls {
            part(&mut headless);
        }
        let wall = measured_since(start);
        let cpu = measurement_cpu(CpuClock::Thread)
            .zip(cpu)
            .map(|(after, before)| after.saturating_sub(before));
        eprintln!(
            "ui turn polls over {count} chats: {name}: {:.3} ms wall, {} ms thread CPU per call",
            wall.as_secs_f64() * 1000.0 / f64::from(calls),
            cpu.map_or("unknown".to_owned(), |cpu| format!(
                "{:.3}",
                cpu.as_secs_f64() * 1000.0 / f64::from(calls)
            )),
        );
    }
    headless.mutator.readiness.manager = false;
    headless.mutator.readiness.models = false;
    headless.mutator.readiness.retries = false;
    headless.mutator.next_shared_poll = None;
    headless.mutator.settle_attention_if_changed(true);
    let turn_polls = |mutator: &mut Mutator| {
        mutator.run_host_poll();
        mutator.run_shared_chat_poll();
        mutator.run_storage_poll();
        mutator.run_workspace_manager_poll();
    };
    for _ in 0..16 {
        turn_polls(&mut headless.mutator);
    }
    support::measure(
        || {
            turn_polls(&mut headless.mutator);
            headless.mutator.chats.len() as u64
        },
        count,
    );
}

/// Benchmarks startup `mutator.catalog-load` until all chats are listed (printing in-use listing
/// latency separately); each log exceeds discovery read size to match real history.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_catalog_load() {
    use seeddesk_core::clock::{measured_since, measurement};
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    let headless = HeadlessMutator::open();
    let count = (256 * support::scale()).min(16_384);
    let store = headless.mutator.chat_store.clone();
    let mut in_use = 0;
    for index in 0..count {
        let identity = format!("{index:032x}");
        let mut records = vec![
            test_created_record(&identity, now_unix_ms()),
            test_user_record(
                Some("user:opening"),
                format!("Synthetic opening {index}: {}", "investigate ".repeat(160)),
                Some(now_unix_ms()),
            ),
        ];
        records.extend((0..24).map(|turn| TranscriptRecord::System {
            text: format!("{turn}:{}", "history ".repeat(512)),
            at_unix_ms: None,
        }));
        let mut bytes = Vec::new();
        for record in records {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
        }
        seeddesk_atomic_file::write(store.log_path(&identity), bytes).unwrap();
        // One chat in thirty-two is in use, about what a long-lived
        // repository keeps; the rest are archived, with nothing to clean.
        if index % 32 == 0 {
            in_use += 1;
        } else {
            seeddesk_atomic_file::write(store.archived_path(&identity), "").unwrap();
        }
    }
    let mut window = Some(headless);
    let mut reported = false;
    support::measure(
        || {
            let mut opened = window.take().expect("the window between samples").reopen();
            opened.clock().measure_real_time();
            let started = measurement();
            let mut in_use_listed = None;
            while opened.mutator.chats.len() < count
                || opened.mutator.readiness.catalog
                || opened
                    .mutator
                    .workers
                    .chat_store_observation_pending
                    .is_some()
            {
                opened.mutator.poll_shared_chats();
                opened.mutator.reconcile_changed_chat_models();
                if in_use_listed.is_none()
                    && opened
                        .mutator
                        .chats
                        .iter()
                        .filter(|entry| !entry.chat.archived)
                        .count()
                        >= in_use
                {
                    in_use_listed = Some(measured_since(started));
                }
            }
            if !std::mem::replace(&mut reported, true) {
                eprintln!(
                    "catalog load over {count} chats: {in_use} in use listed after {:.1} ms, all after {:.1} ms",
                    in_use_listed.unwrap_or_default().as_secs_f64() * 1000.0,
                    measured_since(started).as_secs_f64() * 1000.0
                );
            }
            let listed = opened.mutator.chats.len() as u64;
            window = Some(opened);
            listed
        },
        count,
    );
}

/// Benchmarks printable-key + backspace dispatch with a long-lived roster (excluding polling,
/// painting, and persistence), reporting memory-accounting, caret-layout, and model-invalidation
/// costs separately.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_mutator_typing() {
    use seeddesk_core::clock::{measured_since, measurement};
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    let count = 300 * support::scale();
    headless.mutator.chats = synthetic_chats(&headless.mutator.chat_store, count).into();
    headless.mutator.active_chat = Some(0);
    headless.mutator.picker = None;
    headless.mutator.keyboard_focus = true;
    let mutator = &mut headless.mutator;
    for name in [
        "draft accounting",
        "UI accounting",
        "UI reclamation",
        "caret layout",
        "model invalidation",
    ] {
        let start = measurement();
        for _ in 0..32 {
            match name {
                "draft accounting" => {
                    std::hint::black_box(mutator.retained_draft_projection_bytes());
                }
                "UI accounting" => {
                    std::hint::black_box(mutator.retained_ui_projection_bytes());
                }
                "UI reclamation" => mutator.enforce_ui_projection_budget(Some(0)),
                "model invalidation" => mutator.models_changed(),
                _ => mutator.restart_caret(),
            }
        }
        eprintln!(
            "typing over {count} chats: {name}: {:.3} ms per call",
            measured_since(start).as_secs_f64() * 1000.0 / 32.0
        );
    }
    let retry = seeddesk_core::clock::behaviour() + Duration::from_secs(60);
    for entry in &mut mutator.chats[1..] {
        entry.chat.archived = true;
        mutator
            .readiness
            .cleanup_retry
            .insert(entry.identity().to_owned(), retry);
    }
    let start = measurement();
    for _ in 0..32 {
        mutator.models_changed();
    }
    eprintln!(
        "typing over {count} chats: model invalidation with {} archived cleanup retries: {:.3} ms per call",
        mutator.readiness.cleanup_retry.len(),
        measured_since(start).as_secs_f64() * 1000.0 / 32.0
    );
    support::measure(
        || {
            mutator.handle_key(key(Keysym::x, Some("x")));
            assert_eq!(mutator.chats[0].chat.input.text(), "x");
            mutator.handle_key(key(Keysym::BackSpace, None));
            assert!(mutator.chats[0].chat.input.text().is_empty());
            2
        },
        count,
    );
    assert_eq!(mutator.readiness.cleanup_retry.len(), count - 1);
}

/// Reproduces an up-to-1-minute paint stall (`mutator.coordinator-plan` /
/// `benchmark_coordinator_plan_hit_test`, scale 8 = 2,400 chats) for a coordinator with a
/// 46-item/5-section plan bound to 37 children each keeping its own plan.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_coordinator_plan_hit_test() {
    use crate::ChildGateMode;
    use seeddesk_core::clock::{measured_since, measurement, measurement_cpu, CpuClock};
    use serde_json::json;
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    const CHILDREN: usize = 37;
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    let count = 300 * support::scale();
    let archived = count.saturating_sub(CHILDREN + 1);
    // Storing thousands of chats would print more than the runner keeps.
    let quiet = crate::QuietDiagnostics::begin();
    for index in 0..archived {
        let at = headless.store_started_chat(&format!("{index:032x}"), "Synthetic opening");
        headless.mutator.chats[at].chat.archived = index % 8 != 0;
    }
    let coordinator = format!("{:032x}", 0xc000_0000_u64);
    let children = (0..CHILDREN)
        .map(|child| format!("{:032x}", 0xc000_0001_u64 + child as u64))
        .collect::<Vec<_>>();
    let coordinator_at = headless.store_started_chat(&coordinator, "Coordinate the waves.");
    headless.attach_host(coordinator_at);
    for (number, child) in children.iter().enumerate() {
        seed_child(
            &headless.mutator.chat_store,
            child,
            &coordinator,
            ChildGateMode::Mandatory,
            false,
        );
        let at = headless.store_started_chat(child, "Build one part of the wave.");
        // Two of the children were archived before they reported; the rest
        // are running.
        if number < CHILDREN - 2 {
            headless.attach_host(at);
        } else {
            headless.mutator.chats[at].chat.archived = true;
        }
        write_benchmark_plan(
            &headless,
            child,
            json!({"sections": [{"title": "Part", "items": [
                {"title": "Read the opening", "status": "done"},
                {"title": "Map the code", "status": "done"},
                {"title": "Write the change", "status": "doing"},
                {"title": "Write the test"},
                {"title": "Run the Flake Gate"},
                {"title": "Report"}
            ]}]}),
            &[],
        );
    }
    let bound = |range: std::ops::Range<usize>| {
        range
            .map(|child| json!({"title": format!("Part {child} of the wave"), "child": children[child]}))
            .collect::<Vec<_>>()
    };
    let unbound = |title: &str, items: usize, status: &str| {
        (0..items)
            .map(|item| json!({"title": format!("{title} {item}"), "status": status}))
            .collect::<Vec<_>>()
    };
    write_benchmark_plan(
        &headless,
        &coordinator,
        json!({
            "title": "Coordinate the waves",
            "sections": [
                {"title": "Research", "items": unbound("Read", 3, "done")},
                {"title": "Wave 1", "kind": "wave", "items": bound(0..12)},
                {"title": "Wave 2", "kind": "wave", "items": bound(12..24)},
                {"title": "Wave 3", "kind": "wave", "items": bound(24..CHILDREN)},
                {"title": "Review", "items": unbound("Review", 6, "todo")}
            ]
        }),
        &children,
    );
    headless.observe_store();
    drop(quiet);
    let coordinator_at = headless.chat_index_of(&coordinator);
    headless.mutator.select_chat(coordinator_at);
    let card = headless
        .mutator
        .plan_card()
        .expect("the coordinator shows its plan");
    assert_eq!(card.summary.total, 46, "{:?}", card.summary);
    headless.draw();
    let width = f64::from(headless.mutator.width);
    let height = f64::from(headless.mutator.height);
    let sidebar = (80.0, height * 0.6);
    let conversation = (
        f64::from(headless.mutator.sidebar_width)
            + (width - f64::from(headless.mutator.sidebar_width)) / 2.0,
        height * 0.7,
    );
    let report = |name: &str,
                  calls: u32,
                  part: &mut dyn FnMut(&mut HeadlessMutator) -> std::time::Duration,
                  headless: &mut HeadlessMutator| {
        let cpu = measurement_cpu(CpuClock::Thread);
        let mut timed = std::time::Duration::ZERO;
        for _ in 0..calls {
            timed += part(headless);
        }
        let cpu = measurement_cpu(CpuClock::Thread)
            .zip(cpu)
            .map(|(after, before)| after.saturating_sub(before));
        eprintln!(
            "coordinator plan over {count} chats: {name}: {:.3} ms wall per call, {} ms thread CPU per call with its setup",
            timed.as_secs_f64() * 1000.0 / f64::from(calls),
            cpu.map_or("unknown".to_owned(), |cpu| format!(
                "{:.3}",
                cpu.as_secs_f64() * 1000.0 / f64::from(calls)
            )),
        );
    };
    let timed = |work: &mut dyn FnMut()| {
        let start = measurement();
        work();
        measured_since(start)
    };
    report(
        "plan_card, built once",
        16,
        &mut |headless| {
            timed(&mut || {
                std::hint::black_box(headless.mutator.plan_card());
            })
        },
        &mut headless,
    );
    report(
        "click_target over the sidebar",
        16,
        &mut |headless| {
            timed(&mut || {
                std::hint::black_box(headless.mutator.click_target(sidebar));
            })
        },
        &mut headless,
    );
    report(
        "click_target over the conversation",
        16,
        &mut |headless| {
            timed(&mut || {
                std::hint::black_box(headless.mutator.click_target(conversation));
            })
        },
        &mut headless,
    );
    let mut row = 0;
    report(
        "pointer motion over the sidebar",
        16,
        &mut |headless| {
            row += 1;
            let at = (sidebar.0, sidebar.1 + f64::from(row % 8) * 40.0);
            timed(&mut || headless.point_at(at))
        },
        &mut headless,
    );
    report(
        "draw, one whole frame",
        16,
        &mut |headless| {
            headless.mutator.frames.invalidate();
            headless.settle();
            assert!(headless
                .mutator
                .frames
                .should_draw(!headless.mutator.first_configure));
            headless.mutator.refresh_hover_marks();
            let spent = timed(&mut || headless.mutator.draw().expect("draw the window"));
            headless.settle();
            spent
        },
        &mut headless,
    );
    support::measure(
        || {
            std::hint::black_box(headless.mutator.click_target(sidebar));
            headless.mutator.chats.len() as u64
        },
        count,
    );
}

fn write_benchmark_plan(
    headless: &HeadlessMutator,
    chat: &str,
    arguments: serde_json::Value,
    children: &[String],
) {
    let refs = children.iter().map(String::as_str).collect::<Vec<_>>();
    write_test_plan(headless, chat, arguments, &refs);
}

/// Reproduces a few-FPS regression (`mutator.long-coordinator` /
/// `benchmark_long_running_coordinator`, scale 16 ≈ 4,800 chats) for a 1,000-message coordinator
/// with 163 plan items in 9 sections and 40 active children.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_long_running_coordinator() {
    use crate::ChildGateMode;
    use seeddesk_core::clock::{measured_since, measurement};
    use serde_json::json;
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    const CHILDREN: usize = 40;
    const MESSAGES: usize = 1_000;
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    headless.resize(1920, 1046);
    let count = 300 * support::scale();
    let archived = count.saturating_sub(CHILDREN + 1);
    let quiet = crate::QuietDiagnostics::begin();
    for index in 0..archived {
        let at = headless.store_started_chat(&format!("{index:032x}"), "Synthetic opening");
        headless.mutator.chats[at].chat.archived = index % 64 != 0;
    }
    let coordinator = format!("{:032x}", 0xd000_0000_u64);
    let children = (0..CHILDREN)
        .map(|child| format!("{:032x}", 0xd000_0001_u64 + child as u64))
        .collect::<Vec<_>>();
    let coordinator_at = headless.store_started_chat(&coordinator, "Scan the whole codebase.");
    headless.attach_host(coordinator_at);
    for child in &children {
        seed_child(
            &headless.mutator.chat_store,
            child,
            &coordinator,
            ChildGateMode::Mandatory,
            false,
        );
        let at = headless.store_started_chat(child, "Scan one area.");
        headless.attach_host(at);
        headless.mutator.chats[at].chat.live_subordinate_agents = 1;
        write_benchmark_plan(
            &headless,
            child,
            json!({"sections": [{"title": "Area", "items": [
                {"title": "Read the area", "status": "done"},
                {"title": "List candidate findings", "status": "doing"},
                {"title": "Merge duplicates"},
                {"title": "Report"}
            ]}]}),
            &[],
        );
    }
    let bound = |range: std::ops::Range<usize>| {
        range
            .map(|child| json!({"title": format!("Area {child}"), "child": children[child]}))
            .collect::<Vec<_>>()
    };
    // Four long sections, two finished, one under way and one waiting, each
    // item after the first needing the one before it.
    let chained = |letter: char, title: &str, done: usize| {
        (0..27)
            .map(|item| {
                let mut entry = json!({"title": format!("{title} {item}")});
                if item < done {
                    entry["status"] = json!("done");
                } else if item == done {
                    entry["status"] = json!("doing");
                }
                if item > 0 {
                    entry["depends_on"] = json!([format!("{letter}{item}")]);
                }
                entry
            })
            .collect::<Vec<_>>()
    };
    let research = (0..15)
        .map(|item| json!({"title": format!("Read {item}"), "status": "done"}))
        .collect::<Vec<_>>();
    write_benchmark_plan(
        &headless,
        &coordinator,
        json!({
            "title": "Scan the whole codebase",
            "sections": [
                {"title": "Research", "items": research},
                {"title": "Wave 1", "kind": "wave", "items": bound(0..10)},
                {"title": "Wave 2", "kind": "wave", "items": bound(10..20)},
                {"title": "Wave 3", "kind": "wave", "items": bound(20..30)},
                {"title": "Wave 4", "kind": "wave", "items": bound(30..40)},
                {"title": "Merge", "items": chained('F', "Merge", 27)},
                {"title": "Group", "items": chained('G', "Group", 27)},
                {"title": "Verify", "items": chained('H', "Verify", 9)},
                {"title": "Report", "items": chained('I', "Report", 0)}
            ]
        }),
        &children,
    );
    headless.observe_store();
    drop(quiet);
    let coordinator_at = headless.chat_index_of(&coordinator);
    {
        let entry = &mut headless.mutator.chats[coordinator_at];
        entry.chat.live_subordinate_agents = 2;
        for index in 0..MESSAGES {
            entry.chat.messages.push(test_message(
                if index % 4 == 0 {
                    Speaker::User
                } else {
                    Speaker::Agent
                },
                format!(
                    "Wave {index}: **{} findings** so far, `{}` merged.\n\n- one\n- two\n",
                    index * 3,
                    index
                ),
            ));
        }
        entry.chat.invalidate_geometry();
    }
    headless.mutator.select_chat(coordinator_at);
    let card = headless
        .mutator
        .plan_card()
        .expect("the coordinator shows its plan");
    assert_eq!(card.summary.total, 163, "{:?}", card.summary);
    let draw = |headless: &mut HeadlessMutator| {
        headless.mutator.frames.invalidate();
        headless.settle();
        headless.mutator.refresh_hover_marks();
        let start = measurement();
        headless.mutator.draw().expect("draw the window");
        let spent = measured_since(start);
        headless.settle();
        spent
    };
    draw(&mut headless);
    let builds = |headless: &HeadlessMutator| headless.mutator.plan_card_hold.builds.get();
    let report = |name: &str,
                  calls: u32,
                  mut part: Box<dyn FnMut(&mut HeadlessMutator) -> String + '_>,
                  headless: &mut HeadlessMutator| {
        let before = builds(headless);
        let start = measurement();
        let mut said = String::new();
        for _ in 0..calls {
            said = part(headless);
        }
        let spent = measured_since(start);
        eprintln!(
            "long-running coordinator over {count} chats: {name}: {:.3} ms per call, {:.1} plan cards built per call{said}",
            spent.as_secs_f64() * 1000.0 / f64::from(calls),
            (builds(headless) - before) as f64 / f64::from(calls),
        );
    };
    report(
        "plan_card, built once",
        16,
        Box::new(|headless| {
            std::hint::black_box(headless.mutator.plan_card());
            String::new()
        }),
        &mut headless,
    );
    report(
        "screen reader description of the window",
        4,
        Box::new(|headless| {
            let inventory = headless.mutator.window_inventory();
            format!(", {} controls", inventory.controls.len())
        }),
        &mut headless,
    );
    report(
        "draw, one whole frame",
        8,
        Box::new(|headless| {
            draw(headless);
            String::new()
        }),
        &mut headless,
    );
    let step = crate::ui::paint::THINKING_CYCLE / crate::ui::paint::THINKING_CYCLE_STEPS as u32;
    let thinking = |name: &str, headless: &mut HeadlessMutator| {
        draw(headless);
        let mut asked = 0;
        let mut spent = std::time::Duration::ZERO;
        for _ in 0..16 {
            headless.mutator.thinking_origin -= step;
            headless.mutator.animate_thinking();
            if headless.mutator.frames.is_dirty() {
                asked += 1;
                headless.mutator.refresh_hover_marks();
                let start = measurement();
                headless.mutator.draw().expect("draw the window");
                spent += measured_since(start);
                headless.settle();
            }
        }
        eprintln!(
            "long-running coordinator over {count} chats: thinking step, {name}: {asked} of 16 steps drew a frame, {:.3} ms per step",
            spent.as_secs_f64() * 1000.0 / 16.0,
        );
    };
    thinking("newest message in view", &mut headless);
    {
        let chat = &mut headless.mutator.chats[coordinator_at].chat;
        chat.scroll = TranscriptScroll::Held {
            message: 0,
            pixels: 0,
        };
    }
    thinking("scrolled to the opening", &mut headless);
    headless.mutator.chats[coordinator_at].chat.scroll = TranscriptScroll::Newest;
    draw(&mut headless);
    report(
        "attention, observed once",
        64,
        Box::new(|headless| {
            headless.mutator.settle_attention();
            String::new()
        }),
        &mut headless,
    );
    report(
        "graphics card scene, one whole frame",
        8,
        Box::new(|headless| {
            let layout = mutator_frame_layout(
                headless.mutator.width,
                headless.mutator.height,
                headless.mutator.scale,
            )
            .unwrap();
            let mut scene = crate::ui::paint::gpu_scene::Scene::default();
            let mut canvas = Canvas::gpu(
                layout.width,
                layout.height,
                headless.mutator.scale,
                &mut scene,
            );
            headless
                .mutator
                .paint_frame_calls(&mut canvas, now_unix_ms());
            format!(", {} commands", scene.commands.len())
        }),
        &mut headless,
    );
    report(
        "attention sign, read once",
        64,
        Box::new(|headless| {
            std::hint::black_box(headless.mutator.attention_sign());
            format!(
                ", {} chats maintained",
                headless.mutator.chats.maintenance_indices().len()
            )
        }),
        &mut headless,
    );
    report(
        "attention, a turn that changed nothing",
        64,
        Box::new(|headless| {
            headless.mutator.settle_attention_if_changed(false);
            String::new()
        }),
        &mut headless,
    );
    let layout = mutator_frame_layout(
        headless.mutator.width,
        headless.mutator.height,
        headless.mutator.scale,
    )
    .unwrap();
    let mut kept = crate::ui::paint::gpu_scene::Scene::default();
    {
        let mut canvas = Canvas::gpu(
            layout.width,
            layout.height,
            headless.mutator.scale,
            &mut kept,
        );
        headless
            .mutator
            .paint_frame_calls(&mut canvas, now_unix_ms());
    }
    assert_eq!(
        kept.thinking.len(),
        1,
        "the frame draws the thinking indicator once"
    );
    let mut next = 0;
    report(
        "graphics card scene, one thinking step drawn into the kept scene",
        64,
        Box::new(|headless| {
            next += 1;
            assert!(kept.restep_thinking(
                layout.width,
                layout.height,
                headless.mutator.scale,
                next
            ));
            String::new()
        }),
        &mut headless,
    );
    support::measure(
        || {
            std::hint::black_box(headless.mutator.window_inventory());
            headless.mutator.chats.len() as u64
        },
        count,
    );
}

/// Reproduces a 2s wishlist Create chat stall (`mutator.wishlist-create` /
/// `benchmark_wishlist_create_chat`, scale 12 ≈ 4,100 chats), separating UI presentation latency
/// from full-store/Git filesystem-worker save time.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_wishlist_create_chat() {
    use crate::frontend::headless::HeadlessMutator;
    use crate::harness_wishlist::{Entry, Source, WishlistStore};
    use seeddesk_core::clock::{measured_since, measurement};
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_in(temporary, repository.clone());
    headless.clock().measure_real_time();
    let count = 300 * support::scale();
    for index in 0..count {
        let identity = format!("{index:032x}");
        let at = headless.store_started_chat(&identity, "Synthetic opening");
        if index % 8 != 0 {
            headless
                .mutator
                .chat_store
                .write_chat_archived(&identity, true)
                .expect("archive the synthetic chat");
            headless.mutator.chats[at].chat.archived = true;
        }
    }
    // Every creation spends an entry, and the measurement takes one more
    // creation than it has samples to calibrate on.
    let entries = (0..support::setting("SEEDDESK_PERF_SAMPLES", 31, 200) + 8)
        .map(|number| Entry {
            id: format!("{:032x}", 0xe000_0000_u64 + number as u64),
            title: format!("Synthetic harness gap {number}"),
            problem: "A task met this gap in the harness.".to_owned(),
            improvement: "Close the gap so the next task can check instead of read.".to_owned(),
            benefit: "The task would have been verified by a test.".to_owned(),
            creator: "a".repeat(32),
            creator_source: Source::Chat,
            created_unix_ms: 1_760_000_000_000 + number as u64 * 86_400_000,
            endorsements: Vec::new(),
            objections: Vec::new(),
            comments: Vec::new(),
            preparation: None,
        })
        .collect::<Vec<_>>();
    WishlistStore::open(&headless.mutator.chat_store.shared_state_directory)
        .and_then(|store| store.replace_for_test(&entries))
        .expect("seed the wishlist");
    headless.settle_filesystem();
    let store = headless.mutator.chat_store.clone();
    let report = |name: &str, part: &mut dyn FnMut()| {
        let calls = 8;
        let start = measurement();
        for _ in 0..calls {
            part();
        }
        eprintln!(
            "wishlist create over {count} chats: {name}: {:.3} ms wall per call",
            measured_since(start).as_secs_f64() * 1000.0 / f64::from(calls),
        );
    };
    report("canonical_base", &mut || {
        std::hint::black_box(ChatWorkspace::canonical_base(&repository).unwrap());
    });
    report("select_worktree_storage_directory", &mut || {
        std::hint::black_box(crate::select_worktree_storage_directory(&repository).unwrap());
    });
    report("recover_chat_publication_intents", &mut || {
        store.recover_chat_publication_intents().unwrap();
    });
    report("wishlist entries read", &mut || {
        std::hint::black_box(
            WishlistStore::open(&store.shared_state_directory)
                .and_then(|wishlist| wishlist.entries())
                .unwrap(),
        );
    });
    let agent = crate::PickerChoice::ALL[0].agent();
    let mut next = entries.iter();
    let mut slowest_opening = std::time::Duration::ZERO;
    let mut create = |headless: &mut HeadlessMutator| {
        let entry = next.next().expect("an entry no creation has spent");
        headless.mutator.open_wishlist_entry(&entry.id);
        headless.settle_filesystem();
        let start = measurement();
        headless
            .mutator
            .create_wishlist_chat(&entry.id, agent, None);
        let opened = measured_since(start);
        let active = headless
            .mutator
            .active_chat
            .map(|index| &headless.mutator.chats[index].chat);
        assert!(
            active.is_some_and(|chat| !chat.prepared.is_empty())
                && headless.mutator.wishlist.is_none(),
            "the press opens the chat with its opening"
        );
        slowest_opening = slowest_opening.max(opened);
        headless.settle_filesystem();
        let saved = measured_since(start);
        assert!(
            headless
                .mutator
                .active_chat
                .is_some_and(|index| !headless.mutator.chats[index].shared.liveness.is_settling()),
            "the saved chat stands open"
        );
        saved
    };
    let first = create(&mut headless);
    eprintln!(
        "wishlist create over {count} chats: first whole save: {:.3} ms wall",
        first.as_secs_f64() * 1000.0
    );
    support::measure(
        || {
            create(&mut headless);
            headless.mutator.chats.len() as u64
        },
        count,
    );
    eprintln!(
        "wishlist create over {count} chats: slowest opening: {:.3} ms wall",
        slowest_opening.as_secs_f64() * 1000.0
    );
}

/// Reproduces near-1s accessibility stalls and scroll stutter (`mutator.test-jobs-running` /
/// `benchmark_test_jobs_running_page`, scale 16 ≈ 4,800 chats) with a 60-job active gate placed
/// last so full scans hit worst case.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_test_jobs_running_page() {
    use crate::frontend::headless::HeadlessMutator;
    use seeddesk_core::clock::{measured_since, measurement};
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    const JOBS: usize = 60;
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    headless.resize(1920, 1046);
    let count = 300 * support::scale();
    let quiet = crate::QuietDiagnostics::begin();
    for index in 0..count {
        let at = headless.store_started_chat(&format!("{index:032x}"), "Synthetic opening");
        headless.mutator.chats[at].chat.archived = index % 64 != 0;
    }
    headless.store_started_chat(crate::TEST_JOBS_FIXTURE_CHAT, "Add a Test Jobs overview");
    headless.observe_store();
    drop(quiet);
    headless.mutator.open_test_jobs();
    // No reading of this host's scheduler replaces the synthetic one.
    headless.mutator.next_test_jobs_refresh =
        seeddesk_core::clock::behaviour() + Duration::from_secs(24 * 3600);
    let mut panel = crate::test_jobs_with_chat_runs(crate::test_jobs_fixture(), JOBS);
    panel.tab = crate::TestJobsTab::Running;
    *headless.mutator.test_jobs = Some(panel);
    headless.mutator.frames.invalidate();
    draw_settled(&mut headless);
    let builds = |headless: &HeadlessMutator| headless.mutator.test_jobs_layout_cache.builds.get();
    let report = |name: &str,
                  calls: u32,
                  mut part: Box<dyn FnMut(&mut HeadlessMutator) -> String + '_>,
                  headless: &mut HeadlessMutator| {
        let before = builds(headless);
        let start = measurement();
        let mut said = String::new();
        for _ in 0..calls {
            said = part(headless);
        }
        let spent = measured_since(start);
        eprintln!(
            "Test Jobs Running page over {count} chats: {name}: {:.3} ms per call, {:.1} layouts built per call{said}",
            spent.as_secs_f64() * 1000.0 / f64::from(calls),
            (builds(headless) - before) as f64 / f64::from(calls),
        );
    };
    report(
        "layout, made afresh",
        16,
        Box::new(|headless| {
            headless.mutator.frames.invalidate();
            std::hint::black_box(headless.mutator.test_jobs_layout());
            String::new()
        }),
        &mut headless,
    );
    report(
        "screen reader description of the window",
        4,
        Box::new(|headless| {
            let inventory = headless.mutator.window_inventory();
            format!(", {} controls", inventory.controls.len())
        }),
        &mut headless,
    );
    // Down and back up again, one line a step, so every step moves the page.
    let mut step = 0_i32;
    let mut scroll = move |headless: &mut HeadlessMutator| {
        step += 1;
        headless
            .mutator
            .scroll_test_jobs(if step % 16 < 8 { 1 } else { -1 });
        draw_settled(headless);
    };
    report(
        "scroll step, drawn",
        16,
        Box::new(|headless| {
            scroll(headless);
            String::new()
        }),
        &mut headless,
    );
    report(
        "scroll step, drawn and described for a screen reader",
        16,
        Box::new(|headless| {
            scroll(headless);
            let inventory = headless.mutator.window_inventory();
            format!(", {} controls", inventory.controls.len())
        }),
        &mut headless,
    );
    support::measure(
        || {
            scroll(&mut headless);
            std::hint::black_box(headless.mutator.window_inventory());
            headless.mutator.chats.len() as u64
        },
        count,
    );
}

fn publish_fleet_observation(
    shared: &std::path::Path,
    jobs: usize,
) -> (std::path::PathBuf, crate::test_jobs::SdSchedulerTestServer) {
    let chat = crate::TEST_JOBS_FIXTURE_CHAT;
    let job_name = |index: usize| format!("tests-synthetic-{index}");
    let running = jobs / 8;
    let runs: Vec<serde_json::Value> = (0..running)
        .map(|index| {
            let runner = if index % 3 == 0 { "buildhost" } else { "local" };
            serde_json::json!({
                "request": 1,
                "job": job_name(index),
                "run": format!("run-{index}"),
                "runner": runner,
                "extra": false,
                "on_luck": false,
                "seconds": 15.0 + index as f64,
                "remaining": 75.0,
                "cpu": 1.5,
                "ram": 900_000_000_u64,
                "swap": 0
            })
        })
        .collect();
    let status = serde_json::json!({
        "done": true,
        "protocol_version": 1,
        "slots": 4,
        "draining": false,
        "active": [{
            "id": 1,
            "worktree": format!("/tmp/worktrees/{chat}/checkout"),
            "chat_id": chat,
            "base": "abc",
            "commit": "def",
            "seconds": 30.0,
            "extra_builds": 0,
            "jobs": {"running": running, "waiting": jobs.saturating_sub(running)},
            "cancelling": false,
            "home": "local",
            "priority": [0, 0, -1],
            "queue": "main"
        }],
        "waiting": [],
        "queues": {"main": {"active": 1, "waiting": 0, "cpu": 12.0}},
        "runs": runs,
        "machines": [
            {
                "runner": "local",
                "running": running - running / 3,
                "state": "online",
                "free": {"cpu": 16.0, "cpuCount": 32, "ram": 32_000_000_000_u64, "swap": 0, "disks": {}}
            },
            {
                "runner": "buildhost",
                "running": running / 3,
                "state": "online",
                "vm_jobs": true,
                "free": {"cpu": 16.0, "cpuCount": 32, "ram": 32_000_000_000_u64, "swap": 0, "disks": {}}
            }
        ]
    });
    let server = crate::test_jobs::serve_test_sdscheduler_status(shared, status);
    let history_rows: Vec<_> = (0..jobs)
        .map(|index| {
            crate::test_jobs::new_test_run_row(
                &format!("h-{index}"),
                &job_name(index),
                "local",
                1_790_000_000_000,
                90.0,
            )
        })
        .collect();
    crate::test_jobs::publish_test_run_index(
        shared,
        "store",
        &history_rows,
        &[],
        serde_json::Value::Null,
    );
    let canonical = shared.join("fleet-fixture-checkout");
    std::fs::create_dir_all(&canonical).unwrap();
    let definitions: Vec<_> = (0..jobs.max(539))
        .map(|index| serde_json::json!({"id": job_name(index), "kind": "tests"}))
        .collect();
    seeddesk_atomic_file::write(
        canonical.join("TestJobDefinitions.json"),
        serde_json::json!({"jobs": definitions}).to_string(),
    )
    .unwrap();
    (canonical, server)
}

/// What the Test Jobs page costs while `SDScheduler` runs `60 x scale` jobs.
#[test]
#[ignore = "opt-in performance workload"]
fn benchmark_test_jobs_fleet_page() {
    use seeddesk_core::clock::{measured_since, measurement};
    seeddesk_test_seal::seal_test!(with PerformanceSettings);
    let mut headless = HeadlessMutator::open();
    headless.clock().measure_real_time();
    headless.resize(1920, 1046);
    let jobs = 60 * support::scale();
    headless.store_started_chat(crate::TEST_JOBS_FIXTURE_CHAT, "Add a Test Jobs overview");
    headless.observe_store();
    let shared = headless.mutator.chat_store.shared_state_directory.clone();
    let (canonical, _server) = publish_fleet_observation(&shared, jobs);
    headless.mutator.open_test_jobs();
    headless.mutator.next_test_jobs_refresh =
        seeddesk_core::clock::behaviour() + Duration::from_secs(24 * 3600);
    let read = || crate::test_jobs::read(&shared, &canonical, &[]);
    // The open page keeps what each page gave while the observation names
    // it: after its first reading, only changed pages are read again.
    let cache = crate::test_jobs::ReadCache::default();
    let warm = || crate::test_jobs::read_with(&shared, &canonical, &[], &cache);
    let reading = warm();
    assert!(
        matches!(reading.scheduler, Some(Ok(_))),
        "the fixture is a readable observation: {:?}",
        reading
            .scheduler
            .as_ref()
            .and_then(|result| result.as_ref().err())
    );
    let start = measurement();
    for _ in 0..8 {
        std::hint::black_box(read());
    }
    eprintln!(
        "Test Jobs fleet page, {jobs} unfinished jobs: one reading of what the page reads, nothing kept: {:.3} ms",
        measured_since(start).as_secs_f64() * 1000.0 / 8.0
    );
    let start = measurement();
    for _ in 0..8 {
        std::hint::black_box(warm());
    }
    eprintln!(
        "Test Jobs fleet page, {jobs} unfinished jobs: one reading with the pages kept: {:.3} ms",
        measured_since(start).as_secs_f64() * 1000.0 / 8.0
    );
    headless.mutator.test_jobs.as_mut().unwrap().snapshot = Some(reading);
    let builds = |headless: &HeadlessMutator| headless.mutator.test_jobs_layout_cache.builds.get();
    for tab in [crate::TestJobsTab::Running, crate::TestJobsTab::Queue] {
        headless.mutator.test_jobs.as_mut().unwrap().tab = tab;
        headless.mutator.frames.invalidate();
        draw_settled(&mut headless);
        // A change to what the page shows: it is laid out again.
        let before = builds(&headless);
        let start = measurement();
        for _ in 0..16 {
            headless.mutator.test_jobs.as_mut().unwrap().scroll = 0;
            std::hint::black_box(headless.mutator.test_jobs_layout());
        }
        eprintln!(
            "Test Jobs fleet page, {jobs} unfinished jobs, {tab:?}: layout made afresh: {:.3} ms per call, {:.1} layouts built per call",
            measured_since(start).as_secs_f64() * 1000.0 / 16.0,
            (builds(&headless) - before) as f64 / 16.0,
        );
        // A change elsewhere in the window: a redraw alone.
        let before = builds(&headless);
        let start = measurement();
        for _ in 0..16 {
            headless.mutator.frames.invalidate();
            draw_settled(&mut headless);
        }
        eprintln!(
            "Test Jobs fleet page, {jobs} unfinished jobs, {tab:?}: redraw for a change elsewhere: {:.3} ms per frame, {:.1} layouts built per frame",
            measured_since(start).as_secs_f64() * 1000.0 / 16.0,
            (builds(&headless) - before) as f64 / 16.0,
        );
    }
    headless.mutator.test_jobs.as_mut().unwrap().tab = crate::TestJobsTab::Running;
    support::measure(
        || {
            headless.mutator.frames.invalidate();
            draw_settled(&mut headless);
            builds(&headless)
        },
        jobs,
    );
}
