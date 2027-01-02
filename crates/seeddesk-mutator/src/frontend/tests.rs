use super::*;
use crate::chat_attention_state;
use crate::tests_prelude::*;

mod archive_polling;
mod backend_integration;
mod build_and_vm;
mod change_authors;
mod chat_reactions;
mod chat_row_drag;
mod chat_row_gallery;
mod chat_search;
mod chat_settings;
mod child_takeover;
mod conflict_hand_back;
mod conversation_rendering;
mod conversations;
mod coordinator_sidebar;
mod damage;
mod decisions;
mod disconnected_host;
mod done_marks;
mod drafts_and_clipboard;
mod editing_and_review;
mod everyday;
mod gate_runners;
mod gpu;
mod guardian;
mod header_panel;
mod headless;
mod history_reader;
mod host_card;
mod host_lifecycle;
mod hosted;
mod hosted_app_gates;
mod hosted_coordinators;
mod hosted_gates;
mod hosted_landing_waits;
mod hosted_provider_restarts;
mod hosted_questions;
mod hosted_release_check_waits;
mod hosted_restart_waits;
mod hosted_sessions;
mod hosted_timed_waits;
mod international;
mod keyboard_ring;
mod live_lists;
mod maintainer_mode;
mod manager;
mod merge_repair;
mod multi_selection;
mod navigation_localization;
mod new_app;
mod panels_localization;
mod pi_provider;
mod plan_card;
mod point_trigger;
mod prepare_chat;
mod presentation;
mod private_attachment_sources;
mod provider_account;
mod provider_setup;
mod quarantine;
mod queue_placement;
mod recovery_and_usage;
mod recovery_surfaces;
mod render_performance;
mod rendering_regressions;
mod runtime_and_consent;
mod security_models;
mod shown_text;
mod sidebar_and_picker;
mod skins;
mod streaming;
mod style_gallery;
mod subagent_limit_control;
mod submission_and_gates;
mod templates;
mod vm_chat_seed;
mod vm_coverage;
mod widget_picker_flow;
mod window_appearance;
mod window_defects;
mod window_menu;
mod workspaces;

// Workers perform real Git, filesystem, and media subprocess work whose bounds stretch under
// repository gate load, so the receiver timeout scales with loaded-process deadlines.
fn receive_fixture_completion<T>(
    receiver: &mpsc::Receiver<T>,
) -> std::result::Result<T, mpsc::RecvTimeoutError> {
    receiver.recv_timeout(fixture_completion_budget())
}

fn fixture_completion_budget() -> Duration {
    test_budget(TEST_LOADED_PROCESS_DEADLINE)
}

/// Workers can exceed 10s under load; asserts directly that the scaled budget exceeds 10s.
#[test]
fn fixture_completions_allow_workers_to_outlast_ten_seconds() {
    assert!(
        fixture_completion_budget() > Duration::from_secs(10),
        "a fixture's result is waited for only {:?}",
        fixture_completion_budget()
    );
    let (sender, receiver) = mpsc::sync_channel(1);
    sender.send("completed").unwrap();
    assert_eq!(receive_fixture_completion(&receiver).unwrap(), "completed");
}

fn inherit_while_canonical_operation_is_locked(
    workspace: &ChatWorkspace,
) -> Result<Option<BuildReceipt>> {
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let broad_lock_path = shared.join("canonical-operation.lock");
    let broad_lock = seeddesk_core::lock_diagnostics::HeldFlock::acquire(
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&broad_lock_path)
            .unwrap(),
        seeddesk_core::lock_diagnostics::LockMode::Exclusive,
        true,
        seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::CanonicalBuild,
    )
    .unwrap()
    .expect("every earlier canonical operation let go of its lock");

    let (sender, receiver) = crate::events::mpsc::sync_channel(1);
    let workspace_for_worker = workspace.clone();
    let worker = thread::spawn(move || {
        let _ = sender.send(inherit_canonical_build(&workspace_for_worker));
    });
    // Holding broad_lock across the wait proves inherit_canonical_build never waits on the
    // canonical lock; the 10s limit was exceeded solely by four git subprocesses over the chat
    // worktree under full gate load.
    let inherited = receive_fixture_completion(&receiver);
    broad_lock.release().unwrap();
    worker.join().unwrap();
    inherited
        .expect("optional baseline inheritance waited for the long canonical build transaction")
}

