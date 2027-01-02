use super::super::headless::HeadlessMutator;
use super::*;
use seeddesk_workflow::provider_usage::UsageProvider;

fn archived_entry_with_host(
    identity: &str,
    created_at: u64,
    socket: &str,
    host_revision: u64,
) -> (TempDir, ChatStore, ChatEntry) {
    let (temporary, store) = test_chat_store();
    store
        .create_recorder(&test_created_record(identity, created_at))
        .unwrap();
    let host = test_host_descriptor(identity, socket, 42);
    store.write_owner_host(identity, &host, true).unwrap();
    store.write_chat_archived(identity, true).unwrap();
    let (entries, _) = restore_stored_chats(&store).unwrap();
    let mut entry = entries
        .into_iter()
        .find(|e| e.identity() == identity)
        .unwrap();
    entry.shared.host_revision = host_revision;
    entry.shared.host_retirement_safe = true;
    (temporary, store, entry)
}

fn widget_labels(nodes: &[WidgetNode]) -> Vec<&str> {
    nodes.iter().map(|n| n.label.as_str()).collect()
}

#[test]
fn capacity_wait_and_archived_host_recovery_fences() {
    seeddesk_test_seal::seal_test!();

    // 1. Capacity wait preserves saved input and retires only an idle, unoffered, non-coordinator host.
    let (temporary, repository) = test_repository();
    let archived_ws = temporary.path().join("archived-workspace");
    fs::create_dir(&archived_ws).unwrap();
    let mut window = HeadlessMutator::open_with_guardian(temporary, repository);
    let idle = window.store_chat("000000000000000000000000000000a1");
    window.attach_host(idle);
    window.mutator.chats[idle].shared.host_revision = 11;
    window.mutator.chats[idle].shared.host_retirement_safe = true;
    let waiting = window.store_chat("000000000000000000000000000000a2");
    window.mutator.active_chat = Some(waiting);
    let pending = pending_submission(
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
        "keep this opening exactly",
    );
    window.mutator.chats[waiting].shared.pending_submission = Some(pending.clone());
    window.mutator.retire_archived_hosts();
    assert!(window.host_request().is_none());

    window.mutator.start_submission_host(waiting).unwrap();
    let start = window.guardian_request().expect("async startup");
    window
        .mutator
        .chat_store
        .write_chat_startup_refusal(
            &start.identity,
            crate::ChatStartupRefusalReason::Capacity,
            None,
            now_unix_ms(),
        )
        .unwrap();
    window.refuse_guardian(start);
    assert!(window.mutator.chats[waiting]
        .shared
        .startup_refusal
        .is_none());
    assert_eq!(
        window.mutator.chats[waiting]
            .shared
            .pending_submission
            .as_ref(),
        Some(&pending)
    );
    assert!(window.mutator.chats[waiting]
        .status_line(now_unix_ms())
        .0
        .contains("Waiting for chat capacity"));

    // Coordinator, active preview, and unsafe-to-retire hosts are all spared.
    window.mutator.chats[idle].chat.coordinator = Some(crate::CoordinatorSetting {
        enabled: true,
        inherit_subagent_limits: false,
        allowed: BTreeSet::new(),
        set_by: crate::CoordinatorSetter::Person,
    });
    window.mutator.retire_archived_hosts();
    assert!(window.host_request().is_none());
    window.mutator.chats[idle].chat.coordinator = None;
    window.mutator.chats[idle].shared.preview_active = true;
    window.mutator.retire_archived_hosts();
    assert!(window.host_request().is_none());
    window.mutator.chats[idle].shared.preview_active = false;
    window.mutator.chats[idle].shared.host_retirement_safe = false;
    window.mutator.retire_archived_hosts();
    assert!(window.host_request().is_none());

    window.mutator.chats[idle].shared.host_retirement_safe = true;
    window.mutator.retire_archived_hosts();
    let retire = window.host_request().expect("idle capacity released");
    assert!(matches!(
        retire.command,
        ChatHostWireCommand::Retire {
            expected_revision: 11
        }
    ));
    accept_host_command_and_poll(&mut window, retire, "retired");
    assert!(window.mutator.chats[idle].shared.host.is_none());
    assert!(!window.mutator.chats[idle].chat.archived);
    assert_eq!(
        window.mutator.chats[waiting]
            .shared
            .pending_submission
            .as_ref(),
        Some(&pending)
    );
    window.mutator.chats[waiting]
        .shared
        .pending_submission_retry
        .reset();
    window.mutator.chats[waiting].shared.pending_submission = None;

    // 2. Archived chats leave guardian recovery & dormant build adoption until restored.
    let guardian = "11111111-2222-4333-8444-555555555555";
    let rec_id = "00000000000000000000000000000042";
    let (_tmp_s, store) = test_chat_store();
    store
        .create_recorder(&test_created_record(rec_id, 5))
        .unwrap();
    let mut host = test_host_descriptor(rec_id, "i-42-archived-recovery.sock", 42);
    host.guardian_epoch = guardian.to_owned();
    store.write_owner_host(rec_id, &host, true).unwrap();
    assert_eq!(
        guardian_recovery_candidates(
            &restore_stored_chats(&store).unwrap().0,
            guardian,
            &BTreeSet::new(),
            8
        ),
        vec![rec_id.to_owned()]
    );
    store.write_chat_archived(rec_id, true).unwrap();
    assert!(guardian_recovery_candidates(
        &restore_stored_chats(&store).unwrap().0,
        guardian,
        &BTreeSet::new(),
        8
    )
    .is_empty());
    store.write_chat_archived(rec_id, false).unwrap();
    assert_eq!(
        guardian_recovery_candidates(
            &restore_stored_chats(&store).unwrap().0,
            guardian,
            &BTreeSet::new(),
            8
        ),
        vec![rec_id.to_owned()]
    );

    let rec_idx = window.store_chat(rec_id);
    window.mutator.chats[rec_idx].shared.owner_recorded = true;
    window.mutator.chats[rec_idx].shared.owner_active = true;
    window.mutator.chats[rec_idx].shared.owner_socket =
        PathBuf::from("i-42-archived-recovery.sock");
    window
        .mutator
        .guardian_recovery_queue
        .push_back(rec_id.to_owned());
    window.mutator.chats[rec_idx].chat.archived = true;
    window.mutator.recover_guardian_chats();
    assert!(
        !window.mutator.guardian_recovery_attempted.contains(rec_id)
            && !window
                .mutator
                .guardian_recovery_backoff
                .contains_key(rec_id)
            && window.guardian_request().is_none()
            && !window.guardian_was_asked_directly()
    );
    window.mutator.chats[rec_idx].chat.archived = false;
    window
        .mutator
        .guardian_recovery_queue
        .push_back(rec_id.to_owned());
    window.mutator.recover_guardian_chats();
    let recovery = window
        .guardian_request()
        .expect("restoring admits recovery");
    assert_eq!(recovery.identity, rec_id);
    assert!(matches!(
        recovery.operation,
        FrontendGuardianOperation::Recover { expected_owner_socket_name }
            if expected_owner_socket_name == "i-42-archived-recovery.sock"
    ));

    let entry = &mut window.mutator.chats[rec_idx];
    entry.chat.archived = true;
    entry.shared.liveness = SharedLiveness::Dormant;
    entry.shared.owner_active = false;
    entry.shared.host_start_pending = false;
    entry.shared.startup_refusal = None;
    assert!(!window.mutator.adopt_dormant_build(rec_idx).unwrap());
    assert!(window.guardian_request().is_none());
    window.mutator.chats[rec_idx].chat.archived = false;
    assert!(window.mutator.adopt_dormant_build(rec_idx).unwrap());
    let start = window
        .guardian_request()
        .expect("restoring admits build adoption");
    assert!(matches!(
        start.operation,
        FrontendGuardianOperation::Start {
            purpose: FrontendHostStartPurpose::DormantBuild,
            prior_incarnation_inactive: true,
        }
    ));
    assert!(!window.guardian_was_asked_directly());

    // 3. Pending merge-manager work retires idle archived host but retains worktree until terminal;
    //    absent archived chats schedule cleanup only while artifacts exist.
    let mgr_id = "00000000000000000000000000000043";
    assert!(!super::super::polling::archived_chat_artifacts_may_exist(
        &window.mutator.chat_store,
        mgr_id
    ));
    for dir in [
        AGENT_CACHE_STORE_DIRECTORY_NAME,
        BUILD_PROOF_DIRECTORY_NAME,
        VM_LAB_DIRECTORY_NAME,
        VM_BASELINE_DIRECTORY_NAME,
        SOAK_STATE_STORE_DIRECTORY_NAME,
        "gate-checkpoints",
        "vm",
    ] {
        let p = window
            .mutator
            .chat_store
            .shared_state_directory
            .join(dir)
            .join(mgr_id);
        fs::create_dir_all(&p).unwrap();
        assert!(super::super::polling::archived_chat_artifacts_may_exist(
            &window.mutator.chat_store,
            mgr_id
        ));
        fs::remove_dir(&p).unwrap();
    }
    assert!(!super::super::polling::archived_chat_artifacts_may_exist(
        &window.mutator.chat_store,
        mgr_id
    ));

    let mut snap = test_manager_snapshot(ManagerPhase::Idle);
    snap.proposals.push(test_proposal(
        &format!("mutator/{mgr_id}/chat-6"),
        ProposalStatus::Queued,
    ));
    assert!(chat_has_pending_manager_work(&snap, mgr_id));

    let mut created = test_created_record(mgr_id, 6);
    let TranscriptRecord::Created { worktree, .. } = &mut created else {
        unreachable!()
    };
    *worktree = archived_ws.clone();
    let mgr_idx = window.store_recorded_chat(&created, &[]);
    window
        .mutator
        .chat_store
        .write_chat_archived(mgr_id, true)
        .unwrap();
    window.attach_host(mgr_idx);
    let entry = &mut window.mutator.chats[mgr_idx];
    entry.chat.archived = true;
    entry.shared.host_revision = 11;
    entry.shared.host_retirement_safe = true;
    entry.shared.workspace_present = true;

    window.mutator.reconcile_archived_workspaces();
    let retire = window
        .host_request()
        .expect("retirement without manager snapshot");
    assert!(matches!(
        retire.command,
        ChatHostWireCommand::Retire {
            expected_revision: 11
        }
    ));
    assert!(window.mutator.pending_workspace_cleanups.is_empty() && archived_ws.is_dir());

    let admissions = window.mutator.readiness.cleanup_admissions;
    window.report_merge_manager_holding(snap.proposals);
    accept_host_command_and_poll(&mut window, retire, "retired");
    assert!(window.mutator.chats[mgr_idx].shared.host.is_none());
    window.mutator.reconcile_archived_workspaces();
    assert!(window.mutator.pending_workspace_cleanups.is_empty() && archived_ws.is_dir());
    assert_eq!(window.mutator.readiness.cleanup_admissions, admissions);

    window.report_idle_merge_manager();
    window.mutator.reconcile_archived_workspaces();
    assert_eq!(window.mutator.readiness.cleanup_admissions, admissions + 1);
    window.settle_filesystem();
}

