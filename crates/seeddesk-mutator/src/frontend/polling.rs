use super::*;
pub(super) use crate::archived_chat_artifacts_may_exist;

/// No additional app scan: only the host's rested assessment can vouch for
/// the app commits of the very same landed proposal.
pub(super) fn landed_app_work_is_current(
    entry: &ChatEntry,
    snapshot: Option<&ManagerSnapshot>,
) -> bool {
    if entry.shared.app_worktrees.is_empty() {
        return true;
    }
    if !super::merge_repair::chat_is_at_rest(entry)
        || entry.shared.host.is_none()
        || entry.shared.workspace_dirty
    {
        return false;
    }
    let Some(landed) = entry.chat.merged.as_deref() else {
        return false;
    };
    snapshot.is_some_and(|snapshot| snapshot.proposals.iter().any(|proposal| {
        chat_identity_in_proposal(&proposal.chat_id) == Some(entry.identity())
            && matches!(&proposal.status, ProposalStatus::Landed { canonical_oid } if canonical_oid == landed)
            && crate::manager::proposal_names_app_heads(proposal, &entry.shared.workspace_app_heads)
            && proposal.repositories.len() == entry.shared.app_worktrees.len()
            && entry.shared.app_worktrees.iter().all(|worktree| entry.shared.workspace_app_heads.iter().any(|(name, _)| name == &worktree.repository))
    }))
}

/// Hold after a refused proposal-conflict handoff before re-offering it; avoids retrying or
/// re-reporting on intermediate paint loops.
const PROPOSAL_CONFLICT_DISPATCH_HOLD: Duration = Duration::from_secs(30);

/// How often a window asks the merge manager for a fresh snapshot while its
/// gate runs, which is how often that gate's job counts and estimated finish
/// can move on screen.
pub(super) const GATE_PROGRESS_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// How long a chat this window asked a host to create is read by name: it
/// waits for that host process to publish the chat's log.
const AWAITED_CHAT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.awaited_chat");

pub(super) fn awaited_chat_now() -> Instant {
    AWAITED_CHAT.now()
}

pub(super) const THINKING_WHOLE_FRAME: Duration = Duration::from_millis(250);

impl Mutator {
    /// A seat failure belongs to the window, not to one conversation, so it is
    /// reported through the notice banner that is visible with or without an
    /// open chat.
    pub(crate) fn report_seat_failure(&mut self, message: String) {
        self.notice = Some(Notice::raw(message));
        self.frames.invalidate();
    }

    pub(super) fn caret_field_open(&self) -> bool {
        a_field_holds_the_caret(CaretState {
            keyboard_focus: self.keyboard_focus,
            modal_consent_open: self.modal_consent_open(),
            new_app_text_field: self.new_app.as_ref().map(|form| form.focus.is_text()),
            template_text_field: self.template_dialog.as_ref().map(|dialog| {
                matches!(
                    dialog,
                    TemplateDialog::Naming { .. } | TemplateDialog::Choosing { writing: true, .. }
                )
            }),
            picker_open: self.picker.is_some(),
            rename_open: self.rename.is_some(),
            raised_card_open: self.window_control_panel_is_open(),
            settings_open: self.settings_open,
            chat_open: self.active_chat.is_some() || self.multi_selection_shown(),
            manager_open: self.manager_open,
        })
    }

    /// Whether the field holding the caret is drawn with it now. A plan for
    /// the screen reader holds the blink still, as it holds the thinking
    /// indicator, so a blinking caret alone never describes the window afresh.
    pub(super) fn caret_visible(&self) -> bool {
        self.composition.preedit.is_some() || self.caret_phase_shown()
    }

    pub(super) fn caret_phase_shown(&self) -> bool {
        if self.reader_planning.get() {
            self.caret_field_open()
        } else {
            self.caret_shown
        }
    }

    /// Resets caret blink to solid and scrolls the multiline field back to the caret, undoing any
    /// wheel scroll away from the active edit.
    pub(crate) fn restart_caret(&mut self) {
        self.readiness.drafts = true;
        self.readiness.dialogs = true;
        self.reveal_message_field_caret();
        if self
            .new_app
            .as_ref()
            .is_some_and(|form| form.focus == NewAppField::Description)
        {
            self.reveal_new_app_description_caret();
        }
        self.reveal_template_message_caret();
        self.reveal_keep_going_caret();
        self.caret_origin = seeddesk_core::clock::behaviour();
        self.caret_shown = self.caret_field_open();
        self.frames.invalidate();
    }

    pub(crate) fn ease_faces(&mut self) {
        if crate::ui::skins::motion::owes_a_frame() {
            self.invalidate_presentation();
        }
    }

    pub(super) fn blink_caret(&mut self) {
        let shown = self.caret_field_open()
            && caret_is_visible(seeddesk_core::clock::behaviour_since(self.caret_origin));
        if shown != self.caret_shown {
            self.caret_shown = shown;
            self.invalidate_presentation();
        }
    }

    /// Returns None when overlays (merge manager, picker, dialogs) cover conversations so an
    /// obscured bubble never triggers redraws.
    pub(super) fn thinking_indicator_step(&self) -> Option<u64> {
        if self.content_panel_open()
            || self.picker.is_some()
            || self.template_dialog.is_some()
            || self.modal_consent_open()
        {
            return None;
        }
        // Every pane shares the one bounce, so the indicator runs while any
        // chat on screen is working.
        self.shown_chat_indices()
            .into_iter()
            .any(|index| self.chats[index].agent_is_working())
            .then(|| thinking_step(seeddesk_core::clock::behaviour_since(self.thinking_origin)))
    }

    /// Advance the thinking indicator's bounce, redrawing on exactly the
    /// frames where it moves on screen. Starting or stopping it changes the
    /// conversation's layout and always redraws; a step between only moves
    /// the dots, so it redraws only while they stand in view, and a step
    /// asked of a window owing no other change is drawn into the frame it
    /// already has. A coordinator whose children keep working would
    /// otherwise redraw its whole window thirty times a second.
    ///
    /// Every [`THINKING_WHOLE_FRAME`] a step still asks for the window drawn
    /// whole. A change that moved what the window shows without asking for a
    /// frame was drawn by the very next bounce while every step redrew the
    /// window, and a press answered that way must not wait for the agent to
    /// stop before it shows.
    pub(super) fn animate_thinking(&mut self) {
        let step = self.thinking_indicator_step();
        if step != self.thinking_step {
            let now = seeddesk_core::clock::behaviour();
            let moving = step.is_some() && self.thinking_step.is_some();
            let whole_due = self
                .thinking_whole_frame_at
                .is_none_or(|at| now.saturating_duration_since(at) >= THINKING_WHOLE_FRAME);
            let redraw = !moving || whole_due || self.thinking_indicator_in_view();
            self.thinking_step = step;
            if redraw {
                let alone = moving && !whole_due && !self.frames.is_dirty();
                if moving {
                    self.invalidate_presentation();
                } else {
                    self.frames.invalidate();
                }
                self.thinking_restep = alone.then(|| self.frames.revision());
                if !alone {
                    self.thinking_whole_frame_at = Some(now);
                }
            }
        }
    }

    pub(super) fn thinking_indicator_in_view(&self) -> bool {
        self.shown_chat_indices().into_iter().any(|index| {
            let entry = &self.chats[index];
            entry.agent_is_working() && entry.chat.thinking_indicator_on_screen().unwrap_or(true)
        })
    }

    pub(super) fn restore_withdrawn_queued_message(&mut self, index: usize, origin: &str) {
        let shared = &mut self.chats[index].shared;
        shared.withdrawn_origins.retain(|held| held != origin);
        if let Some(message) = shared.withdrawn_messages.remove(origin) {
            if !shared
                .host_queued
                .iter()
                .any(|held| held.origin() == origin)
            {
                shared.host_queued.push(message);
            }
        }
        self.refresh_queued_projection(index);
    }

    fn settle_queued_withdrawal(&mut self, result: &FrontendHostOperationResult) -> bool {
        let ChatHostWireCommand::WithdrawQueued { item } = &result.command else {
            return false;
        };
        let Some(index) = self
            .chats
            .iter()
            .position(|chat| chat.identity() == result.identity)
        else {
            return true;
        };
        let origin = decisions::withdrawal_origin(item);
        if !self.chats[index]
            .shared
            .withdrawn_origins
            .iter()
            .any(|held| held == origin)
        {
            return true;
        }
        let step = decisions::step_busy_decision(
            &mut self.chats[index].shared.busy_decisions,
            &result.command,
            &result.response,
            seeddesk_core::clock::behaviour(),
        );
        match step {
            BusyDecisionStep::RetryAt(_) => return true,
            BusyDecisionStep::GaveUp => {
                self.restore_withdrawn_queued_message(index, origin);
                self.report_chat_failure(index, "The queued message could not be deleted because the chat stayed busy. It is still queued; press Delete to try again.".into());
            }
            BusyDecisionStep::Settled => {
                let accepted = result.response.as_ref().is_ok_and(|response| {
                    response.ok
                        && matches!(
                            response.payload,
                            Some(ChatHostWirePayload::Command { accepted: true, .. })
                        )
                });
                let refusal = result
                    .response
                    .as_ref()
                    .ok()
                    .filter(|response| !response.retryable && !accepted)
                    .and_then(|response| {
                        response.error.clone().or_else(|| match &response.payload {
                            Some(ChatHostWirePayload::Command {
                                outcome,
                                accepted: false,
                            }) => Some(outcome.clone()),
                            _ => None,
                        })
                    });
                if accepted {
                    self.chats[index].shared.withdrawn_messages.remove(origin);
                } else {
                    self.restore_withdrawn_queued_message(index, origin);
                    self.report_chat_failure(index, refusal.map_or_else(||
                        "SeedDesk could not tell whether the queued message was deleted. It is shown again until the chat confirms; press Delete to try again.".into(),
                        |reason| format!("The queued message could not be deleted: {reason}")));
                }
            }
        }
        reread_whole_host_account(&mut self.chats[index].shared);
        self.chats[index].shared.probe_requested = true;
        self.frames.invalidate();
        true
    }