fn prune_canonical_builds_for_test(workspace: &ChatWorkspace, replacement_head: &str) {
    let release = workspace.path.join("replacement-release");
    write_test_release_outputs_at(&release);
    drop(
        retain_canonical_build(
            &workspace.common_git_directory,
            &release,
            replacement_head,
            &GateScope::Full,
        )
        .unwrap(),
    );
    seeddesk_core::canonical_build::prune_canonical_builds(
        &workspace.common_git_directory,
        replacement_head,
    )
    .unwrap();
    fs::remove_dir_all(release).unwrap();
}

fn write_built_x_server_cache_entry(checkout: &Path, server: &[u8]) -> (String, Vec<u8>) {
    let identity = managed_x_server_recipe_identity(checkout)
        .unwrap()
        .expect("the fixture checkout carries a managed X server recipe");
    let entry = checkout
        .join(MANAGED_X_SERVER_CACHE_RELATIVE)
        .join(&identity);
    fs::create_dir_all(&entry).unwrap();
    let path = entry.join(MANAGED_X_SERVER_ARTIFACT_NAME);
    seeddesk_atomic_file::write(&path, server).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let receipt = serde_json::json!({
        "recipe": identity,
        "sha256": seeddesk_core::digest::hex(Sha256::digest(server)),
    });
    let receipt_bytes = serde_json::to_vec(&receipt).unwrap();
    seeddesk_atomic_file::write(entry.join(MANAGED_X_SERVER_RECEIPT_NAME), &receipt_bytes).unwrap();
    (identity, receipt_bytes)
}

/// Parent directories containing allowed paths exist inside the sandbox because bwrap creates them
/// as mount points; descending into them proves unlisted contents were not exposed.
fn assert_unlisted_entries_are_hidden(
    workspace: &ChatWorkspace,
    directory: &Path,
    restored: &[PathBuf],
    probed: &mut usize,
) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if restored.iter().any(|allowed| path.starts_with(allowed)) {
            continue;
        }
        if restored.iter().any(|allowed| allowed.starts_with(&path)) {
            assert_unlisted_entries_are_hidden(workspace, &path, restored, probed);
            continue;
        }
        *probed += 1;
        assert!(
            !run_sandboxed(workspace, "/usr/bin/test", &["-e", path.to_str().unwrap()]),
            "{} stayed readable inside the sandbox",
            path.display()
        );
    }
}

/// Probes each point at its fractional pixel center (matching real pointer events) and requires
/// widget_target_geometry to contain every hit-tested control, catching fallbacks that log
/// mutator_widget_region_missed_point.
fn assert_inspection_covers_every_press(
    window: &crate::frontend::headless::HeadlessMutator,
    points: impl IntoIterator<Item = (i32, i32)>,
    case: &str,
) -> BTreeMap<String, usize> {
    let width = i32::try_from(window.mutator.width).unwrap();
    let height = i32::try_from(window.mutator.height).unwrap();
    let mut found = BTreeMap::new();
    for (x, y) in points {
        let position = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        let Some(target) = window.mutator.resolve_click_target(position) else {
            continue;
        };
        let (_, role, area) = window
            .mutator
            .widget_target_geometry(target, position, width, height);
        assert!(
            area.contains(position.0, position.1),
            "{case}: a press at {position:?} lands on {target:?}, but its \
             {role} box {area:?} does not contain it"
        );
        assert!(
            area.width > 1 && area.height > 1,
            "{case}: {target:?} at {position:?} reports only the fallback \
             pixel {area:?}"
        );
        *found.entry(format!("{target:?}")).or_insert(0) += 1;
    }
    found
}

/// Every `step`th pixel of `area`, row by row, with its last column and row
/// always included so a sweep reaches both edges.
fn probe_grid(area: Area, step: i32) -> Vec<(i32, i32)> {
    let axis = |start: i32, length: i32| {
        let end = start + length - 1;
        let mut along: Vec<i32> = (start..=end).step_by(step.max(1) as usize).collect();
        if along.last() != Some(&end) && length > 0 {
            along.push(end);
        }
        along
    };
    let columns = axis(area.x, area.width);
    axis(area.y, area.height)
        .into_iter()
        .flat_map(|y| columns.iter().map(move |&x| (x, y)))
        .collect()
}

fn code_block_conversation(text: &str) -> (Font, Chat) {
    let font = test_font();
    let mut chat = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
    chat.messages.push(test_message(Speaker::Agent, text));
    (font, chat)
}