#[test]
fn guardian_backoff_retirement_cadence_and_handover_rules() {
    let origin = seeddesk_core::clock::behaviour();

    // 1. Per-chat bounded guardian recovery backoff resets only after stability window.
    let mut backoffs = BTreeMap::new();
    let chat = "00000000000000000000000000000031";
    let other = "00000000000000000000000000000032";
    assert_eq!(
        record_guardian_recovery_failure(&mut backoffs, chat, origin),
        CHAT_HOST_RECOVERY_RETRY_INITIAL
    );
    assert_eq!(
        record_guardian_recovery_failure(&mut backoffs, other, origin),
        CHAT_HOST_RECOVERY_RETRY_INITIAL
    );
    let mut now = origin;
    for expected in 2..=20 {
        now += Duration::from_secs(1);
        assert!(
            record_guardian_recovery_failure(&mut backoffs, chat, now)
                <= CHAT_HOST_RECOVERY_RETRY_MAX
        );
        assert_eq!(backoffs[chat].failures, expected);
    }
    assert_eq!(
        guardian_chat_host_recovery_delay(u32::MAX),
        CHAT_HOST_RECOVERY_RETRY_MAX
    );

    record_guardian_recovery_success(&mut backoffs, chat, true, now);
    let recovered_at = backoffs[chat].recovered_at.unwrap();
    let early = recovered_at + CHAT_HOST_RECOVERY_STABLE_WINDOW - Duration::from_millis(1);
    record_guardian_recovery_failure(&mut backoffs, chat, early);
    assert_eq!(backoffs[chat].failures, 22);
    record_guardian_recovery_success(&mut backoffs, chat, true, early);
    record_guardian_recovery_success(
        &mut backoffs,
        chat,
        false,
        early + CHAT_HOST_HEALTH_CHECK_INTERVAL,
    );
    assert_eq!(backoffs[chat].failures, 23);
    let stable = early + CHAT_HOST_RECOVERY_STABLE_WINDOW;
    assert_eq!(
        record_guardian_recovery_failure(&mut backoffs, chat, stable),
        CHAT_HOST_RECOVERY_RETRY_INITIAL
    );
    assert_eq!(backoffs[chat].failures, 1);
    record_guardian_recovery_success(&mut backoffs, other, false, stable);
    assert_eq!(backoffs[other].failures, 0);
    assert_eq!(
        backoffs[other].next_attempt,
        stable + CHAT_HOST_HEALTH_CHECK_INTERVAL
    );

    let looping = "00000000000000000000000000000033";
    let mut t = origin;
    for expected in 1..=20 {
        record_guardian_recovery_success(&mut backoffs, looping, true, t);
        assert_eq!(backoffs[looping].failures, expected);
        let step = backoffs[looping].next_attempt.duration_since(t);
        assert_eq!(
            step,
            guardian_chat_host_recovery_delay(expected).max(CHAT_HOST_HEALTH_CHECK_INTERVAL)
        );
        t += step;
    }
    let stable_check = backoffs[looping].recovered_at.unwrap() + CHAT_HOST_RECOVERY_STABLE_WINDOW;
    record_guardian_recovery_success(&mut backoffs, looping, false, stable_check);
    assert_eq!(
        (backoffs[looping].failures, backoffs[looping].recovered_at),
        (0, None)
    );

    // Stale guardian result releases attempt without resurrecting; valid failure schedules retry.
    let mut queue = VecDeque::new();
    let mut attempted = BTreeSet::from([looping.to_owned()]);
    let mut retry_backoffs = BTreeMap::new();
    assert_eq!(
        schedule_guardian_recovery_retry(
            &mut queue,
            &mut attempted,
            &mut retry_backoffs,
            looping,
            false,
            origin
        ),
        None
    );
    assert!(!attempted.contains(looping) && queue.is_empty());
    attempted.insert(looping.to_owned());
    assert_eq!(
        schedule_guardian_recovery_retry(
            &mut queue,
            &mut attempted,
            &mut retry_backoffs,
            looping,
            true,
            origin
        ),
        Some(CHAT_HOST_RECOVERY_RETRY_INITIAL)
    );
    assert_eq!(queue.pop_front().as_deref(), Some(looping));

    // 2. Archived host retirement cadence is single-flight, interval-bounded, and respects deleting/hostless states.
    let (_tmp, _store, mut entry) = archived_entry_with_host(
        "00000000000000000000000000000041",
        4,
        "i-41-cadence.sock",
        9,
    );
    let now = seeddesk_core::clock::behaviour();
    assert_eq!(archived_host_retirement_revision(&entry, now), Some(9));
    entry.shared.host_retirement_in_flight = true;
    assert_eq!(archived_host_retirement_revision(&entry, now), None);
    entry.shared.host_retirement_in_flight = false;
    entry.shared.next_host_retirement = now + ARCHIVED_HOST_RETIREMENT_RETRY_INTERVAL;
    assert_eq!(archived_host_retirement_revision(&entry, now), None);
    let due = now + ARCHIVED_HOST_RETIREMENT_RETRY_INTERVAL;
    assert_eq!(archived_host_retirement_revision(&entry, due), Some(9));
    entry.chat.deleting = true;
    assert_eq!(archived_host_retirement_revision(&entry, due), None);
    entry.chat.deleting = false;
    entry.shared.host = None;
    assert_eq!(archived_host_retirement_revision(&entry, due), None);

    let mut core = ConversationCore::new(ChatAgent::Mixed);
    core.voice = Some(AgentModel::ClaudeOpus);
    assert!(core.push_user_message_with_item(Some("user:handed-over"), "start"));
    assert!(core.complete_assistant_item("answer", "done"));
    core.apply_and_record(TranscriptRecord::System {
        text: "window notice".to_owned(),
        at_unix_ms: None,
    });
    assert!(core.push_user_message_with_item(Some("user:steered"), "taller"));
    assert_eq!(
        core.mixed_feed_mark_after(1, AgentModel::ClaudeOpus, "user:steered", Speaker::User),
        Some(4)
    );
    assert_eq!(
        core.mixed_feed_mark_after(1, AgentModel::CodexSol, "user:steered", Speaker::User),
        None
    );
    assert_eq!(
        core.mixed_feed_mark_after(0, AgentModel::ClaudeOpus, "user:steered", Speaker::User),
        None
    );
    core.transcript_base = 2;
    assert_eq!(
        core.mixed_feed_mark_after(1, AgentModel::ClaudeOpus, "user:steered", Speaker::User),
        None
    );

    for (status, releases) in [
        (ChatStatus::Ready, true),
        (ChatStatus::UsageLimited, true),
        (ChatStatus::CapacityLimited, true),
        (ChatStatus::TransientError, true),
        (ChatStatus::CredentialLimited, true),
        (ChatStatus::Failed("restart".to_owned()), true),
        (ChatStatus::Connecting, false),
        (ChatStatus::Waiting, false),
        (ChatStatus::Streaming, false),
        (ChatStatus::Stalled, false),
        (ChatStatus::TransportProblem("reset".to_owned()), false),
    ] {
        assert_eq!(status.releases_the_worktree(), releases, "{status:?}");
    }

    let ready = ChatStatus::Ready;
    assert_eq!(
        handover_blocker_for(SharedHandoverAction::DispatchPrivate, false, &ready, 0, 0),
        None
    );
    assert_eq!(
        handover_blocker_for(SharedHandoverAction::ResumeLocally, false, &ready, 0, 0),
        None
    );
    assert_eq!(
        handover_blocker_for(SharedHandoverAction::ProbeOwner, false, &ready, 0, 0),
        Some(HandoverBlocker::ForeignOwner)
    );
    assert_eq!(
        handover_blocker_for(SharedHandoverAction::Wait, true, &ready, 0, 0),
        Some(HandoverBlocker::Settling)
    );
    assert_eq!(
        handover_blocker_for(SharedHandoverAction::Wait, false, &ready, 2, 0),
        Some(HandoverBlocker::LeftoverWork)
    );
    assert_eq!(
        handover_blocker_for(SharedHandoverAction::Wait, false, &ready, 0, 1),
        Some(HandoverBlocker::LeftoverWork)
    );
    assert_eq!(
        handover_blocker_for(
            SharedHandoverAction::Wait,
            false,
            &ChatStatus::Streaming,
            0,
            0
        ),
        Some(HandoverBlocker::Working)
    );
    for silent in [
        ChatStatus::Stalled,
        ChatStatus::TransportProblem("reset".to_owned()),
    ] {
        assert_eq!(
            handover_blocker_for(SharedHandoverAction::Wait, false, &silent, 0, 0),
            Some(HandoverBlocker::SilentTurn)
        );
    }
    assert!(HandoverBlocker::SilentTurn
        .sentence("Claude Opus 5", 0, 0)
        .contains("stop it"));
    assert!(HandoverBlocker::LeftoverWork
        .sentence("Codex Sol", 1, 0)
        .contains("1 background task"));
    assert!(HandoverBlocker::LeftoverWork
        .sentence("Codex Sol", 0, 3)
        .contains("3 collaboration agents"));
}