    pub(super) fn poll_frontend_host_operations(&mut self) {
        let mut received = false;
        let mut badge_pressed = Vec::new();
        let mut badge_answers = Vec::new();
        let host_event_limit = if self.workers.host_operation_receiver.is_ready() {
            MAX_AUXILIARY_EVENTS_PER_LOOP
        } else {
            0
        };
        for _ in 0..host_event_limit {
            let Ok(result) = self.workers.host_operation_receiver.try_recv() else {
                break;
            };
            received = true;
            if !self.noticed_host_probes.is_empty() {
                self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
            }
            if !matches!(result.command, ChatHostWireCommand::Snapshot { .. }) {
                self.models_changed();
                self.readiness.drafts = true;
            }
            if self.settle_queued_withdrawal(&result) {
                continue;
            }
            // A person's decision a chat was only too busy to take is sent
            // again rather than answered as a refusal.
            if self.settle_busy_decision(&result) {
                self.frames.invalidate();
                continue;
            }
            // If the recorded host died before accepting VmControl, keep the press standing and
            // mark the host Dormant so it routes to the resumed host.
            if result.connect_unreachable
                && matches!(result.command, ChatHostWireCommand::VmControl { .. })
            {
                if let Some(index) = self.chats.index_of(&result.identity) {
                    // A predecessor's late failure must not mark its
                    // replacement gone.
                    let shared = &mut self.chats[index].shared;
                    if shared.host.as_ref() == Some(&result.host) {
                        shared.liveness = SharedLiveness::Dormant;
                        shared.probe_requested = false;
                    }
                    self.deliver_vm_decision(index, result.command);
                    self.frames.invalidate();
                }
                continue;
            }
            // A coordinator decision is answered where it was pressed, on the
            // Settings card, and nothing else waits on it.
            if matches!(
                result.command,
                ChatHostWireCommand::CoordinatorDecision { .. }
            ) {
                self.settle_coordinator_decision(&result);
                continue;
            }
            if let ChatHostWireCommand::QuestionReply { key, .. } = &result.command {
                let accepted = result.response.as_ref().is_ok_and(|response| {
                    response.ok
                        && matches!(
                            response.payload,
                            Some(ChatHostWirePayload::Command { accepted: true, .. })
                        )
                });
                if !accepted {
                    self.question_reply_not_taken(
                        &result.identity,
                        key,
                        super::questions::UNCONFIRMED_QUESTION_REPLY,
                    );
                }
            }
            let Some(index) = self.chats.index_of(&result.identity) else {
                continue;
            };
            let shared = &mut self.chats[index].shared;
            if let ChatHostWireCommand::PreparedChatDecision {
                prepared_chat_request_id,
                ..
            } = &result.command
            {
                // The click closed this exact card before proof or host I/O.
                // Its reply now either removes the matching durable
                // projection below or reveals it again through this clear.
                shared.finish_prepared_chat_answer(prepared_chat_request_id);
            }
            if let ChatHostWireCommand::Submit { text, agent } = &result.command {
                let Some(pending) = shared.pending_submission.clone().filter(|pending| {
                    pending.request_id == result.request_id
                        && pending.text == *text
                        && pending.opening.as_ref().and_then(|opening| opening.origin) == *agent
                }) else {
                    continue;
                };
                shared.pending_submission_in_flight = false;
                let owner_is_definitively_gone =
                    result.connect_unreachable && shared.host.as_ref() == Some(&result.host);
                if owner_is_definitively_gone {
                    shared.liveness = SharedLiveness::Dormant;
                    shared.probe_requested = false;
                }
                let (accepted, terminal, detail) = match &result.response {
                    Ok(response) => {
                        let accepted = response.ok
                            && matches!(
                                response.payload,
                                Some(ChatHostWirePayload::Command { accepted: true, .. })
                            );
                        let terminal = !response.retryable
                            && (accepted
                                || response.error.is_some()
                                || matches!(
                                    response.payload,
                                    Some(ChatHostWirePayload::Command { .. })
                                ));
                        let detail = response
                            .payload
                            .as_ref()
                            .and_then(|payload| match payload {
                                ChatHostWirePayload::Command { outcome, .. } => {
                                    Some(outcome.clone())
                                }
                                _ => None,
                            })
                            .or_else(|| response.error.clone())
                            .unwrap_or_else(|| "the chat gave no answer either way".to_owned());
                        (accepted, terminal, detail)
                    }
                    Err(error) => (false, false, format!("{error:#}")),
                };
                if accepted {
                    let accepted_revision = result
                        .response
                        .as_ref()
                        .map_or(0, |response| response.revision);
                    let _ = shared;
                    if !self.defer_child_start_settlement(index, &pending, accepted_revision) {
                        self.apply_accepted_shared_submission(index, &pending, accepted_revision);
                    }
                } else if terminal {
                    let _ = shared;
                    let returned = take_back_pending_submission(&mut self.chats[index], &pending);
                    if returned.restored_an_opening() {
                        self.store_prepared_messages(index);
                    }
                    self.refresh_queued_projection(index);
                    self.report_chat_failure(
                        index,
                        format!(
                            "This chat would not take your message; {}: {detail}",
                            returned.describe()
                        ),
                    );
                } else {
                    let retarget_exit_pending = result.response.as_ref().is_ok_and(|response| {
                        response.retryable
                            && response.error.as_deref() == Some(RETARGET_PROVIDER_EXIT_PENDING)
                    });
                    if retarget_exit_pending {
                        shared
                            .pending_submission_retry
                            .wait_for_provider_exit(seeddesk_core::clock::behaviour());
                        self.frames.invalidate();
                        continue;
                    }
                    if !owner_is_definitively_gone {
                        // Never resend an unsettled submission UUID to the same endpoint; fence
                        // submissions until a fresh read-only snapshot clarifies host state or
                        // clears a post-turn fence.
                        if let SharedLiveness::Live {
                            submission_fenced, ..
                        } = &mut shared.liveness
                        {
                            *submission_fenced = true;
                        }
                        shared.probe_requested = true;
                    }
                    if !self.noticed_host_probes.contains(&result.identity) {
                        self.noticed_host_probes.push_back(result.identity.clone());
                    }
                    let retry_delay = if owner_is_definitively_gone {
                        // No process accepted this connection, so the exact
                        // request can move straight to a newly resumed host.
                        shared
                            .pending_submission_retry
                            .retry_now(seeddesk_core::clock::behaviour());
                        Duration::ZERO
                    } else {
                        shared
                            .pending_submission_retry
                            .failed(seeddesk_core::clock::behaviour())
                    };
                    let _ = diagnostic_line(format!(
                        "mutator_durable_submit_retry chat={} request={} retry_ms={} owner_gone={} reason={}\n",
                        result.identity,
                        pending.request_id,
                        retry_delay.as_millis(),
                        owner_is_definitively_gone,
                        serde_json::to_string(&detail).unwrap_or_default(),
                    ));
                }
                self.frames.invalidate();
                continue;
            }
            if matches!(
                result.command,
                ChatHostWireCommand::Snapshot { .. } | ChatHostWireCommand::Stop
            ) && shared.host.as_ref() != Some(&result.host)
            {
                // A predecessor reply cannot change or stop its replacement.
                continue;
            }
            if matches!(result.command, ChatHostWireCommand::Snapshot { .. }) {
                if !result.response.as_ref().is_ok_and(|response| response.ok) {
                    let failures = self
                        .readiness
                        .host_retry
                        .get(&result.identity)
                        .map_or(1, |(_, failures)| failures.saturating_add(1));
                    self.readiness.host_retry.insert(
                        result.identity.clone(),
                        (
                            seeddesk_core::clock::behaviour()
                                + shared_submission_retry_delay(failures)
                                    .max(HOST_SNAPSHOT_RETRY_INITIAL),
                            failures,
                        ),
                    );
                    if !self.noticed_host_probes.contains(&result.identity) {
                        self.noticed_host_probes.push_back(result.identity.clone());
                    }
                    self.readiness.retries = true;
                } else {
                    self.readiness.host_retry.remove(&result.identity);
                }
                let resting_before = (
                    self.chats[index].rests_with_nothing_on_its_way(),
                    self.chats[index].rests_as_child(),
                );
                let running_before = self.chats[index].agent_is_running();
                let storage_may_change_before =
                    super::operations::chat_storage_may_change(&self.chats[index]);
                let had_host_snapshot = self.chats[index].shared.host_snapshot_answered;
                let completed_turns_before = self.chats[index].chat.completed_turns;
                let mut workspace_changed = false;
                let entry = &mut self.chats[index];
                let (shared, chat) = (&mut entry.shared, &mut entry.chat);
                shared.pending_host_snapshot = false;
                // Decrement awaited snapshots on refusals as well as successes; leaving the counter
                // stuck once kept finished chats out of the attention sign permanently.
                shared.agent_input_snapshots_awaited =
                    shared.agent_input_snapshots_awaited.saturating_sub(1);
                shared.probe_requested |= shared.agent_input_snapshots_awaited > 0;
                if result.response.is_ok() {
                    // Something answered this request, whatever it said, so a
                    // later silence is a change worth recording again.
                    shared.reported_snapshot_unreachable = None;
                }
                match result.response {
                    Ok(response) if response.ok => match response.payload {
                        Some(ChatHostWirePayload::Snapshot { snapshot })
                            if snapshot.identity == result.identity
                                && shared
                                    .host
                                    .as_ref()
                                    .is_some_and(|host| host.host_pid == snapshot.host_pid) =>
                        {
                            workspace_changed = had_host_snapshot
                                && (shared.workspace_head_oid != snapshot.workspace_head_oid
                                    || shared.workspace_app_heads != snapshot.workspace_app_heads
                                    || shared.workspace_dirty != snapshot.workspace_dirty);
                            let last_turn_error = snapshot
                                .last_turn_error
                                .as_deref()
                                .and_then(crate::bounded_turn_error);
                            let changed_model = shared.landing_wait != snapshot.landing_wait
                                || shared.vm != snapshot.vm
                                || shared.window_control != snapshot.window_control
                                || shared.pending_diagnostic != snapshot.pending_diagnostic
                                || shared.pending_prepared_chat != snapshot.pending_prepared_chat
                                || shared.pending_soak != snapshot.pending_soak
                                || shared.restart_wait != snapshot.restart_wait
                                || shared.release_check_wait != snapshot.release_check_wait
                                || shared.candidate_action != snapshot.candidate_action
                                || shared.kept_submission != snapshot.kept_submission
                                || shared.unreviewed_candidate_action
                                    != snapshot.unreviewed_candidate_action
                                || shared.preview_active != snapshot.preview_active
                                || shared.workspace_head_oid != snapshot.workspace_head_oid
                                || shared.workspace_app_heads != snapshot.workspace_app_heads
                                || shared.workspace_dirty != snapshot.workspace_dirty
                                || !matches!(&shared.liveness, SharedLiveness::Live { submission_fenced, .. } if *submission_fenced == snapshot.submission_fenced)
                                || chat.background_tasks != snapshot.background_tasks
                                || chat.live_subordinate_agents != snapshot.live_subordinate_agents
                                || shared.background_tasks_overdue
                                    != snapshot.background_tasks_overdue
                                || shared.last_turn_error != last_turn_error
                                || shared.questions != snapshot.questions
                                || shared.held_questions != snapshot.held_questions
                                || shared.child_messages != snapshot.child_messages
                                || shared.received_parent_messages
                                    != snapshot.received_parent_messages
                                || shared.provider_parked != snapshot.provider_parked
                                || shared.quarantine != snapshot.quarantine
                                || shared.host_revision == 0
                                || !matches!(&shared.liveness, SharedLiveness::Live { status, .. } if status == &snapshot.status);
                            if changed_model {
                                if self
                                    .flake_hunt_view
                                    .as_ref()
                                    .is_some_and(|view| view.chats.contains_key(&result.identity))
                                {
                                    self.readiness.hunt = true;
                                }
                                self.readiness.models = true;
                                self.readiness.manager = true;
                                self.readiness.generation_inputs = None;
                                self.readiness.retries = true;
                            }
                            let status = snapshot.status.clone();
                            let accepts_handover = status == "ready"
                                && snapshot.background_tasks == 0
                                && snapshot.live_subordinate_agents == 0
                                && snapshot.durable_pending_messages == 0;
                            // A `NotModified` reply below means the revision
                            // itself has not moved, so this judgment stays as
                            // current as the revision it is read beside.
                            shared.host_retirement_safe =
                                chat_host_snapshot_is_safe_to_retire(&snapshot);
                            shared.host_revision = snapshot.revision;
                            shared.host_snapshot_answered = true;
                            shared.process_roles = snapshot.process_roles;
                            shared.candidate_action = snapshot.candidate_action;
                            shared.kept_submission = snapshot.kept_submission;
                            shared.unreviewed_candidate_action =
                                snapshot.unreviewed_candidate_action;
                            shared.blocked_try_reason = snapshot.blocked_try_reason;
                            shared.preview_build_required = snapshot.preview_build_required;
                            shared.preview_active = snapshot.preview_active;
                            shared.preview_revision_oid = snapshot.preview_revision_oid;
                            shared.background_tasks_quiet_since_unix_ms =
                                snapshot.background_tasks_quiet_since_unix_ms;
                            shared.background_tasks_overdue = snapshot.background_tasks_overdue;
                            shared.prompt_suggestion = snapshot.prompt_suggestion;
                            shared.last_turn_error = last_turn_error;
                            shared.provider_parked = snapshot.provider_parked;
                            let landing_wait = snapshot
                                .landing_wait
                                .and_then(crate::landing_wait::LandingWaitWire::bounded);
                            // Poll immediately when landing_wait changes because the host blocks
                            // its agent call until this window reports on the awaited chats.
                            if landing_wait.as_ref().is_some_and(|wait| {
                                shared.landing_wait.as_ref().is_none_or(|known| {
                                    known.parked != wait.parked
                                        || !known
                                            .chats
                                            .iter()
                                            .map(|chat| &chat.chat)
                                            .eq(wait.chats.iter().map(|chat| &chat.chat))
                                })
                            }) {
                                shared.probe_requested = true;
                            }
                            shared.landing_wait = landing_wait;
                            shared.restart_wait = snapshot
                                .restart_wait
                                .and_then(crate::restart_wait::RestartWaitWire::bounded);
                            shared.release_check_wait = snapshot
                                .release_check_wait
                                .and_then(crate::release_check_wait::ReleaseCheckWaitWire::bounded);
                            shared.workspace_head_oid = snapshot.workspace_head_oid;
                            shared.root_code_changes = snapshot.root_code_changes;
                            shared.workspace_app_heads = snapshot.workspace_app_heads;
                            shared.workspace_dirty = snapshot.workspace_dirty;
                            shared.build_ready = snapshot.build_ready;
                            shared.workspace_status = Some(snapshot.workspace_status);
                            project_authoritative_gate_progress(
                                &mut shared.authoritative_gate_progress,
                                ObservedGate {
                                    running: snapshot.build_in_progress,
                                    elapsed_millis: snapshot.build_elapsed_millis,
                                    // A host from before the job gate names
                                    // the route of an authoritative gate.
                                    authoritative: snapshot.build_authoritative
                                        || snapshot.build_scope.is_some(),
                                    attempt_id: snapshot.build_attempt_id,
                                    failures: snapshot.build_failures,
                                    diagnostic: snapshot.build_diagnostic,
                                },
                                seeddesk_core::clock::behaviour(),
                            );
                            // Gate progress, capacity waits, and ETA come from SDScheduler via
                            // scheduler_feed, never from the host snapshot.
                            if let (Some(progress), Some(status)) = (
                                shared.authoritative_gate_progress.as_mut(),
                                self.scheduler_feed.status(),
                            ) {
                                let live = progress.attempt_id.as_deref().and_then(|attempt| {
                                    seeddesk_workflow::live_gate::observe_in(status, attempt)
                                });
                                progress.show_attempt(live.as_ref());
                            }
                            shared.pending_diagnostic = snapshot.pending_diagnostic;
                            shared.pending_prepared_chat = snapshot.pending_prepared_chat;
                            shared.pending_soak = snapshot.pending_soak;
                            // Clamp flake_gate rows and repetition marks here so a host cannot
                            // force unbounded panel layout.
                            shared.flake_gate = snapshot.flake_gate.map(FlakeGateWire::bounded);
                            if let (Some(flake), Some(status)) =
                                (shared.flake_gate.as_mut(), self.scheduler_feed.status())
                            {
                                let live = shared
                                    .authoritative_gate_progress
                                    .as_ref()
                                    .and_then(|progress| progress.attempt_id.as_deref())
                                    .and_then(|attempt| {
                                        seeddesk_workflow::live_gate::observe_in(status, attempt)
                                    });
                                super::scheduler_feed::show_flake_run(flake, live.as_ref());
                            }
                            shared.provider_account = snapshot.provider_account;
                            shared.pi_models = snapshot.pi_models;
                            shared.quarantine = snapshot.quarantine;
                            shared.questions = snapshot.questions;
                            shared.held_questions = snapshot.held_questions;
                            shared.child_messages = snapshot.child_messages;
                            shared.received_parent_messages = snapshot.received_parent_messages;
                            shared.vm = snapshot.vm;
                            if window_badge_was_pressed(
                                shared.window_control.as_ref(),
                                snapshot.window_control.as_ref(),
                                snapshot.window_badge_answered,
                            ) {
                                badge_pressed.push(result.identity.clone());
                            }
                            // Every press this status counts is answered by
                            // now, here or in the window that stood before.
                            if let Some((presses, _)) = snapshot
                                .window_control
                                .as_ref()
                                .map(|status| status.badge_presses)
                                .zip(snapshot.window_badge_answered)
                                .filter(|(presses, answered)| presses > answered)
                            {
                                badge_answers.push((result.identity.clone(), presses));
                            }
                            // The colour offered with Allow is the session's
                            // own once nothing waits for confirmation.
                            if snapshot
                                .window_control
                                .as_ref()
                                .is_none_or(|status| status.pending.is_none())
                            {
                                shared.window_tint_offered = None;
                            }
                            shared.window_control = snapshot.window_control;
                            let refused = snapshot
                                .queued_messages
                                .iter()
                                .find(|message| message.refused.is_some());
                            if let Some(refused) = refused.filter(|message| {
                                shared.restored_refusal.as_deref() != Some(message.item.as_str())
                                    && shared.pending_submission.is_none()
                            }) {
                                self.notice = (match restore_refused_message(chat, refused) {
                                    Ok(_) => refused.refused.clone(),
                                    Err(error) => Some(format!("{error:#}")),
                                })
                                .map(Notice::raw);
                                shared.restored_refusal = Some(refused.item.clone());
                            }
                            shared.host_queued = snapshot
                                .queued_messages
                                .into_iter()
                                .map(|queued| QueuedMessage {
                                    item: queued.item,
                                    text: queued.text,
                                })
                                .collect();
                            let still_queued = shared
                                .host_queued
                                .iter()
                                .filter(|queued| {
                                    shared
                                        .withdrawn_origins
                                        .iter()
                                        .any(|origin| origin == queued.origin())
                                })
                                .cloned()
                                .collect::<Vec<_>>();
                            shared.withdrawn_origins.retain(|origin| {
                                still_queued.iter().any(|queued| queued.origin() == origin)
                                    || shared
                                        .accepted_submissions
                                        .iter()
                                        .any(|(_, accepted)| accepted.origin() == origin)
                                    || shared.pending_submission.as_ref().is_some_and(|pending| {
                                        submitted_item_prefix(&pending.request_id) == *origin
                                    })
                            });
                            shared.withdrawn_messages.retain(|origin, _| {
                                shared
                                    .host_queued
                                    .iter()
                                    .any(|queued| queued.origin() == origin)
                            });
                            shared.busy_decisions.retain(|retry| match &retry.command {
                                ChatHostWireCommand::WithdrawQueued { item } => {
                                    shared.host_queued.iter().any(|queued| {
                                        queued.origin() == decisions::withdrawal_origin(item)
                                    })
                                }
                                _ => true,
                            });
                            // Retire accepted_submissions with revision <= snapshot.revision; the
                            // snapshot is at least as new as those acceptances and accounts for
                            // their queued or transcript state.
                            shared
                                .accepted_submissions
                                .retain(|(revision, _)| snapshot.revision < *revision);
                            shared.liveness = SharedLiveness::Live {
                                status,
                                accepts_handover,
                                submission_fenced: snapshot.submission_fenced,
                            };
                            let _ = shared;
                            self.chats[index].chat.status = chat_status_from_wire(&snapshot.status);
                            self.chats[index].chat.background_tasks = snapshot.background_tasks;
                            self.chats[index].chat.live_subordinate_agents =
                                snapshot.live_subordinate_agents;
                            self.chats[index].chat.background_task_details = snapshot
                                .background_task_details
                                .into_iter()
                                .map(|task| RetainedBackgroundTask {
                                    task_id: String::new(),
                                    task_type: String::new(),
                                    description: task.description,
                                    first_observed_unix_ms: task.first_observed_unix_ms,
                                })
                                .collect();
                            self.chats[index].chat.completed_turns = snapshot.completed_turns;
                            self.chats[index].chat.voice = snapshot.voice;
                            self.chats[index].chat.absorb_sidebar_spend(&snapshot.spend);
                            // An older host's omission proves no readability.
                            if let Some(availability) = snapshot.spend_availability {
                                self.chats[index].chat.core.spend_availability = availability;
                            }
                            self.note_unreadable_spending();
                            // Read the log immediately rather than waiting for the store watch:
                            // released messages and closing turn chunks were written before this
                            // snapshot, preventing half-streamed text or flicker next to a Ready
                            // status.
                            let turn_finished = self.chats[index].chat.completed_turns
                                > completed_turns_before
                                || (running_before && !self.chats[index].agent_is_running());
                            let model_before = (
                                self.chats[index].chat.has_agent_input(),
                                self.chats[index].chat.agent,
                                self.chats[index].rests_with_nothing_on_its_way(),
                            );
                            let entry = &mut self.chats[index];
                            if host_released_a_standing_message(&entry.shared, &entry.chat)
                                || turn_finished
                            {
                                let tailed = tail_shared_chat(&mut entry.shared, &mut entry.chat);
                                let model_after = (
                                    entry.chat.has_agent_input(),
                                    entry.chat.agent,
                                    entry.rests_with_nothing_on_its_way(),
                                );
                                if model_before != model_after {
                                    self.models_changed();
                                }
                                if tailed
                                    && self.active_chat != Some(index)
                                    && !self.chat_is_multi_selected(index)
                                {
                                    let cold = !self.chats[index].needs_maintenance();
                                    self.chats[index].chat.trim_retained_transcript_to(
                                        if cold { 1 } else { 64 },
                                        if cold {
                                            0
                                        } else {
                                            MAX_INACTIVE_TRANSCRIPT_BYTES
                                        },
                                    );
                                    self.enforce_inactive_transcript_budget();
                                }
                            }
                            self.refresh_queued_projection(index);
                            self.frames.invalidate();
                        }
                        Some(ChatHostWirePayload::NotModified) => {
                            shared.host_revision = response.revision;
                            shared.host_snapshot_answered = true;
                        }
                        _ => {
                            let _ = diagnostic_line(format!(
                                "mutator_chat_host_snapshot_invalid chat={}\n",
                                result.identity
                            ));
                        }
                    },
                    Ok(response) => {
                        let _ = diagnostic_line(format!(
                            "mutator_chat_host_snapshot_failed chat={} reason={}\n",
                            result.identity,
                            serde_json::to_string(
                                response.error.as_deref().unwrap_or("host refused snapshot")
                            )
                            .unwrap_or_default()
                        ));
                    }
                    Err(error) => {
                        let reason = format!("{error:#}");
                        let is_new =
                            host_silence_is_new(&mut shared.reported_snapshot_unreachable, &reason);
                        if result.connect_unreachable && shared.host.as_ref() == Some(&result.host)
                        {
                            shared.liveness = SharedLiveness::Dormant;
                            shared.probe_requested = false;
                            self.frames.invalidate();
                        }
                        if is_new {
                            let _ = diagnostic_line(format!(
                                "mutator_chat_host_snapshot_unreachable chat={} reason={}\n",
                                result.identity,
                                serde_json::to_string(&reason).unwrap_or_default()
                            ));
                        }
                    }
                }
                let storage_may_change_after =
                    super::operations::chat_storage_may_change(&self.chats[index]);
                let storage_activity_settled = (storage_may_change_before
                    && !storage_may_change_after)
                    || (had_host_snapshot
                        && (self.chats[index].chat.completed_turns > completed_turns_before
                            || workspace_changed));
                if storage_activity_settled {
                    if self.chats[index].shared.storage.is_resting() {
                        self.chats[index].shared.storage.resume();
                        self.readiness.storage_dirty = true;
                    }
                    if let Some(pending) = self.workers.chat_storage_pending.as_mut() {
                        if pending.identity == result.identity {
                            pending.may_be_stale = true;
                        }
                    }
                }
                if (
                    self.chats[index].rests_with_nothing_on_its_way(),
                    self.chats[index].rests_as_child(),
                ) != resting_before
                {
                    self.models_changed();
                }
                continue;
            }
            // Retire uses the host's revision fence rather than a UUID ledger slot, so refusal,
            // lost reply, and unreachable all simply retry after a newer snapshot.
            if matches!(result.command, ChatHostWireCommand::Retire { .. }) {
                let accepted = result.response.as_ref().is_ok_and(|response| {
                    response.ok
                        && matches!(
                            response.payload,
                            Some(ChatHostWirePayload::Command { accepted: true, .. })
                        )
                });
                if !project_host_retirement_response(shared, &result.host, accepted) {
                    continue;
                }
                let _ = shared;
                // Its ownership and process locks fall with the host process
                // itself. Read the store again at once so the archived
                // workspace reconciler can try for them as soon as it exits.
                self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
                self.readiness.manager = true;
                let _ = diagnostic_line(format!(
                    "mutator_archived_chat_host_retired chat={}\n",
                    result.identity
                ));
                self.frames.invalidate();
                continue;
            }
            if let ChatHostWireCommand::DiagnosticReview {
                diagnostic_request_id,
                digest,
            } = &result.command
            {
                let review = result.response.as_ref().ok().and_then(|response| {
                    let Some(ChatHostWirePayload::DiagnosticReview {
                        request_id,
                        digest: returned_digest,
                        content,
                    }) = response.payload.as_ref()
                    else {
                        return None;
                    };
                    (response.ok
                        && request_id == diagnostic_request_id
                        && returned_digest == digest)
                        .then(|| DiagnosticReviewRequest {
                            label: format!(
                                "Frozen diagnostics {}",
                                &digest[..digest.len().min(12)]
                            ),
                            content: content.clone(),
                        })
                });
                let failure = result
                    .response
                    .as_ref()
                    .err()
                    .map(|error| format!("{error:#}"))
                    .or_else(|| {
                        result
                            .response
                            .as_ref()
                            .ok()
                            .and_then(|response| response.error.clone())
                    });
                let _ = shared;
                match review {
                    Some(review) => {
                        let chat = result.identity.clone();
                        self.open_auxiliary_window_for(
                            Some("notepad"),
                            move |token| spawn_diagnostic_review(review, token),
                            move |this, result| {
                                if let Err(error) = result {
                                    this.report_failure_for_chat(
                                        &chat,
                                        format!("Could not open frozen diagnostics: {error:#}"),
                                    );
                                }
                            },
                        );
                    }
                    None => self.report_chat_failure(
                        index,
                        format!(
                            "The host could not return that exact frozen diagnostic snapshot: {}",
                            failure.unwrap_or_else(
                                || "its reply did not match the consent card".to_owned()
                            )
                        ),
                    ),
                }
                self.frames.invalidate();
                continue;
            }
            // Failure and SystemNote take no ledger slot; if unkept, Failure falls back to the
            // notice band, whereas SystemNote (annotating already-visible events, often lost when
            // the host has exited) logs to diagnostics only.
            if let ChatHostWireCommand::Failure { text }
            | ChatHostWireCommand::SystemNote { text } = &result.command
            {
                let kept = result.response.as_ref().is_ok_and(|response| response.ok);
                let text = text.clone();
                let _ = shared;
                if !kept {
                    if matches!(result.command, ChatHostWireCommand::SystemNote { .. }) {
                        let reason = match &result.response {
                            Ok(response) => response
                                .error
                                .clone()
                                .unwrap_or_else(|| "the host refused".to_owned()),
                            Err(error) => format!("{error:#}"),
                        };
                        let _ = diagnostic_line(format!(
                            "mutator_system_note_not_recorded chat={} unreachable={} reason={}\n",
                            result.identity,
                            result.connect_unreachable,
                            serde_json::to_string(&reason).unwrap_or_default()
                        ));
                    } else {
                        self.notice = Some(Notice::raw(text));
                        self.frames.invalidate();
                    }
                }
                continue;
            }
            // StopBackgroundTasks takes no ledger slot: probe immediately so the shrinking task
            // list confirms success, and report refusals in the notice band so the pressed control
            // is not left silently stale.
            if matches!(result.command, ChatHostWireCommand::StopBackgroundTasks) {
                shared.probe_requested = true;
                let refused = match &result.response {
                    Ok(response) if response.ok => None,
                    Ok(response) => Some(
                        response
                            .error
                            .clone()
                            .unwrap_or_else(|| "the chat refused".to_owned()),
                    ),
                    Err(error) => Some(format!("{error:#}")),
                };
                let _ = shared;
                if let Some(detail) = refused {
                    self.report_chat_failure(
                        index,
                        format!("The background tasks could not be stopped: {detail}"),
                    );
                }
                self.frames.invalidate();
                continue;
            }
            // Nobody pressed anything for these two, so neither says anything:
            // the next status shows a label that arrived, and a press whose
            // answer did not arrive is answered again after a later snapshot.
            if matches!(
                result.command,
                ChatHostWireCommand::WindowBadgeAnswered { .. }
                    | ChatHostWireCommand::WindowControl {
                        request: seeddesk_core::window_access::WindowSessionCommand::Label { .. },
                    }
            ) {
                match &result.response {
                    Ok(response) if response.ok => shared.probe_requested = true,
                    refused => {
                        let reason = match refused {
                            Ok(response) => response.error.clone().unwrap_or_default(),
                            Err(error) => format!("{error:#}"),
                        };
                        let _ = diagnostic_line(format!(
                            "mutator_window_badge_unapplied chat={} command={} reason={}\n",
                            result.identity,
                            result.command.kind(),
                            serde_json::to_string(&reason).unwrap_or_default()
                        ));
                    }
                }
                continue;
            }
            let mut earlier_delivery_unknown = false;
            if matches!(result.command, ChatHostWireCommand::Stop) {
                if let Some(operation) = shared
                    .pending_host_operations
                    .get_mut(&FrontendHostOperationKind::Stop)
                {
                    earlier_delivery_unknown = operation.delivery_may_have_happened;
                    if !result.connect_unreachable {
                        operation.delivery_may_have_happened = true;
                    }
                }
                if result.connect_unreachable {
                    shared.liveness = SharedLiveness::Dormant;
                    shared.probe_requested = false;
                }
            }
            // Person decisions take no ledger slot (nothing to settle) but still fall through to
            // clear prior band errors on accept or report refusals without dropping them.
            let person_decision = matches!(
                result.command,
                ChatHostWireCommand::VmControl { .. }
                    | ChatHostWireCommand::WindowControl { .. }
                    | ChatHostWireCommand::FlakeSignOff { .. }
                    | ChatHostWireCommand::SoakDecision { .. }
                    | ChatHostWireCommand::SetPiModel { .. }
            );
            if !settle_frontend_host_operation(
                &mut shared.pending_host_operations,
                &result.command,
                &result.request_id,
                &result.response,
            ) && !person_decision
            {
                continue;
            }
            let _ = shared;
            if self.settle_flake_report_instruction(&result) {
                self.frames.invalidate();
                continue;
            }
            if self.report_disabled_merge_repair(&result) {
                self.frames.invalidate();
                continue;
            }
            if matches!(
                result.command,
                ChatHostWireCommand::Candidate {
                    request: CandidateRequest::AutomaticMerge,
                    ..
                }
            ) && result.response.as_ref().is_ok_and(|response| {
                response.request_id.as_deref() == Some(result.request_id.as_str())
                    && !response.ok
                    && response.retryable
                    && response.refused_before_execution()
            }) {
                // An automatic merge meeting the host's update fence is
                // background work still to do, not a press the person must
                // repeat. Read its new offer before deciding what to merge.
                let _ = diagnostic_line(format!(
                    "mutator_automatic_merge_held chat={}\n",
                    result.identity
                ));
                self.reconsider_automatic_merge(index);
                self.frames.invalidate();
                continue;
            }
            let shared = &mut self.chats[index].shared;
            if matches!(
                result.command,
                ChatHostWireCommand::DiagnosticDecision { .. }
            ) && shared
                .pending_host_operations
                .remove(&FrontendHostOperationKind::DiagnosticDecision)
                .is_some()
                && !result
                    .response
                    .as_ref()
                    .is_ok_and(ChatHostWireResponse::refused_before_execution)
            {
                let _ = shared;
                self.report_chat_failure(
                    index,
                    "The diagnostic decision's transport outcome is unknown. The host still enforces the frozen snapshot as one-shot; press Deny or make a fresh Share once gesture to resolve what remains."
                        .to_owned(),
                );
                self.frames.invalidate();
                continue;
            }
            let handover_is_ambiguous =
                matches!(result.command, ChatHostWireCommand::Handover { .. })
                    && (result.response.is_err()
                        || result
                            .response
                            .as_ref()
                            .is_ok_and(|response| response.retryable));
            if handover_is_ambiguous {
                let owner_socket_was_unreachable =
                    result.connect_unreachable && shared.host.as_ref() == Some(&result.host);
                let delay = schedule_frontend_handover_retry(
                    &mut shared.pending_host_operations,
                    &result.command,
                    &result.request_id,
                    &result.response,
                    seeddesk_core::clock::behaviour(),
                )
                .unwrap_or(SHARED_SUBMISSION_RETRY_INITIAL);
                let _ = delay;
                if owner_socket_was_unreachable
                    && await_frontend_handover_owner_observation(
                        &mut shared.pending_host_operations,
                        &result.command,
                        &result.request_id,
                        self.workers.next_chat_store_observation_serial,
                    )
                {
                    shared.liveness = SharedLiveness::Dormant;
                    shared.probe_requested = true;
                    self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
                }
                self.frames.invalidate();
                continue;
            }
            // The Mutator's own instruction to a chat that was only too busy
            // to take it is a wait, never a refusal: nobody would write it
            // again, so it is offered again under the same UUID.
            if let Some(delay) = schedule_frontend_instruction_retry(
                &mut shared.pending_host_operations,
                &result.command,
                &result.request_id,
                &result.response,
                seeddesk_core::clock::behaviour(),
            ) {
                let _ = shared;
                let detail = result
                    .response
                    .as_ref()
                    .ok()
                    .and_then(|response| response.error.clone())
                    .unwrap_or_default();
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_instruction_held chat={} retry_ms={} detail={}\n",
                    result.identity,
                    delay.as_millis(),
                    serde_json::to_string(&detail).unwrap_or_default()
                ));
                self.frames.invalidate();
                continue;
            }
            // If the recorded host died (e.g. power cycle or restart leaving stale durable owner),
            // mark Dormant so the retry re-hosts here first under the same UUID instead of failing
            // forever; manager-delegated conflicts use bounded backoff below.
            let whole_chat_operation = matches!(
                result.command,
                ChatHostWireCommand::ToMixed
                    | ChatHostWireCommand::ToSolo { .. }
                    | ChatHostWireCommand::Merge { .. }
                    | ChatHostWireCommand::BrowseAsAgent
            ) || result.command.is_manager_delegation();
            if whole_chat_operation
                && result.connect_unreachable
                && shared.host.as_ref() == Some(&result.host)
            {
                shared.liveness = SharedLiveness::Dormant;
                shared.probe_requested = true;
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_operation_owner_gone chat={} action={}\n",
                    result.identity,
                    frontend_host_operation_kind(&result.command)
                        .map_or("unledgered", FrontendHostOperationKind::description)
                ));
                if !result.command.is_manager_delegation()
                    && schedule_frontend_owner_gone_retry(
                        &mut shared.pending_host_operations,
                        &result.command,
                        &result.request_id,
                        seeddesk_core::clock::behaviour(),
                    )
                    .is_some()
                {
                    self.frames.invalidate();
                    continue;
                }
            }
            if let Some(delay) = schedule_frontend_held_retry(
                &mut shared.pending_host_operations,
                &result.command,
                &result.request_id,
                &result.response,
                seeddesk_core::clock::behaviour(),
            ) {
                // Held operations keep their UUID and auto-retry when the agent is free; announce
                // once so a click doesn't look dropped during a long gate run.
                let announcement = take_frontend_held_announcement(
                    &mut shared.pending_host_operations,
                    &result.command,
                    &result.response,
                );
                let _ = (shared, delay);
                if announcement.is_some() {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_host_operation_held chat={} action={}\n",
                        result.identity,
                        frontend_host_operation_kind(&result.command)
                            .map_or("unledgered", FrontendHostOperationKind::description)
                    ));
                    self.notice = Some(Notice::navigation_text(
                        match frontend_host_operation_kind(&result.command) {
                            Some(FrontendHostOperationKind::ToMixed) => "notice.to_mixed_held",
                            Some(FrontendHostOperationKind::ToSolo) => "notice.to_solo_held",
                            _ => "notice.merge_held",
                        },
                    ));
                }
                self.frames.invalidate();
                continue;
            }
            let accepted = result.response.as_ref().is_ok_and(|response| {
                response.ok
                    && matches!(
                        response.payload,
                        Some(ChatHostWirePayload::Command { accepted: true, .. })
                    )
            });
            if accepted {
                let described_from = result
                    .response
                    .as_ref()
                    .ok()
                    .map(|response| response.revision);
                match result.command {
                    ChatHostWireCommand::BrowseAsAgent => self.notice = None,
                    ChatHostWireCommand::KeepGoingMerge { .. } => {
                        shared.kept_submission = None;
                        shared.kept_submission_press_in_flight = false;
                        reread_whole_host_account(shared);
                    }
                    ChatHostWireCommand::Instruction { .. } => {
                        // Written by the Mutator rather than by the reader,
                        // but agent input all the same: it starts a turn, and
                        // the status this window holds was read before it.
                        shared.submission_described_from = described_from;
                        let _ = shared;
                        self.notice = None;
                    }
                    ChatHostWireCommand::Handover { model, fed, .. } => {
                        let _ = shared;
                        let entry = &mut self.chats[index];
                        let shared = &mut entry.shared;
                        project_accepted_handover(
                            &mut entry.chat.core,
                            &mut shared.liveness,
                            model,
                        );
                        entry.chat.invalidate_layout();
                        let _ = diagnostic_line(format!(
                            "mutator_chat_handover chat={} model={} handed={fed}\n",
                            result.identity,
                            model.context_key(),
                        ));
                        self.notice = None;
                    }
                    ChatHostWireCommand::Merge { .. } => {
                        reread_whole_host_account(shared);
                        shared.candidate_action = None;
                        shared.unreviewed_candidate_action = None;
                        shared.blocked_try_reason = None;
                        shared.preview_build_required = false;
                        let _ = shared;
                        // Clear only a stale merge-held notice now that the merge landed; preserve
                        // any other notice shown since.
                        if self.notice.as_ref().is_some_and(|notice| {
                            notice.is_navigation("notice.merge_held")
                                || notice.raw_text() == Some(MERGE_HELD_NOTICE)
                        }) {
                            self.notice = None;
                        }
                    }
                    ChatHostWireCommand::ResolveProposalConflict { .. }
                    | ChatHostWireCommand::CarryMergeRepair { .. } => {
                        if let ChatHostWireCommand::CarryMergeRepair { repair } = &result.command {
                            self.merge_repair_driver
                                .carried(&repair.instruction_id, described_from);
                        }
                        reread_host_account_with_turn_on_its_way(shared, described_from);
                        // Preserve turn-in-flight state across the reread until a snapshot at this
                        // revision confirms it, and clear candidate/conflict actions now so a
                        // racing manager poll cannot show a stale frame calling the human back.
                        shared.candidate_action = None;
                        shared.unreviewed_candidate_action = None;
                        shared.blocked_try_reason = None;
                        shared.preview_build_required = false;
                        // No special follow-up needed: ordinary host and manager polls observe
                        // whether the handoff completed cleanly or stopped.
                    }
                    ChatHostWireCommand::ToMixed => {
                        reread_whole_host_account(shared);
                        let _ = shared;
                        // No local projection: the host-appended transcript record reaches every
                        // window via the ordinary log tail.
                        let _ = diagnostic_line(format!(
                            "mutator_chat_to_mixed_accepted chat={}\n",
                            result.identity
                        ));
                        self.notice = None;
                    }
                    ChatHostWireCommand::ToSolo { model } => {
                        reread_whole_host_account(shared);
                        let _ = shared;
                        let _ = diagnostic_line(format!(
                            "mutator_chat_to_solo_accepted chat={} model={}\n",
                            result.identity,
                            model.context_key()
                        ));
                        self.notice = None;
                    }
                    ChatHostWireCommand::Candidate { action, .. } => {
                        reread_whole_host_account(shared);
                        shared.candidate_action = None;
                        shared.unreviewed_candidate_action = None;
                        shared.blocked_try_reason = None;
                        shared.preview_build_required = false;
                        if matches!(
                            action,
                            CandidateAction::Approve
                                | CandidateAction::MergeDocumentation
                                | CandidateAction::MergeUnreviewed
                        ) {
                            // The commit is the merge manager's now. Until
                            // its report names it, this is what says the
                            // automatic merge asked for it is under way.
                            if let Some(request) = shared.auto_merge_requested.as_mut() {
                                request.accepted = true;
                            }
                        }
                        let merge_queue_changed = matches!(
                            action,
                            CandidateAction::Approve
                                | CandidateAction::MergeDocumentation
                                | CandidateAction::MergeUnreviewed
                                | CandidateAction::CancelMerge
                        );
                        let _ = shared;
                        if action == CandidateAction::UseAsMergeRepair {
                            self.notice = None;
                        }
                        if merge_queue_changed {
                            // Fetch the manager's durable record immediately (even if its event
                            // stream is reconnecting) so the sidebar reflects Queued or withdrawn
                            // state right away.
                            self.request_workspace_cleanup_snapshot();
                        }
                    }
                    ChatHostWireCommand::Duplicate { .. } => {
                        let duplicate = result.response.as_ref().ok().and_then(|response| {
                            let Some(ChatHostWirePayload::Command { outcome, .. }) =
                                response.payload.as_ref()
                            else {
                                return None;
                            };
                            outcome.strip_prefix("duplicated:").map(str::to_owned)
                        });
                        if let Some(identity) = duplicate {
                            if let Err(error) = self.adopt_hosted_duplicate(&identity) {
                                self.report_chat_failure(index, duplicate_open_failure(&error));
                            }
                        }
                    }
                    ChatHostWireCommand::Dispatch { .. } => {
                        self.chats[index]
                            .chat
                            .finish_dispatch_draft(&result.request_id, true);
                    }
                    ChatHostWireCommand::DiagnosticDecision { .. } => {
                        reread_whole_host_account(shared);
                        shared.pending_diagnostic = None;
                        self.notice = None;
                    }
                    ChatHostWireCommand::SoakDecision { operation_id, .. } => {
                        reread_whole_host_account(shared);
                        if shared
                            .pending_soak
                            .as_ref()
                            .is_some_and(|pending| pending.operation_id == operation_id)
                        {
                            shared.pending_soak = None;
                        }
                        self.notice = None;
                    }
                    ChatHostWireCommand::FlakeSignOff { .. } => {
                        // Do not optimistically project FlakeSignOff as settled locally; wait for
                        // the host's next snapshot to confirm the new standing.
                        reread_whole_host_account(shared);
                        self.notice = None;
                    }
                    ChatHostWireCommand::PreparedChatDecision {
                        prepared_chat_request_id,
                        ..
                    } => {
                        reread_whole_host_account(shared);
                        if shared
                            .pending_prepared_chat
                            .as_ref()
                            .is_some_and(|pending| pending.request_id == prepared_chat_request_id)
                        {
                            shared.pending_prepared_chat = None;
                        }
                        self.notice = None;
                        // A chat prepared on this decision is discovered the
                        // way every chat another window created is: by the
                        // shared store, which the reader then chooses to open.
                        self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
                    }
                    ChatHostWireCommand::DiagnosticAttachSafe => {
                        reread_whole_host_account(shared);
                        self.notice = None;
                    }
                    ChatHostWireCommand::DiagnosticAttachRecentJournal => {
                        reread_whole_host_account(shared);
                        self.notice = None;
                    }
                    ChatHostWireCommand::SetPiModel { provider, model_id } => {
                        shared.probe_requested = true;
                        self.notice = None;
                        self.adopt_accepted_pi_model(index, &provider, &model_id);
                    }
                    ChatHostWireCommand::Stop | ChatHostWireCommand::CoordinatorStop { .. } => {
                        project_accepted_frontend_stop(&mut self.chats[index], &result.request_id);
                        let _ = diagnostic_line(format!(
                            "mutator_chat_stopped chat={}\n",
                            result.identity
                        ));
                        self.notice = None;
                    }
                    // Handled before the ledger gate above, or on a worker of
                    // its own; none of them reaches this arm.
                    ChatHostWireCommand::QuestionReply { .. }
                    | ChatHostWireCommand::Failure { .. }
                    | ChatHostWireCommand::SystemNote { .. }
                    | ChatHostWireCommand::DiagnosticReview { .. }
                    | ChatHostWireCommand::Snapshot { .. }
                    | ChatHostWireCommand::Submit { .. }
                    | ChatHostWireCommand::WithdrawQueued { .. }
                    | ChatHostWireCommand::Retire { .. }
                    | ChatHostWireCommand::StopBackgroundTasks
                    | ChatHostWireCommand::WindowBadgeAnswered { .. }
                    | ChatHostWireCommand::CoordinatorDecision { .. }
                    | ChatHostWireCommand::VmScreen => {}
                    // Host updates control state before replying, so probe immediately instead of
                    // waiting for the normal poll interval while the user watches the pressed
                    // control.
                    ChatHostWireCommand::VmControl { .. }
                    | ChatHostWireCommand::WindowControl { .. } => {
                        shared.probe_requested = true;
                        self.notice = None;
                    }
                }
                self.frames.invalidate();
                continue;
            }

            if matches!(result.command, ChatHostWireCommand::KeepGoingMerge { .. }) {
                shared.kept_submission_press_in_flight = false;
            }
            if matches!(result.command, ChatHostWireCommand::Dispatch { .. })
                && !shared
                    .pending_host_operations
                    .contains_key(&FrontendHostOperationKind::Dispatch)
            {
                self.chats[index]
                    .chat
                    .finish_dispatch_draft(&result.request_id, false);
            }
            let action = match &result.command {
                ChatHostWireCommand::Instruction { .. } => "instruction",
                ChatHostWireCommand::Failure { .. } => "failure report",
                ChatHostWireCommand::SystemNote { .. } => "system note",
                ChatHostWireCommand::Handover { .. } => "handover",
                ChatHostWireCommand::Stop | ChatHostWireCommand::CoordinatorStop { .. } => "stop",
                ChatHostWireCommand::StopBackgroundTasks => "background-task stop",
                ChatHostWireCommand::WindowBadgeAnswered { .. } => "answered badge press",
                ChatHostWireCommand::Merge { .. } => "merge",
                ChatHostWireCommand::BrowseAsAgent => "Browse as agent request",
                ChatHostWireCommand::ResolveProposalConflict { .. } => {
                    "automatic proposal-conflict handoff"
                }
                ChatHostWireCommand::CarryMergeRepair { .. } => "automatic repair handoff",
                ChatHostWireCommand::ToMixed => "conversion to a mixed chat",
                ChatHostWireCommand::ToSolo { .. } => "conversion to a solo chat",
                ChatHostWireCommand::Candidate { .. } => "candidate action",
                ChatHostWireCommand::Duplicate { .. } => "duplication",
                ChatHostWireCommand::Dispatch { .. } => "dispatch decision",
                ChatHostWireCommand::DiagnosticReview { .. } => "diagnostic review",
                ChatHostWireCommand::DiagnosticDecision { .. } => "diagnostic decision",
                ChatHostWireCommand::SoakDecision { .. } => "flake-soak decision",
                ChatHostWireCommand::FlakeSignOff { .. } => "Flake Gate sign-off",
                ChatHostWireCommand::PreparedChatDecision { .. } => {
                    "answer about preparing the chat"
                }
                ChatHostWireCommand::DiagnosticAttachSafe => "safe diagnostic attachment",
                ChatHostWireCommand::DiagnosticAttachRecentJournal => "recent-log attachment",
                ChatHostWireCommand::Retire { .. } => "detached retirement",
                ChatHostWireCommand::Snapshot { .. } => "snapshot",
                ChatHostWireCommand::Submit { .. } => "submission",
                ChatHostWireCommand::WithdrawQueued { .. } => "delete of a queued message",
                ChatHostWireCommand::VmControl { .. } => "VM decision",
                ChatHostWireCommand::CoordinatorDecision { .. } => "coordinator decision",
                ChatHostWireCommand::SetPiModel { .. } => "Pi model change",
                ChatHostWireCommand::KeepGoingMerge { .. } => "Keep Going merge",
                ChatHostWireCommand::VmScreen => "picture of the VM",
                ChatHostWireCommand::WindowControl { .. } => "window control",
                ChatHostWireCommand::QuestionReply { .. } => "question reply",
            };
            let not_executed = result.response.as_ref().is_ok_and(|response| {
                response.request_id.as_deref() == Some(result.request_id.as_str())
                    && response.refused_before_execution()
            });
            let (ambiguous, detail) = match result.response {
                Err(error) => (
                    !matches!(result.command, ChatHostWireCommand::Stop)
                        || !result.connect_unreachable
                        || earlier_delivery_unknown,
                    format!("{error:#}"),
                ),
                Ok(response) => {
                    let well_formed_terminal = if response.ok {
                        matches!(response.payload, Some(ChatHostWirePayload::Command { .. }))
                    } else {
                        response.error.is_some()
                    };
                    (
                        (response.retryable && !not_executed) || !well_formed_terminal,
                        response
                            .error
                            .unwrap_or_else(|| "the chat gave no answer either way".to_owned()),
                    )
                }
            };
            // Log refused/unanswered operations to the journal since the host may leave no trace.
            let _ = diagnostic_line(format!(
                "mutator_chat_host_operation_unapplied chat={} action={} ambiguous={ambiguous} detail={}\n",
                result.identity,
                serde_json::to_string(action).unwrap_or_default(),
                serde_json::to_string(&detail).unwrap_or_default()
            ));
            // The band names the control the person actually pressed, while
            // the journal line above keeps the command's own vocabulary.
            let pressed = match &result.command {
                ChatHostWireCommand::Candidate { action, .. } => action.label().to_owned(),
                _ => format!("the {action}"),
            };
            let report = if not_executed
                && matches!(
                    result.command,
                    ChatHostWireCommand::PreparedChatDecision { .. }
                ) {
                format!("This chat could not take your answer yet. Nothing was applied; it is safe to press again. ({detail})")
            } else if ambiguous && person_decision {
                format!(
                    "SeedDesk could not tell whether {pressed} went through; the control shows what the chat decided. ({detail})"
                )
            } else if ambiguous {
                format!(
                    "SeedDesk could not tell whether {pressed} went through. Asking for it again picks up the same one rather than starting a second. ({detail})"
                )
            } else if result.connect_unreachable {
                format!("SeedDesk could not complete {pressed}. No request was sent to that host. ({detail})")
            } else {
                format!("This chat refused {pressed}: {detail}")
            };
            // A revealed card supersedes temporary rows even when delivery
            // was uncertain. The durable request still prevents duplicates.
            let refused_prepared_chat = match &result.command {
                ChatHostWireCommand::PreparedChatDecision {
                    prepared_chat_request_id,
                    ..
                } => Some(prepared_chat_request_id.clone()),
                _ => None,
            };
            if matches!(&result.command, ChatHostWireCommand::Stop)
                && self.chats[index].chat.deleting
            {
                // A deletion marker is already the durable request. Keep
                // retrying its exact Stop instead of turning a transport
                // problem into the first retained transcript message.
                self.notice = Some(Notice::navigation_detail(
                    "notice.empty_chat_deletion_pending",
                    report.clone(),
                ));
                self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
                self.frames.invalidate();
                continue;
            }
            if refused_operation_is_reported_in_the_band(&result.command) {
                if matches!(result.command, ChatHostWireCommand::VmControl { .. }) {
                    self.forget_vm_decision(index);
                }
                self.notice = Some(Notice::raw(report));
                self.frames.invalidate();
                continue;
            }
            self.report_chat_failure(index, report);
            if let Some(request_id) = refused_prepared_chat {
                self.remove_prepared_chat_placeholders(&result.identity, &request_id);
            }
        }
        if received {
            self.schedule_requested_host_probes();
        }
        // The desktop has already brought this window to the front; the
        // chat the pressed badge names comes forward in it.
        if let Some(index) = badge_pressed
            .last()
            .and_then(|identity| self.chats.index_of(identity))
        {
            self.select_chat(index);
            self.frames.invalidate();
        }
        for (identity, presses) in badge_answers {
            self.answer_window_badge(&identity, presses);
        }
        if self.chats.has_controlled_windows()
            && self.chats.controlled_windows_revision() != self.readiness.window_labels_revision
        {
            self.relabel_controlled_windows();
        }
        let now = seeddesk_core::clock::behaviour();
        if std::mem::take(&mut self.readiness.retries)
            || self.readiness.retry_next.is_some_and(|next| now >= next)
        {
            if self.chats.has_retry_candidates() {
                self.dispatch_due_handover_retries();
                self.dispatch_due_instruction_retries();
                self.dispatch_due_held_retries();
                self.dispatch_due_busy_decisions();
                self.dispatch_due_auto_merges();
            }
            let due = self.refresh_retry_deadlines(now);
            if due.manager {
                self.readiness.manager = true;
            }
            if due.shared {
                self.next_shared_poll = Some(now);
            }
            if due.drafts {
                self.readiness.drafts = true;
            }
        }
    }

    /// Re-offers held merges/conversions without judging readiness (the host decides and holds
    /// while busy). If the prior host died or stopped, this window takes over the chat first while
    /// keeping the exact UUID so no duplicate operation is created.
    pub(super) fn dispatch_due_held_retries(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        for index in self.chats.retry_candidate_indices() {
            if self.chats[index].shared.startup_refusal.is_some() {
                continue;
            }
            for kind in HELD_FRONTEND_OPERATION_KINDS {
                let (command, resume_here) = {
                    let shared = &self.chats[index].shared;
                    let Some((_, command)) =
                        due_frontend_held_retry(&shared.pending_host_operations, kind, now)
                    else {
                        continue;
                    };
                    let resume_here = chat_operation_route(
                        shared.host.is_some(),
                        shared.owner_active,
                        &shared.liveness,
                    ) == ChatOperationRoute::ResumeLocally;
                    (command, resume_here)
                };
                if resume_here {
                    // Runs on every Wayland poll, so blocking on guardian fork/bootstrap would
                    // freeze the window. Delegate host startup to the background worker and keep
                    // the operation due for the first poll after attach.
                    if let Err(error) = self
                        .start_chat_host(index, FrontendHostStartPurpose::WholeChatOperation(kind))
                    {
                        self.defer_held_whole_chat_operation(index, kind, &format!("{error:#}"));
                    }
                    continue;
                }
                let delegated_conflict = command.is_manager_delegation();
                if let Err(error) = self.request_private_chat_host(index, command) {
                    // Delegated conflicts already have exponential backoff from the request path;
                    // push only ordinary held clicks out by CHAT_HOST_ADMISSION_RETRY to avoid
                    // retrying every frame while the queue is full.
                    let shared = &mut self.chats[index].shared;
                    if let Some(operation) = shared.pending_host_operations.get_mut(&kind) {
                        if !delegated_conflict {
                            operation.next_retry = Some(now + CHAT_HOST_ADMISSION_RETRY);
                        }
                    }
                    self.report_chat_failure(
                        index,
                        format!(
                            "The held {} could not be offered again: {error:#}",
                            kind.description()
                        ),
                    );
                    self.frames.invalidate();
                }
            }
        }
    }

    pub(super) fn dispatch_due_handover_retries(&mut self) {
        for index in self.chats.retry_candidate_indices() {
            let now = seeddesk_core::clock::behaviour();
            let (request_id, command, action) = {
                let shared = &self.chats[index].shared;
                if shared.stop_after_start
                    || shared
                        .pending_host_operations
                        .contains_key(&FrontendHostOperationKind::Stop)
                {
                    continue;
                }
                let Some((request_id, command)) =
                    due_frontend_handover_retry(&shared.pending_host_operations, now)
                else {
                    continue;
                };
                let action = shared_handover_action(
                    shared.host.is_some(),
                    shared.owner_active,
                    &shared.liveness,
                    matches!(self.chats[index].chat.status, ChatStatus::Ready)
                        && self.chats[index].chat.background_tasks == 0
                        && self.chats[index].chat.live_subordinate_agents == 0,
                );
                (request_id, command, action)
            };
            let host = match action {
                SharedHandoverAction::Wait => continue,
                SharedHandoverAction::ProbeOwner => {
                    self.request_shared_owner_probe(index);
                    continue;
                }
                SharedHandoverAction::ResumeLocally => {
                    // As for a held merge: the start goes to the guardian
                    // worker, the handover stays due, and the first poll
                    // after the host attaches offers it.
                    if let Err(error) = self.start_chat_host(
                        index,
                        FrontendHostStartPurpose::WholeChatOperation(
                            FrontendHostOperationKind::Handover,
                        ),
                    ) {
                        let shared = &mut self.chats[index].shared;
                        if let Some(operation) = shared
                            .pending_host_operations
                            .get_mut(&FrontendHostOperationKind::Handover)
                        {
                            operation.retry_failures = operation.retry_failures.saturating_add(1);
                            let delay = shared_submission_retry_delay(operation.retry_failures);
                            operation.next_retry = Some(seeddesk_core::clock::behaviour() + delay);
                            self.report_chat_failure(index, format!(
                                "The handover is still waiting while this chat comes back; trying again in {}. ({error:#})",
                                retry_delay_phrase(delay)
                            ));
                            self.frames.invalidate();
                        }
                    }
                    // Whatever descriptor the chat still records belongs to
                    // the host this start replaces, so nothing is sent to it.
                    continue;
                }
                SharedHandoverAction::DispatchPrivate => {
                    let shared = &self.chats[index].shared;
                    let Some(host) = shared.host.clone() else {
                        continue;
                    };
                    host
                }
            };
            let identity = self.chats[index].identity().to_owned();
            let request = FrontendHostOperationRequest {
                personal_takeover: None,
                window_control_token: None,
                submission_stop_fence: None,
                identity,
                host,
                request_id,
                command,
                admitted_at: seeddesk_core::clock::measurement(),
            };
            match self.workers.host_operation_sender.try_send(request) {
                Ok(()) => {
                    let shared = &mut self.chats[index].shared;
                    if let Some(operation) = shared
                        .pending_host_operations
                        .get_mut(&FrontendHostOperationKind::Handover)
                    {
                        operation.in_flight = true;
                        operation.next_retry = None;
                    }
                }
                Err(TrySendError::Full(_)) => {
                    let shared = &mut self.chats[index].shared;
                    if let Some(operation) = shared
                        .pending_host_operations
                        .get_mut(&FrontendHostOperationKind::Handover)
                    {
                        operation.retry_failures = operation.retry_failures.saturating_add(1);
                        let delay = shared_submission_retry_delay(operation.retry_failures);
                        operation.next_retry = Some(seeddesk_core::clock::behaviour() + delay);
                    }
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    let shared = &mut self.chats[index].shared;
                    let delay = shared
                        .pending_host_operations
                        .get_mut(&FrontendHostOperationKind::Handover)
                        .map(|operation| {
                            operation.retry_failures = operation.retry_failures.saturating_add(1);
                            let delay = shared_submission_retry_delay(operation.retry_failures);
                            operation.next_retry = Some(seeddesk_core::clock::behaviour() + delay);
                            delay
                        })
                        .unwrap_or(SHARED_SUBMISSION_RETRY_MAX);
                    self.report_chat_failure(
                        index,
                        format!(
                            "SeedDesk's background worker for this chat stopped. The handover is still saved, and the next attempt waits {}.",
                            retry_delay_phrase(delay)
                        ),
                    );
                    self.frames.invalidate();
                    break;
                }
            }
        }
    }

    /// Retry Mutator instructions a busy chat deferred, preserving each original request UUID.
    /// Stopping chats take none, and hostless chats wait rather than spawning a host just for a
    /// retry.
    pub(super) fn dispatch_due_instruction_retries(&mut self) {
        for index in self.chats.retry_candidate_indices() {
            let now = seeddesk_core::clock::behaviour();
            let (request_id, command) = {
                let shared = &self.chats[index].shared;
                if shared.stop_after_start
                    || shared.host.is_none()
                    || shared
                        .pending_host_operations
                        .contains_key(&FrontendHostOperationKind::Stop)
                {
                    continue;
                }
                let Some(due) =
                    due_frontend_instruction_retry(&shared.pending_host_operations, now)
                else {
                    continue;
                };
                due
            };
            if let Err(error) = self.request_private_chat_host_with_id(index, command, &request_id)
            {
                let shared = &mut self.chats[index].shared;
                if let Some(operation) = shared
                    .pending_host_operations
                    .get_mut(&FrontendHostOperationKind::Instruction)
                {
                    operation.retry_failures = operation.retry_failures.saturating_add(1);
                    operation.next_retry =
                        Some(now + shared_submission_retry_delay(operation.retry_failures));
                }
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_instruction_deferred chat={} reason={}\n",
                    self.chats[index].identity(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    pub(super) fn adopt_hosted_duplicate(&mut self, identity: &str) -> Result<()> {
        ensure!(
            is_chat_identity(identity),
            "host returned an invalid duplicate identity"
        );
        // The shared store watcher can discover the published transcript
        // before the Duplicate reply arrives; still select, refresh sidecars
        // for, and start the duplicate instead of leaving it dormant.
        if let Some(index) = self.chats.index_of(identity) {
            self.readiness.sidecars.insert(identity.to_owned());
            self.finish_adopted_chat(index, true, true);
            return Ok(());
        }
        let store = self.chat_store.clone();
        let identity = identity.to_owned();
        self.filesystem_once(
            format!("load-duplicate:{identity}"),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Loading duplicated chat…",
            ),
            move || -> Result<_> {
                let loaded = open_chat_log(&store.log_path(&identity))?
                    .context("hosted duplicate has no complete durable transcript")?;
                Ok(shared_entry_from_log(&store, loaded))
            },
            |window, result| match result {
                Ok(entry) => {
                    window.adopt_created_chat(entry, true, true);
                }
                Err(error) => {
                    window.notice = Some(Notice::navigation_detail(
                        "notice.could_not_open_the_duplicated_chat_158a76",
                        format!("{error:#}"),
                    ))
                }
            },
        )?;
        Ok(())
    }

    pub(super) fn retained_shared_tail_bytes(&self) -> usize {
        self.chats.maintained().fold(0usize, |retained, entry| {
            let shared = &entry.shared;
            let pending = shared
                .tail
                .pending
                .capacity()
                .saturating_add(shared.activity_tail.retained_pending_bytes());
            retained.saturating_add(pending)
        })
    }

    pub(super) fn defer_shared_tails_except(&mut self, reserved: usize) {
        for index in self.chats.maintenance_indices() {
            let entry = &mut self.chats[index];
            if index == reserved {
                continue;
            }
            {
                let shared = &mut entry.shared;
                shared.tail.defer_pending();
                shared.activity_tail.defer_pending();
            }
        }
    }

    /// Poll one tail within the aggregate byte budget; returning true requests an exclusive
    /// follow-up turn that losslessly rewinds other speculative tails so remaining on-disk bytes
    /// can reach a newline.
    pub(super) fn poll_shared_tail_at(&mut self, index: usize) -> bool {
        #[cfg(test)]
        {
            self.readiness.tail_reads += 1;
        }
        let total = self.retained_shared_tail_bytes();
        let current_shared = &self.chats[index].shared;
        if current_shared.liveness.is_settling() {
            return false;
        }
        let current = current_shared
            .tail
            .pending
            .capacity()
            .saturating_add(current_shared.activity_tail.retained_pending_bytes());
        let pending_limit = shared_tail_pending_limit(total, current);
        let entry = &mut self.chats[index];
        let model_before = (
            entry.chat.has_agent_input(),
            entry.chat.agent,
            entry.rests_with_nothing_on_its_way(),
        );
        let shared = &mut entry.shared;
        let changed = tail_shared_chat_with_pending_limit(shared, &mut entry.chat, pending_limit);
        if changed {
            self.frames.invalidate();
        }
        let needs_more = shared
            .tail
            .pending
            .len()
            .saturating_add(shared.activity_tail.pending_len())
            >= pending_limit
            && (shared.tail.has_immediate_work().unwrap_or(false)
                || shared.activity_tail.has_immediate_work());
        let model_after = (
            entry.chat.has_agent_input(),
            entry.chat.agent,
            entry.rests_with_nothing_on_its_way(),
        );
        if model_before != model_after {
            self.models_changed();
        }
        if changed && self.active_chat != Some(index) && !self.chat_is_multi_selected(index) {
            let cold = !self.chats[index].needs_maintenance();
            self.chats[index].chat.trim_retained_transcript_to(
                if cold { 1 } else { 64 },
                if cold {
                    0
                } else {
                    MAX_INACTIVE_TRANSCRIPT_BYTES
                },
            );
            self.enforce_inactive_transcript_budget();
        }
        needs_more
    }

    /// Finish at most one publication per UI turn; retries update the committed entry in place
    /// without creating a new UUID. Rebind the tail to the durable inode under its final name
    /// before collecting the ready alias and starting the host.
    pub(super) fn poll_pending_chat_publications(&mut self) {
        let _operation = self.operation_span(Operation::ChatPublication);
        let now = seeddesk_core::clock::behaviour();
        let Some((_index, identity, expected_device, expected_inode, launch)) =
            self.chats.maintenance_entries().find_map(|(index, entry)| {
                let shared = &entry.shared;
                let SharedLiveness::PublicationPending {
                    launch_after_publication,
                    next_retry,
                    ..
                } = &shared.liveness
                else {
                    return None;
                };
                (*next_retry <= now).then(|| {
                    (
                        index,
                        shared.identity.clone(),
                        shared.tail.device,
                        shared.tail.inode,
                        *launch_after_publication,
                    )
                })
            })
        else {
            return;
        };

        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.filesystem_once(format!("publication:{identity}"), crate::frontend::filesystem::ProgressLabel::navigation("progress.Finishing chat publication…"), move || -> Result<PathBuf> {
            let identity = target;
        let final_path = store.log_path(&identity);
        let durable = store
            .ensure_chat_publications_durable()
            .or_else(|original| {
                // Another window's janitor may finish linking and remove .ready between retries;
                // matching the pinned tail inode adopts only that exact publication, never a
                // colliding UUID.
                let metadata = fs::symlink_metadata(&final_path).with_context(|| {
                    format!(
                        "reinspect externally recovered chat publication {}",
                        final_path.display()
                    )
                })?;
                ensure!(
                    metadata.is_file()
                        && !metadata.file_type().is_symlink()
                        && metadata.uid() == unsafe { libc::geteuid() }
                        && metadata.dev() == expected_device
                        && metadata.ino() == expected_inode,
                    "recovered chat publication {} does not name the retained transcript: {original:#}",
                    final_path.display()
                );
                sync_directory(
                    &store.directory,
                    "externally recovered chat-history identity",
                )?;
                store
                    .pending_chat_publications
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&identity);
                Ok(())
            });

        durable?;
        let metadata = fs::symlink_metadata(&final_path)?;
        ensure!(metadata.is_file() && !metadata.file_type().is_symlink() && metadata.uid() == unsafe { libc::geteuid() } && metadata.dev() == expected_device && metadata.ino() == expected_inode, "the final name does not identify the retained transcript");
        Ok(final_path)
        }, move |window, result| {
            let Some(index) = window.chats.index_of(&identity) else { return; };
        if !matches!(window.chats[index].shared.liveness, SharedLiveness::PublicationPending { .. }) { return; }
        if let Err(error) = result.as_ref() {
            {
                let shared = &mut window.chats[index].shared;
                if let SharedLiveness::PublicationPending {
                    next_retry,
                    problem,
                    ..
                } = &mut shared.liveness
                {
                    *next_retry = now + CHAT_PUBLICATION_RETRY_INTERVAL;
                    let next = brief_publication_problem(&format!("{error:#}"));
                    if *problem != next {
                        *problem = next;
                        window.frames.invalidate();
                    }
                }
            }
            return;
        }
        let final_path = result.expect("publication checked above");
        {
            let shared = &mut window.chats[index].shared;
            shared.tail.path = final_path.clone();
            shared.liveness = SharedLiveness::Dormant;
            shared.probe_requested = true;
        }
        window.frames.invalidate();
        let _ = diagnostic_line(format!(
            "mutator_chat_publication_recovered chat={identity} path={}\n",
            final_path.display()
        ));

        if !launch {
            return;
        }
        if let Err(error) = window.start_chat_host(index, FrontendHostStartPurpose::NewChat) {
            window.notice = Some(Notice::navigation_detail("notice.could_not_start_the_published_chat_36bae9", format!("{error:#}")));
        }

        });
        self.disk_error(queued);
    }

    pub(super) fn poll_shared_chats(&mut self) {
        self.change_sidebar_unasked(Self::poll_shared_chat_work);
    }

    fn poll_shared_chat_work(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if self.readiness.models || self.readiness.retries {
            self.schedule_requested_host_probes();
        }
        if self.transcript_restore_poll_needed() {
            self.poll_transcript_restores();
        }
        if self.workers.chat_store_observation_receiver.is_ready() {
            self.poll_chat_store_observation();
        }
        if self.workers.guardian_operation_receiver.is_ready() {
            self.poll_guardian_operation_results();
        }
        if self.requested_chat_selection_poll_needed() {
            self.open_requested_chat();
        }
        if self.guardian_recovery_poll_needed(now) {
            self.recover_guardian_chats();
        }
        let now = seeddesk_core::clock::behaviour();
        let requested = self.next_shared_poll.is_some_and(|next| now >= next);
        let vm_control_due = self.vm_control_decisions_due(now);
        let awaited_ready = self.awaited_chats_poll_needed(now);
        if !requested
            && !self.readiness.models
            && !self.shared_work_ready()
            && !vm_control_due
            && !awaited_ready
        {
            return;
        }
        self.next_shared_poll = None;
        if self.readiness.models || requested || vm_control_due {
            if (self.readiness.models || requested) && self.chats.has_retry_candidates() {
                for index in self.chats.retry_candidate_indices() {
                    if self.chats[index].shared.pending_submission.is_some()
                        && self.chats[index]
                            .shared
                            .pending_submission_retry
                            .refresh_status(now)
                    {
                        self.frames.invalidate();
                    }
                }
                self.expire_chat_excuses();
                self.poll_pending_chat_publications();
            }
            if !self.vm_control_decisions.is_empty() {
                self.expire_vm_control_decision();
            }
        }
        self.poll_awaited_chats();
        self.schedule_resync_slice();
        self.poll_scheduled_chat_tails();
        self.request_chat_store_observation();
        self.probe_noticed_shared_chats();
    }

    pub(super) fn poll_scheduled_chat_tails(&mut self) {
        for _ in 0..MAX_SHARED_TAILS_PER_POLL {
            let identity = match self.shared_tail_reservation.take() {
                Some(identity) => identity,
                None => match self.readiness.tails.pop() {
                    Some(identity) => identity,
                    None => break,
                },
            };
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            if self.poll_shared_tail_at(index) {
                self.defer_shared_tails_except(index);
                self.shared_tail_reservation = Some(identity);
                break;
            }
            let shared = &self.chats[index].shared;
            if shared.tail.has_immediate_work().unwrap_or(false)
                || shared.activity_tail.has_immediate_work()
            {
                self.readiness.tails.insert(identity);
            }
        }
    }

    pub(super) fn recover_guardian_chats(&mut self) {
        self.poll_guardian_operation_results();
        for _ in 0..MAX_GUARDIAN_RECOVERIES_PER_LOOP {
            let Some(identity) = self.guardian_recovery_queue.pop_front() else {
                break;
            };
            if self.guardian_recovery_attempted.contains(&identity) {
                continue;
            }
            let now = seeddesk_core::clock::behaviour();
            if self
                .guardian_recovery_backoff
                .get(&identity)
                .is_some_and(|state| now < state.next_attempt)
            {
                self.guardian_recovery_queue.push_back(identity);
                continue;
            }
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            if self.chats[index].chat.archived {
                // The chat was archived after this check was queued. Its host
                // is being retired, so reattaching to it — or restarting it —
                // is exactly what must not happen behind that intent.
                continue;
            }
            let shared = &self.chats[index].shared;
            if !shared.owner_recorded
                || !shared.owner_active
                || shared.stop_after_start
                || shared
                    .pending_host_operations
                    .contains_key(&FrontendHostOperationKind::Stop)
            {
                continue;
            }
            let Some(expected_owner_socket_name) = shared
                .owner_socket
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
            else {
                continue;
            };
            match self.workers.guardian_operation_sender.try_send(
                FrontendGuardianOperationRequest {
                    identity: identity.clone(),
                    operation: FrontendGuardianOperation::Recover {
                        expected_owner_socket_name,
                    },
                    admitted_at: seeddesk_core::clock::measurement(),
                },
            ) {
                Ok(()) => {
                    self.guardian_recovery_attempted.insert(identity);
                }
                Err(TrySendError::Full(_)) => {
                    self.guardian_recovery_queue.push_front(identity);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    let delay = record_guardian_recovery_failure(
                        &mut self.guardian_recovery_backoff,
                        &identity,
                        seeddesk_core::clock::behaviour(),
                    );
                    if !self.guardian_recovery_queue.contains(&identity) {
                        self.guardian_recovery_queue.push_back(identity.clone());
                    }
                    let _ = diagnostic_line(format!(
                        "mutator_guardian_recovery_worker_unavailable chat={identity} retry_ms={}\n",
                        delay.as_millis()
                    ));
                }
            }
        }
    }

    pub(super) fn poll_guardian_operation_results(&mut self) {
        for _ in 0..MAX_AUXILIARY_EVENTS_PER_LOOP {
            let Ok(result) = self.workers.guardian_operation_receiver.try_recv() else {
                break;
            };
            self.models_changed();
            let Some(index) = self.chats.index_of(&result.identity) else {
                continue;
            };
            if let FrontendGuardianOperation::Start {
                purpose,
                prior_incarnation_inactive,
            } = &result.operation
            {
                if !self.chats[index].shared.host_start_pending {
                    continue;
                }
                self.chats[index].shared.host_start_pending = false;
                let pick_token = self.chats[index]
                    .shared
                    .window_control_pick_pending
                    .take()
                    .filter(|token| {
                        Some(*token) == self.chats[index].shared.latest_window_control_token
                    });
                let pick_window = pick_token.is_some();
                let held_vm_decision = self.chats[index].shared.vm_decision_awaiting_host.take();
                let held_coordinator_decision = self.chats[index]
                    .shared
                    .coordinator_decision_awaiting_host
                    .take();
                let descriptor = match result.descriptor {
                    Ok(descriptor) => descriptor,
                    Err(error) => {
                        self.chats[index].shared.stop_after_start = false;
                        // Press proof expires long before startup would be retried, so discard any
                        // waiting VM decision on start failure.
                        if held_vm_decision.is_some() {
                            self.forget_vm_decision(index);
                        }
                        if held_coordinator_decision.is_some() {
                            self.forget_coordinator_press(index);
                        }
                        let startup_refusal = self.fresh_startup_refusal(index);
                        if let Some(reason) = startup_refusal
                            .filter(|reason| *reason != crate::ChatStartupRefusalReason::Capacity)
                        {
                            let _ = diagnostic_line(format!(
                                "mutator_chat_host_start_refused chat={} reason={}\n",
                                result.identity,
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                            self.refuse_chat_startup(index, reason);
                            continue;
                        }
                        if held_coordinator_decision.is_some() {
                            self.report_chat_failure(
                                index,
                                unstarted_chat_press_notice(PressedControl::Coordinator, &error),
                            );
                            if held_vm_decision.is_none()
                                && self.chats[index].shared.pending_submission.is_none()
                                && !pick_window
                            {
                                self.frames.invalidate();
                                continue;
                            }
                        }
                        if held_vm_decision.is_some() {
                            self.report_chat_failure(
                                index,
                                unstarted_chat_press_notice(PressedControl::Vm, &error),
                            );
                            if self.chats[index].shared.pending_submission.is_none() && !pick_window
                            {
                                self.frames.invalidate();
                                continue;
                            }
                        }
                        if (*purpose == FrontendHostStartPurpose::WindowControl || pick_window)
                            && self.chats[index].shared.pending_submission.is_none()
                        {
                            self.report_chat_failure(
                                index,
                                format!("Could not open the window picker. Press Take Over... to try again. ({error:#})"),
                            );
                            self.frames.invalidate();
                            continue;
                        }
                        if *purpose == FrontendHostStartPurpose::DormantBuild && !pick_window {
                            let _ = diagnostic_line(format!(
                                "mutator_dormant_build_unavailable chat={} reason={}\n",
                                result.identity,
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                            self.frames.invalidate();
                            continue;
                        }
                        if let (FrontendHostStartPurpose::WholeChatOperation(kind), false) =
                            (*purpose, pick_window)
                        {
                            // The reader's merge or conversion remains in the ledger; only this
                            // window's admission attempt backs off while the held-retry poll keeps
                            // it queued.
                            let detail = format!("{error:#}");
                            let _ = diagnostic_line(format!(
                                "mutator_whole_chat_operation_start_failed chat={} operation={} reason={}\n",
                                result.identity,
                                kind.diagnostic_name(),
                                serde_json::to_string(&detail).unwrap_or_default()
                            ));
                            self.defer_held_whole_chat_operation(index, kind, &detail);
                            continue;
                        }
                        if *purpose == FrontendHostStartPurpose::DelegatedConflict && !pick_window {
                            let detail = format!("{error:#}");
                            let _ = diagnostic_line(format!(
                                "mutator_delegated_conflict_start_failed chat={} reason={}\n",
                                result.identity,
                                serde_json::to_string(&detail).unwrap_or_default()
                            ));
                            self.report_chat_failure(
                                index,
                                format!(
                                    "A returned merge conflict is waiting for this chat, which could not be started yet. It will be tried again. ({detail})"
                                ),
                            );
                            self.frames.invalidate();
                            continue;
                        }
                        if *purpose == FrontendHostStartPurpose::DelegatedRepair && !pick_window {
                            let detail = format!("{error:#}");
                            let _ = diagnostic_line(format!(
                                "mutator_delegated_repair_start_failed chat={} reason={}\n",
                                result.identity,
                                serde_json::to_string(&detail).unwrap_or_default()
                            ));
                            self.report_chat_failure(
                                index,
                                format!(
                                    "The Merge Manager's repair is waiting for this chat, which could not be started yet. It will be tried again. ({detail})"
                                ),
                            );
                            self.frames.invalidate();
                            continue;
                        }
                        if *purpose == FrontendHostStartPurpose::RestartNotice
                            && !pick_window
                            && self.chats[index].shared.pending_submission.is_none()
                        {
                            // Nobody clicked for this, so it is tried again on
                            // its own schedule and only said out loud once it
                            // has stopped being tried.
                            let detail = format!("{error:#}");
                            let _ = diagnostic_line(format!(
                                "mutator_restart_notice_resume_failed chat={} reason={}\n",
                                result.identity,
                                serde_json::to_string(&detail).unwrap_or_default()
                            ));
                            self.note_restart_resume_failure(&result.identity, &detail);
                            self.frames.invalidate();
                            continue;
                        }
                        if *purpose == FrontendHostStartPurpose::UsageLimitWait
                            && !pick_window
                            && self.chats[index].shared.pending_submission.is_none()
                        {
                            // Nobody clicked for this one either. The chat
                            // already says it is waiting, and the window asks
                            // again on its own, less often each time.
                            let _ = diagnostic_line(format!(
                                "mutator_usage_wait_host_start_failed chat={} reason={}\n",
                                result.identity,
                                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                            ));
                            self.frames.invalidate();
                            continue;
                        }
                        let retry_delay = self.chats[index]
                            .shared
                            .pending_submission
                            .is_some()
                            .then(|| {
                                self.chats[index]
                                    .shared
                                    .pending_submission_retry
                                    .failed(seeddesk_core::clock::behaviour())
                            });
                        self.chats[index]
                            .shared
                            .pending_submission_retry
                            .capacity_waiting = crate::GuardianRequestFailure::of(&error)
                            == Some(crate::GuardianRequestFailure::Capacity)
                            || startup_refusal == Some(crate::ChatStartupRefusalReason::Capacity);
                        let _ = diagnostic_line(format!(
                            "mutator_chat_host_start_deferred chat={} retry_ms={} reason={}\n",
                            result.identity,
                            retry_delay.map_or(0, |delay| delay.as_millis()),
                            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                        ));
                        if retry_delay.is_none() {
                            self.report_chat_failure(
                                index,
                                format!(
                                    "This chat could not be started yet. Startup will be tried again when this chat is used again. ({error:#})"
                                ),
                            );
                        }
                        self.frames.invalidate();
                        continue;
                    }
                };
                self.chats[index]
                    .shared
                    .pending_submission_retry
                    .capacity_waiting = false;
                let expected_epoch = self
                    .guardian_hosts
                    .as_ref()
                    .map(|guardian| guardian.guardian_epoch.as_str());
                if self.chats[index].chat.archived
                    || descriptor.identity != result.identity
                    || expected_epoch != Some(descriptor.guardian_epoch.as_str())
                    || descriptor.host_pid == 0
                {
                    let detail = if self.chats[index].chat.archived {
                        "the chat was archived while it was starting".to_owned()
                    } else {
                        "the guardian returned a stale or invalid chat host".to_owned()
                    };
                    let _ = diagnostic_line(format!(
                        "mutator_chat_host_start_stale chat={} reason={}\n",
                        result.identity,
                        serde_json::to_string(&detail).unwrap_or_default()
                    ));
                    if held_vm_decision.is_some() {
                        self.forget_vm_decision(index);
                    }
                    if held_coordinator_decision.is_some() {
                        self.forget_coordinator_press(index);
                    }
                    self.frames.invalidate();
                    continue;
                }
                match self.attach_local_chat_host(index, descriptor, *prior_incarnation_inactive) {
                    Ok(()) => {
                        if *purpose == FrontendHostStartPurpose::DormantBuild {
                            let worktree = &self.chats[index].shared.worktree;
                            let _ = diagnostic_line(format!(
                                "mutator_dormant_build_hosted chat={} worktree={}\n",
                                result.identity,
                                worktree.display()
                            ));
                        }
                        // Guardian exchange only proves the new descriptor, not that the host
                        // finished transcript and workspace recovery. Fence pending submissions
                        // behind a read-only snapshot and keep predecessor ambiguity backoff until
                        // the replacement answers.
                        let shared = &mut self.chats[index].shared;
                        shared.liveness = SharedLiveness::Unknown;
                        shared.probe_requested = true;
                        // Reset operation retry_failures now that the host started; prior backoff
                        // was for host startup, not the queued operation.
                        if let FrontendHostStartPurpose::WholeChatOperation(kind) = *purpose {
                            if let Some(operation) = shared.pending_host_operations.get_mut(&kind) {
                                if !operation.in_flight {
                                    operation.retry_failures = 0;
                                    operation.next_retry = Some(seeddesk_core::clock::behaviour());
                                }
                            }
                        }
                        self.probe_shared_chat_at(index);
                        if pick_window && self.active_chat == Some(index) {
                            if let Err(error) = self.request_private_chat_host_with_window_token(
                                index,
                                ChatHostWireCommand::WindowControl {
                                    request:
                                        seeddesk_core::window_access::WindowSessionCommand::Pick,
                                },
                                pick_token,
                            ) {
                                self.report_chat_failure(
                                    index,
                                    format!("Could not open the window picker. Press Take Over... to try again. ({error:#})"),
                                );
                            }
                        }
                        // The decision is about this chat, not about what the
                        // window shows, so it goes whichever chat is open.
                        if let Some(command) = held_vm_decision {
                            self.deliver_vm_decision(index, command);
                        }
                        if let Some(command) = held_coordinator_decision {
                            self.deliver_coordinator_decision(index, command);
                        }
                    }
                    Err(error) => {
                        if held_vm_decision.is_some() {
                            self.forget_vm_decision(index);
                        }
                        if held_coordinator_decision.is_some() {
                            self.forget_coordinator_press(index);
                        }
                        self.report_chat_failure(
                            index,
                            format!("This chat started, but this window could not attach to it: {error:#}"),
                        );
                    }
                }
                self.frames.invalidate();
                continue;
            }
            let FrontendGuardianOperation::Recover {
                expected_owner_socket_name,
            } = result.operation
            else {
                unreachable!();
            };
            // guardian_recovery_attempted tracks only an in-flight exchange, not permanent
            // exemption; successes re-check on the health interval and failures/stale results use
            // bounded crash backoff.
            self.guardian_recovery_attempted.remove(&result.identity);
            let expected_recovery_authorized = shared_recovery_authorized_by_guardian(
                &self.chats[index].shared,
                self.guardian_hosts
                    .as_ref()
                    .map(|guardian| guardian.guardian_epoch.as_str())
                    .unwrap_or_default(),
                Some(&expected_owner_socket_name),
            );
            let descriptor = match result.descriptor {
                Ok(descriptor) => descriptor,
                // Owner record moved or host exited while this request was in flight, so the error
                // applies to a superseded incarnation. Retry against the current owner record
                // instead of reporting failure, authorizing against the current record rather than
                // the stale expectation.
                Err(error) if result.stale => {
                    let recovery_still_authorized = shared_recovery_authorized_by_guardian(
                        &self.chats[index].shared,
                        self.guardian_hosts
                            .as_ref()
                            .map(|guardian| guardian.guardian_epoch.as_str())
                            .unwrap_or_default(),
                        None,
                    );
                    let delay = schedule_guardian_recovery_retry(
                        &mut self.guardian_recovery_queue,
                        &mut self.guardian_recovery_attempted,
                        &mut self.guardian_recovery_backoff,
                        &result.identity,
                        recovery_still_authorized,
                        seeddesk_core::clock::behaviour(),
                    );
                    self.chats[index].shared.reported_guardian_recovery = None;
                    let _ = diagnostic_line(format!(
                        "mutator_guardian_recovery_stale chat={} host_pid=0 authorized={} retry_ms={} reason={}\n",
                        result.identity,
                        recovery_still_authorized,
                        delay.map_or(0, |delay| delay.as_millis()),
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    continue;
                }
                Err(error) => {
                    let delay = schedule_guardian_recovery_retry(
                        &mut self.guardian_recovery_queue,
                        &mut self.guardian_recovery_attempted,
                        &mut self.guardian_recovery_backoff,
                        &result.identity,
                        expected_recovery_authorized,
                        seeddesk_core::clock::behaviour(),
                    );
                    // Recovery that failed makes the next success news again.
                    self.chats[index].shared.reported_guardian_recovery = None;
                    let failure = GuardianRequestFailure::of(&error);
                    if failure == Some(GuardianRequestFailure::Busy) {
                        // Busy means the guardian was never queried (unexpected since only one
                        // worker talks to it); retry shortly without reporting a failure to the
                        // user.
                        let _ = diagnostic_line(format!(
                            "mutator_guardian_recovery_busy chat={} retry_ms={}\n",
                            result.identity,
                            delay.map_or(0, |delay| delay.as_millis()),
                        ));
                        continue;
                    }
                    // The measurement and the class come first and are the
                    // only fields the safe diagnostic feed keeps of this line.
                    let _ = diagnostic_line(format!(
                        "mutator_guardian_recovery_failed elapsed_ms={} outcome={} chat={} retry_ms={} authorized={} reason={}\n",
                        elapsed_milliseconds(result.admitted_at),
                        failure.map_or("other", GuardianRequestFailure::diagnostic_name),
                        result.identity,
                        delay.map_or(0, |delay| delay.as_millis()),
                        expected_recovery_authorized,
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    // Guardian error reasons are internal vocabulary (logged above); show the user
                    // a generic actionable message since health checks run periodically, not just
                    // after window replacement.
                    let title = self.chats[index].chat.title();
                    self.report_chat_failure(index, format!(
                        "This window lost touch with “{title}” and could not safely restart it. If it does not come back by itself, send it a message to start it again."
                    ));
                    self.frames.invalidate();
                    continue;
                }
            };
            let expected_epoch = self
                .guardian_hosts
                .as_ref()
                .map(|guardian| guardian.guardian_epoch.as_str());
            let shared = &mut self.chats[index].shared;
            let current_owner = shared
                .owner_socket
                .file_name()
                .and_then(|name| name.to_str());
            let current_matches = current_owner == Some(expected_owner_socket_name.as_str())
                || current_owner == Some(descriptor.ipc_socket_name.as_str());
            if !shared.owner_recorded
                || !shared.owner_active
                || !current_matches
                || descriptor.identity != result.identity
                || expected_epoch != Some(descriptor.guardian_epoch.as_str())
                || descriptor.host_pid == 0
                || (!result.restarted && descriptor.ipc_socket_name != expected_owner_socket_name)
            {
                let recovery_still_authorized = shared_recovery_authorized_by_guardian(
                    shared,
                    expected_epoch.unwrap_or_default(),
                    None,
                );
                schedule_guardian_recovery_retry(
                    &mut self.guardian_recovery_queue,
                    &mut self.guardian_recovery_attempted,
                    &mut self.guardian_recovery_backoff,
                    &result.identity,
                    recovery_still_authorized,
                    seeddesk_core::clock::behaviour(),
                );
                shared.reported_guardian_recovery = None;
                let _ = diagnostic_line(format!(
                    "mutator_guardian_recovery_stale chat={} host_pid={} authorized={}\n",
                    result.identity, descriptor.host_pid, recovery_still_authorized
                ));
                continue;
            }
            shared.owner_socket = self.chat_store.directory.join(&descriptor.ipc_socket_name);
            shared.host = Some(descriptor.clone());
            shared.owner_active = true;
            shared.owner_recorded = true;
            if result.restarted {
                shared.host_snapshot_answered = false;
                // Stopped incarnations have inactive owner sidecars and cannot recover, so a
                // restarted host is a genuinely new process; clear pending state so ambiguous Stop
                // commands do not reuse the predecessor's UUID.
                reset_restarted_host_frontend_state(
                    &mut shared.pending_host_operations,
                    &mut shared.pending_host_snapshot,
                    &mut shared.host_revision,
                    &mut shared.submission_described_from,
                );
            }
            let attachment_is_new = guardian_attachment_is_new(
                &mut shared.reported_guardian_recovery,
                descriptor.host_pid,
                &descriptor.ipc_socket_name,
            );
            // Periodic health checks re-proving the same endpoint must keep existing host state;
            // only a new/restarted attachment resets to revision 0 and fences until the first
            // snapshot. Keeping an old revision alongside a fenced placeholder would receive "not
            // modified" forever and stall decisions.
            if result.restarted
                || attachment_is_new
                || !matches!(shared.liveness, SharedLiveness::Live { .. })
            {
                shared.host_revision = 0;
                shared.host_snapshot_answered = false;
                shared.liveness = SharedLiveness::Live {
                    status: crate::localization::text("Updating chat status…").to_owned(),
                    accepts_handover: false,
                    submission_fenced: true,
                };
                shared.probe_requested = true;
            }
            if attachment_is_new {
                let _ = diagnostic_line(format!(
                    "mutator_guardian_chat_recovered chat={} frontend_pid={} host_pid={} restarted={} ipc={}\n",
                    result.identity,
                    std::process::id(),
                    descriptor.host_pid,
                    result.restarted,
                    descriptor.ipc_socket_name,
                ));
            }
            record_guardian_recovery_success(
                &mut self.guardian_recovery_backoff,
                &result.identity,
                result.restarted,
                seeddesk_core::clock::behaviour(),
            );
            self.frames.invalidate();
        }
    }

    /// Adopt a newly discovered chat under retention limits, replacing any provisional row (from
    /// approval or model-picker press) in place once durable. Returns whether the durable row is
    /// new; the caller must still rearrange the sidebar.
    pub(super) fn adopt_discovered_chat(&mut self, identity: &str, entry: ChatEntry) -> bool {
        let adopted = self.take_discovered_chat(identity, entry);
        if adopted {
            self.settle_adopted_chats();
        }
        adopted
    }

    /// [`Self::adopt_discovered_chat`] without the checks that look over the
    /// whole list, for a caller adopting a slice of chats at once, which
    /// settles them together with [`Self::settle_adopted_chats`] afterwards.
    pub(super) fn take_discovered_chat(&mut self, identity: &str, mut entry: ChatEntry) -> bool {
        let listed = self.chats.index_of(identity);
        let provisional = listed.filter(|&index| {
            self.chats[index].shared.liveness.is_provisional()
                || matches!(
                    self.chats[index].shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
        });
        if provisional.is_none() && listed.is_some() {
            return false;
        }
        self.readiness.held.removed_chats.remove(identity);
        self.readiness.sidecars.insert(identity.to_owned());
        self.note_hunt_chat_listed(identity);

        let messages = entry.chat.messages.len();
        let backend = entry.chat.agent.diagnostic_backend();
        let retained_tails = self.retained_shared_tail_bytes();
        {
            let shared = &mut entry.shared;
            let entry_tail = shared
                .tail
                .pending
                .capacity()
                .saturating_add(shared.activity_tail.retained_pending_bytes());
            if retained_tails.saturating_add(entry_tail) > MAX_RETAINED_SHARED_TAIL_BYTES {
                shared.tail.defer_pending();
                shared.activity_tail.defer_pending();
            }
        }
        // An archived chat is history: it is counted into the traversal's one
        // summary line instead of writing a line of its own, which for a long
        // archive was a thousand journal records every time a window opened.
        if let Some(line) = self.chat_catalog_pass.adopted(
            backend,
            entry.chat.archived,
            entry.shared.workspace_present,
        ) {
            let _ = diagnostic_line(line);
        }
        if !entry.chat.archived {
            let _ = diagnostic_line(format!(
                "mutator_shared_chat_discovered chat={identity} backend={backend} messages={messages}\n"
            ));
        }
        if let Some(index) = provisional {
            // Descent and batch markers may trail direct transcript reads by a frame in sliced
            // observation; preserve the provisional row's spawned_by and group until observation
            // catches up.
            if entry.chat.spawned_by.is_none() {
                entry.chat.spawned_by = self.chats[index].chat.spawned_by.clone();
            }
            if entry.chat.group.is_none() {
                entry.chat.group = self.chats[index].chat.group.clone();
            }
            // The same holds for the place this window gave the row and the
            // store has confirmed, which a read begun before that write
            // landed does not hold yet.
            if entry.chat.order.is_none() {
                entry.chat.order = self.chats[index].chat.order;
            }
            if entry.shared.pi_model_choice.is_none() {
                entry.shared.pi_model_choice = self.chats[index].shared.pi_model_choice.clone();
            }
            // A new chat's reader has been in it since the press, and what
            // they wrote there belongs to the saved chat.
            if self.chats[index].shared.liveness.is_provisional() {
                entry.chat.take_draft_from(&mut self.chats[index].chat);
            }
            self.chats[index] = entry;
        } else {
            self.chats.push(entry);
            Arc::make_mut(&mut self.readiness.known).insert(identity.to_owned());
        }
        true
    }

    /// Hold the chats just adopted to the window's retention limits, which
    /// look over every listed chat, so a slice of them is looked over once.
    pub(super) fn settle_adopted_chats(&mut self) {
        self.enforce_inactive_transcript_budget();
        self.note_unreadable_spending();
        self.frames.invalidate();
    }

    /// Prune listed or expired awaited-chat entries and timed-out placeholders (no I/O here).
    /// Awaited chats are read directly by path in awaited_chat_reads ahead of the paced catalog
    /// traversal so Prepare-chat entries appear immediately.
    pub(super) fn poll_awaited_chats(&mut self) {
        if self.awaited_chats.is_empty() {
            return;
        }
        // A row press holds an index until its release decides whether it was
        // a click or a drag, exactly as in the traversal's own adoption.
        if matches!(self.pointer_drag, Some(DragTarget::ChatRow(_))) {
            return;
        }
        let provisional = self
            .chats
            .maintained()
            .filter(|entry| {
                matches!(
                    entry.shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
            })
            .map(|entry| entry.identity().to_owned())
            .collect::<BTreeSet<_>>();
        let chats = &self.chats;
        expire_awaited_chats(
            &mut self.awaited_chats,
            |identity| chats.index_of(identity).is_some() && !provisional.contains(identity),
            AWAITED_CHAT.now(),
        );
        let expired = provisional
            .into_iter()
            .filter(|identity| {
                !self.awaited_chats.contains_key(identity)
                    && !self.readiness.held.removed_chats.contains(identity)
            })
            .collect::<Vec<_>>();
        if !expired.is_empty() {
            for identity in &expired {
                self.remove_chat_entry_by_identity(identity);
            }
            self.notice = Some(Notice::navigation_plural(
                "notice.preparation_delayed",
                expired.len() as u64,
                &[("count", &expired.len().to_string())],
                None,
            ));
            self.frames.invalidate();
        }
    }

    /// Open the chat the person clicked while it was still being prepared, as
    /// its notice promises, once its durable record has been adopted: a click
    /// that landed a moment before that was otherwise simply lost.
    pub(super) fn request_selection_of_preparing_chat(&mut self, identity: String) {
        self.requested_chat_selection = Some((
            identity,
            AWAITED_CHAT.now() + crate::host_pressure::dilated(AWAITED_CHAT_PROBE_LIFETIME),
        ));
        self.requested_chat_selection_by_click = true;
    }

    /// Open the chat a press outside every window asked this window for, once
    /// its row is in the sidebar, exactly as following a link to it would.
    pub(super) fn open_requested_chat(&mut self) {
        let Some((identity, deadline)) = &self.requested_chat_selection else {
            return;
        };
        // A row press holds an index until its release decides whether it was
        // a click or a drag; the request keeps until the release.
        if matches!(self.pointer_drag, Some(DragTarget::ChatRow(_))) {
            return;
        }
        let listed = self.chats.by_identity(identity).is_some_and(|entry| {
            !matches!(
                entry.shared.liveness,
                SharedLiveness::PreparedChatPending { .. }
            )
        });
        if !listed {
            if AWAITED_CHAT.now() >= *deadline {
                self.requested_chat_selection = None;
            }
            return;
        }
        let Some((identity, _)) = self.requested_chat_selection.take() else {
            return;
        };
        self.requested_chat_selection_by_click = false;
        if let Err(error) = self.select_linked_chat(&identity) {
            let _ = diagnostic_line(format!(
                "mutator_requested_chat_unopened chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    /// Watch for `identity` until it appears, because this window just asked
    /// a host to create it, or because a question or message between chats
    /// names it before this window has listed it.
    pub(crate) fn await_chat(&mut self, identity: String) {
        if self.awaited_chats.len() >= MAX_AWAITED_CHATS
            && !self.awaited_chats.contains_key(&identity)
        {
            return;
        }
        self.awaited_chats.insert(
            identity,
            AWAITED_CHAT.now() + crate::host_pressure::dilated(AWAITED_CHAT_PROBE_LIFETIME),
        );
        // Schedule an immediate shared poll so a chat that already exists on
        // disk is adopted on the next turn even when no other store change or
        // clock tick wakes `poll_shared_chats`.
        let now = seeddesk_core::clock::behaviour();
        self.next_shared_poll = Some(self.next_shared_poll.map_or(now, |next| next.min(now)));
    }

    /// Insert frontend-only placeholder rows for a trusted Prepare-chat press; the host remains
    /// sole owner of creation and durability and other windows see nothing until published, when
    /// deterministic identities allow in-place replacement.
    pub(super) fn show_prepared_chat_placeholders(
        &mut self,
        source_chat: &str,
        request: &PreparedChatConsentWire,
        first_chat_id: u64,
    ) -> bool {
        let targets = request
            .target_previews()
            .into_iter()
            .enumerate()
            .map(|(index, target)| {
                (
                    prepared_chat_target_identity_at(source_chat, &request.request_id, index),
                    first_chat_id.saturating_add(u64::try_from(index).unwrap_or(u64::MAX)),
                    target,
                )
            })
            .collect::<Vec<_>>();
        let missing = targets
            .iter()
            .filter(|(identity, _, _)| !self.chats.iter().any(|entry| entry.identity() == identity))
            .count();
        if missing == 0 {
            return false;
        }
        if self.awaited_chats.len().saturating_add(missing) > MAX_AWAITED_CHATS {
            let _ = diagnostic_line(format!(
                "mutator_prepared_chat_immediate_rows_skipped chats={} loaded={} awaited={}\n",
                missing,
                self.chats.len(),
                self.awaited_chats.len()
            ));
            return false;
        }
        let Ok(storage) = select_worktree_storage_directory(&self.project_root) else {
            return false;
        };
        let sidebar_anchor = self.sidebar_scroll_anchor();
        let mut shown = Vec::with_capacity(missing);
        for (identity, chat_id, target) in targets {
            if self.chats.iter().any(|entry| entry.identity() == identity) {
                continue;
            }
            let group = target.group_start_index.map(|group_start_index| {
                prepared_chat_target_identity_at(
                    source_chat,
                    &request.request_id,
                    group_start_index,
                )
            });
            self.chats.push(prepared_chat_placeholder_entry(
                &self.chat_store,
                &storage,
                source_chat,
                &request.request_id,
                identity.clone(),
                chat_id,
                target.agent,
                group,
                &target.opening,
            ));
            self.note_hunt_chat_listed(&identity);
            shown.push(identity.clone());
            self.await_chat(identity);
        }
        self.arrange_arrived_chats();
        self.place_below_their_parent(source_chat, &shown);
        self.restore_sidebar_scroll(sidebar_anchor);
        self.frames.invalidate();
        true
    }

    /// Place newly prepared chats directly under parent in proposal order and persist the
    /// arrangement; this also determines Test Worker Pool serving order. Leave them at the end if
    /// parent is absent from the working list.
    pub(super) fn place_below_their_parent(&mut self, parent: &str, prepared: &[String]) {
        if prepared.is_empty() {
            return;
        }
        let mut placed = false;
        self.rearrange_chats(|chats| {
            let (mut new, mut rest): (Vec<ChatEntry>, Vec<ChatEntry>) = chats
                .drain(..)
                .partition(|entry| prepared.iter().any(|identity| identity == entry.identity()));
            new.sort_by_key(|entry| {
                prepared
                    .iter()
                    .position(|identity| identity == entry.identity())
            });
            let place = {
                // A chat a coordinator started descends from that
                // coordinator whatever chat prepared it.
                let rows: Vec<ListedDescent<'_>> = rest
                    .iter()
                    .map(|entry| ListedDescent {
                        identity: entry.identity(),
                        spawned_by: entry
                            .chat
                            .child
                            .as_ref()
                            .map(|child| child.parent.as_str())
                            .or(entry.chat.spawned_by.as_deref()),
                        group: entry.chat.group.as_deref(),
                        shown: !(entry.chat.archived || entry.chat.deleting),
                    })
                    .collect();
                below_the_descent_of(&rows, parent)
            };
            match place {
                Some(place) => {
                    rest.splice(place..place, new);
                    placed = true;
                }
                None => rest.extend(new),
            }
            *chats = rest;
            gather_chat_blocks(chats);
        });
        if placed {
            self.store_chat_order();
        }
    }

    /// Re-lay out chats by creation order and saved arrangement, deferring via
    /// deferred_chat_arrangement while a local "chat-order" write is in flight so stale stored
    /// positions don't revert the user's reorder and get re-persisted. Place unplaced
    /// coordinator-started chats under their coordinator afterwards via place_new_children.
    pub(super) fn arrange_arrived_chats(&mut self) {
        if self.workers.filesystem.pending("chat-order") {
            self.deferred_chat_arrangement = true;
        } else {
            self.rearrange_chats(|chats| {
                sort_chats_by_creation(chats);
                arrange_chats(chats);
            });
        }
        self.place_new_children();
    }

    pub(super) fn remove_prepared_chat_placeholders(
        &mut self,
        source_chat: &str,
        request_id: &str,
    ) {
        let identities = self
            .chats
            .iter()
            .filter_map(|entry| match &entry.shared.liveness {
                SharedLiveness::PreparedChatPending {
                    source_chat: source,
                    request_id: request,
                } if source == source_chat && request == request_id => {
                    Some(entry.identity().to_owned())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for identity in identities {
            self.awaited_chats.remove(&identity);
            self.remove_chat_entry_by_identity(&identity);
        }
    }

    pub(super) fn poll_chat_store_observation(&mut self) {
        self.change_sidebar_unasked(Self::adopt_chat_store_observation);
    }

    fn adopt_chat_store_observation(&mut self) {
        let _operation = self.operation_span(Operation::ChatDiscovery);
        let Ok(mut result) = self.workers.chat_store_observation_receiver.try_recv() else {
            return;
        };
        // A request this pass claimed is no other window's to answer, so it is
        // acted on whichever pass this was: dropping it would leave the launch
        // that made it to replace the session with nothing written down.
        if let Some(request) = result.launch_restart_withdrawn.take() {
            self.withdraw_launch_restart(&request);
        }
        if let Some(request) = result.launch_restart_requested.take() {
            self.answer_launch_restart(request);
        }
        if self.workers.chat_store_observation_pending != Some(result.serial) {
            return;
        }
        self.workers.chat_store_observation_pending = None;
        self.readiness.store_retry = None;
        let frame_revision_before = self.frames.revision();
        let mut observation_changed = false;
        let sidebar_anchor = self.sidebar_scroll_anchor();
        if result.discovery_cursor.is_some() {
            self.chat_discovery_cursor = result.discovery_cursor.clone();
        }
        if let Some(error) = result.scan_error {
            self.defer_store_observation();
            let _ = diagnostic_line(format!(
                "mutator_chat_store_unreadable reason={}\n",
                serde_json::to_string(&error).unwrap_or_default()
            ));
        }

        // Defer external order-changing discoveries while a ChatRow press could still become a drag
        // so row indices don't shift under the pointer; the next scanner traversal will re-find
        // them.
        let may_adopt_order = !matches!(self.pointer_drag, Some(DragTarget::ChatRow(_)));
        // Discovery shares the liveness-probe poll clock, which throttled 200 chats to ~10s on
        // initial load; schedule unfinished traversal slices on the next turn instead so the
        // catalog converges in under a second with the same per-turn bound.
        let traversal_unfinished = !result.discovery_traversal_finished;
        if self.readiness.catalog {
            self.chat_catalog_pass.sliced(result.listed_archived);
        }
        let mut chats_discovered = false;
        // The chats this window waits for by name, read whole by the worker
        // ahead of its traversal: adopting them touches no store either.
        let mut awaited_unread = false;
        for awaited in result.awaited {
            match awaited.read {
                AwaitedChatRead::Loaded(loaded) => {
                    if !may_adopt_order {
                        continue;
                    }
                    let entry = super::chat_catalog::entry_from_catalog(*loaded);
                    self.awaited_chats.remove(&awaited.identity);
                    if self.take_discovered_chat(&awaited.identity, entry) {
                        chats_discovered = true;
                    }
                }
                AwaitedChatRead::Absent => {}
                AwaitedChatRead::Unread => awaited_unread = true,
            }
        }
        for discovery in result.discoveries {
            match discovery.outcome {
                Ok(Some(loaded)) => {
                    if !may_adopt_order {
                        continue;
                    }
                    // The worker read everything the entry is drawn from;
                    // adopting it here touches no store.
                    let entry = super::chat_catalog::entry_from_catalog(loaded);
                    if self.take_discovered_chat(&discovery.identity, entry) {
                        chats_discovered = true;
                    }
                }
                Ok(None) => {
                    // A creator has made the path but has not finished its
                    // identity line. It remains eligible for the next scan.
                }
                Err(error) => {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_log_unreadable path={} reason={}\n",
                        discovery.path.display(),
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    // Never permanently blacklist failed identities: the error may be a transient
                    // partial write or temporary I/O failure, and an unbounded set is both
                    // unbounded attacker state and prevents recovery.
                }
            }
        }
        if chats_discovered {
            self.settle_adopted_chats();
            self.arrange_arrived_chats();
            // A chat a terminal prepared arrives with no host to report on
            // it, and may have asked to be started.
            self.readiness.models = true;
        }
        // A slice deferred for a drag leaves its chats to the next traversal,
        // so this one has not offered everything it passed.
        if result.discovery_traversal_finished
            && may_adopt_order
            && self.readiness.store_retry.is_none()
        {
            self.readiness.catalog =
                self.readiness.observation_epoch != self.readiness.catalog_epoch;
            if self.readiness.catalog {
                self.chat_discovery_cursor = None;
            }
            if let Some(line) = self.chat_catalog_pass.finish(self.chats.len()) {
                let _ = diagnostic_line(line);
            }
        }
        // Only accelerate next_shared_poll when an unfinished slice actually adopted a chat;
        // spinning on unfinished creator logs, unreadable files, or dragged rows would peg the
        // frame loop at dispatch rate.
        if (traversal_unfinished || awaited_unread) && chats_discovered {
            self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
        }

        let mut noticed = false;
        let mut host_notice = false;
        for identity in result.noticed {
            // Promote unnoticed identities (from desktop warnings, CLI, or crashes) to await_chat
            // for direct reads rather than waiting on the slowly paced catalog traversal.
            if self.chats.index_of(&identity).is_none() {
                self.await_chat(identity.clone());
            }
            if !result
                .sidecars
                .iter()
                .any(|sidecar| sidecar.query.identity == identity)
            {
                self.readiness.sidecars.insert(identity.clone());
                noticed = true;
            }
            if self.noticed_host_probes.len() < MAX_QUEUED_CHAT_CHANGE_NOTICES
                && !self.noticed_host_probes.contains(&identity)
            {
                self.noticed_host_probes.push_back(identity);
                host_notice = true;
            }
        }
        if let Some(identity) = result.selection_requested {
            self.requested_chat_selection = Some((
                identity,
                AWAITED_CHAT.now() + crate::host_pressure::dilated(AWAITED_CHAT_PROBE_LIFETIME),
            ));
            self.requested_chat_selection_by_click = false;
        }
        if noticed || host_notice {
            // Somebody just changed one of these chats in another process.
            // Read its sidecars and live host on the next turn rather than on
            // the clocks that pace a catalog nobody touched.
            self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
        }

        let queued = self
            .guardian_recovery_queue
            .iter()
            .cloned()
            .chain(self.guardian_recovery_attempted.iter().cloned())
            .collect::<BTreeSet<_>>();
        if let Some(guardian) = &self.guardian_hosts {
            self.guardian_recovery_queue
                .extend(guardian_recovery_candidates(
                    // Only a chat that is not archived is recovered, and every
                    // one of those is maintained.
                    self.chats.maintained(),
                    &guardian.guardian_epoch,
                    &queued,
                    MAX_SHARED_CHAT_LOG_OPENS_PER_POLL,
                ));
        }

        let mut places_changed = false;
        let mut placement_reservations_changed = false;
        let mut children_arrived: Vec<String> = Vec::new();
        let mut listing_changed = false;
        let mut newly_archived = false;
        let mut missing_logs = Vec::new();
        let mut stale_reads = Vec::new();
        let observation_serial = result.serial;
        for observed in result.sidecars {
            if !observed.log_present {
                let publication_is_pending = self
                    .chats
                    .by_identity(&observed.query.identity)
                    .is_some_and(|entry| entry.shared.liveness.is_settling());
                if missing_log_proves_chat_deleted(
                    observed.query.transcript_publication_pending,
                    publication_is_pending,
                ) {
                    missing_logs.push(observed.query.identity);
                }
                continue;
            }
            let Some(index) = self.chats.index_of(&observed.query.identity) else {
                continue;
            };
            if observed.restart_resume_needed {
                self.restart_notices.note_resume(&observed.query.identity);
                observation_changed = true;
            }
            // A fan-out shows its origin chat's group before the marker has
            // landed, so a read that started before then is no news about it.
            let group_pending = self
                .workers
                .filesystem
                .pending(&format!("group:{}", observed.query.identity));
            let entry = &mut self.chats[index];
            // Workspace presence is independent of sidecar revision, but still uses CAS because
            // local cleanup may supersede the worker's sample mid-read.
            if entry.shared.workspace_present == observed.query.workspace_present
                && entry.shared.workspace_present != observed.workspace_present
            {
                entry.shared.workspace_present = observed.workspace_present;
                entry.shared.storage.restore_worktree_allocated_bytes(None);
                entry.shared.storage.refresh_now();
                // Workspace reclaim is shared idempotently with the merge-manager daemon under
                // owner/lifecycle locks; log the reclaim upon CAS observation of absence (not only
                // in the local reaper) so daemon-performed reclaims between lock release and local
                // cleanup are still recorded once.
                if !observed.workspace_present && (entry.chat.archived || observed.archived) {
                    let _ = diagnostic_line(format!(
                        "mutator_archived_workspace_cleaned chat={} worktree={}\n",
                        observed.query.identity,
                        observed.query.workspace_path.display()
                    ));
                }
                // Workspace presence is list membership while the Archive
                // filter is active, so its scrollbar may need a new ceiling.
                listing_changed = true;
                self.frames.invalidate();
            }
            // Every field uses compare-and-swap semantics. User input and an
            // agent event may have changed local state while the worker was
            // blocked in the filesystem; that newer state always wins.
            let sidecars_unchanged = entry.chat.sidecar_revision == observed.query.revision;
            // Discarding a stale read can drop concurrent cross-process updates (e.g. coordinator
            // recording a child merge), and local edits don't always emit re-read notices; queue
            // stale_reads to re-read immediately.
            if !sidecars_unchanged {
                stale_reads.push(observed.query.identity.clone());
            }
            if sidecars_unchanged {
                if let Some(setting) = observed.subagent_limit {
                    if entry.chat.subagent_limit != setting
                        || entry.chat.subagent_limit_pending != observed.subagent_limit_pending
                    {
                        entry.chat.subagent_limit = setting;
                        entry.chat.subagent_limit_pending = observed.subagent_limit_pending;
                        self.frames.invalidate();
                    }
                }
            }
            if sidecars_unchanged
                && entry.chat.custom_name == observed.query.custom_name
                && entry.chat.custom_name != observed.custom_name
            {
                entry.chat.custom_name = observed.custom_name;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && !entry.chat.archive_unstored
                && entry.chat.archived == observed.query.archived
                && entry.chat.archived != observed.archived
            {
                entry.chat.archived = observed.archived;
                newly_archived |= observed.archived;
                listing_changed = true;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && !entry.chat.archive_unstored
                && entry.chat.deleting == observed.query.deleting
                && entry.chat.deleting != observed.deleting
            {
                entry.chat.deleting = observed.deleting;
                newly_archived |= observed.deleting;
                listing_changed = true;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.excuse == observed.query.excuse
                && entry.chat.excuse != observed.excuse
            {
                entry.chat.excuse = observed.excuse;
                self.frames.invalidate();
            }
            // Host and all windows can write the done mark; use CAS against observed.query.done so
            // an in-flight read never reverts a local toggle.
            if sidecars_unchanged
                && entry.chat.done == observed.query.done
                && entry.chat.done != observed.done
            {
                entry.chat.done = observed.done;
                placement_reservations_changed = true;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.high_priority == observed.query.high_priority
                && entry.chat.high_priority != observed.high_priority
            {
                entry.chat.high_priority = observed.high_priority;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.side_queue == observed.query.side_queue
                && entry.chat.side_queue != observed.side_queue
            {
                entry.chat.side_queue = observed.side_queue;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.auto_merge == observed.query.auto_merge
                && entry.chat.auto_merge != observed.auto_merge
            {
                entry.chat.auto_merge = observed.auto_merge;
                // Children that land themselves follow this chat's mode.
                self.readiness.models = true;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.keep_worktree == observed.query.keep_worktree
                && entry.chat.keep_worktree != observed.keep_worktree
            {
                entry.chat.keep_worktree = observed.keep_worktree;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.coordinator == observed.query.coordinator
                && entry.chat.coordinator != observed.coordinator
            {
                entry.chat.coordinator = observed.coordinator;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.keep_going == observed.query.keep_going
                && entry.chat.keep_going != observed.keep_going
            {
                entry.chat.keep_going = observed.keep_going;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.path_access == observed.query.path_access
                && entry.chat.path_access != observed.path_access
            {
                entry.chat.path_access = observed.path_access;
                self.frames.invalidate();
            }
            // A record naming another coordinator moves the chat in the
            // list, so it is adopted only where a place would be: never
            // under a press that may still be the start of a drag.
            let parent = |child: &Option<crate::ChildSetting>| {
                child.as_ref().map(|child| child.parent.clone())
            };
            let moves = parent(&entry.chat.child) != parent(&observed.child);
            if sidecars_unchanged
                && (may_adopt_order || !moves)
                && entry.chat.child == observed.query.child
                && entry.chat.child != observed.child
            {
                // A record that arrives after its chat was listed places the
                // chat under its coordinator once, as its arrival with the
                // chat would have.
                if entry.chat.child.is_none() {
                    children_arrived.push(observed.query.identity.clone());
                }
                entry.chat.child = observed.child;
                self.readiness.models = true;
                places_changed |= moves;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.subtree_collapsed == observed.query.subtree_collapsed
                && entry.chat.subtree_collapsed != observed.subtree_collapsed
            {
                entry.chat.subtree_collapsed = observed.subtree_collapsed;
                listing_changed = true;
                self.frames.invalidate();
            }
            // Only the chat's host writes its plan and its report, so the
            // store's value is adopted whenever it differs: no window holds a
            // newer one of its own.
            if entry.chat.plan != observed.plan {
                entry.chat.plan = observed.plan;
                entry.chat.invalidate_layout();
                self.frames.invalidate();
            }
            if entry.chat.child_report != observed.child_report {
                entry.chat.child_report = observed.child_report;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && entry.chat.merged == observed.query.merged
                && entry.chat.merged != observed.merged
            {
                entry.chat.merged = observed.merged;
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && may_adopt_order
                && entry.chat.order == observed.query.order
                && entry.chat.order != observed.order
            {
                entry.chat.order = observed.order;
                places_changed = true;
                self.frames.invalidate();
            }
            // Adopt group with compare-and-swap against observed.query.group (and !group_pending)
            // so an older in-flight read never clobbers a newly assigned group while external
            // changes still sync.
            if sidecars_unchanged
                && may_adopt_order
                && !group_pending
                && entry.chat.group == observed.query.group
                && entry.chat.group != observed.group
            {
                entry.chat.group = observed.group;
                places_changed = true;
                self.frames.invalidate();
            }
            // spawned_by is write-once and never cleared, so adopting only when local is None and
            // observed is Some prevents stale reads from erasing it and needs no drag guard
            // (learning it moves no row).
            if entry.chat.spawned_by.is_none() && observed.spawned_by.is_some() {
                entry.chat.spawned_by = observed.spawned_by;
                self.frames.invalidate();
            }
            // Only the store holds what a terminal wrote to the chat, so its
            // newest read is adopted whole; routing hands it over.
            if entry.chat.terminal_messages != observed.terminal_messages {
                entry.chat.terminal_messages = observed.terminal_messages;
                observation_changed = true;
            }
            // A worktree is opened once and never closed: like a group, a
            // window only ever learns one.
            if entry
                .shared
                .adopt_worktree_record(observed.worktree.as_ref())
            {
                self.frames.invalidate();
            }
            if entry
                .shared
                .adopt_app_worktree_records(&observed.app_worktrees)
            {
                self.frames.invalidate();
            }
            if entry.chat.absorb_sidebar_spend(&observed.spend) {
                self.frames.invalidate();
            }
            if entry.chat.core.spend_availability != observed.spend_availability {
                entry.chat.core.spend_availability = observed.spend_availability;
                self.frames.invalidate();
            }
            if entry.chat.core.spend_persisted != observed.spend_persisted {
                entry.chat.core.spend_persisted = observed.spend_persisted;
                observation_changed = true;
            }

            if sidecars_unchanged && !entry.chat.prepared_unstored {
                match observed.prepared {
                    PreparedMessagesRead::Loaded(prepared) => {
                        if entry.chat.prepared != prepared || entry.prepared_deferred {
                            entry.chat.prepared = prepared;
                            entry.prepared_deferred = false;
                            entry.chat.bump_sidecar_revision();
                            self.frames.invalidate();
                        }
                    }
                    PreparedMessagesRead::Deferred => {
                        if !entry.prepared_deferred {
                            entry.prepared_deferred = true;
                            entry.chat.bump_sidecar_revision();
                            self.notice = Some(Notice::navigation_text(
                                "notice.this_chat_s_saved_opening_could_not_be_read_its_a50245",
                            ));
                            let _ = diagnostic_line(format!(
                                "mutator_chat_prepared_deferred chat={} reason=unreadable-sidecar\n",
                                observed.query.identity
                            ));
                            self.frames.invalidate();
                        }
                    }
                }
            }
            if sidecars_unchanged
                && !entry.chat.fleet_unstored
                && entry.chat.fleet == observed.query.fleet
                && entry.chat.fleet != observed.fleet
            {
                entry.chat.fleet = observed.fleet;
                entry.chat.bump_sidecar_revision();
                self.frames.invalidate();
            }
            if sidecars_unchanged
                && !entry.chat.start_accounts_unstored
                && entry.chat.start_accounts == observed.query.start_accounts
                && entry.chat.start_accounts != observed.start_accounts
            {
                entry.chat.start_accounts = observed.start_accounts;
                entry.chat.bump_sidecar_revision();
                self.frames.invalidate();
            }
            if entry.shared.pending_diagnostic == observed.query.pending_diagnostic {
                match observed.pending_diagnostic {
                    Ok(pending) if entry.shared.pending_diagnostic != pending => {
                        entry.shared.pending_diagnostic = pending;
                        self.frames.invalidate();
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = diagnostic_line(format!(
                            "mutator_diagnostic_sidecar_unreadable chat={} reason={}\n",
                            observed.query.identity,
                            serde_json::to_string(&error).unwrap_or_default()
                        ));
                    }
                }
            }
            if entry.shared.pending_prepared_chat == observed.query.pending_prepared_chat {
                match observed.pending_prepared_chat {
                    Ok(pending) if entry.shared.pending_prepared_chat != pending => {
                        entry.shared.pending_prepared_chat = pending;
                        self.frames.invalidate();
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let _ = diagnostic_line(format!(
                            "mutator_prepare_chat_sidecar_unreadable chat={} reason={}\n",
                            observed.query.identity,
                            serde_json::to_string(&error).unwrap_or_default()
                        ));
                    }
                }
            }
            let mut handover_canceled_by_stop = false;
            if let Some((owner, owner_active, explicit_stop)) = observed.owner {
                let owner_socket = self.chat_store.directory.join(&owner.ipc_socket_name);
                let archived = entry.chat.archived;
                let shared = &mut entry.shared;
                let observation_matches = owner_observation_is_adoptable(
                    sidecars_unchanged,
                    shared.liveness.is_settling(),
                    true,
                    observed.query.owner_socket.as_deref(),
                    &shared.owner_socket,
                );
                if observation_matches {
                    if settle_frontend_stop_owner_observation(
                        &mut shared.pending_host_operations,
                        explicit_stop.as_deref(),
                    ) {
                        // Stop commits this UUID to the durable owner record before replying, so
                        // matching it there serves as the lost reply's receipt and unblocks
                        // handover buttons.
                        self.notice = None;
                        self.frames.invalidate();
                    }
                    let explicit_stop_changed =
                        explicit_stop.is_some() && shared.observed_explicit_stop != explicit_stop;
                    if explicit_stop_changed {
                        project_accepted_stop(&mut entry.chat.core);
                        entry.chat.invalidate_layout();
                    }
                    match settle_frontend_handover_owner_observation(
                        &mut shared.pending_host_operations,
                        explicit_stop_changed,
                        observation_serial,
                        seeddesk_core::clock::behaviour(),
                    ) {
                        HandoverOwnerObservation::CanceledByStop => {
                            handover_canceled_by_stop = true;
                            self.frames.invalidate();
                        }
                        HandoverOwnerObservation::Retry
                            if owner_active && shared.owner_socket == owner_socket =>
                        {
                            // The durable record still names the unreachable
                            // endpoint as active: this was a crash, not Stop.
                            // The exact UUID may now recover through takeover.
                            shared.liveness = SharedLiveness::Dormant;
                            shared.probe_requested = true;
                            self.frames.invalidate();
                        }
                        HandoverOwnerObservation::Unchanged | HandoverOwnerObservation::Retry => {}
                    }
                }
                if observation_matches
                    && (shared.owner_socket != owner_socket
                        || shared.owner_active != owner_active
                        || shared.host.as_ref() != owner_active.then_some(&owner)
                        || shared.observed_explicit_stop != explicit_stop)
                {
                    let retire_private_host = owner_observation_retires_private_host(
                        shared.host.as_ref(),
                        &owner_socket,
                        owner_active,
                    );
                    let archived_retirement_completed =
                        owner_observation_completes_archived_host_retirement(
                            archived,
                            shared.host_retirement_in_flight,
                            shared.host.as_ref(),
                            &owner_socket,
                            owner_active,
                        );
                    let _ = diagnostic_line(format!(
                        "mutator_shared_chat_owner_changed chat={} owner={}\n",
                        shared.identity,
                        owner_socket.display()
                    ));
                    shared.owner_socket = owner_socket;
                    shared.owner_active = owner_active;
                    shared.owner_recorded = true;
                    shared.observed_explicit_stop = explicit_stop;
                    if retire_private_host {
                        retire_frontend_private_host(shared);
                    }
                    shared.host = owner_active.then_some(owner);
                    shared.liveness = if owner_active {
                        SharedLiveness::Unknown
                    } else {
                        SharedLiveness::Dormant
                    };
                    shared.probe_requested = true;
                    if archived_retirement_completed {
                        let _ = diagnostic_line(format!(
                            "mutator_archived_chat_host_retired chat={}\n",
                            shared.identity
                        ));
                    }
                    self.frames.invalidate();
                }
            }
            if handover_canceled_by_stop {
                self.report_chat_failure(
                    index,
                    "A later Stop ended the older pending handover; the chat remains stopped."
                        .to_owned(),
                );
            }
        }
        if placement_reservations_changed {
            self.refresh_placement_reservations();
        }
        let any_children_arrived = !children_arrived.is_empty();
        let sidebar_changed = chats_discovered
            || places_changed
            || self.deferred_chat_arrangement
            || any_children_arrived;
        if places_changed || self.deferred_chat_arrangement {
            // Shared observations may still describe the order before the
            // reader's drag. Keep the requested order until its writes finish.
            self.deferred_chat_arrangement = self.workers.filesystem.pending("chat-order");
            if !self.deferred_chat_arrangement {
                self.rearrange_chats(arrange_chats);
            }
        }
        self.place_children_under_their_coordinators(children_arrived);
        if !stale_reads.is_empty() {
            for identity in stale_reads {
                self.readiness.sidecars.insert(identity);
            }
            self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
        }
        if self
            .active_chat
            .is_some_and(|index| self.chats[index].chat.deleting)
        {
            self.transition_active_chat(None);
        }
        for identity in missing_logs {
            if self.remove_chat_entry_by_identity(&identity) {
                let _ =
                    diagnostic_line(format!("mutator_chat_deleted_elsewhere chat={identity}\n"));
                listing_changed = true;
            }
        }
        observation_changed |= chats_discovered
            || listing_changed
            || places_changed
            || placement_reservations_changed
            || any_children_arrived
            || self.frames.revision() != frame_revision_before;
        if observation_changed {
            self.models_changed();
            self.readiness.storage_dirty = true;
            self.spend_prepared_messages();
            self.note_unreadable_spending();
        }
        if sidebar_changed || listing_changed {
            self.restore_sidebar_scroll(sidebar_anchor);
        }
        if newly_archived {
            self.request_workspace_cleanup_snapshot();
        }
    }

    pub(super) fn note_unreadable_spending(&mut self) {
        let unreadable = self.chats.unreadable_spending_count();
        let mut pending = None;
        for mut entry in self.chats.maintained_mut() {
            if entry.chat.core.spend_unreadable_notified || !entry.reports_unreadable_spending() {
                continue;
            }
            if entry.chat.take_unreadable_spend_notice().is_some() {
                let title = entry.chat.title();
                let detail = match &entry.chat.core.spend_availability {
                    crate::SpendAvailability::Unreadable { reason } => Some(reason.clone()),
                    _ => None,
                };
                pending = Some(Notice::navigation(
                    "notice.spend_unreadable_named",
                    &[("title", &title)],
                    detail,
                ));
            }
        }
        if let Some(notice) = pending {
            self.notice = Some(if unreadable == 1 {
                notice
            } else {
                Notice::navigation_plural(
                    "notice.spend_unreadable",
                    unreadable as u64,
                    &[("count", &unreadable.to_string())],
                    None,
                )
            });
            self.frames.invalidate();
        }
    }

    /// Snapshots the window's current sidecar belief as compare-and-swap witnesses; worker answers
    /// apply only where local state still matches what was queried.
    pub(super) fn chat_sidecar_query(&self, index: usize) -> ChatSidecarQuery {
        let entry = &self.chats[index];
        let shared = &entry.shared;
        ChatSidecarQuery {
            identity: entry.identity().to_owned(),
            revision: entry.chat.sidecar_revision,
            transcript_publication_pending: shared.liveness.is_settling(),
            workspace_path: shared.directory.clone(),
            workspace_present: shared.workspace_present,
            worktrees_on_demand: shared.worktrees_on_demand,
            owner_socket: (!shared.owner_socket.as_os_str().is_empty())
                .then(|| shared.owner_socket.clone()),
            custom_name: entry.chat.custom_name.clone(),
            archived: entry.chat.archived,
            deleting: entry.chat.deleting,
            excuse: entry.chat.excuse,
            high_priority: entry.chat.high_priority,
            side_queue: entry.chat.side_queue,
            auto_merge: entry.chat.auto_merge,
            keep_worktree: entry.chat.keep_worktree,
            done: entry.chat.done.clone(),
            coordinator: entry.chat.coordinator.clone(),
            keep_going: entry.chat.keep_going.clone(),
            path_access: entry.chat.path_access.clone(),
            child: entry.chat.child.clone(),
            subtree_collapsed: entry.chat.subtree_collapsed,
            merged: entry.chat.merged.clone(),
            order: entry.chat.order,
            group: entry.chat.group.clone(),
            spend: entry.chat.spend.clone(),
            spend_persisted: entry.chat.spend_persisted.clone(),
            spend_availability: entry.chat.spend_availability.clone(),
            fleet: entry.chat.fleet.clone(),
            start_accounts: entry.chat.start_accounts.clone(),
            pending_diagnostic: shared.pending_diagnostic.clone(),
            pending_prepared_chat: shared.pending_prepared_chat.clone(),
        }
    }

    /// The chats the next store observation reads by name: every awaited
    /// chat the window has not listed yet, or lists only as the row it
    /// showed for a chat still being prepared.
    pub(super) fn awaited_chat_reads(&self) -> Vec<String> {
        self.awaited_chats
            .keys()
            .filter(|identity| {
                self.chats.by_identity(identity).is_none_or(|entry| {
                    matches!(
                        entry.shared.liveness,
                        SharedLiveness::PreparedChatPending { .. }
                    )
                })
            })
            .cloned()
            .collect()
    }

    pub(super) fn request_chat_store_observation(&mut self) {
        if self.workers.chat_store_observation_pending.is_some()
            || self
                .readiness
                .store_retry
                .is_some_and(|at| seeddesk_core::clock::behaviour() < at)
        {
            return;
        }
        let awaited = self.awaited_chat_reads();
        if !self.readiness.catalog
            && !self.readiness.store_requests
            && self.readiness.sidecars.is_empty()
            && awaited.is_empty()
        {
            return;
        }
        if self.readiness.known_dirty || self.readiness.known.len() != self.chats.len() {
            self.readiness.known = Arc::new(
                self.chats
                    .iter()
                    .map(|entry| entry.identity().to_owned())
                    .collect(),
            );
            self.readiness.known_dirty = false;
        }
        let queries = self.shared_chat_sidecar_queries();
        let serial = self.workers.next_chat_store_observation_serial;
        self.workers.next_chat_store_observation_serial = self
            .workers
            .next_chat_store_observation_serial
            .wrapping_add(1)
            .max(1);
        let known = Arc::clone(&self.readiness.known);
        self.readiness.observation_epoch = self.readiness.catalog_epoch;
        match spawn_chat_store_observation(
            serial,
            self.chat_store.clone(),
            queries,
            awaited,
            known,
            self.readiness.catalog,
            std::iter::from_fn(|| self.readiness.notices.pop()).collect(),
            self.unreadable_chat_logs.clone(),
            self.chat_discovery_cursor.clone(),
            self.held_launch_restart(),
            self.workers.chat_store_observation_sender.clone(),
        ) {
            Ok(()) => {
                self.readiness.store_requests = false;
                self.readiness.store_retry = None;
                self.workers.chat_store_observation_pending = Some(serial);
            }
            Err(error) => {
                self.defer_store_observation();
                let _ = diagnostic_line(format!(
                    "mutator_chat_store_observation_start_failed reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    fn defer_store_observation(&mut self) {
        // Only a failed read/start owns this retry. Rebuild bounded slices
        // rather than dropping queries already admitted to the failed worker.
        let retry = seeddesk_core::clock::behaviour() + Duration::from_secs(1);
        self.readiness.store_retry = Some(retry);
        self.readiness.resync = Some(0);
        self.readiness.catalog = true;
        self.readiness.store_requests = true;
        self.readiness.catalog_epoch = self.readiness.catalog_epoch.wrapping_add(1);
        self.next_shared_poll = Some(retry);
    }

    /// Give up ordinary prepared openings once their chat has spoken.
    /// Coordinator children retire theirs at their explicit admission boundary.
    pub(super) fn spend_prepared_messages(&mut self) {
        for index in self.chats.maintenance_indices() {
            // A child's first transcript input may be only a prefix of its
            // mixed opening. Its automatic start retires that opening after
            // durable settlement; manual admission also retires it explicitly.
            if !self.chats[index].chat.has_spoken()
                || self.chats[index].chat.prepared.is_empty()
                || self.chats[index].chat.child.is_some()
            {
                continue;
            }
            self.chats[index].chat.prepared.clear();
            self.chats[index].chat.fleet = PreparedFleet::default();
            self.store_prepared_messages(index);
            self.store_prepared_fleet(index);
            self.frames.invalidate();
        }
    }

    /// Probes invalidated chat hosts in a bounded fair slice so owning windows sync live agent
    /// state for headers and sidebar discs instead of showing stale local reads.
    pub(super) fn probe_noticed_shared_chats(&mut self) {
        if self.noticed_host_probes.is_empty() {
            return;
        }
        let chats = &self.chats;
        let retries = &self.readiness.host_retry;
        let now = seeddesk_core::clock::behaviour();
        let visits = noticed_host_probe_visits(&mut self.noticed_host_probes, |identity| {
            chats.index_of(identity).map(|index| {
                (
                    index,
                    chats[index].shared.pending_host_snapshot
                        || retries.get(identity).is_some_and(|(at, _)| *at > now),
                )
            })
        });
        if !visits.is_empty() && !self.noticed_host_probes.is_empty() {
            self.next_shared_poll = Some(now);
        }
        for index in visits {
            self.probe_shared_chat_at(index);
        }
    }

    /// Requests an authoritative snapshot for one hosted invalidated chat; unhosted rows have no
    /// host snapshot and rely on store observation for liveness.
    pub(super) fn probe_shared_chat_at(&mut self, index: usize) {
        let Some(entry) = self.chats.get(index) else {
            return;
        };
        if self
            .readiness
            .host_retry
            .get(entry.identity())
            .is_some_and(|(at, _)| seeddesk_core::clock::behaviour() < *at)
        {
            return;
        }
        let transcript_messages_total = entry.chat.transcript_messages_total;
        // Populated here because only frontends subscribe to the merge manager, left None until a
        // snapshot arrives; a stale head simply fails host CAS and resyncs.
        let merge_manager_hold = self
            .merge_manager_model
            .snapshot
            .as_deref()
            .map(|snapshot| MergeManagerHold {
                accepted_revision: chat_revision_was_accepted(
                    snapshot,
                    &entry.shared.identity,
                    &entry.shared.workspace_head_oid,
                    &entry.shared.workspace_app_heads,
                )
                .then(|| entry.shared.workspace_head_oid.clone()),
                merge_indicator: ChatMergeIndicator::for_chat(
                    Some(snapshot),
                    entry.identity(),
                    entry.chat.merged.is_some(),
                    chat_change_is_running(entry, self.running_generation()),
                ),
                waited_chats: self.waited_chat_records(entry, snapshot),
            });
        let waited_chats = merge_manager_hold
            .as_ref()
            .filter(|_| entry.shared.landing_wait.is_some())
            .map(|hold| hold.waited_chats.clone());
        // Questions and messages between chats that concern this chat, which
        // only a window can route.
        let question_routing = self.question_routing_hold(entry.identity());
        // A Keep Going agent hands its accepted work to this Merge Manager
        // while its turn runs, so its host is told where it is.
        let merge_manager_socket = self.merge_manager.socket_path.clone();
        let shared = &mut self.chats[index].shared;
        shared.probe_requested = false;
        if shared.liveness.is_settling() {
            return;
        }
        if !shared.owner_active {
            if shared.liveness != SharedLiveness::Dormant {
                shared.liveness = SharedLiveness::Dormant;
                self.frames.invalidate();
            }
            return;
        }
        if let Some(host) = shared.host.clone() {
            if shared.pending_host_snapshot {
                return;
            }
            let request = FrontendHostOperationRequest {
                personal_takeover: None,
                window_control_token: None,
                submission_stop_fence: None,
                identity: shared.identity.clone(),
                host: host.clone(),
                request_id: uuid::Uuid::new_v4().hyphenated().to_string(),
                command: ChatHostWireCommand::Snapshot {
                    // Once a window has seen a live gate, one unconditional
                    // snapshot after it ends is what clears the timer even if
                    // no conversation revision changed with the transition.
                    since_revision: shared_snapshot_since_revision(
                        shared.host_revision,
                        shared.authoritative_gate_progress.is_some()
                            || (shared.pending_submission.is_some()
                                && matches!(
                                    shared.liveness,
                                    SharedLiveness::Live {
                                        submission_fenced: true,
                                        ..
                                    }
                                )),
                    ),
                    after_transcript_ordinal: Some(transcript_messages_total),
                    merge_manager_hold,
                    question_routing,
                    merge_manager_socket,
                },
                admitted_at: seeddesk_core::clock::measurement(),
            };
            match self.workers.host_operation_sender.try_send(request) {
                Ok(()) => {
                    shared.pending_host_snapshot = true;
                    if let Some(records) = waited_chats {
                        shared.landing_records_sent = Some((host, records));
                    }
                }
                Err(TrySendError::Full(_)) => {
                    shared.probe_requested = true;
                }
                Err(TrySendError::Disconnected(_)) => {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_host_snapshot_worker_unavailable chat={}\n",
                        shared.identity
                    ));
                }
            }
            return;
        }
        let _ = shared;
        self.request_shared_owner_probe(index);
    }

    /// Ask the bounded sidecar observer to recover the current authenticated
    /// descriptor when this projection has not adopted it yet.
    pub(super) fn request_shared_owner_probe(&mut self, index: usize) {
        let shared = &mut self.chats[index].shared;
        if shared.host.is_some() || !shared.owner_active {
            return;
        }
        shared.liveness = SharedLiveness::Unknown;
        self.readiness.sidecars.insert(shared.identity.clone());
        self.next_shared_poll = Some(seeddesk_core::clock::behaviour());
    }

    pub(super) fn request_workspace_cleanup_snapshot(&mut self) {
        self.request_workspace_cleanup_snapshot_at(seeddesk_core::clock::behaviour());
    }

    /// Refresh holds must expire: manager busy refusals, timeouts, or worker start failures drop
    /// silently, and an unbounded hold stalled all future merge-state updates until manager
    /// restart.
    pub(super) fn request_workspace_cleanup_snapshot_at(&mut self, now: Instant) {
        self.workspace_cleanup_snapshot_hold =
            next_snapshot_refresh_hold(self.workspace_cleanup_snapshot_hold, now, || {
                self.merge_manager.request_snapshot_refresh()
            });
    }

    /// Retires archived/idle unoffered hosts via revision-fenced Stop (busy hosts refuse and
    /// retry); runs before the merge-manager fence so unreachable managers or pending approved work
    /// keep the worktree without pinning an idle agent.
    pub(super) fn retire_archived_hosts(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        let capacity_waiting = self.chats.maintained().any(|entry| {
            entry.shared.pending_submission.is_some()
                && entry.shared.pending_submission_retry.capacity_waiting
        });
        let retirements = self
            .chats
            .maintenance_entries()
            .filter_map(|(index, entry)| {
                archived_host_retirement_revision(entry, now)
                    .or_else(|| {
                        (capacity_waiting && self.active_chat != Some(index))
                            .then(|| {
                                super::chat_state::capacity_host_retirement_revision(entry, now)
                            })
                            .flatten()
                    })
                    .map(|expected_revision| (index, expected_revision))
            })
            .take(MAX_WORKSPACE_CLEANUP_SCANS_PER_POLL)
            .collect::<Vec<_>>();
        for (index, expected_revision) in retirements {
            {
                let shared = &mut self.chats[index].shared;
                shared.host_retirement_in_flight = true;
                shared.next_host_retirement = now + ARCHIVED_HOST_RETIREMENT_RETRY_INTERVAL;
            }
            let sent = self.request_private_chat_host(
                index,
                ChatHostWireCommand::Retire { expected_revision },
            );
            if let Err(error) = sent {
                // Nothing durable happened, so nothing is reported to the
                // reader: an archived chat is off the list, and this bounded
                // pass comes back for it.
                self.chats[index].shared.host_retirement_in_flight = false;
                let _ = diagnostic_line(format!(
                    "mutator_archived_chat_retirement_unsent chat={} reason={}\n",
                    self.chats[index].identity(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    /// Starts cleanup for archived chats with no pending approved work/repair and a free ownership
    /// lock; transfers the ownership claim into the worker and rechecks a per-chat archive
    /// lifecycle claim after start to prevent resume races during removal.
    pub(super) fn reconcile_archived_workspaces(&mut self) {
        let indices = self.chats.maintenance_indices();
        if indices.is_empty() {
            self.workspace_cleanup_cursor = 0;
            self.readiness.cleanup_remaining = None;
            self.readiness.cleanup_retry.clear();
            return;
        }
        // Stopping an empty chat does not depend on merge-manager
        // availability. The snapshot gates destructive cleanup below, but a
        // manager reconnect must not leave the already-hidden agent running.
        let deletion_hosts = self
            .chats
            .maintenance_entries()
            .filter(|(_, entry)| {
                entry.chat.deleting
                    && !entry.chat.archive_unstored
                    && entry.shared.host.is_some()
                    && !entry
                        .shared
                        .pending_host_operations
                        .get(&FrontendHostOperationKind::Stop)
                        .is_some_and(|operation| operation.in_flight)
            })
            .map(|(index, _)| index)
            .take(MAX_WORKSPACE_CLEANUP_SCANS_PER_POLL)
            .collect::<Vec<_>>();
        for index in deletion_hosts {
            if let Err(error) = self.request_private_chat_host(index, ChatHostWireCommand::Stop) {
                self.notice = Some(Notice::navigation_detail(
                    "notice.this_empty_chat_is_hidden_and_will_be_deleted_bu_ca0a05",
                    format!("{error:#}"),
                ));
                self.frames.invalidate();
            }
        }
        self.retire_archived_hosts();
        let now = seeddesk_core::clock::behaviour();
        let candidates: Vec<usize> = indices
            .into_iter()
            .filter(|&index| {
                let entry = &self.chats[index];
                let identity = entry.identity();
                entry.chat.archived
                    && !entry.chat.archive_unstored
                    && !(entry.chat.deleting && entry.shared.host.is_some())
                    && !self.pending_workspace_cleanups.contains(identity)
                    && self
                        .readiness
                        .cleanup_retry
                        .get(identity)
                        .is_none_or(|at| now >= *at)
                    && entry.shared.settled_workspace_cleanup.as_ref()
                        != Some(&WorkspaceCleanupInputs::of(entry))
            })
            .collect();
        if candidates.is_empty() {
            self.readiness.cleanup_remaining = None;
            return;
        }
        if self
            .merge_manager_model
            .workspace_cleanup_snapshot()
            .is_none()
        {
            self.request_workspace_cleanup_snapshot();
            return;
        }
        let chat_count = candidates.len();
        let mut remaining = self
            .readiness
            .cleanup_remaining
            .take()
            .unwrap_or(chat_count)
            .min(chat_count);
        let start = candidates.partition_point(|&index| index < self.workspace_cleanup_cursor);
        let visits = candidates[start..]
            .iter()
            .chain(&candidates[..start])
            .copied()
            .take(remaining.min(MAX_WORKSPACE_CLEANUP_SCANS_PER_POLL));
        for index in visits {
            if self.pending_workspace_cleanups.len() >= MAX_WORKSPACE_CLEANUPS {
                break;
            }
            self.workspace_cleanup_cursor = (index + 1) % self.chats.len().max(1);
            remaining -= 1;
            self.reconcile_archived_workspace(index);
        }
        if remaining > 0 {
            self.readiness.cleanup_remaining = Some(remaining);
            // Continue on the next fair slice, or when an admitted worker
            // completes and releases capacity. No timer scans idle history.
            self.readiness.manager = self.pending_workspace_cleanups.len() < MAX_WORKSPACE_CLEANUPS;
        }
    }

    fn reconcile_archived_workspace(&mut self, index: usize) {
        let identity = self.chats[index].identity();
        if self
            .readiness
            .cleanup_retry
            .get(identity)
            .is_some_and(|at| seeddesk_core::clock::behaviour() < *at)
        {
            return;
        }
        if self.chats[index].chat.deleting && self.chats[index].shared.host.is_some() {
            return;
        }
        // Ignore local unstored archive flags (archive_unstored): reclaiming a checkout before the
        // store commits would race the write deciding whether the chat is archived.
        let Some((identity, path, branch, base_branch, base_oid, deleting)) =
            (if self.chats[index].chat.archived && !self.chats[index].chat.archive_unstored {
                let shared = &self.chats[index].shared;
                Some((
                    shared.identity.clone(),
                    shared.directory.clone(),
                    shared.branch.clone(),
                    shared.base_branch.clone(),
                    shared.base_oid.clone(),
                    self.chats[index].chat.deleting,
                ))
            } else {
                None
            })
        else {
            return;
        };
        // Kept worktrees still have disposable catalog snapshots, provider
        // caches and journals to fold. Their worker checks only those and
        // retains the checkout.
        let keep_worktree = !deleting && self.chats[index].chat.keep_worktree;
        let inputs = WorkspaceCleanupInputs::of(&self.chats[index]);
        if self.chats[index].shared.settled_workspace_cleanup.as_ref() == Some(&inputs) {
            return;
        }
        let blocked = self
            .merge_manager_model
            .workspace_cleanup_snapshot()
            .is_some_and(|snapshot| chat_has_pending_manager_work(snapshot, &identity));
        if blocked || !self.pending_workspace_cleanups.insert(identity.clone()) {
            return;
        }
        #[cfg(test)]
        {
            self.readiness.cleanup_admissions += 1;
        }
        self.workspace_cleanup_inputs
            .insert(identity.clone(), inputs);
        let workspace_present = self.chats[index].shared.workspace_present;
        let worktrees_on_demand = self.chats[index].shared.worktrees_on_demand;
        let canonical_root = self.project_root.clone();
        let store = self.chat_store.clone();
        let sender = self.workers.workspace_cleanup_sender.clone();
        let worker_identity = identity.clone();
        let worker_path = path.clone();
        let spawned = thread::Builder::new()
            .name(format!("mutator-workspace-cleanup-{}", &identity[..8]))
            .spawn(move || {
                let outcome = (|| -> Result<WorkspaceCleanupOutcome> {
                    // Even determining whether there is anything to reclaim
                    // reads storage placement and metadata. Keep that wait
                    // behind the same bounded worker as removal itself.
                    if keep_worktree {
                        let common = store.shared_state_directory.parent()
                            .context("shared state has no common Git directory")?;
                        if !seeddesk_workflow::worktree_storage::catalogs::archived_provider_state_reclaimable(common, &worker_identity).unwrap_or(true) {
                            return Ok(WorkspaceCleanupOutcome::Nothing);
                        }
                    } else if !workspace_present
                        && !archived_chat_artifacts_may_exist(&store, &worker_identity)
                        && !crate::archived_app_worktrees_may_remain(
                            &worker_identity,
                            &worker_path,
                        )
                    {
                        return Ok(WorkspaceCleanupOutcome::Nothing);
                    }
                    reclaim_archived_chat(
                        &store,
                        ArchivedChatReclaim {
                            canonical_root: &canonical_root,
                            identity: &worker_identity,
                            path: &worker_path,
                            branch: &branch,
                            base_branch: &base_branch,
                            base_oid: &base_oid,
                            worktrees_on_demand,
                            deleting,
                        },
                    )
                })()
                .map_err(|error| format!("{error:#}"));
                let _ = sender.send(WorkspaceCleanupResult {
                    identity: worker_identity,
                    path: worker_path,
                    outcome,
                });
            });
        if let Err(error) = spawned {
            self.pending_workspace_cleanups.remove(&identity);
            self.workspace_cleanup_inputs.remove(&identity);
            self.note_workspace_cleanup_failure(
                &identity,
                format!("start archived workspace cleanup: {error}"),
            );
        }
    }

    /// A named change retires only this archive's completed cleanup receipt.
    pub(super) fn forget_settled_workspace_cleanup(&mut self, identity: &str) {
        if let Some(entry) = self.chats.by_identity_mut(identity) {
            entry.shared.archive_cleanup_epoch = entry.shared.archive_cleanup_epoch.wrapping_add(1);
            entry.shared.settled_workspace_cleanup = None;
        }
    }

    pub(super) fn retry_deferred_workspace_cleanups(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        let due = self
            .readiness
            .cleanup_retry
            .iter()
            .filter(|(_, at)| now >= **at)
            .take(MAX_WORKSPACE_CLEANUP_SCANS_PER_POLL)
            .map(|(identity, _)| identity.clone())
            .collect::<Vec<_>>();
        for identity in due {
            if self.pending_workspace_cleanups.len() >= MAX_WORKSPACE_CLEANUPS {
                // Completion wakes this consumer. Keep retries dormant while
                // every worker slot is occupied instead of spinning on due.
                break;
            }
            self.readiness.cleanup_retry.remove(&identity);
            if let Some(index) = self
                .chats
                .index_of(&identity)
                .filter(|&index| self.chats[index].chat.archived)
            {
                if self
                    .merge_manager_model
                    .workspace_cleanup_snapshot()
                    .is_some()
                {
                    self.reconcile_archived_workspace(index);
                } else {
                    self.defer_workspace_cleanup(&identity);
                    self.request_workspace_cleanup_snapshot();
                }
            }
        }
    }

    fn defer_workspace_cleanup(&mut self, identity: &str) {
        if self
            .chats
            .by_identity(identity)
            .is_some_and(|entry| entry.chat.archived)
        {
            // Kernel-lock release cannot reliably announce a durable change.
            // Track only the affected loaded chat until this attempt settles.
            self.readiness.cleanup_retry.insert(
                identity.to_owned(),
                seeddesk_core::clock::behaviour() + ARCHIVED_HOST_RETIREMENT_RETRY_INTERVAL,
            );
        }
    }

    pub(super) fn poll_workspace_cleanup_results(&mut self) {
        for _ in 0..MAX_AUXILIARY_EVENTS_PER_LOOP {
            let Ok(result) = self.workers.workspace_cleanup_receiver.try_recv() else {
                break;
            };
            self.pending_workspace_cleanups.remove(&result.identity);
            let inputs = self.workspace_cleanup_inputs.remove(&result.identity);
            let settled = matches!(
                &result.outcome,
                Ok(WorkspaceCleanupOutcome::Nothing
                    | WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved)
            );
            let still_current = inputs.as_ref().is_some_and(|inputs| {
                self.chats
                    .by_identity(&result.identity)
                    .is_some_and(|entry| inputs.matches(entry))
            });
            self.readiness.cleanup_retry.remove(&result.identity);
            if self.readiness.cleanup_remaining.is_some() {
                self.readiness.manager = true;
            }
            match result.outcome {
                Ok(WorkspaceCleanupOutcome::Deferred) => {
                    self.defer_workspace_cleanup(&result.identity);
                }
                Ok(WorkspaceCleanupOutcome::ArchivedWorkspaceRemoved) => {
                    self.workspace_cleanup_failures.remove(&result.identity);
                    let mut listing_changed = false;
                    // Reports cleanup once across races: skip re-reporting if a store observation
                    // already saw the unlinked checkout before this worker result landed, unless
                    // the row is no longer listed.
                    let mut already_reported = false;
                    if let Some(entry) = self
                        .chats
                        .by_identity_mut(&result.identity)
                        .filter(|entry| entry.shared.directory == result.path)
                    {
                        if entry.shared.workspace_present {
                            entry.shared.workspace_present = false;
                            entry.shared.storage.restore_worktree_allocated_bytes(None);
                            entry.shared.storage.refresh_now();
                            self.readiness.storage_dirty = true;
                            listing_changed = true;
                            self.frames.invalidate();
                        } else {
                            already_reported = true;
                        }
                    }
                    if listing_changed {
                        self.clamp_sidebar_scroll();
                    }
                    if !already_reported {
                        let _ = diagnostic_line(format!(
                            "mutator_archived_workspace_cleaned chat={} worktree={}\n",
                            result.identity,
                            result.path.display()
                        ));
                    }
                }
                Ok(WorkspaceCleanupOutcome::EmptyChatDeleted) => {
                    self.workspace_cleanup_failures.remove(&result.identity);
                    let _ = diagnostic_line(format!(
                        "mutator_empty_chat_deleted chat={} worktree={}\n",
                        result.identity,
                        result.path.display()
                    ));
                    self.remove_chat_entry_by_identity(&result.identity);
                }
                Ok(WorkspaceCleanupOutcome::EmptyChatDeletionCanceled) => {
                    self.workspace_cleanup_failures.remove(&result.identity);
                    if let Some(entry) = self.chats.by_identity_mut(&result.identity) {
                        entry.chat.deleting = false;
                        entry.chat.archived = true;
                        entry.chat.bump_sidecar_revision();
                    }
                    self.clamp_sidebar_scroll();
                    self.frames.invalidate();
                    let _ = diagnostic_line(format!(
                        "mutator_empty_chat_deletion_canceled chat={} reason=durable-content\n",
                        result.identity
                    ));
                }
                Ok(WorkspaceCleanupOutcome::Nothing) => {
                    self.workspace_cleanup_failures.remove(&result.identity);
                }
                Err(error) => self.note_workspace_cleanup_failure(&result.identity, error),
            }
            if settled && still_current {
                let shown = self.shown_chat_indices();
                let index = self.chats.index_of(&result.identity);
                if let Some(entry) = self.chats.by_identity_mut(&result.identity) {
                    if entry.chat.archived && !entry.chat.archive_unstored {
                        entry.shared.settled_workspace_cleanup =
                            Some(WorkspaceCleanupInputs::of(entry));
                        if !entry.shared.workspace_present {
                            entry.shared.storage.stop_refreshing();
                            entry.shared.tail.defer_pending();
                            entry.shared.activity_tail.defer_pending();
                            if index.is_some_and(|index| !shown.contains(&index)) {
                                entry.chat.trim_retained_transcript_to(1, 0);
                                entry.chat.release_inactive_projection();
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) fn note_workspace_cleanup_failure(&mut self, identity: &str, error: String) {
        self.defer_workspace_cleanup(identity);
        if self
            .workspace_cleanup_failures
            .get(identity)
            .is_some_and(|reported| reported == &error)
        {
            return;
        }
        self.workspace_cleanup_failures
            .insert(identity.to_owned(), error.clone());
        let _ = diagnostic_line(format!(
            "mutator_archived_workspace_cleanup_failed chat={identity} reason={}\n",
            serde_json::to_string(&error).unwrap_or_default()
        ));
        let deleting = self
            .chats
            .by_identity(identity)
            .is_some_and(|entry| entry.chat.deleting);
        let text = if deleting {
            format!(
                "Could not finish deleting empty chat {}: {error}",
                &identity[..8]
            )
        } else {
            format!(
                "Could not clean archived chat {}'s workspace: {error}",
                &identity[..8]
            )
        };
        if deleting {
            self.notice = Some(Notice::raw(text));
            self.frames.invalidate();
            return;
        }
        match self.chats.index_of(identity) {
            Some(index) => self.report_chat_failure(index, text),
            None => self.notice = Some(Notice::raw(text)),
        }
        self.frames.invalidate();
    }

    pub(super) fn poll_workspace_observation_result(&mut self) {
        let Ok(result) = self.workers.workspace_observation_receiver.try_recv() else {
            return;
        };
        if self.workers.workspace_observation_pending.as_ref()
            != Some(&(result.serial, result.chat_identity.clone()))
        {
            return;
        }
        self.workers.workspace_observation_pending = None;
        let Some(index) = self.chats.index_of(&result.chat_identity) else {
            return;
        };
        let outcome = match result.outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_workspace_observation_failed chat={} reason={}\n",
                    result.chat_identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                self.readiness
                    .workspace
                    .failed(seeddesk_core::clock::behaviour());
                return;
            }
        };
        let shared = &mut self.chats[index].shared;
        let WorkspaceObservation::Shared {
            base_advance,
            build_proof_available,
        } = outcome
        else {
            return;
        };
        if shared.worktree != result.workspace_path {
            return;
        }
        if shared.base_advance != base_advance {
            shared.base_advance = base_advance;
            self.frames.invalidate();
        }
        let mut unfinished =
            base_advance == BaseAdvance::Unknown || self.readiness.workspace.unwatched;
        if build_proof_available && shared.liveness == SharedLiveness::Dormant {
            // The host that takes the build over ends this chat's dormancy.
            // One that could not start leaves the build to be offered again.
            unfinished |= !self.chats[index].chat.archived;
            match self.adopt_dormant_build(index) {
                Ok(true) => self.frames.invalidate(),
                Ok(false) => {}
                Err(error) => {
                    let identity = self.chats[index].identity().to_owned();
                    let _ = diagnostic_line(format!(
                        "mutator_dormant_build_unavailable chat={identity} reason={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                }
            }
        }
        if unfinished {
            self.readiness
                .workspace
                .failed(seeddesk_core::clock::behaviour());
        } else {
            self.readiness.workspace.settled();
        }
    }

    pub(super) fn active_workspace_observation_available(&self) -> bool {
        self.active_chat
            .and_then(|index| self.chats.get(index))
            .is_some_and(|entry| {
                entry.shared.workspace_present
                    && entry.shared.worktree_open
                    && !matches!(
                        entry.shared.liveness,
                        SharedLiveness::PreparedChatPending { .. }
                    )
            })
    }

    pub(super) fn request_active_workspace_observation(&mut self) {
        if self.workers.workspace_observation_pending.is_some() {
            return;
        }
        let Some(index) = self.active_chat else {
            return;
        };
        // Skips workspace observation for deferred chats before host materialization, non-durable
        // prepared placeholders, and workspace chats without an opened worktree.
        if !self.active_workspace_observation_available() {
            return;
        }
        self.readiness.workspace.begin(&self.chats[index]);
        let watched = self.follow_active_workspace(index);
        self.readiness.workspace.unwatched = watched.is_err();
        if let Err(error) = watched {
            let _ = diagnostic_line(format!(
                "mutator_workspace_watch_failed reason={}\n",
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
        }
        let serial = self.workers.next_workspace_observation_serial;
        self.workers.next_workspace_observation_serial = self
            .workers
            .next_workspace_observation_serial
            .wrapping_add(1)
            .max(1);
        let identity = self.chats[index].identity().to_owned();
        let shared = &self.chats[index].shared;
        let result = spawn_shared_workspace_observation(
            serial,
            identity.clone(),
            shared.worktree.clone(),
            self.project_root.clone(),
            shared.branch.clone(),
            shared.base_branch.clone(),
            self.chat_store.clone(),
            self.workers.workspace_observation_sender.clone(),
        );
        match result {
            Ok(()) => self.workers.workspace_observation_pending = Some((serial, identity)),
            Err(error) => {
                self.readiness
                    .workspace
                    .failed(seeddesk_core::clock::behaviour());
                let _ = diagnostic_line(format!(
                    "mutator_workspace_observation_start_failed reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    /// Once Take Over's panel has stood for its guard, redraw it with its
    /// controls live.
    pub(super) fn poll_window_control_readiness(&mut self) {
        if self
            .window_control_ready_at
            .is_some_and(|deadline| seeddesk_core::clock::behaviour() >= deadline)
        {
            self.window_control_ready_at = None;
            self.frames.invalidate();
        }
    }

    pub(super) fn poll_workspaces_and_manager(&mut self) {
        self.change_sidebar_unasked(Self::poll_workspace_and_manager_work);
    }

    fn poll_workspace_and_manager_work(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if self
            .window_control_ready_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.poll_window_control_readiness();
        }
        if self.workers.workspace_observation_receiver.is_ready() {
            self.poll_workspace_observation_result();
        }
        if self.workers.manager_storage.is_due(now) {
            self.poll_manager_storage();
        }
        // Gates report progress through snapshots, and repository integrations
        // retire there after landing and pushing. Follow outstanding manager
        // work on its own cadence rather than relying on archive cleanup.
        if self
            .workspace_cleanup_snapshot_hold
            .is_some_and(|at| now >= at)
        {
            self.workspace_cleanup_snapshot_hold = None;
            self.readiness.manager = true;
        }
        if self.merge_manager_model.progress_refresh_needed()
            && now >= self.next_gate_progress_refresh
        {
            self.next_gate_progress_refresh = now + GATE_PROGRESS_REFRESH_INTERVAL;
            self.request_workspace_cleanup_snapshot_at(now);
        }
        let child_exited = std::mem::take(&mut self.readiness.child_exited);
        if self.merge_manager.lifecycle_poll_needed(now, child_exited) {
            self.merge_manager.poll_lifecycle_at(now);
        }
        let mut landing_observed = false;
        let manager_feed_limit = if self.merge_manager.feed.is_ready() {
            MAX_AUXILIARY_EVENTS_PER_LOOP
        } else {
            0
        };
        for _ in 0..manager_feed_limit {
            let Ok(message) = self.merge_manager.feed.try_recv() else {
                break;
            };
            if self
                .flake_hunt_view
                .as_ref()
                .is_some_and(|view| !view.claims.is_empty())
            {
                self.invalidate_hunt_input();
            }
            self.models_changed();
            for mut entry in self.chats.maintained_mut() {
                if entry.shared.provider_parked || entry.shared.landing_wait.is_some() {
                    entry.shared.probe_requested = true;
                }
            }
            self.merge_manager.note_feed(&message);
            let snapshot_received = matches!(
                &message,
                ManagerFeedMessage::Payload(ManagerResponse::Snapshot { .. })
            );
            // Proposal records and remaining merge counts live only on snapshots, so status-change
            // and landing events trigger a snapshot refresh to keep UI views accurate.
            let events = match &message {
                ManagerFeedMessage::Payload(ManagerResponse::Event { event }) => {
                    std::slice::from_ref(event)
                }
                ManagerFeedMessage::Events(events) => events.as_slice(),
                _ => &[],
            };
            landing_observed |= events.iter().any(|event| {
                matches!(
                    event.kind,
                    ManagerEventKind::Landed { .. }
                        | ManagerEventKind::ProposalStatusChanged { .. }
                )
            });
            self.hold_manager_rows();
            let accepted = self
                .merge_manager_model
                .apply_feed_and_take_snapshot(message);
            if snapshot_received && !self.merge_manager_model.snapshot_is_stale() {
                // Clears the refresh hold on non-stale snapshot responses (accepted or refused);
                // leaves the hold intact when stale (manager broadcasting evicted events) so a
                // broken peer cannot trigger per-frame retries.
                self.workspace_cleanup_snapshot_hold = None;
            }
            if let Some(snapshot) = accepted {
                self.queue_manager_storage(&snapshot);
                self.adopt_concluded_merge_repairs(&snapshot);
            }
            self.clamp_manager_scroll();
            self.frames.invalidate();
        }
        // A validation (or its Flake Gate stage) the manager just began is
        // shown as the scheduler's latest status has it, without waiting for
        // the next push.
        if manager_feed_limit > 0 && self.scheduler_feed.status().is_some() {
            self.show_scheduler_status();
        }
        // A due cleanup must see manager fences already queued on the feed
        // before it can admit destructive work against the retained snapshot.
        let manager_feed_pending = self.merge_manager.feed.is_ready();
        if !manager_feed_pending && !self.readiness.cleanup_retry.is_empty() {
            self.retry_deferred_workspace_cleanups();
        }
        if self.conflict_hand_back_driver.is_ready_or_due(now) {
            self.readiness.manager = true;
        }
        // Consults the retained snapshot on every cheap poll without another manager round trip,
        // covering in-place event patches and conflicts discovered before chat listing finished.
        if !manager_feed_pending && std::mem::take(&mut self.readiness.manager) {
            let proposal_conflicts = self
                .merge_manager_model
                .snapshot
                .as_deref()
                .map(proposal_conflict_dispatches)
                .unwrap_or_default();
            self.dispatch_proposal_conflicts(proposal_conflicts.clone());
            self.hand_back_resolved_conflicts(&proposal_conflicts);
            self.drive_merge_repair();
            self.follow_open_manager_entry();
            if landing_observed || self.merge_manager_model.snapshot_is_stale() {
                // Refreshes the snapshot on landings (events carry only proposal IDs, not chat
                // identities) and while stale (new-proposal events missing from the snapshot) until
                // a newer snapshot catches up.
                self.request_workspace_cleanup_snapshot();
            }
            self.reconcile_archived_workspaces();
        }
        if self.workers.restart_probe_receiver.is_ready()
            || (!self.workers.restart_probe.pending && now >= self.workers.restart_probe.next_check)
        {
            self.refresh_restart_requirement();
        }
        if self.workers.active_generation_receiver.is_ready()
            || (!self.workers.active_generation.pending
                && now >= self.workers.active_generation.next_check)
        {
            self.refresh_active_generation();
        }
        if self.workers.workspace_cleanup_receiver.is_ready() {
            self.poll_workspace_cleanup_results();
        }
        if landing_observed {
            self.readiness.workspace.changed = true;
        }
        if self
            .workspace_observation_due()
            .is_some_and(|due| now >= due)
        {
            self.next_workspace_refresh = now + WORKSPACE_REFRESH_INTERVAL;
            self.request_active_workspace_observation();
        }
    }

    /// Syncs each repair chat's standing with durable manager repair records (concluded when idle,
    /// active when bound), restoring state across window or Mutator restarts.
    pub(super) fn adopt_concluded_merge_repairs(&mut self, snapshot: &ManagerSnapshot) {
        for mut entry in self.chats.maintained_mut() {
            if entry.chat.repair.is_none() {
                continue;
            }
            let concluded = merge_repair_concluded(snapshot, entry.identity());
            if entry.chat.repair_concluded != concluded {
                entry.chat.repair_concluded = concluded;
                self.frames.invalidate();
            }
        }
    }

    /// Emits a chat message with the manager's verbatim stop reason when a delegated conflict stops
    /// permanently (otherwise the badge vanishes silently); reports only proposals dispatched by
    /// this window to avoid re-narrating history on newly opened windows.
    fn report_blocked_proposal_conflicts(&mut self, retired: &[String]) {
        if retired.is_empty() {
            return;
        }
        let Some(snapshot) = self.merge_manager_model.snapshot.clone() else {
            return;
        };
        for (identity, text) in blocked_conflict_reports(&snapshot, retired) {
            let Some(index) = self.chats.index_of(&identity) else {
                continue;
            };
            self.report_chat_failure(index, text);
        }
    }

    /// Tell chat `index` that its submitted changes met a merge conflict which
    /// could not be handed back to it. The person knows those changes as this
    /// chat's own, so the proposal's identity goes only to the diagnostic line.
    fn report_proposal_conflict_failure(
        &mut self,
        index: usize,
        proposal_id: &str,
        failure: ProposalConflictHandoffFailure,
    ) {
        let _ = diagnostic_line(format!(
            "mutator_proposal_conflict_handoff_failed chat={} proposal={proposal_id} reason={}\n",
            self.chats[index].identity(),
            failure.reason(),
        ));
        self.report_chat_failure(index, failure.message());
    }

    /// Dispatches delegated proposal conflicts concurrently using immutable commit hashes and a
    /// shared operation UUID across the frontend ledger and host receipt, leaving the manager free
    /// for queued proposals.
    pub(super) fn dispatch_proposal_conflicts(&mut self, conflicts: Vec<ProposalConflictDispatch>) {
        let active = conflicts
            .iter()
            .map(|dispatch| dispatch.operation_id.clone())
            .collect::<BTreeSet<_>>();
        let retired = self
            .dispatched_proposal_conflicts
            .iter()
            .filter(|(operation_id, _)| !active.contains(*operation_id))
            .map(|(_, proposal_id)| proposal_id.clone())
            .collect::<Vec<_>>();
        self.dispatched_proposal_conflicts
            .retain(|operation_id, _| active.contains(operation_id));
        self.deferred_proposal_conflicts
            .retain(|operation_id, _| active.contains(operation_id));
        self.report_blocked_proposal_conflicts(&retired);

        for dispatch in conflicts {
            let ProposalConflictDispatch {
                chat_id,
                proposal_model,
                operation_id,
                proposal_id,
                proposal_oid,
                changes_seeddesk: _,
                integration_oid,
                notice,
                repositories,
            } = dispatch;
            if self
                .dispatched_proposal_conflicts
                .contains_key(&operation_id)
            {
                continue;
            }
            if self
                .deferred_proposal_conflicts
                .get(&operation_id)
                .is_some_and(|until| seeddesk_core::clock::behaviour() < *until)
            {
                continue;
            }
            let Some(identity) = chat_identity_in_proposal(&chat_id) else {
                continue;
            };
            let Some(index) = self.chats.index_of(identity) else {
                // Shared chat discovery is bounded. Leaving this undispatched
                // makes the same retained snapshot try again once the row is
                // present rather than treating discovery latency as failure.
                continue;
            };
            let model = AgentModel::from_repair_model(proposal_model).or_else(|| {
                // v14 proposals always record the exact model; older backend-only records fall back
                // to the chat header only for Single-model chats, never Mixed (which may have
                // changed voice since submission).
                match self.chats[index].chat.core.agent {
                    ChatAgent::Single { model } => Some(model),
                    ChatAgent::Mixed => None,
                }
            });
            let Some(model) = model else {
                self.dispatched_proposal_conflicts
                    .insert(operation_id.clone(), proposal_id.clone());
                self.report_proposal_conflict_failure(
                    index,
                    &proposal_id,
                    ProposalConflictHandoffFailure::UnknownAuthor,
                );
                continue;
            };
            let command = ChatHostWireCommand::ResolveProposalConflict {
                conflict: ProposalConflictMerge {
                    operation_id: operation_id.clone(),
                    proposal_id: proposal_id.clone(),
                    proposal_oid,
                    integration_oid,
                    model,
                    notice,
                    repositories,
                },
            };
            let command_fingerprint = chat_host_wire_fingerprint(&command);

            if self.chats[index].shared.host.is_none() {
                if self.chats[index].shared.owner_active {
                    self.request_shared_owner_probe(index);
                    continue;
                }
                if matches!(
                    self.chats[index].shared.liveness,
                    SharedLiveness::PublicationPending { .. }
                ) {
                    continue;
                }
                // Spawns host startup on a background worker because this poll runs inside the
                // Wayland turn (fork + bootstrap round trip), using a bounded hold so failing hosts
                // are not retried every frame.
                if let Err(error) =
                    self.start_chat_host(index, FrontendHostStartPurpose::DelegatedConflict)
                {
                    self.report_proposal_conflict_failure(
                        index,
                        &proposal_id,
                        ProposalConflictHandoffFailure::HostNotStarted(format!("{error:#}")),
                    );
                }
                self.deferred_proposal_conflicts.insert(
                    operation_id.clone(),
                    seeddesk_core::clock::behaviour() + PROPOSAL_CONFLICT_DISPATCH_HOLD,
                );
                continue;
            }

            match self.request_private_chat_host_with_id(index, command, &operation_id) {
                Ok(()) => {
                    self.deferred_proposal_conflicts.remove(&operation_id);
                    self.dispatched_proposal_conflicts
                        .insert(operation_id, proposal_id.clone());
                    self.frames.invalidate();
                }
                Err(error) => {
                    // Queue admission reserves the ledger entry before trying the bounded worker;
                    // when full, the held-operation path owns retries, so recording the dispatch
                    // prevents bypassing its backoff every frame.
                    let retained_for_retry = self.chats[index]
                        .shared
                        .pending_host_operations
                        .get(&FrontendHostOperationKind::Merge)
                        .is_some_and(|pending| {
                            pending.request_id == operation_id
                                && pending.fingerprint == command_fingerprint
                        });
                    if retained_for_retry {
                        self.dispatched_proposal_conflicts
                            .insert(operation_id.clone(), proposal_id.clone());
                    } else {
                        // Backs off refusals without a ledger entry (typically a slot held by
                        // another merge) so they are not retried and re-reported on every paint
                        // loop.
                        self.deferred_proposal_conflicts.insert(
                            operation_id.clone(),
                            seeddesk_core::clock::behaviour() + PROPOSAL_CONFLICT_DISPATCH_HOLD,
                        );
                    }
                    self.report_proposal_conflict_failure(
                        index,
                        &proposal_id,
                        ProposalConflictHandoffFailure::NotQueued(format!("{error:#}")),
                    );
                }
            }
        }
    }

    /// Recomputes whether canonical holds stable-boundary changes missing from the running broker
    /// (from Mutator or manual merges) to offer whole-session restart, self-clearing after restart.
    pub(super) fn refresh_restart_requirement(&mut self) {
        for _ in 0..MAX_AUXILIARY_EVENTS_PER_LOOP {
            let Ok(result) = self.workers.restart_probe_receiver.try_recv() else {
                break;
            };
            self.workers.restart_probe.pending = false;
            let answer = match result.response {
                Ok(answer) => answer,
                Err(error) => {
                    self.note_restart_probe_failure(format!("{error:#}"));
                    continue;
                }
            };
            let RestartProbeAnswer {
                reload,
                root_work,
                broker_required,
                readiness,
                computed_for,
            } = answer;
            let previous_reload = self.restart_control_state();
            match reload {
                Some(Ok(reload)) => self.workers.restart_probe.reload.apply(reload),
                Some(Err(error)) => {
                    let error = format!("{error:#}");
                    if self.workers.restart_probe.reload.last_error.as_ref() != Some(&error) {
                        let _ = diagnostic_line(format!(
                            "mutator_canonical_reload_probe_unavailable error={error}\n"
                        ));
                        self.workers.restart_probe.reload.last_error = Some(error);
                    }
                    self.workers.restart_probe.reload.available = None;
                }
                None => self.workers.restart_probe.reload.available = None,
            }
            if self.restart_control_state() != previous_reload {
                self.frames.invalidate();
            }
            let required = root_work.restart_blocked().is_some() || broker_required;
            self.workers.restart_probe.broker_required = broker_required;
            if self.workers.restart_probe.root_work.as_ref() != Some(&root_work) {
                self.workers.restart_probe.root_work = Some(root_work);
                self.frames.invalidate();
            }
            self.workers.restart_probe.computed_for = computed_for;
            self.workers.restart_probe.last_error = None;
            // An unreadable store leaves the previous answer standing rather
            // than claiming nothing is kept: promising a build the store may
            // refuse would be worse than saying what was last true.
            if readiness.is_some() && readiness != self.workers.restart_probe.readiness {
                self.workers.restart_probe.readiness = readiness;
                self.frames.invalidate();
            }
            if required != self.workers.restart_probe.required {
                self.cancel_restart_confirmation();
                self.workers.restart_probe.required = required;
                self.window.set_title(if required {
                    super::restart::RESTART_REQUIRED_TITLE
                } else {
                    "Mutator"
                });
                self.frames.invalidate();
                let _ = diagnostic_line(format!("mutator_restart_required {required}\n"));
            }
        }
        if seeddesk_core::clock::behaviour() < self.workers.restart_probe.next_check {
            return;
        }
        self.workers.restart_probe.next_check =
            seeddesk_core::clock::behaviour() + RESTART_PROBE_INTERVAL;
        if self.workers.restart_probe.pending {
            return;
        }
        self.workers.restart_probe.pending = true;
        if let Err(error) = spawn_restart_probe(
            self.project_root.clone(),
            self.settings_store.common_git_directory.clone(),
            self.workers.restart_probe.computed_for.clone(),
            self.workers.restart_probe.broker_required,
            self.workers.restart_probe.reload.inputs(),
            self.workers.restart_probe_sender.clone(),
        ) {
            self.workers.restart_probe.pending = false;
            self.note_restart_probe_failure(format!("{error:#}"));
        }
    }

    /// Record a restart-probe failure once per distinct message, so a
    /// persistent outage produces one diagnostic line instead of one per
    /// probe interval.
    pub(super) fn note_restart_probe_failure(&mut self, error: String) {
        if self.workers.restart_probe.last_error.as_deref() != Some(error.as_str()) {
            let _ = diagnostic_line(format!("mutator_restart_probe_unavailable error={error}\n"));
            self.workers.restart_probe.last_error = Some(error);
        }
    }

    /// What the desktop is running, as every row, the attention sign, and the
    /// hold this window hands a chat host all read it. One probe answers it
    /// for the whole list, so the three can never disagree.
    pub(super) fn running_generation(&self) -> RunningGeneration<'_> {
        RunningGeneration {
            merges: &self.workers.active_generation.contained,
            unmoved: &self.workers.active_generation.unmoved,
        }
    }

    /// Offloads worktree reads to a slow background probe (never touching the filesystem during
    /// Wayland rendering) to compute Active vs Canon across restarts and Super+W reloads, dropping
    /// Active once a chat commits or edits past what is loaded.
    pub(super) fn refresh_active_generation(&mut self) {
        for _ in 0..MAX_AUXILIARY_EVENTS_PER_LOOP {
            let Ok(result) = self.workers.active_generation_receiver.try_recv() else {
                break;
            };
            self.workers.active_generation.pending = false;
            let mut calculation = match result.response {
                Ok(calculation) => calculation,
                Err(error) => {
                    self.note_active_generation_failure(format!("{error:#}"));
                    continue;
                }
            };
            calculation.unmoved.retain(|identity| {
                self.chats.by_identity(identity).is_some_and(|entry| {
                    landed_app_work_is_current(entry, self.merge_manager_model.snapshot.as_deref())
                })
            });
            self.workers.active_generation.retained = calculation.retained;
            self.workers.active_generation.last_error = None;
            if calculation.contained != self.workers.active_generation.contained {
                self.workers.active_generation.contained = calculation.contained;
                self.frames.invalidate();
            }
            if calculation.unmoved != self.workers.active_generation.unmoved {
                self.workers.active_generation.unmoved = calculation.unmoved;
                self.frames.invalidate();
            }
        }
        if seeddesk_core::clock::behaviour() < self.workers.active_generation.next_check {
            return;
        }
        self.workers.active_generation.next_check =
            seeddesk_core::clock::behaviour() + ACTIVE_GENERATION_PROBE_INTERVAL;
        if self.workers.active_generation.pending {
            return;
        }
        self.workers.active_generation.pending = true;
        let mut wanted: BTreeSet<usize> = self.chats.maintenance_indices().into_iter().collect();
        wanted.extend(self.shown_chat_indices());
        if self.archive_open {
            let capacity = sidebar_chat_capacity(
                usage_adjusted_height(self.height, self.usage.len(), self.settings.maintainer_mode),
                self.settings.maintainer_mode,
            );
            wanted.extend(
                self.visible_chats()
                    .into_iter()
                    .skip(self.sidebar_first_visible)
                    .take(capacity),
            );
        }
        let indices: Vec<usize> = wanted.into_iter().collect();
        if self.readiness.generation_input_indices != indices {
            self.readiness.generation_inputs = None;
            self.readiness.generation_input_indices = indices.clone();
        }
        let inputs = if let Some(inputs) = &self.readiness.generation_inputs {
            Arc::clone(inputs)
        } else {
            let merged = indices
                .iter()
                .map(|&index| &self.chats[index])
                .filter_map(|entry| entry.chat.merged.clone())
                .collect();
            // Probes only chats with work in the running generation in one combined pass; a chat's
            // own preview is answered by its host except on older hosts that omit the loaded
            // commit.
            let chats = indices
                .iter()
                .map(|&index| &self.chats[index])
                .filter_map(|entry| {
                    let claim = if entry.preview_standing() == PreviewStanding::Unnamed {
                        ActiveClaim::UnnamedPreview
                    } else {
                        ActiveClaim::Landing(entry.chat.merged.clone()?)
                    };
                    Some(ChatWorkLocation {
                        identity: entry.identity().to_owned(),
                        branch: entry.shared.branch.clone(),
                        app_landing_matches: landed_app_work_is_current(
                            entry,
                            self.merge_manager_model.snapshot.as_deref(),
                        ),
                        worktree: (entry.shared.workspace_present && entry.shared.worktree_open)
                            .then(|| entry.shared.worktree.clone()),
                        claim,
                    })
                })
                .collect();
            let inputs = Arc::new((merged, chats));
            self.readiness.generation_inputs = Some(Arc::clone(&inputs));
            inputs
        };
        let performance_directory = match seeddesk_core::locations::RuntimeLocations::from_session()
        {
            Ok(layout) => layout.resolve(PERFORMANCE_DIRECTORY),
            Err(error) => {
                self.workers.active_generation.pending = false;
                self.note_active_generation_failure(format!("{error:#}"));
                return;
            }
        };
        if let Err(error) = spawn_active_generation_probe(
            self.project_root.clone(),
            performance_directory,
            inputs,
            self.workers.active_generation.retained.clone(),
            self.workers.active_generation_sender.clone(),
        ) {
            self.workers.active_generation.pending = false;
            self.note_active_generation_failure(format!("{error:#}"));
        }
    }

    pub(super) fn note_active_generation_failure(&mut self, error: String) {
        if self.workers.active_generation.last_error.as_deref() != Some(error.as_str()) {
            let _ = diagnostic_line(format!(
                "mutator_active_generation_probe_unavailable error={error}\n"
            ));
            self.workers.active_generation.last_error = Some(error);
        }
    }

    /// Asks the open chat's host to stop orphaned background tasks via the agent's tools while
    /// keeping the agent running, updating UI as the observed task set shrinks.
    pub(super) fn stop_background_tasks_of_active_chat(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        if self.chats[index].shared.host.is_none() {
            self.report_chat_failure(
                index,
                "This chat is owned by another frontend; stop its background tasks there."
                    .to_owned(),
            );
            self.frames.invalidate();
            return;
        }
        if let Err(error) =
            self.request_private_chat_host(index, ChatHostWireCommand::StopBackgroundTasks)
        {
            self.report_chat_failure(
                index,
                format!("The request to stop the background tasks could not be queued: {error:#}"),
            );
        }
        self.frames.invalidate();
    }

    /// Exposes transcript band, message, and speaker/time header nodes so the source inspector can
    /// target labels individually even though clicks on any of them start message text selection.
    #[cfg(test)]
    pub(super) fn transcript_widget_nodes(&self, position: (f64, f64)) -> Vec<WidgetNode> {
        self.transcript_widget_nodes_in(position, &self.conversation_geometry())
    }

    pub(super) fn transcript_widget_nodes_in(
        &self,
        position: (f64, f64),
        measured: &ConversationGeometry,
    ) -> Vec<WidgetNode> {
        let position = self.plain_transcript_position_in(position, measured);
        let Some(index) = self.active_chat else {
            return Vec::new();
        };
        // A VM viewer or standing modal owns the content column, so
        // the conversation under them is not what the pointer is looking at.
        if self.vm_screen_window.is_some()
            || self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.active_changed_files().is_some()
            || self.active_plan_view().is_some()
            || self.active_picture_viewer().is_some()
            || self.picker.is_some()
            || self.template_dialog.is_some()
            || self.manager_open
            || self.settings_open
        {
            return Vec::new();
        }
        let chat = &self.chats[index].chat;
        let width = self.transcript_width();
        let height = self.question_transcript_height_in(measured);
        let rows = measured.field_rows;
        let (band_top, band_bottom) = transcript_band(height, measured.top, measured.mixed, rows);
        let band = Area {
            x: self.sidebar_width,
            y: band_top,
            width: width.saturating_sub(self.sidebar_width).max(1),
            height: band_bottom.saturating_sub(band_top).max(1),
        };
        if !band.contains(position.0, position.1) {
            return Vec::new();
        }
        let mut nodes = transcript_inspection_nodes(
            &self.font,
            chat,
            self.sidebar_width,
            width,
            height,
            measured.top,
            self.thinking_step.is_some(),
            chat_background_tasks_block(&self.chats[index]),
            rows,
            self.scale,
            band,
            position,
        );
        if let Some(layout) = measured.viewport.filter(|layout| layout.plain) {
            let unit = seeddesk_core::desktop_protocol::SCENE_UNITS_PER_PIXEL;
            let origin = layout.origin.saturating_mul(unit);
            let clip = seeddesk_core::desktop_protocol::SceneRect::from_logical(
                seeddesk_core::model::Rect {
                    x: layout.viewport.x,
                    y: layout.viewport.y,
                    width: layout.viewport.width,
                    height: layout.viewport.height,
                },
            );
            for node in &mut nodes {
                for span in &mut node.region.spans {
                    let rect = &mut span.rectangle;
                    let top = (rect.y + origin).max(clip.y);
                    let bottom = (rect.y + origin + rect.height).min(clip.y + clip.height);
                    let left = rect.x.max(clip.x);
                    let right = (rect.x + rect.width).min(clip.x + clip.width);
                    rect.x = left;
                    rect.y = top;
                    rect.width = (right - left).max(0);
                    rect.height = (bottom - top).max(0);
                }
                node.region
                    .spans
                    .retain(|span| span.rectangle.width > 0 && span.rectangle.height > 0);
            }
            nodes.retain(|node| !node.region.spans.is_empty());
        }
        nodes
    }

    /// Central is_button classification drives release activation, cursor, and hover lift together,
    /// while hover lift also pairs each control's painted box with its hit box (which need not
    /// match).
    pub(super) fn hovered_button(&self) -> Option<HoveredButton> {
        let position = self.pointer_position?;
        let target = self.button_at(position)?;
        let rounding = target.rounding()?;
        let width = i32::try_from(self.width).unwrap_or(i32::MAX).max(1);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX).max(1);
        // The box the control paints, the part of it showing, and the box a
        // press on the control lands in, which is what the pointer has to be
        // inside of for the lift to be drawn at all.
        let (area, clip, hit) = match target {
            // A chat row's control paints a square inside the taller, wider
            // band that answers for it.
            ClickTarget::ArchiveChat(index) | ClickTarget::UnarchiveChat(index) => {
                let row_top = self.chat_row_top(index)?;
                let area = chat_row_button_area(self.sidebar_width, row_top);
                (
                    area,
                    area,
                    chat_row_button_band(self.sidebar_width, row_top),
                )
            }
            // The filter is a pill inset in the Archive row; its band reaches
            // the row's edges.
            ClickTarget::ArchiveWorkspaceFilter => {
                let area = archive_workspace_filter_area(
                    self.sidebar_width,
                    self.height,
                    self.settings.maintainer_mode,
                );
                (
                    area,
                    area,
                    archive_workspace_filter_band(
                        self.sidebar_width,
                        self.height,
                        self.settings.maintainer_mode,
                    ),
                )
            }
            // While the archive is open, the filter at the right end of the shared Archive row box
            // is a sibling control, so the toggle's hover lift clips straight at its boundary
            // rather than rounding inside it.
            ClickTarget::ArchiveToggle => {
                let toggle = archive_view_toggle_area(
                    self.sidebar_width,
                    self.height,
                    self.archive_open,
                    self.settings.maintainer_mode,
                );
                (
                    archive_toggle_area(
                        self.sidebar_width,
                        self.height,
                        self.settings.maintainer_mode,
                    ),
                    toggle,
                    toggle,
                )
            }
            // The interactive-session row answers a press anywhere along its
            // sentence; what it paints as a control is the box at its left.
            ClickTarget::NewAppInteractive => {
                let row = self.picker_layout().form?.interactive;
                let area = new_app_interactive_box(row);
                (area, area, row)
            }
            // The controls travelling with the conversation are drawn cut at
            // the band's edges, and answer presses only where they show.
            ClickTarget::SaveFirstMessageAsTemplate | ClickTarget::OpenTemplatePicker => {
                let (candidate, control) = self.conversation_template_control()?;
                if candidate != target {
                    return None;
                }
                (control.drawn, control.shown, control.shown)
            }
            ClickTarget::OpenMessage(block) => {
                let control = self.open_message_control(block)?;
                (control.drawn, control.shown, control.shown)
            }
            ClickTarget::ToggleProviderActivity(key) => {
                let control = self.provider_activity_toggle_control(key)?;
                (control.drawn, control.shown, control.shown)
            }
            ClickTarget::PlanCardFold => {
                let control = self.plan_card_fold_control()?;
                (control.drawn, control.shown, control.shown)
            }
            ClickTarget::StopBackgroundTasks => {
                let control = self.background_tasks_stop_control()?;
                (control.drawn, control.shown, control.shown)
            }
            ClickTarget::PreparedFleet(control) => {
                let control = self.prepared_fleet_control(control)?;
                (control.drawn, control.shown, control.shown)
            }
            ClickTarget::EditPrepared(_) | ClickTarget::DeletePrepared(_) => {
                let control = self.prepared_message_control(target)?;
                (control.drawn, control.shown, control.shown)
            }
            // A link is its text alone, lit by its own colour rather than by
            // a box; the inspector's box for it is the pointer's own pixel.
            ClickTarget::TranscriptLink(_) | ClickTarget::SettingsProviderPageLink(_) => {
                return None
            }
            _ => {
                let area = self.painted_control_area(target).unwrap_or_else(|| {
                    self.widget_target_geometry(target, position, width, height)
                        .2
                });
                (area, area, area)
            }
        };
        let (area, clip, hit) = if matches!(
            target,
            ClickTarget::SaveFirstMessageAsTemplate
                | ClickTarget::OpenTemplatePicker
                | ClickTarget::OpenMessage(_)
                | ClickTarget::ToggleProviderActivity(_)
                | ClickTarget::PlanCardFold
                | ClickTarget::StopBackgroundTasks
                | ClickTarget::PreparedFleet(_)
                | ClickTarget::EditPrepared(_)
                | ClickTarget::DeletePrepared(_)
        ) && (target == ClickTarget::PlanCardFold
            || self.question_viewport().is_some_and(|layout| layout.plain))
        {
            (
                self.question_screen_area(area),
                self.question_screen_area(clip),
                self.question_screen_area(hit),
            )
        } else {
            (area, clip, hit)
        };
        hit.contains(position.0, position.1)
            .then_some(HoveredButton {
                area,
                radius: rounding.radius(area.height),
                clip,
            })
    }

    /// Rejects clicks on scrolled-past portions of the control by checking against its clipped
    /// visible region rather than its full drawn rect.
    pub(super) fn background_tasks_stop_at(
        &self,
        position: (f64, f64),
        conversation: &OpenConversation<'_>,
    ) -> bool {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        self.background_tasks_stop_control_in(conversation)
            .is_some_and(|control| control.shown.contains(x, y))
    }

    /// Computes the open chat's background-tasks stop control rect clipped to the visible band,
    /// measured against the exact layout that drew it (like the prepared-fleet stepper).
    pub(super) fn background_tasks_stop_control(&self) -> Option<BandControl> {
        let entry = self.active_entry()?;
        // The block offers no control far more often than it offers one.
        chat_background_tasks_block(entry).filter(|block| block.control)?;
        self.background_tasks_stop_control_in(
            &self.open_conversation(&self.conversation_geometry())?,
        )
    }

    fn background_tasks_stop_control_in(
        &self,
        conversation: &OpenConversation<'_>,
    ) -> Option<BandControl> {
        let block =
            chat_background_tasks_block(conversation.entry).filter(|block| block.control)?;
        let (width, layout) = (conversation.width, &conversation.layout);
        let flow_index = layout.background_tasks_index()?;
        let top = layout
            .visible_blocks(conversation.offset_from_end())
            .find(|(block, _)| *block == flow_index)
            .map(|(_, top)| top)?;
        BandControl::showing(
            background_tasks_stop_area(width, top, block),
            layout.band_top,
            layout.band_bottom,
        )
    }

    /// Holds the open conversation at the rail mark's message; marks store absolute positions
    /// because resolving against the current text page would jump to the wrong message after
    /// scrolling.
    pub(super) fn show_transcript_message(&mut self, block: usize) {
        let Some(index) = self.active_chat else {
            return;
        };
        let chat = &self.chats[index].chat;
        if !chat
            .core
            .transcript_mark_entries()
            .any(|(message, _)| message == block)
        {
            return;
        }
        let target = block
            .checked_sub(chat.core.transcript_base)
            .and_then(|rank| {
                crate::HistoryTarget::in_messages(
                    &chat.core.messages,
                    rank,
                    chat.core.truncated_transcript_ordinals.contains(&block),
                )
            });
        let anchor = crate::HistoryAnchor {
            message: block,
            byte: 0,
        };
        self.request_history_window(index, anchor);
        self.chats[index].chat.history_target = target;
    }

    /// Fast-paths pointer motion outside the 34-column rail strip before laying out the
    /// conversation, since every desktop pointer motion event passes through here.
    pub(super) fn transcript_mark_at(
        &self,
        position: (f64, f64),
        conversation: &OpenConversation<'_>,
    ) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if x < f64::from(self.sidebar_width)
            || x >= f64::from(
                self.sidebar_width
                    .saturating_add(transcript_mark_rail_width()),
            )
        {
            return None;
        }
        transcript_mark_at(
            &Self::transcript_marks_of(conversation),
            self.sidebar_width,
            x,
            y,
        )
    }

    /// The rail beside the open conversation, laid out exactly as the frame
    /// drawing it does. Empty while no conversation is open and while the one
    /// that is carries nothing the reader wrote.
    pub(super) fn transcript_marks_of_open_chat(&self) -> Vec<TranscriptMark> {
        self.open_conversation(&self.conversation_geometry())
            .map_or_else(Vec::new, |conversation| {
                Self::transcript_marks_of(&conversation)
            })
    }

    fn transcript_marks_of(conversation: &OpenConversation<'_>) -> Vec<TranscriptMark> {
        transcript_marks_for_chat(&conversation.layout, &conversation.entry.chat)
    }
}

/// Return a refused message to an empty field without replacing a newer edit.
/// Build its replacement fallibly before changing any visible state.
pub(super) fn restore_refused_message(
    chat: &mut Chat,
    message: &crate::ChatHostQueuedMessageWire,
) -> Result<bool> {
    if !chat.input.text().is_empty() {
        return Ok(false);
    }
    let mut input = Editor::default();
    input.try_insert_str(&message.text).context("There is not enough memory to restore the refused message. It is still saved in the chat's queue; your edit is unchanged")?;
    chat.dispatch_draft_claim = None;
    chat.input = input;
    chat.input_history = EditHistory::default();
    chat.invalidate_draft_layout();
    Ok(true)
}

impl Mutator {
    pub(super) fn apply_accepted_shared_submission(
        &mut self,
        index: usize,
        pending: &PendingSharedSubmission,
        accepted_revision: u64,
    ) {
        let shared = &mut self.chats[index].shared;
        shared.pending_submission_in_flight = false;
        shared.pending_submission_retry.reset();
        // Whatever the message was, the chat is answering it from
        // this revision on, and the status this window holds was
        // read before it.
        shared.submission_described_from = Some(accepted_revision);
        // Tracks the newly accepted message locally until the next host snapshot confirms it; for
        // partial mixed openings, the prepared opening stays visible and the queue is hidden until
        // the final part is accepted.
        let origin = submitted_item_prefix(&pending.request_id);
        if !shared.withdrawn_origins.iter().any(|held| held == &origin)
            && !shared
                .accepted_submissions
                .iter()
                .any(|(_, accepted)| accepted.origin() == origin)
        {
            shared.accepted_submissions.push((
                accepted_revision,
                QueuedMessage {
                    item: origin,
                    text: pending.text.clone(),
                },
            ));
        }
        let accepted_request_id = pending.request_id.clone();
        let advance = advance_accepted_shared_submission(
            pending,
            pending
                .opening
                .as_ref()
                .and_then(|opening| {
                    opening
                        .child_start
                        .as_deref()
                        .map(|root| crate::child_start_submission_id(root, opening.sent + 1))
                })
                .unwrap_or_else(|| uuid::Uuid::new_v4().hyphenated().to_string()),
        );
        let opening_copies = accepted_opening_copies(accepted_request_id, &advance);
        shared.pending_submission = match &advance {
            AcceptedSharedSubmission::OpeningNext(next) => Some(next.clone()),
            AcceptedSharedSubmission::Ordinary
            | AcceptedSharedSubmission::OpeningComplete { .. } => None,
        };
        let _ = shared;
        let mut retained_earlier_opening = false;
        match advance {
            AcceptedSharedSubmission::Ordinary => {
                // Clears the draft only when input text still matches pending.text:
                // checkpoint-restored submissions may have been admitted in another process with
                // stale field text, while modified text is a newer user edit to keep.
                if self.chats[index].chat.input.text() == pending.text {
                    self.chats[index].chat.clear_draft();
                }
            }
            AcceptedSharedSubmission::OpeningNext(_) => {}
            AcceptedSharedSubmission::OpeningComplete { .. } => {
                if let Some(copies) = opening_copies {
                    let shared = &mut self.chats[index].shared;
                    match &shared.accepted_opening_copies {
                        None => shared.accepted_opening_copies = Some(copies),
                        Some(existing) if existing == &copies => {}
                        Some(_) => {
                            retained_earlier_opening = true;
                        }
                    }
                }
                self.chats[index].chat.prepared.clear();
                self.store_prepared_messages(index);
                self.chats[index].chat.fleet = PreparedFleet::default();
                self.store_prepared_fleet(index);
            }
        }
        // Tails the chat only as decided by the originating action, ignoring late acknowledgements
        // that arrive after the user pressed an end control or scrolled.
        let entry = &mut self.chats[index];
        {
            let shared = &mut entry.shared;
            tail_shared_chat(shared, &mut entry.chat);
        }
        if retained_earlier_opening {
            self.report_chat_failure(
                            index,
                            "Mutator kept the opening it already had for this chat; no duplicate chats were started."
                                .to_owned(),
                        );
        }
        self.restart_caret();
        self.refresh_queued_projection(index);
        let _ = diagnostic_line(format!(
            "mutator_durable_submit_accepted chat={} request={}\n",
            self.chats[index].identity(),
            pending.request_id
        ));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProposalConflictHandoffFailure {
    UnknownAuthor,
    HostNotStarted(String),
    NotQueued(String),
}

impl ProposalConflictHandoffFailure {
    fn reason(&self) -> &'static str {
        match self {
            Self::UnknownAuthor => "unknown_author",
            Self::HostNotStarted(_) => "host_not_started",
            Self::NotQueued(_) => "not_queued",
        }
    }

    pub(super) fn message(&self) -> String {
        match self {
            Self::UnknownAuthor => "This chat's submitted changes have a merge conflict, but Mutator cannot tell which model wrote them, so the conflict could not be handed back automatically. Resolve the conflict in this chat, then submit its changes again.".to_owned(),
            Self::HostNotStarted(error) => format!(
                "This chat's submitted changes have a merge conflict, but this chat could not be started to resolve it yet: {error}"
            ),
            Self::NotQueued(error) => format!(
                "This chat's submitted changes have a merge conflict, but Mutator could not hand it to this chat yet: {error}"
            ),
        }
    }
}

/// Omits the copy's chat ID from the error text because the store scanner automatically surfaces
/// the saved copy in the chat list.
pub(super) fn duplicate_open_failure(error: &anyhow::Error) -> String {
    format!(
        "A copy of this chat was saved, but this window could not open it yet: {error:#}. The copy appears in the chat list on its own; open it from there."
    )
}

/// Detects unacknowledged window badge presses: compares press counts on an existing grant, or
/// checks against the host's answered count (defaulting to 0 if omitted) on first sight.
pub(super) fn window_badge_was_pressed(
    before: Option<&seeddesk_core::window_access::WindowSessionStatus>,
    after: Option<&seeddesk_core::window_access::WindowSessionStatus>,
    answered: Option<u64>,
) -> bool {
    let Some(after) = after else {
        return false;
    };
    match before.filter(|before| before.session == after.session) {
        Some(before) => after.badge_presses > before.badge_presses,
        None => answered.is_some_and(|answered| after.badge_presses > answered),
    }
}