fn code_block_panels(layout: &TranscriptLayout, width: i32) -> Vec<CodePanel> {
    layout
        .visible_blocks(layout.offset_from_end(TranscriptScroll::Newest))
        .filter_map(|(index, top)| {
            let block = layout.blocks.get(index)?;
            Some(code_panels(
                block,
                top + bubble_block_drop(),
                bubble_left(DEFAULT_SIDEBAR_WIDTH, width, block) + bubble_text_inset(),
                layout.band_top,
                layout.band_bottom,
            ))
        })
        .flatten()
        .collect()
}

fn test_changed_files_panel() -> ChangedFilesPanel {
    ChangedFilesPanel {
        chat: "chat".to_owned(),
        floor: "3aa5513b63".to_owned(),
        commits: 2,
        against: describe_chat_work("3aa5513b63", 2, true),
        files: vec![
            ChangedFile {
                path: "crates/seeddesk-mutator/src/main.rs".to_owned(),
                repository: None,
                status: FileChange::Modified,
                lines: Some(ChangedLines {
                    added: 1055,
                    removed: 22,
                }),
                review: ChangeReview::Net,
            },
            ChangedFile {
                path: "docs/notes.md".to_owned(),
                repository: None,
                status: FileChange::Added,
                lines: Some(ChangedLines {
                    added: 3,
                    removed: 0,
                }),
                review: ChangeReview::Net,
            },
            ChangedFile {
                path: "assets/icon.png".to_owned(),
                repository: None,
                status: FileChange::Untracked,
                lines: None,
                review: ChangeReview::Net,
            },
        ],
        repositories: Vec::new(),
        source: None,
        authors: None,
        pending_authors: None,
        scroll: 0,
        highlighted: 0,
        loading: false,
        selection: None,
    }
}

/// Whether the viewer wrote glyphs along the row `baseline` names, counted
/// from the window's top edge. A line that stopped being drawn leaves its
/// row exactly the supplied background colour.
fn vm_screen_row_has_ink(
    pixels: &[Vec<(u8, u8, u8)>],
    window: Area,
    baseline: i32,
    fill: Color,
) -> bool {
    let fill = (fill.0, fill.1, fill.2);
    // A glyph's own rows sit above the baseline it rests on.
    ((baseline - 8)..baseline).any(|offset| {
        let row = usize::try_from(window.y + offset).unwrap();
        pixels.get(row).is_some_and(|row| {
            row.iter()
                .skip(usize::try_from(window.x + VM_SCREEN_PADDING).unwrap())
                .take(usize::try_from(window.width - VM_SCREEN_PADDING * 2).unwrap())
                .any(|pixel| *pixel != fill)
        })
    })
}

fn canvas_rgb_rows(
    width: i32,
    height: i32,
    draw: impl FnOnce(&mut Canvas<'_>),
) -> Vec<Vec<(u8, u8, u8)>> {
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
    draw(&mut canvas);
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| {
                    let index = ((y * width + x) * 4) as usize;
                    (pixels[index + 2], pixels[index + 1], pixels[index])
                })
                .collect()
        })
        .collect()
}

fn drawn_vm_screen(panel: &VmScreenPanel, width: i32, height: i32) -> Vec<Vec<(u8, u8, u8)>> {
    canvas_rgb_rows(width, height, |canvas| {
        render_vm_screen_window(
            canvas,
            u32::try_from(width).unwrap(),
            u32::try_from(height).unwrap(),
            &test_font(),
            panel,
            false,
            None,
        );
    })
}

fn drawn_changed_files(
    panel: &ChangedFilesPanel,
    width: i32,
    height: i32,
) -> Vec<Vec<(u8, u8, u8)>> {
    canvas_rgb_rows(width, height, |canvas| {
        render_changed_files(
            canvas,
            DEFAULT_SIDEBAR_WIDTH,
            u32::try_from(width).unwrap(),
            u32::try_from(height).unwrap(),
            &test_font(),
            panel,
            None,
        );
    })
}