#[test]
fn archived_host_busy_retention_retirement_and_worktree_removal() {
    let (_temporary, host, mut chat) = test_hosted_single_chat(61);
    chat.recorder
        .as_mut()
        .unwrap()
        .record(&TranscriptRecord::System {
            text: "non-empty chat".to_owned(),
            at_unix_ms: Some(2),
        })
        .unwrap();
    let store = host.session.ownership.store.clone();
    let identity = host.session.workspace.identity.clone();
    let repository = host.session.workspace.canonical_root.clone();
    let worktree = host.session.workspace.path.clone();
    let branch = host.session.workspace.branch.clone();
    let base_branch = host.session.workspace.base_branch.clone();
    let base_oid = host.session.workspace.base_oid.clone();
    let worktrees_on_demand = host.session.workspace.layout == crate::WorkspaceLayout::Workspace;
    let head = head_of(&worktree);
    let epoch = "11111111-2222-4333-8444-555555555555";
    let nonce = "0123456789abcdef0123456789abcdef";
    let mut runtime = test_chat_host_runtime(host, chat, epoch, nonce, "i-61-archived.sock");
    let observe = |rt: &mut ChatHostRuntime, req_id: &str| {
        let resp = rt.answer_ipc(&test_chat_host_wire_request(
            req_id,
            epoch,
            nonce,
            test_snapshot_command(),
        ));
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = resp.payload else {
            unreachable!()
        };
        snapshot
    };

    // 1. Busy archived host refuses retirement and retains owner & quiescence locks.
    runtime.core.status = ChatStatus::Streaming;
    store.write_chat_archived(&identity, true).unwrap();
    let (entries, unreadable) = restore_stored_chats(&store).unwrap();
    assert!(unreadable.is_empty());
    let mut entry = entries
        .into_iter()
        .find(|e| e.identity() == identity)
        .unwrap();
    assert!(entry.chat.archived && !entry.chat.deleting && entry.shared.host.is_some());
    let now = seeddesk_core::clock::behaviour();
    assert_eq!(archived_host_retirement_revision(&entry, now), None);

    let working = observe(&mut runtime, "30303030-4040-4505-8606-707070707070");
    entry.shared.host_retirement_safe = chat_host_snapshot_is_safe_to_retire(&working);
    entry.shared.host_revision = working.revision;
    assert_eq!(archived_host_retirement_revision(&entry, now), None);
    let refused = runtime.answer_ipc(&test_chat_host_wire_request(
        "40404040-5050-4606-8707-808080808080",
        epoch,
        nonce,
        ChatHostWireCommand::Retire {
            expected_revision: working.revision,
        },
    ));
    assert!(matches!(
        refused.payload,
        Some(ChatHostWirePayload::Command {
            accepted: false,
            ..
        })
    ));
    assert!(runtime.shutdown_requested_at.is_none());
    assert!(store.read_owner_record(&identity).unwrap().unwrap().active);
    assert!(store.claim_chat_quiescence(&identity).unwrap().is_none());

    // 2. Settling to Ready allows revision-fenced retirement; lingering presence still blocks removal.
    runtime.core.status = ChatStatus::Ready;
    runtime.revision = runtime.revision.wrapping_add(1).max(1);
    let settled = observe(&mut runtime, "50505050-6060-4707-8808-909090909090");
    entry.shared.host_retirement_safe = chat_host_snapshot_is_safe_to_retire(&settled);
    entry.shared.host_revision = settled.revision;
    assert_eq!(
        archived_host_retirement_revision(&entry, now),
        Some(settled.revision)
    );
    entry.chat.archived = false;
    assert_eq!(archived_host_retirement_revision(&entry, now), None);
    entry.chat.archived = true;

    let retired = runtime.answer_ipc(&test_chat_host_wire_request(
        "20202020-3030-4404-8505-606060606060",
        epoch,
        nonce,
        ChatHostWireCommand::Retire {
            expected_revision: settled.revision,
        },
    ));
    assert!(matches!(
        retired.payload,
        Some(ChatHostWirePayload::Command { accepted: true, .. })
    ));
    assert!(runtime.shutdown_requested_at.is_some());
    let released = store.read_owner_record(&identity).unwrap().unwrap();
    assert!(!released.active);
    assert!(released
        .last_stop
        .as_ref()
        .and_then(DurableHostStop::explicit_request_id)
        .is_none());

    let addressed = entry.shared.host.clone().unwrap();
    entry.shared.host_retirement_in_flight = true;
    assert!(!project_host_retirement_response(
        &mut entry.shared,
        &addressed,
        false
    ));
    assert!(!entry.shared.host_retirement_in_flight && entry.shared.host.is_some());
    entry.shared.host_retirement_in_flight = true;
    assert!(project_host_retirement_response(
        &mut entry.shared,
        &addressed,
        true
    ));
    assert!(entry.shared.host.is_none() && !entry.shared.owner_active);
    assert_eq!(archived_host_retirement_revision(&entry, now), None);

    let lingering = store
        .claim_chat_process_presence(&identity)
        .unwrap()
        .unwrap();
    drop(runtime);
    assert!(store.claim_chat_quiescence(&identity).unwrap().is_none());
    drop(lingering);

    // 3. Once kernel locks free, worktree removes cleanly while log & branch survive and restore.
    let deadline = test_deadline(Duration::from_secs(3));
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(
        seeddesk_wait::lock_free(&store.owner_lock_path(&identity), &bound).unwrap()
            && seeddesk_wait::lock_free(&store.process_lock_path(&identity), &bound).unwrap()
    );
    let quiescence = store.claim_chat_quiescence(&identity).unwrap().unwrap();
    let lifecycle = store
        .claim_workspace_lifecycle(&identity, CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .unwrap();
    assert!(remove_archived_chat_workspace(ArchivedWorkspaceRemoval {
        canonical_root: &repository,
        identity: &identity,
        path: &worktree,
        branch: &branch,
        base_branch: &base_branch,
        base_oid: &base_oid,
        worktrees_on_demand,
        process_exclusion: &quiescence._processes,
        lifecycle: &lifecycle,
    })
    .unwrap());
    assert!(!worktree.exists() && store.log_path(&identity).exists());
    assert_eq!(
        checkout_git_stdout(
            &repository,
            &["rev-parse", &format!("refs/heads/{branch}")],
            "branch"
        )
        .unwrap()
        .trim(),
        head
    );
    drop((quiescence, lifecycle));
    store.write_chat_archived(&identity, false).unwrap();
    let restored = ChatWorkspace::attach_or_recreate(
        &repository,
        &identity,
        &worktree,
        &branch,
        &base_branch,
        &base_oid,
    )
    .unwrap();
    assert_eq!(head_of(&restored.path), head);
}

#[test]
fn deferred_cleanup_retries_scan_budget_and_manager_fences() {
    seeddesk_test_seal::seal_test!();

    // 1. Deferred cleanup retries on deadline, clears on Nothing/restore/removal, and yields to queued fences.
    let mut window = HeadlessMutator::open();
    window.report_idle_merge_manager();
    let id1 = "00000000000000000000000000000cc1";
    let idx1 = window.store_recorded_chat(&test_created_record(id1, 6), &[]);
    window.mutator.chats[idx1].chat.archived = true;
    window.mutator.chats[idx1].shared.workspace_present = false;
    let path1 = window.mutator.chats[idx1].shared.directory.clone();
    deliver_workspace_cleanup(&mut window, id1, path1, WorkspaceCleanupOutcome::Deferred);
    let due = window.mutator.readiness.cleanup_retry[id1];
    window.mutator.retry_deferred_workspace_cleanups();
    assert!(window.mutator.pending_workspace_cleanups.is_empty());
    window.advance(due.saturating_duration_since(seeddesk_core::clock::behaviour()));
    window.mutator.retry_deferred_workspace_cleanups();
    assert_eq!(window.mutator.pending_workspace_cleanups.len(), 1);
    assert!(window.mutator.pending_workspace_cleanups.contains(id1));
    let completed = window.take_workspace_cleanup();
    assert_eq!(completed.outcome.unwrap(), WorkspaceCleanupOutcome::Nothing);
    deliver_workspace_cleanup(
        &mut window,
        id1,
        completed.path,
        WorkspaceCleanupOutcome::Nothing,
    );
    assert!(window.mutator.readiness.cleanup_retry.is_empty());
    window.advance(Duration::from_secs(60));
    window.mutator.retry_deferred_workspace_cleanups();
    assert!(window.mutator.pending_workspace_cleanups.is_empty());

    let path1 = window.mutator.chats[idx1].shared.directory.clone();
    deliver_workspace_cleanup(&mut window, id1, path1, WorkspaceCleanupOutcome::Deferred);
    window.mutator.chats[idx1].chat.archived = false;
    window.mutator.models_changed();
    assert!(window.mutator.readiness.cleanup_retry.is_empty());
    window
        .mutator
        .readiness
        .cleanup_retry
        .insert(id1.to_owned(), due);
    assert!(window.mutator.remove_chat_entry_by_identity(id1));
    assert!(window.mutator.readiness.cleanup_retry.is_empty());

    // Cleanup retry adopts newly queued manager fences before admitting work.
    let id2 = "00000000000000000000000000000cc2";
    let idx2 = window.store_recorded_chat(&test_created_record(id2, 6), &[]);
    window.mutator.chats[idx2].chat.archived = true;
    window
        .mutator
        .readiness
        .cleanup_retry
        .insert(id2.to_owned(), seeddesk_core::clock::behaviour());
    let before = window.mutator.readiness.cleanup_admissions;
    window.report_merge_manager_holding(vec![test_proposal(
        &format!("mutator/{id2}/chat-6"),
        ProposalStatus::Queued,
    )]);
    assert_eq!(window.mutator.readiness.cleanup_admissions, before);
    assert!(window.mutator.readiness.cleanup_retry.is_empty());

    // 2. Scan budget and worker capacity continue in bounded slices and become quiet cleanly.
    let mut w2 = HeadlessMutator::open();
    let count = 2 * MAX_WORKSPACE_CLEANUP_SCANS_PER_POLL + 1;
    w2.report_merge_manager_holding(
        (0..count)
            .map(|id| {
                test_proposal(
                    &format!("mutator/{id:032x}/chat-{}", id + 1),
                    ProposalStatus::Queued,
                )
            })
            .collect(),
    );
    for id in 0..count {
        let identity = format!("{id:032x}");
        let idx = w2.store_recorded_chat(&test_created_record(&identity, id as u64 + 1), &[]);
        w2.mutator.chats[idx].chat.archived = true;
    }
    for id in 0..MAX_WORKSPACE_CLEANUPS {
        w2.mutator
            .pending_workspace_cleanups
            .insert(format!("busy-{id}"));
    }
    w2.mutator.readiness.manager = false;
    w2.mutator.reconcile_archived_workspaces();
    assert_eq!(w2.mutator.readiness.cleanup_remaining, Some(count));
    assert!(!w2.mutator.readiness.manager);
    deliver_workspace_cleanup(
        &mut w2,
        "busy-0",
        PathBuf::new(),
        WorkspaceCleanupOutcome::Nothing,
    );
    let mut slices = 0;
    while std::mem::take(&mut w2.mutator.readiness.manager) {
        w2.mutator.reconcile_archived_workspaces();
        slices += 1;
        assert!(slices <= 3);
    }
    assert_eq!(slices, 3);
    assert_eq!(w2.mutator.readiness.cleanup_remaining, None);
    assert!(w2.mutator.readiness.cleanup_retry.is_empty());
}

#[test]
fn codex_usage_exchange_meters_and_hover_card() {
    // 1. Codex app-server declared rate-limit exchange (no thread creation).
    let temporary = tempfile::tempdir().unwrap();
    let mut limits = codex_rate_limits_result();
    limits["rateLimitsByLimitId"]["codex"]["credits"] = json!({
        "hasCredits": true, "unlimited": false, "balance": "12500"
    });
    let executable = fake_codex_app_server(
        temporary.path(),
        &json!({"id": CODEX_USAGE_REQUEST_ID, "result": limits}).to_string(),
    );
    let reading = read_codex_usage(&executable).unwrap();
    assert_eq!(reading.limit_resets_available, Some(1));
    assert_eq!(reading.credits_balance.as_deref(), Some("12500"));
    assert_eq!(reading.windows.len(), 3);
    assert_eq!(
        (
            reading.windows[0].label.as_str(),
            reading.windows[0].scope.as_deref(),
            reading.windows[0].used_percent
        ),
        ("weekly", None, 90)
    );
    assert_eq!(
        reading.windows[2].scope.as_deref(),
        Some("GPT-5.3-Codex-Spark")
    );
    let requests = codex_double_requests(temporary.path());
    let methods: Vec<_> = requests
        .iter()
        .map(|r| r["method"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        methods,
        vec!["initialize", "initialized", "account/rateLimits/read"]
    );
    assert_eq!(requests[0]["id"], json!(INITIALIZE_REQUEST_ID));
    assert_eq!(requests[2]["id"], json!(CODEX_USAGE_REQUEST_ID));

    assert_eq!(usage_limit_resets_text(0), "0 resets");
    assert_eq!(usage_limit_resets_text(1), "1 reset");
    let mut row = usage_row(Backend::Codex, &UsageReading::Pending, 0);
    for (resets, balance, expected) in [
        (
            Some(0),
            Some("12345.6789010000"),
            Some("0 resets | 12345.68 credits"),
        ),
        (Some(1), Some("1"), Some("1 reset | 1.00 credit")),
        (None, Some("0"), Some("0.00 credits")),
        (Some(2), None, Some("2 resets")),
        (None, None, None),
    ] {
        row.limit_resets_available = resets;
        row.credits_balance = balance.map(str::to_owned);
        assert_eq!(usage_account_facts_text(&row).as_deref(), expected);
    }

    for (left, reset, expected) in [
        (3, Some(2), usage_ample_color()),
        (50, Some(50), usage_ample_color()),
        (49, Some(50), usage_low_color()),
        (40, Some(50), usage_low_color()),
        (39, Some(50), usage_spent_color()),
        (80, Some(100), usage_spent_color()),
        (50, None, usage_ample_color()),
        (49, None, usage_low_color()),
        (20, None, usage_low_color()),
        (19, None, usage_spent_color()),
    ] {
        assert_eq!(usage_share_color(left, reset), expected);
    }

    let font = test_font();
    let row_width = DEFAULT_SIDEBAR_WIDTH - SIDEBAR_PADDING * 2;
    let short_err = usage_failure_lines(
        &font,
        "no stored Claude credential; run claude auth login",
        row_width,
    );
    assert_eq!(short_err.len(), 2);
    assert_eq!(
        short_err.join(" "),
        "no stored Claude credential; run claude auth login"
    );
    let long_err = usage_failure_lines(&font, &"provider prose ".repeat(20), row_width);
    assert_eq!(long_err.len(), 2);
    assert!(long_err[1].ends_with('\u{2026}'));
    assert!(long_err.iter().all(|l| text_width(
        &font,
        l,
        seeddesk_ui::appearance::text_pixels(10.5)
    ) <= row_width as f32));

    const HOUR_MS: u64 = 3_600_000;
    const DAY_MS: u64 = 24 * HOUR_MS;
    let now = 1_786_200_000_000;
    let win = |label: &str, used_percent: u32, rem: Option<u64>| UsageWindow {
        label: label.to_owned(),
        scope: None,
        used_percent,
        resets_at_unix_ms: rem.map(|r| now + r),
    };
    let mut snapshot = UsageSnapshot::default();
    snapshot
        .provider_mut(UsageProvider::Codex)
        .record_reading(vec![win("weekly", 40, Some(7 * DAY_MS / 4))], now);
    snapshot.provider_mut(UsageProvider::Claude).record_reading(
        vec![
            win("weekly", 20, Some(7 * DAY_MS / 2)),
            win("session", 92, Some(HOUR_MS)),
        ],
        now,
    );
    let rows = usage_rows(
        &UsageReading::Published(Box::new(snapshot), None, None),
        now,
    );
    let read_out = |r: &UsageRow| {
        usage_time_lines(r)
            .iter()
            .map(|l| (l.label.clone(), usage_time_text(l)))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        read_out(&rows[0]),
        vec![("weekly".to_owned(), "25%".to_owned())]
    );
    assert_eq!(
        read_out(&rows[1]),
        vec![
            ("weekly".to_owned(), "50%".to_owned()),
            ("session".to_owned(), "20%".to_owned())
        ]
    );
    assert!(read_out(&rows[2]).is_empty());
    assert_eq!(rows[0].reset_remaining_percent, Some(25));

    let mut undated = UsageSnapshot::default();
    undated
        .provider_mut(UsageProvider::Codex)
        .record_reading(vec![win("weekly", 40, None)], now);
    let undated_rows = usage_rows(&UsageReading::Published(Box::new(undated), None, None), now);
    assert_eq!(
        read_out(&undated_rows[0]),
        vec![("weekly".to_owned(), "—".to_owned())]
    );
    assert!(usage_time_lines(&usage_row(
        Backend::Codex,
        &UsageReading::Unreadable("torn".to_owned()),
        now
    ))
    .is_empty());
    assert!(usage_time_lines(&usage_row(Backend::Codex, &UsageReading::Pending, now)).is_empty());

    let width = DEFAULT_SIDEBAR_WIDTH;
    let row_h = usage_row_height() + USAGE_ROW_GAP;
    let top = row_h;
    let canvas_h = row_h * 3;
    let mut pixels = vec![0u8; (width * canvas_h * 4) as usize];
    let claude_row = UsageRow {
        backend: Backend::Claude,
        security: None,
        account_label: None,
        account: None,
        limit_resets_available: None,
        credits_balance: None,
        remaining_percent: None,
        reset_remaining_percent: None,
        detail: String::new(),
        window: String::new(),
        failed: false,
        stale: None,
        submeters: vec![
            UsageSubmeter {
                label: "weekly".to_owned(),
                remaining_percent: 80,
                reset_remaining_percent: Some(30),
                detail: "2d 3h".to_owned(),
            },
            UsageSubmeter {
                label: "session".to_owned(),
                remaining_percent: 8,
                reset_remaining_percent: Some(40),
                detail: "2h".to_owned(),
            },
        ],
    };
    render_usage_row(
        &mut Canvas::over(&mut pixels, width, canvas_h, 1.0),
        &font,
        top,
        row_width,
        &claude_row,
    );
    assert!(pixels.as_chunks::<4>().0.iter().enumerate().all(|(i, p)| {
        let y = i as i32 / width;
        p.iter().all(|c| *c == 0) || (top..top + row_h).contains(&y)
    }));
    let has_color = |cols: std::ops::Range<i32>, color: Color| {
        (top..top + row_h).any(|y| {
            cols.clone().any(|x| {
                let idx = ((y * width + x) * 4) as usize;
                pixels[idx..idx + 3] == [color.2, color.1, color.0]
            })
        })
    };
    let left = SIDEBAR_PADDING..SIDEBAR_PADDING + row_width / 2;
    let right = SIDEBAR_PADDING + row_width / 2..SIDEBAR_PADDING + row_width;
    assert!(has_color(left.clone(), usage_ample_color()) && !has_color(left, usage_spent_color()));
    assert!(
        has_color(right.clone(), usage_spent_color()) && !has_color(right, usage_ample_color())
    );

    let lines = |n: usize| -> Vec<UsageTimeLine> {
        (0..n)
            .map(|i| UsageTimeLine {
                label: format!("window {i}"),
                left_percent: Some(50),
            })
            .collect()
    };
    for h in [480_u32, 720, 1440] {
        let panel = usage_panel_area(DEFAULT_SIDEBAR_WIDTH, h);
        for index in 0..Backend::ACCOUNT_BACKED.len() {
            let r = usage_row_area(panel, index);
            let card = usage_hover_card(
                &font,
                DEFAULT_SIDEBAR_WIDTH,
                1200,
                h,
                r,
                &lines(2),
                None,
                None,
            );
            assert!(card.x >= DEFAULT_SIDEBAR_WIDTH);
            assert!(
                card.x + card.width <= 1200 - USAGE_HOVER_MARGIN
                    && card.y >= USAGE_HOVER_MARGIN
                    && card.y + card.height <= i32::try_from(h).unwrap() - USAGE_HOVER_MARGIN
            );
        }
    }
    let sample_row = usage_row_area(usage_panel_area(DEFAULT_SIDEBAR_WIDTH, 720), 0);
    let one = usage_hover_card(
        &font,
        DEFAULT_SIDEBAR_WIDTH,
        1200,
        720,
        sample_row,
        &lines(1),
        None,
        None,
    );
    let three = usage_hover_card(
        &font,
        DEFAULT_SIDEBAR_WIDTH,
        1200,
        720,
        sample_row,
        &lines(3),
        None,
        None,
    );
    assert_eq!(three.height - one.height, 2 * usage_hover_line_height());
    assert!(
        usage_hover_heading_height() > 0
            && usage_hover_heading_baseline() > 0
            && usage_hover_heading_baseline() <= usage_hover_heading_height()
            && usage_hover_text_baseline() > 0
            && usage_hover_text_baseline() <= usage_hover_line_height()
    );
    assert_ne!(usage_reset_marker_color(), usage_ample_color());
    let narrow = usage_hover_card(
        &font,
        DEFAULT_SIDEBAR_WIDTH,
        300,
        720,
        sample_row,
        &lines(2),
        None,
        None,
    );
    assert!(narrow.x >= USAGE_HOVER_MARGIN && narrow.x + narrow.width <= 300 - USAGE_HOVER_MARGIN);
    let with_facts = usage_hover_card(
        &font,
        168,
        300,
        720,
        Area {
            x: 14,
            y: 400,
            width: 140,
            height: usage_row_height(),
        },
        &lines(1),
        None,
        Some("0 resets | 9007199254740993.13 credits"),
    );
    let mut card_px = vec![0u8; 300 * 720 * 4];
    render_usage_hover_card(
        &mut Canvas::over(&mut card_px, 300, 720, 1.0),
        168,
        300,
        720,
        &font,
        Area {
            x: 14,
            y: 400,
            width: 140,
            height: usage_row_height(),
        },
        &lines(1),
        None,
        Some("0 resets | 9007199254740993.13 credits"),
    );
    assert!(card_px.as_chunks::<4>().0.iter().enumerate().all(|(i, p)| {
        p.iter().all(|c| *c == 0) || with_facts.contains((i % 300) as f64, (i / 300) as f64)
    }));
}

#[test]
fn sidebar_bottom_layout_source_inspector_and_cli_menu() {
    seeddesk_test_seal::seal_test!();

    let stride = chat_row_height() + CHAT_ROW_GAP;
    for height in [480_u32, 720, 1080, 1440] {
        let usage = usage_panel_area(DEFAULT_SIDEBAR_WIDTH, height);
        let release_gate = crate::release_gate_row_area(DEFAULT_SIDEBAR_WIDTH, height);
        let row = crate::manager_row_area(DEFAULT_SIDEBAR_WIDTH, height);
        let hunt = crate::flake_hunt_button_area(DEFAULT_SIDEBAR_WIDTH, height);
        let manager = merge_manager_button_area(DEFAULT_SIDEBAR_WIDTH, height, true);
        let archive = archive_toggle_area(DEFAULT_SIDEBAR_WIDTH, height, true);
        assert!(usage.height > 0 && usage.height <= base_usage_panel_height());
        let wl = crate::wishlist_button_area(DEFAULT_SIDEBAR_WIDTH);
        assert!(usage.y >= wl.y + wl.height);
        assert_eq!(row.y + row.height + MANAGER_ROW_BOTTOM_GAP, archive.y);
        assert_eq!((hunt.y, hunt.height), (row.y, row.height));
        if crate::release_gate_shares_the_archive_row(height) {
            assert_eq!((manager.y, manager.height), (row.y, row.height));
            assert_eq!(
                (release_gate.y, release_gate.height),
                (archive.y, archive.height)
            );
            assert_eq!(usage.y + usage.height + USAGE_PANEL_BOTTOM_GAP, row.y);
        } else {
            assert_eq!(
                manager.y + manager.height + crate::RELEASE_GATE_ROW_GAP,
                row.y
            );
            assert_eq!((release_gate.y, release_gate.height), (row.y, row.height));
            assert!(hunt.x + hunt.width < release_gate.x);
            assert_eq!(usage.y + usage.height + USAGE_PANEL_BOTTOM_GAP, manager.y);
        }

        let capacity = sidebar_chat_capacity(
            usage_adjusted_height(height, Backend::ACCOUNT_BACKED.len(), true),
            false,
        );
        let visible: Vec<_> = (0..capacity).collect();
        let target = |x: i32, y: i32| {
            sidebar_target(
                (f64::from(x), f64::from(y)),
                DEFAULT_SIDEBAR_WIDTH,
                height,
                0,
                &visible,
                false,
            )
        };
        assert_eq!(target(DEFAULT_SIDEBAR_WIDTH / 2, usage.y + 4), None);
        assert_eq!(
            target(hunt.x + hunt.width / 2, row.y + row.height / 2),
            Some(ClickTarget::FlakeHuntRow)
        );
        assert_eq!(
            target(
                manager.x + manager.width / 2,
                manager.y + manager.height / 2
            ),
            Some(ClickTarget::MergeManager)
        );
        assert_eq!(
            target(hunt.x + hunt.width + 1, row.y + row.height / 2),
            None
        );
        assert_eq!(
            target(
                release_gate.x + release_gate.width / 2,
                release_gate.y + release_gate.height / 2
            ),
            Some(ClickTarget::ReleaseGateRow)
        );

        assert_eq!(
            usage_panel_area_for_rows(DEFAULT_SIDEBAR_WIDTH, height, 0, true).height,
            0
        );
        for rows in 0..=Backend::ACCOUNT_BACKED.len() {
            let panel = usage_panel_area_for_rows(DEFAULT_SIDEBAR_WIDTH, height, rows, true);
            assert_eq!(panel.y + panel.height, usage.y + usage.height);
            let cap = sidebar_chat_capacity(usage_adjusted_height(height, rows, true), false);
            assert!(cap >= capacity);
            if height >= 600 {
                let last_bottom = chat_list_top(false)
                    + (i32::try_from(cap).unwrap() - 1) * stride
                    + chat_row_height();
                assert!(last_bottom <= panel.y && last_bottom + stride + CHAT_ROW_GAP > panel.y);
            }
        }

        for (index, backend) in Backend::ACCOUNT_BACKED.into_iter().enumerate() {
            let r = usage_row_area(usage, index);
            assert!(r.y >= usage.y && r.y + r.height <= usage.y + usage.height);
            let pt = middle(r);
            let nodes = usage_widget_nodes(DEFAULT_SIDEBAR_WIDTH, height, pt);
            assert_eq!(
                widget_labels(&nodes),
                vec!["Subscription usage", &format!("{} usage", backend.label())]
            );
            assert!(nodes
                .iter()
                .all(|n| !n.interactive && n.region.contains(WidgetPoint { x: pt.0, y: pt.1 })));
        }
        assert!(usage_widget_nodes(
            DEFAULT_SIDEBAR_WIDTH,
            height,
            (f64::from(usage.x + 4), f64::from(usage.y - 1))
        )
        .is_empty());
    }

    let font = test_font();
    let width = i32::try_from(INITIAL_WIDTH).unwrap();
    let height = i32::try_from(INITIAL_HEIGHT).unwrap();
    let sidebar = DEFAULT_SIDEBAR_WIDTH;
    let content_top = content_top();
    let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
    let sent_at = now_unix_ms();
    chat.messages.push(test_message_at(
        Speaker::User,
        "hello from the reader",
        Some(sent_at),
    ));
    chat.messages.push(test_message_at(
        Speaker::Agent,
        "hello from the agent",
        Some(sent_at),
    ));
    let layout = test_layout_transcript(&font, &chat, width, height);
    let visible = visible_blocks(
        layout.flow_heights(),
        layout.band_top,
        layout.band_bottom,
        layout.offset_from_end(chat.scroll),
    );
    assert_eq!(visible.len(), 2);
    let band = Area {
        x: sidebar,
        y: layout.band_top,
        width: width.saturating_sub(sidebar).max(1),
        height: layout.band_bottom.saturating_sub(layout.band_top).max(1),
    };
    let today = local_civil_time(sent_at);
    let inspect = |pos: (f64, f64)| {
        transcript_inspection_nodes(
            &font,
            &chat,
            sidebar,
            width,
            height,
            content_top,
            false,
            None,
            1,
            1.0,
            band,
            pos,
        )
    };
    assert_eq!(
        widget_labels(&inspect((
            f64::from(sidebar + 8),
            f64::from(layout.band_top + 4)
        ))),
        vec!["Conversation transcript"]
    );
    for (index, top) in visible {
        let block = &layout.blocks[index];
        let speaker = message_speaker_label(&chat, &block.message, block.standing);
        let msg_area = message_block_area(sidebar, width, block, top);
        let bubble_pt = (
            f64::from(msg_area.x + msg_area.width / 2),
            f64::from(top + BUBBLE_BLOCK_DROP + block.bubble_height / 2),
        );
        assert_eq!(
            widget_labels(&inspect(bubble_pt)),
            vec![
                "Conversation transcript",
                &format!("Message from {speaker}")
            ]
        );
        let on_reader = block.message.speaker.addresses_the_agent();
        let x = bubble_left(sidebar, width, block);
        let sp_w = text_width(&font, &speaker, message_label_size())
            .ceil()
            .max(1.0) as i32;
        let sp_x = if on_reader {
            x + block.bubble_width - sp_w
        } else {
            x
        };
        let sp_pt = middle(Area {
            x: sp_x,
            y: top,
            width: sp_w,
            height: BUBBLE_BLOCK_DROP,
        });
        assert_eq!(
            widget_labels(&inspect(sp_pt)),
            vec![
                "Conversation transcript",
                &format!("Message from {speaker}"),
                speaker.as_str()
            ]
        );
        assert!(matches!(
            transcript_chrome_at(&font, &chat, block, sidebar, width, top, today, sp_pt),
            Some(TranscriptChrome::Speaker { .. })
        ));
        let time_label = today
            .zip(block.message.at_unix_ms.and_then(local_civil_time))
            .map(|(t, at)| message_time_label(at, t))
            .unwrap();
        let tm_w = text_width(&font, &time_label, message_label_size())
            .ceil()
            .max(1.0) as i32;
        let tm_x = if on_reader {
            sp_x - MESSAGE_LABEL_GAP - tm_w
        } else {
            sp_x + sp_w + MESSAGE_LABEL_GAP
        };
        let tm_pt = (
            f64::from(tm_x + tm_w / 2),
            f64::from(top + BUBBLE_BLOCK_DROP / 2),
        );
        assert!(matches!(
            transcript_chrome_at(&font, &chat, block, sidebar, width, top, today, tm_pt),
            Some(TranscriptChrome::Time { .. })
        ));
    }

    // 3. Usage row secondary click opens CLI menu only for rows with accounts, dismisses on Escape, and reports launch failure.
    let mut headless = HeadlessMutator::open();
    headless.focus();
    headless.mutator.usage_polling = UsagePolling::Stopped;
    headless.settle_filesystem();
    let account = "0123456789abcdef0123456789abcdef";
    let mut rows = usage_rows(&UsageReading::Pending, 0);
    for r in &mut rows {
        if r.backend == Backend::Claude {
            r.account = Some(account.to_owned());
            r.account_label = Some("Third".to_owned());
        }
    }
    let count = rows.len();
    headless.mutator.usage = rows;
    headless.mutator.frames.invalidate();
    let (w, h) = (headless.mutator.width, headless.mutator.height);
    let panel = usage_panel_area_for_rows(
        headless.mutator.sidebar_width,
        h,
        count,
        headless.mutator.settings.maintainer_mode,
    );
    let on_row = |backend: Backend| {
        let idx = Backend::ALL.iter().position(|b| *b == backend).unwrap();
        middle(usage_row_area_for_rows(panel, idx, count))
    };
    headless.secondary_click(on_row(Backend::Gemini));
    assert!(headless.mutator.usage_menu.is_none() && headless.mutator.chat_menu.is_none());

    headless.secondary_click(on_row(Backend::Claude));
    let menu = headless.mutator.usage_menu.clone().unwrap();
    assert_eq!(
        (menu.provider, menu.account.as_str()),
        (crate::AccountProvider::Claude, account)
    );
    assert_eq!(
        usage_menu_layout(&menu, w, h)
            .items
            .iter()
            .map(|(i, _)| i.label())
            .collect::<Vec<_>>(),
        ["Open in CLI"]
    );
    headless.press_key(Keysym::Escape, None);
    assert!(headless.mutator.usage_menu.is_none());

    headless.secondary_click(on_row(Backend::Claude));
    let menu = headless.mutator.usage_menu.clone().unwrap();
    let (_, item) = usage_menu_layout(&menu, w, h).items[0];
    headless.click_area(item);
    assert!(headless.mutator.usage_menu.is_none());
    headless.settle_filesystem();
    assert!(headless
        .mutator
        .notice
        .as_deref()
        .unwrap()
        .starts_with("Could not open Claude in SeedTerm:"));
}