fn write_test_video(path: &Path) {
    let mut command = Command::new("/usr/bin/ffmpeg");
    command
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(["-f", "lavfi", "-i", "color=c=0xD04030:s=160x90:r=2:d=1"])
        .args(["-an", "-c:v", "mpeg4", "-q:v", "2"])
        .arg(path);
    let output = crate::bounded_command_output(
        &mut command,
        "make video-thumbnail fixture",
        // Fixture creation also crosses the real sandbox startup boundary.
        // Its scheduling latency is not part of thumbnail correctness.
        TEST_LOADED_PROCESS_DEADLINE,
        1024,
    )
    .unwrap();
    assert!(
        output.status.success(),
        "make video fixture: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Must read real bytes from a real pipe because a toolkit ReadPipe conversion closes the fd early
/// (causing EBADF or empty paste). Must write from a background thread: when concurrent build
/// processes exceed the pipe-buffer soft limit, smaller pipe capacities deadlock a synchronous
/// oversized write and hung a gate lane for hours.
fn written_clipboard_pipe(bytes: &[u8]) -> ReadPipe {
    let mut descriptors = [0; 2];
    assert_eq!(
        unsafe { libc::pipe(descriptors.as_mut_ptr()) },
        0,
        "the test needs a pipe"
    );
    // SAFETY: both descriptors are fresh from `pipe` and each is owned
    // exactly once from here on.
    let (reader, writer) = unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    };
    let bytes = bytes.to_vec();
    std::thread::Builder::new()
        .name("test-clipboard-owner".to_owned())
        .spawn(move || {
            let mut written = File::from(writer);
            // A reader that stops early — a paste cap, a dropped pipe —
            // ends this write with a broken pipe, which is exactly what a
            // real owner sees; there is nobody left to tell.
            let _ = written.write_all(&bytes);
        })
        .expect("the test needs a writer thread");
    ReadPipe::from(reader)
}

fn accepted_opening_test_pending(request_id: &str, starts: usize) -> PendingSharedSubmission {
    PendingSharedSubmission {
        personal_takeover: None,
        after_explicit_stop: None,
        request_id: request_id.to_owned(),
        text: "do the work".to_owned(),
        opening: Some(PendingSharedOpening {
            child_start: None,
            prepared: vec!["do the work".to_owned()],
            mixed: false,
            sent: 0,
            origin: Some(ChatAgent::chosen(AgentModel::ClaudeOpus)),
            starts,
            also: Vec::new(),
        }),
    }
}

/// How many chats one accepted opening still owes, whichever models they
/// stand on.
fn owed_opening_copies(copies: &AcceptedOpeningCopies) -> usize {
    copies
        .fleet
        .copies(ChatAgent::chosen(AgentModel::ClaudeOpus))
        .iter()
        .fold(0, |total, entry| total + entry.chats)
}

fn checkpoint_with_pending_submission(
    frontend: &str,
    identity: &str,
    pending: Option<PendingSharedSubmission>,
) -> DurableFrontendDraftFile {
    let mut checkpoint = DurableFrontendDraftFile::empty(frontend);
    let mut draft = durable_test_draft("", 0, 0);
    draft.pending_submit = pending;
    checkpoint.chats.insert(identity.to_owned(), draft);
    checkpoint
}

/// The card one frozen journal request puts in front of its reader, as a
/// frontend receives it: metadata only, with the bytes left in the host.
fn test_diagnostic_consent_wire() -> DiagnosticConsentWire {
    let snapshot = test_frozen_diagnostic_snapshot("0123456789abcdef");
    DiagnosticConsentWire {
        request_id: "5c1d6f70-8a9b-4c0d-8e1f-203142536475".to_owned(),
        source: snapshot.source.clone(),
        scope: snapshot.scope.clone(),
        reason: "reading the compositor's own record of the failure".to_owned(),
        digest: snapshot.digest.clone(),
        bytes: snapshot.bytes,
        lines: snapshot.lines,
        truncated: snapshot.truncated,
        risks: snapshot.risks.clone(),
        captured_unix_ms: snapshot.captured_unix_ms,
        requester_paused: false,
        backend: RecordedBackend::Claude,
        model: AgentModel::ClaudeOpus,
        turn_epoch: 1,
        destination: "Claude · Opus · this exact conversation".to_owned(),
        retention: DIAGNOSTIC_BACKEND_RETENTION_NOTICE.to_owned(),
    }
}

fn test_soak_consent_wire() -> SoakConsentWire {
    SoakConsentWire {
        operation_id: "12ab34cd56ef78ab90cd12ef34ab56cd".to_owned(),
        source_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        runs: 4,
        stagger_seconds: 30,
        max_concurrent_runs: SOAK_MAX_CONCURRENT_RUNS,
        cargo_jobs_per_run: SOAK_CARGO_JOBS_PER_RUN,
        test_threads_per_run: SOAK_TEST_THREADS_PER_RUN,
        profile_mode: "light".to_owned(),
        digest: "89abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567".to_owned(),
        requested_unix_ms: 2_000,
    }
}

fn codex_double_requests(directory: &Path) -> Vec<Value> {
    fs::read_to_string(directory.join("received"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn middle(area: Area) -> (f64, f64) {
    crate::frontend::headless::area_center(area)
}

#[track_caller]
fn head_of(checkout: &Path) -> String {
    test_git_stdout(checkout, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned()
}

fn test_message(speaker: Speaker, text: impl Into<String>) -> ChatMessage {
    test_message_at(speaker, text, None)
}

fn test_message_at(
    speaker: Speaker,
    text: impl Into<String>,
    at_unix_ms: Option<u64>,
) -> ChatMessage {
    ChatMessage {
        speaker,
        text: text.into(),
        item_id: None,
        model: None,
        at_unix_ms,
    }
}

fn test_user_record(
    item: Option<&str>,
    text: impl Into<String>,
    at_unix_ms: Option<u64>,
) -> TranscriptRecord {
    TranscriptRecord::User {
        item: item.map(str::to_owned),
        text: text.into(),
        at_unix_ms,
    }
}

fn test_final_record(
    item: impl Into<String>,
    text: impl Into<String>,
    at_unix_ms: Option<u64>,
) -> TranscriptRecord {
    TranscriptRecord::Final {
        item: item.into(),
        text: text.into(),
        model: None,
        at_unix_ms,
    }
}

fn live_liveness(status: &str, accepts_handover: bool) -> SharedLiveness {
    SharedLiveness::Live {
        status: status.to_owned(),
        accepts_handover,
        submission_fenced: false,
    }
}

fn live_ready_liveness() -> SharedLiveness {
    live_liveness("ready", true)
}

fn pending_submission(
    request_id: impl Into<String>,
    text: impl Into<String>,
) -> PendingSharedSubmission {
    PendingSharedSubmission {
        personal_takeover: None,
        after_explicit_stop: None,
        request_id: request_id.into(),
        text: text.into(),
        opening: None,
    }
}

fn test_host_op_request(
    identity: impl Into<String>,
    host: GuardianHostedChatDescriptor,
    request_id: impl Into<String>,
    command: ChatHostWireCommand,
) -> FrontendHostOperationRequest {
    FrontendHostOperationRequest {
        personal_takeover: None,
        window_control_token: None,
        submission_stop_fence: None,
        identity: identity.into(),
        host,
        request_id: request_id.into(),
        command,
        admitted_at: seeddesk_core::clock::measurement(),
    }
}

fn test_wire_command_ok(
    request_id: Option<&str>,
    guardian_epoch: &str,
    revision: u64,
    outcome: &str,
) -> ChatHostWireResponse {
    ChatHostWireResponse {
        version: CHAT_HOST_PROTOCOL_VERSION,
        request_id: request_id.map(str::to_owned),
        guardian_epoch: guardian_epoch.to_owned(),
        revision,
        ok: true,
        retryable: false,
        error: None,
        payload: Some(ChatHostWirePayload::Command {
            outcome: outcome.to_owned(),
            accepted: true,
        }),
    }
}

fn test_wire_error(
    request_id: Option<&str>,
    guardian_epoch: &str,
    revision: u64,
    retryable: bool,
    error: &str,
) -> ChatHostWireResponse {
    ChatHostWireResponse {
        version: CHAT_HOST_PROTOCOL_VERSION,
        request_id: request_id.map(str::to_owned),
        guardian_epoch: guardian_epoch.to_owned(),
        revision,
        ok: false,
        retryable,
        error: Some(error.to_owned()),
        payload: None,
    }
}

fn test_layout_transcript(
    font: &Font,
    chat: &Chat,
    width: i32,
    height: i32,
) -> Arc<TranscriptLayout> {
    test_layout_transcript_scaled(font, chat, width, height, 1.0)
}

fn test_layout_transcript_scaled(
    font: &Font,
    chat: &Chat,
    width: i32,
    height: i32,
    scale: f32,
) -> Arc<TranscriptLayout> {
    layout_transcript(
        font,
        chat,
        DEFAULT_SIDEBAR_WIDTH,
        width,
        height,
        content_top(),
        false,
        None,
        1,
        scale,
    )
}

fn test_click_target(
    position: (f64, f64),
    first_visible: usize,
    chats: &[usize],
    renaming: bool,
    picker: bool,
    archived: bool,
) -> Option<ClickTarget> {
    click_target(
        position,
        DEFAULT_SIDEBAR_WIDTH,
        INITIAL_WIDTH,
        INITIAL_HEIGHT,
        first_visible,
        chats,
        renaming,
        picker,
        archived,
    )
}

fn test_sidebar_click(position: (f64, f64), chats: &[usize]) -> Option<ClickTarget> {
    test_click_target(position, 0, chats, false, false, false)
}

fn draft_picture(mark: char) -> DurableDraftPicture {
    DurableDraftPicture {
        mark,
        attachment_chat: None,
        leaf: None,
        stage: None,
        widget: None,
        chat: None,
        wishlist: None,
    }
}

fn draft_with_pictures(
    text: impl Into<String>,
    pictures: Vec<DurableDraftPicture>,
    stages: Vec<crate::AttachmentStageReference>,
) -> DurableChatDraft {
    let text = text.into();
    let len = text.len();
    DurableChatDraft {
        personal_opening: false,
        provisional: None,
        editor: crate::DurableEditorDraft {
            text,
            caret: len,
            anchor: len,
            pictures,
            stages,
        },
        pending_submit: None,
    }
}

fn draft_checkpoint_with(
    frontend: &str,
    active_chat: Option<&str>,
    chats: impl IntoIterator<Item = (impl Into<String>, DurableChatDraft)>,
) -> DurableFrontendDraftFile {
    let mut checkpoint = DurableFrontendDraftFile::empty(frontend);
    checkpoint.revision = 1;
    checkpoint.active_chat = active_chat.map(str::to_owned);
    for (identity, draft) in chats {
        checkpoint.chats.insert(identity.into(), draft);
    }
    checkpoint
}

#[track_caller]
fn record_opening_entry(store: &ChatStore, identity: &str, text: &str) -> ChatEntry {
    let mut recorder = store
        .create_recorder(&test_created_record(identity, 1))
        .unwrap();
    recorder
        .record(&test_user_record(Some("user:opening"), text, Some(2)))
        .unwrap();
    drop(recorder);
    let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
    shared_entry_from_log(store, loaded)
}

fn provider_process_matching(
    headless: &crate::frontend::headless::HeadlessMutator,
    identity: &str,
    script: &str,
) -> Option<u32> {
    let host = headless.hosted().host_pid(identity)?;
    hosted::descendants_of(host).into_iter().find(|pid| {
        fs::read(format!("/proc/{pid}/cmdline"))
            .is_ok_and(|cmdline| String::from_utf8_lossy(&cmdline).contains(script))
    })
}

fn has_codex_provider(
    headless: &crate::frontend::headless::HeadlessMutator,
    identity: &str,
) -> bool {
    provider_process_matching(headless, identity, "fake_codex.py").is_some()
}

fn agent_bubble_color() -> Color {
    themed(|palette| palette.transcript.answer_bubble)
}

#[track_caller]
fn deliver_paste_event(
    window: &mut crate::frontend::headless::HeadlessMutator,
    destination: crate::PasteDestination,
    chat_identity: impl Into<String>,
    content: io::Result<PastedContent>,
) {
    window
        .mutator
        .workers
        .paste_sender
        .send(ClipboardPaste {
            wishlist: None,
            destination,
            chat_identity: chat_identity.into(),
            content,
        })
        .unwrap();
    window.run(crate::frontend::headless::Lane::Pastes);
    window.deliver(crate::frontend::headless::Lane::Pastes);
    window.mutator.poll_pastes();
}

fn test_snapshot_command() -> ChatHostWireCommand {
    ChatHostWireCommand::Snapshot {
        since_revision: None,
        after_transcript_ordinal: None,
        merge_manager_hold: None,
        question_routing: None,
        merge_manager_socket: None,
    }
}

#[track_caller]
fn answer_host_and_poll(
    window: &mut crate::frontend::headless::HeadlessMutator,
    request: FrontendHostOperationRequest,
    response: ChatHostWireResponse,
) {
    window.answer_host(request, response);
    window.mutator.poll_frontend_host_operations();
}

#[track_caller]
fn accept_host_command_and_poll(
    window: &mut crate::frontend::headless::HeadlessMutator,
    request: FrontendHostOperationRequest,
    outcome: &str,
) {
    let response = crate::frontend::headless::accepted_host_command(&request, outcome);
    answer_host_and_poll(window, request, response);
}

#[track_caller]
fn fail_host_operation(
    window: &mut crate::frontend::headless::HeadlessMutator,
    request: FrontendHostOperationRequest,
    connect_unreachable: bool,
    error: &str,
) {
    window.finish_host_operation(FrontendHostOperationResult {
        identity: request.identity,
        host: request.host,
        window_control_token: request.window_control_token,
        connect_unreachable,
        request_id: request.request_id,
        command: request.command,
        response: Err(anyhow::anyhow!("{error}")),
    });
}

#[track_caller]
fn probe_and_answer_snapshot(
    window: &mut crate::frontend::headless::HeadlessMutator,
    index: usize,
    answer: &str,
    configure: impl FnOnce(&mut crate::ChatHostSnapshotWire),
) {
    window.mutator.chats[index].shared.probe_requested = true;
    window.mutator.probe_shared_chat_at(index);
    let request = window.host_request().unwrap();
    assert!(matches!(
        request.command,
        ChatHostWireCommand::Snapshot { .. }
    ));
    let mut response = test_snapshot_response(answer.to_owned());
    response.request_id = Some(request.request_id.clone());
    response.guardian_epoch = request.host.guardian_epoch.clone();
    let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
        unreachable!()
    };
    snapshot.identity = request.identity.clone();
    snapshot.host_pid = request.host.host_pid;
    configure(snapshot);
    answer_host_and_poll(window, request, response);
}

#[track_caller]
fn deliver_workspace_cleanup(
    window: &mut crate::frontend::headless::HeadlessMutator,
    identity: impl Into<String>,
    path: PathBuf,
    outcome: WorkspaceCleanupOutcome,
) {
    window
        .mutator
        .workers
        .workspace_cleanup_sender
        .send(WorkspaceCleanupResult {
            identity: identity.into(),
            path,
            outcome: Ok(outcome),
        })
        .unwrap();
    window.run(crate::frontend::headless::Lane::WorkspaceCleanup);
    window.deliver(crate::frontend::headless::Lane::WorkspaceCleanup);
    window.mutator.poll_workspace_cleanup_results();
}

#[track_caller]
fn deliver_store_observation(
    window: &mut crate::frontend::headless::HeadlessMutator,
    result: crate::ChatStoreObservationResult,
) {
    window
        .mutator
        .workers
        .chat_store_observation_sender
        .try_send(result)
        .unwrap();
    window.run(crate::frontend::headless::Lane::StoreObservation);
    window.deliver(crate::frontend::headless::Lane::StoreObservation);
    window.mutator.poll_chat_store_observation();
}

#[track_caller]
fn observe_sidecar_queries(
    window: &mut crate::frontend::headless::HeadlessMutator,
    serial: u64,
    queries: Vec<ChatSidecarQuery>,
    known: BTreeSet<String>,
    take_changes: bool,
) {
    let changes = if take_changes {
        window.mutator.chat_store.take_chat_changes()
    } else {
        Vec::new()
    };
    let (sender, receiver) = crate::events::mpsc::sync_channel(1);
    spawn_chat_store_observation(
        serial,
        window.mutator.chat_store.clone(),
        queries,
        Vec::new(),
        known.into(),
        true,
        changes,
        BTreeSet::new(),
        None,
        None,
        sender,
    )
    .unwrap();
    let observed = receiver
        .recv_timeout(test_budget(Duration::from_secs(10)))
        .unwrap();
    window.mutator.workers.chat_store_observation_pending = Some(serial);
    deliver_store_observation(window, observed);
}

fn created_record_for_workspace(
    workspace: &ChatWorkspace,
    number: u64,
    created_unix_ms: u64,
) -> TranscriptRecord {
    let mut created = test_created_record(&workspace.identity, created_unix_ms);
    if let TranscriptRecord::Created {
        chat,
        branch,
        worktree,
        base_branch,
        base_oid,
        ..
    } = &mut created
    {
        *chat = number;
        *branch = workspace.branch.clone();
        *worktree = workspace.path.clone();
        *base_branch = workspace.base_branch.clone();
        *base_oid = workspace.base_oid.clone();
    }
    created
}

fn ring_target(window: &crate::frontend::headless::HeadlessMutator) -> Option<ClickTarget> {
    window
        .mutator
        .key_ring
        .as_ref()
        .and_then(|ring| ring.control.as_ref())
        .map(|control| control.target)
}

#[track_caller]
fn walk_ring_to(window: &mut crate::frontend::headless::HeadlessMutator, target: ClickTarget) {
    let count = window.mutator.ring_controls().len();
    for _ in 0..=count {
        if ring_target(window) == Some(target) {
            return;
        }
        window.press_key(Keysym::Tab, None);
    }
    assert_eq!(ring_target(window), Some(target));
}

#[track_caller]
fn reader_target_at(
    window: &crate::frontend::headless::HeadlessMutator,
    point: (f64, f64),
) -> seeddesk_ui::accessibility::Target {
    let payload = window.mutator.widget_inspection_payload(point);
    let node = payload.nodes.last().expect("control stands at point");
    seeddesk_ui::accessibility::Target {
        window: 1,
        control_id: None,
        role: node.role.clone(),
        label: node.label.clone(),
        region: serde_json::from_value(serde_json::to_value(&node.region).unwrap()).unwrap(),
        sources: serde_json::from_value(serde_json::to_value(&node.sources).unwrap()).unwrap(),
    }
}

#[track_caller]
fn step_disk(
    window: &mut crate::frontend::headless::HeadlessMutator,
    executor: &crate::frontend::filesystem::FilesystemExecutor,
) {
    executor.deliver(executor.execute_next().unwrap());
    window.mutator.poll_filesystem();
}

fn drain_disk_queue(
    window: &mut crate::frontend::headless::HeadlessMutator,
    executor: &crate::frontend::filesystem::FilesystemExecutor,
) {
    while let Some(completion) = executor.execute_next() {
        executor.deliver(completion);
        window.mutator.poll_filesystem();
    }
}

fn step_filesystem(window: &mut crate::frontend::headless::HeadlessMutator) {
    window.run(crate::frontend::headless::Lane::Filesystem);
    window.deliver(crate::frontend::headless::Lane::Filesystem);
    window.mutator.poll_filesystem();
}

#[track_caller]
fn fill_filesystem_queue(window: &mut crate::frontend::headless::HeadlessMutator, prefix: &str) {
    for n in 0..128 {
        window
            .mutator
            .filesystem(
                format!("{prefix}:{n}"),
                crate::frontend::filesystem::ProgressLabel::silent(),
                || (),
                |_, _| {},
            )
            .unwrap();
    }
}

fn shift_key(window: &mut crate::frontend::headless::HeadlessMutator, keysym: Keysym) {
    window.shortcut_with(
        keysym,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
}

#[track_caller]
fn pasted_window_text(window: &mut crate::frontend::headless::HeadlessMutator) -> String {
    String::from_utf8(
        window
            .paste_window_selection("text/plain;charset=utf-8")
            .expect("the window put text on the clipboard"),
    )
    .unwrap()
}

fn chat_row_has_color(
    window: &mut crate::frontend::headless::HeadlessMutator,
    index: usize,
    color: Color,
) -> bool {
    let row = hosted::chat_row(window, index);
    let row = Area {
        x: 0,
        y: row.1 as i32 - 20,
        width: window.mutator.sidebar_width,
        height: 44,
    };
    window.draw();
    window.window_frame().count_color(Some(row), color, 0) > 0
}

#[track_caller]
fn seed_coordinator(store: &ChatStore, identity: &str, set_by: crate::CoordinatorSetter) {
    store
        .write_coordinator_setting(
            identity,
            &crate::CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: BTreeSet::from(["mixed".to_owned()]),
                set_by,
            },
        )
        .unwrap();
}

#[track_caller]
fn seed_child(
    store: &ChatStore,
    child: &str,
    parent: &str,
    gate_mode: crate::ChildGateMode,
    keep_after_integration: bool,
) {
    store
        .write_child_setting(
            child,
            &crate::ChildSetting::new(parent, gate_mode, keep_after_integration),
        )
        .unwrap();
}

fn test_child_report(
    commit: Option<&str>,
    reviewed_revision: Option<&str>,
    accepted: bool,
    summary: &str,
    reported_unix_ms: u64,
) -> crate::ChildReport {
    crate::ChildReport {
        evidence_manifest: None,
        mode: if commit.is_some() {
            crate::ChildReportMode::Implementation
        } else {
            crate::ChildReportMode::FindingsOnly
        },
        interim: false,
        reviewed_revision: reviewed_revision.map(str::to_owned),
        commit: commit.map(str::to_owned),
        repositories: Vec::new(),
        summary: summary.to_owned(),
        verified: String::new(),
        open_risks: String::new(),
        accepted,
        reported_unix_ms,
    }
}

#[track_caller]
fn write_test_plan(
    window: &crate::frontend::headless::HeadlessMutator,
    chat: &str,
    arguments: serde_json::Value,
    children: &[&str],
) {
    let update = crate::plan::tools::parse_update(&arguments).unwrap();
    let checked = crate::plan::Checked {
        now_unix_ms: now_unix_ms(),
        is_own_child: &|candidate| children.contains(&candidate),
        is_on_branch: &|_| false,
    };
    window
        .mutator
        .chat_store
        .change_plan(
            chat,
            || crate::plan::Plan::new(now_unix_ms()),
            |plan| plan.apply(&update, &checked),
        )
        .unwrap();
}
