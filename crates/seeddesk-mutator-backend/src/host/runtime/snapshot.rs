use super::{
    delegated_conflict_status_text, workspace_status_text, ChatHostRuntime, PendingMessage,
    MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES, MAX_CHAT_HOST_SNAPSHOT_TEXT_BYTES,
};
use crate::{
    bounded_chat_control_text, candidate_claims_active_preview, chat_status_wire, BuildReadiness,
    CandidateAction, CandidateRequest, ChatHostBackgroundTaskWire, ChatHostMessageWire,
    ChatHostProcessRoleWire, ChatHostQueuedMessageWire, ChatHostSnapshotWire, ChatMessage,
    ChatStatus, DurableDiagnosticRequest, RunningDiagnosticWire, Speaker,
};
use seeddesk_core::application_performance_protocol::ApplicationProcessRole;
use seeddesk_core::desktop_observation::ObservedProcess;
use std::collections::VecDeque;

impl ChatHostRuntime {
    pub fn snapshot(&self, after_transcript_ordinal: Option<usize>) -> ChatHostSnapshotWire {
        let (retained, retained_transcript_base) = bounded_chat_host_snapshot_messages(
            &self.core.messages,
            self.core.transcript_base,
            after_transcript_ordinal,
        );
        let build_in_progress = self.host.session.build_broker.build_in_progress();
        let active_gate = build_in_progress
            .then(|| self.host.session.build_broker.active_gate())
            .flatten();
        // A preview build running for this chat is the press already made:
        // the control waits for it rather than offering the same press again.
        let preview_building = active_gate.as_ref().is_some_and(|gate| {
            gate.diagnostic
                .as_ref()
                .and_then(crate::DiagnosticOperation::kind)
                == Some(crate::BuildRequestKind::PreviewBuild)
        });
        let mut process_roles = Vec::with_capacity(3);
        let host_pid = std::process::id();
        if let Some(start_ticks) = crate::vm_controller::process_start_ticks(host_pid) {
            process_roles.push(ChatHostProcessRoleWire {
                role: ApplicationProcessRole::GuardianChatHost,
                process: ObservedProcess {
                    pid: host_pid,
                    start_ticks,
                },
            });
        }
        if let Some(process) = self
            .host
            .session
            .runner
            .as_ref()
            .and_then(|runner| runner.client.process_identity())
        {
            process_roles.push(ChatHostProcessRoleWire {
                role: ApplicationProcessRole::Provider,
                process,
            });
        }
        if let Some(process_role) = active_gate
            .as_ref()
            .and_then(|gate| gate.process_role.clone())
        {
            process_roles.push(ChatHostProcessRoleWire {
                role: process_role.role,
                process: process_role.process,
            });
        }
        // Build progress lives in SDScheduler (windows subscribe directly); this snapshot only
        // names the attempt and carries host-known build state.
        let (
            build_elapsed,
            build_authoritative,
            build_failures,
            build_attempt_id,
            build_diagnostic,
        ) = match active_gate {
            Some(gate) => (
                Some(gate.elapsed),
                gate.preview.is_some(),
                Some(gate.failures),
                Some(gate.attempt_id.clone()),
                gate.diagnostic.as_ref().and_then(RunningDiagnosticWire::of),
            ),
            None => (None, false, None, None, None),
        };
        let candidate_offers_are_settled = self.host.session.subagent_handoff.is_none()
            && (!self.provider_parked() || self.landing_wait_allows_merge())
            && !self.transcript_durability_frozen
            && !self.refresh_before_dispatch
            && self.automatic_sync_pending.is_none();
        let candidate_action = (candidate_offers_are_settled && !preview_building)
            .then(|| self.candidate_action(CandidateRequest::Ordinary))
            .flatten();
        let preview_build_required = candidate_action == Some(CandidateAction::Try)
            && self.host.session.preview_build_required();
        // Shift-held override sent beside None or Try (Approve keeps its already-seen preview);
        // kept separate so the ordinary offer stays authoritative, and omitted once the merge
        // manager holds that exact commit.
        let unreviewed_candidate_action =
            (matches!(candidate_action, None | Some(CandidateAction::Try))
                && candidate_offers_are_settled)
                .then(|| self.candidate_action(CandidateRequest::UnreviewedMerge))
                .flatten();
        let candidate_detail = if candidate_action.is_some() {
            self.host.session.candidate_size_advisory()
        } else if preview_building {
            Some(super::session::PREVIEW_BUILDING_DETAIL.to_owned())
        } else if self.host.session.subagent_handoff.is_some()
            || self.transcript_durability_frozen
            || self.refresh_before_dispatch
            || self.revision_left_this_chat()
            || self.carries_delegated_conflict()
            || self.host.session.workspace.parent_chat().is_some()
        {
            None
        } else {
            self.host.session.blocked_try_reason(
                &self.core,
                build_in_progress,
                unreviewed_candidate_action,
            )
        };
        let account_recovery_requested = self
            .host
            .session
            .runner
            .as_ref()
            .is_some_and(|runner| runner.client.account_recovery_requested());
        let pi_models = self.pi_models_wire();
        ChatHostSnapshotWire {
            provider_account: self.provider_account.clone(),
            pi_models,
            quarantine: self.quarantine_snapshot.project(
                &self.host.session.ownership.store,
                &self.host.session.workspace.identity,
                &self.core,
            ),
            questions: self.core.questions.cards.clone(),
            held_questions: self.question_routing.held_wire(),
            child_messages: self.question_routing.outgoing.clone(),
            received_parent_messages: self
                .question_routing
                .received
                .iter()
                .filter(|id| self.offered_parent_messages.contains(id))
                .cloned()
                .collect(),
            identity: self.host.session.workspace.identity.clone(),
            host_pid,
            process_roles,
            revision: self.revision,
            status: bounded_chat_control_text(
                &chat_status_wire(&self.core.status),
                MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES,
            ),
            background_tasks: self.core.background_tasks,
            submission_fenced: self.host.session.subagent_handoff.is_some()
                || self.transcript_durability_frozen
                || self.post_turn_barrier_holds_messages()
                || self.automatic_sync_pending.is_some(),
            live_subordinate_agents: self.core.live_subordinate_agents,
            background_task_details: self
                .core
                .background_task_details
                .iter()
                .map(|task| ChatHostBackgroundTaskWire {
                    description: task.description.clone(),
                    first_observed_unix_ms: task.first_observed_unix_ms,
                })
                .collect(),
            background_tasks_quiet_since_unix_ms: self
                .background_quiescence
                .as_ref()
                .map(|quiescence| quiescence.since_unix_ms),
            background_tasks_overdue: self.background_tasks_overdue(),
            prompt_suggestion: self.core.prompt_suggestion.clone(),
            last_turn_error: (matches!(self.core.status, ChatStatus::Ready | ChatStatus::Failed(_))
                && !account_recovery_requested
                && self.host.session.durable_pending_message_count() == 0)
                .then(|| self.core.last_turn_error.clone())
                .flatten(),
            completed_turns: self.core.completed_turns,
            transcript_messages_total: self.core.transcript_messages_total,
            retained_transcript_base,
            retained_messages: retained,
            voice: self.core.voice,
            spend: self.core.spend.clone(),
            spend_availability: self.core.spend_availability.unreadable().then(|| self.core.spend_availability.clone()),
            workspace_head_oid: bounded_chat_control_text(
                &self.host.session.workspace_assessment.head_oid,
                MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES,
            ),
            root_code_changes: self
                .host
                .session
                .workspace_assessment
                .root_code_changes
                .clone(),
            workspace_app_heads: self.host.session.workspace_assessment.app_heads(),
            workspace_dirty: self.host.session.workspace_assessment.uncommitted(),
            build_ready: self.host.session.build_readiness == BuildReadiness::Ready,
            build_in_progress,
            provider_parked: self.provider_parked(),
            landing_wait: self.landing_wait_wire(),
            restart_wait: self.suspension.restart()
                .filter(|wait| wait.parked())
                .map(|wait| crate::restart_wait::RestartWaitWire {
                    commit: wait.durable.commit.clone(),
                    timer: wait.durable.timer.as_ref().map(crate::timed_park::Timer::wire),
                }),
            release_check_wait: self.release_check_wait_wire(),
            build_elapsed_millis: build_elapsed
                .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
            build_scope: None,
            build_attempt_id,
            build_authoritative,
            build_failures,
            build_diagnostic,
            candidate_action,
            unreviewed_candidate_action,
            blocked_try_reason: candidate_detail.map(|detail| {
                bounded_chat_control_text(&detail, MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES)
            }),
            preview_build_required,
            kept_submission: self
                .keep_going
                .kept
                .as_ref()
                .map(crate::keep_going::KeptSubmissionWire::of),
            preview_active: self
                .host
                .session
                .candidate
                .as_ref()
                .is_some_and(candidate_claims_active_preview),
            preview_revision_oid: self
                .host
                .session
                .candidate
                .as_ref()
                .filter(|candidate| candidate_claims_active_preview(candidate))
                .map(|candidate| candidate.revision_oid.clone()),
            workspace_status: bounded_chat_control_text(
                &if self.carries_delegated_conflict() {
                    delegated_conflict_status_text(self.host.session.build_readiness)
                } else {
                    workspace_status_text(
                        &self.host.session,
                        self.core.merge_repair_state(),
                        self.revision_left_this_chat(),
                    )
                },
                MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES,
            ),
            durable_pending_messages: self.host.session.durable_pending_message_count(),
            durable_pending_bytes: self.host.session.durable_pending_message_bytes(),
            queued_messages: self
                .host
                .session
                .runner
                .as_ref()
                .map_or_else(Vec::new, |runner| {
                    let mut queued = bounded_chat_host_snapshot_queue(&runner.pending);
                    if let Some(reason) = self.core.messages.iter().rev().find(|message| message.speaker == Speaker::Failure).map(|message| message.text.as_str()) {
                        for message in &mut queued {
                            if let Some(refused) = &mut message.refused { *refused = format!("{}: {reason}. The message is unsent and editable; press Enter to retry.", runner.identity.backend.label()); }
                        }
                    }
                    queued
                }),
            turn_epoch: self
                .host
                .session
                .runner
                .as_ref()
                .map_or(0, |runner| runner.turn_epoch),
            pending_diagnostic: self.pending_diagnostic.as_ref().and_then(|pending| {
                pending.durable.as_ref().map_or_else(
                    || Some(pending.wire.clone()),
                    DurableDiagnosticRequest::awaiting_wire,
                )
            }),
            pending_prepared_chat: self
                .pending_prepared_chat
                .as_ref()
                .and_then(|pending| pending.durable.awaiting_wire()),
            pending_soak: self.pending_soak.clone(),
            flake_gate: self.flake_gate.clone().map(|mut gate| {
                // Read from the broker's start of the gate at the moment of
                // asking, so the host keeps no reading that moves on its own.
                if let (Some(running), Some(elapsed)) = (gate.running.as_mut(), build_elapsed) {
                    running.elapsed_millis = elapsed.as_millis().try_into().unwrap_or(u64::MAX);
                }
                gate
            }),
            vm: self.vm_status_wire(),
            window_control: self
                .host
                .session
                .build_broker
                .vm_gateway()
                .window_control
                .state(),
            window_badge_answered: self
                .host
                .session
                .build_broker
                .vm_gateway()
                .window_control
                .badge_answered(),
        }
    }
}

impl ChatHostRuntime {
    /// The current Pi session's model state for snapshots and projection
    /// change notices. A Pi model switch changes what the Settings card
    /// shows without touching transcript or workspace state.
    pub(super) fn pi_models_wire(&self) -> Option<crate::ChatHostPiModelsWire> {
        self.host
            .session
            .runner
            .as_ref()
            .and_then(|runner| runner.client.pi_model_state())
            .map(|(models, current)| crate::ChatHostPiModelsWire {
                current: current.map(pi_model_wire),
                models: models.iter().map(pi_model_wire).collect(),
            })
    }
}

fn pi_model_wire(model: &crate::agents::PiModel) -> crate::ChatHostPiModelWire {
    crate::ChatHostPiModelWire {
        provider: model.provider.clone(),
        id: model.id.clone(),
        name: model.name.clone(),
    }
}

pub fn bounded_chat_host_snapshot_messages(
    messages: &[ChatMessage],
    transcript_base: usize,
    after_transcript_ordinal: Option<usize>,
) -> (Vec<ChatHostMessageWire>, usize) {
    let mut retained = VecDeque::new();
    let mut retained_bytes = 0_usize;
    let requested_start = after_transcript_ordinal
        .map(|ordinal| ordinal.saturating_sub(1))
        .unwrap_or(transcript_base);
    let first_retained = requested_start
        .saturating_sub(transcript_base)
        .min(messages.len());
    for message in messages[first_retained..].iter().rev() {
        let mut text = message.text.clone();
        if text.len() > MAX_CHAT_HOST_SNAPSHOT_TEXT_BYTES {
            let mut end = MAX_CHAT_HOST_SNAPSHOT_TEXT_BYTES;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        // Item identities originate in durable/provider input and are not UI
        // prose. Never synthesize a truncated identity that could alias a
        // real one; omit pathological metadata from the projection instead.
        let item_id = message
            .item_id
            .as_ref()
            .filter(|item| item.len() <= MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES)
            .cloned();
        let bytes = text
            .len()
            .saturating_add(item_id.as_ref().map_or(0, String::len))
            .saturating_add(128);
        if retained_bytes.saturating_add(bytes) > MAX_CHAT_HOST_SNAPSHOT_TEXT_BYTES {
            break;
        }
        retained_bytes = retained_bytes.saturating_add(bytes);
        retained.push_front(ChatHostMessageWire {
            speaker: match message.speaker {
                Speaker::User => "user",
                Speaker::Agent => "agent",
                Speaker::System => "system",
                Speaker::Failure => "failure",
                Speaker::Instruction => "instruction",
            }
            .to_owned(),
            text,
            item_id,
            model: message.model,
            at_unix_ms: message.at_unix_ms,
        });
    }
    let omitted = messages.len().saturating_sub(retained.len());
    (retained.into(), transcript_base.saturating_add(omitted))
}

/// Queued messages in FIFO send order, projecting only unrecorded user messages not yet in the
/// transcript.
/// Instructions, handovers, mixed-chat inputs, and mid-turn refused user messages already live in
/// the transcript.
pub fn bounded_chat_host_snapshot_queue(
    pending: &VecDeque<PendingMessage>,
) -> Vec<ChatHostQueuedMessageWire> {
    let mut queued = Vec::new();
    for message in pending {
        let refused = message.dispatch_state() == crate::ProviderDispatchState::Refused;
        if (message.recorded() && !refused) || !matches!(message, PendingMessage::User { .. }) {
            continue;
        }
        let Some(item) = message
            .transcript_item()
            .filter(|item| item.len() <= MAX_CHAT_HOST_SNAPSHOT_FIELD_BYTES)
        else {
            continue;
        };
        queued.push(ChatHostQueuedMessageWire {
            item: item.to_owned(),
            text: message.transcript_text().to_owned(),
            refused: refused.then(|| "The provider refused this message. It is unsent and editable; press Enter to retry.".to_owned()),
        });
    }
    queued
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use std::io::Read;

    #[test]
    fn an_app_only_draft_is_published_as_workspace_dirty() {
        seeddesk_test_seal::seal_test!();
        use crate::workspace::app_worktrees_tests::AssetRepositoryFixture;
        let fixture = AssetRepositoryFixture::new();
        let apps = fixture.add("snapshot-fixture", &[("README.md", "asset repository\n")]);
        let (_temporary, mut host, chat) = test_hosted_single_chat_in_workspace(6247);
        assert!(host.session.workspace.has_worktree());
        let record = host.session.workspace.app_worktree_request(&apps).unwrap();
        let opened = host
            .session
            .workspace
            .materialize_app_worktree(&fixture.locations, &apps, &record)
            .unwrap();
        host.session.workspace.app_worktrees.push(opened.clone());
        host.session.workspace_assessment = host.session.workspace.inspect().unwrap();
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            "i-6247-snapshot.sock",
        );
        assert!(!runtime.snapshot(None).workspace_dirty);
        seeddesk_atomic_file::write(opened.path.join("draft.md"), "app-only draft\n").unwrap();
        runtime.host.session.workspace_assessment =
            runtime.host.session.workspace.inspect().unwrap();
        assert!(
            !runtime.host.session.workspace_assessment.dirty,
            "SeedDesk's worktree is unchanged"
        );
        assert!(runtime.snapshot(None).workspace_dirty);
    }

    #[test]
    fn only_the_messages_a_reader_cannot_otherwise_see_are_projected() {
        let mut pending = VecDeque::new();
        pending.push_back(PendingMessage::User {
            item: "user:first".to_owned(),
            text: "and now the clock".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        });
        pending.push_back(PendingMessage::User {
            item: "user:refused-mid-turn".to_owned(),
            text: "then the tray".to_owned(),
            recorded: true,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        });
        pending.push_back(PendingMessage::Instruction {
            item: "instruction:merge".to_owned(),
            text: "finish the merge".to_owned(),
            recorded: false,
            prompt: None,
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        });
        pending.push_back(PendingMessage::Handover {
            item: "handover:one".to_owned(),
            text: "the conversation so far".to_owned(),
            model: AgentModel::ClaudeOpus,
            fed: 0,
            dispatch_unknown: ProviderDispatchState::Ready,
        });
        assert_eq!(
            bounded_chat_host_snapshot_queue(&pending),
            [ChatHostQueuedMessageWire {
                refused: None,
                item: "user:first".to_owned(),
                text: "and now the clock".to_owned(),
            }],
            "a message already recorded is drawn from the transcript that carries it, an \
             instruction is written there when it is queued, and a handover is that transcript"
        );

        // A carry-over prompt is transport context rather than words the user
        // wrote, so the conversation shows the message and never the prompt.
        let mut duplicated = VecDeque::new();
        duplicated.push_back(PendingMessage::User {
            item: "user:duplicated".to_owned(),
            text: "and now the clock".to_owned(),
            recorded: false,
            prompt: Some("everything said before this".to_owned()),
            dispatch_unknown: ProviderDispatchState::Ready,
            carried: Vec::new(),
        });
        assert_eq!(
            bounded_chat_host_snapshot_queue(&duplicated)
                .first()
                .map(|queued| queued.text.clone()),
            Some("and now the clock".to_owned())
        );
    }

    #[test]
    fn chat_host_content_snapshots_are_not_refused_for_encoded_size() {
        let escaped = "\u{1}".repeat(MAX_CHAT_HOST_SNAPSHOT_TEXT_BYTES);
        let bounded = test_snapshot_response(escaped.clone());
        assert!(
            serde_json::to_vec(&bounded).unwrap().len() < MAX_CHAT_HOST_SNAPSHOT_BYTES,
            "the raw snapshot budget must cover worst-case JSON escaping"
        );
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        let drain = thread::spawn(move || {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).unwrap();
            bytes
        });
        write_chat_host_response(&mut writer, &bounded).unwrap();
        seeddesk_core::socket_end::end_socket(&writer);
        drop(writer);
        assert!(drain.join().unwrap().len() <= MAX_CHAT_HOST_SNAPSHOT_BYTES);

        let oversized = test_snapshot_response(format!("{escaped}{escaped}"));
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        let drain = thread::spawn(move || crate::read_content_bytes(&mut reader).unwrap());
        write_chat_host_response(&mut writer, &oversized).unwrap();
        seeddesk_core::socket_end::end_socket(&writer);
        drop(writer);
        assert!(drain.join().unwrap().len() > MAX_CHAT_HOST_SNAPSHOT_BYTES);

        let pathological = ChatMessage {
            speaker: Speaker::Agent,
            text: "visible".to_owned(),
            item_id: Some("x".repeat(8 * 1024 * 1024)),
            model: None,
            at_unix_ms: None,
        };
        let (messages, base) = bounded_chat_host_snapshot_messages(&[pathological], 41, None);
        assert_eq!(base, 41);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, "visible");
        assert_eq!(messages[0].item_id, None, "oversized identity is omitted");

        let over_budget = ChatMessage {
            speaker: Speaker::Agent,
            text: "y".repeat(MAX_CHAT_HOST_SNAPSHOT_TEXT_BYTES),
            item_id: None,
            model: None,
            at_unix_ms: None,
        };
        let (messages, base) = bounded_chat_host_snapshot_messages(&[over_budget], 41, None);
        assert!(
            messages.is_empty(),
            "even the first message obeys the aggregate cap"
        );
        assert_eq!(
            base, 42,
            "the cursor explicitly reports the omitted message"
        );
    }

    #[test]
    fn snapshot_exposes_last_turn_error_until_next_input_or_completion() {
        let (_temporary, host, chat) = test_hosted_single_chat_in_workspace(6248);
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            "i-6248-snapshot.sock",
        );
        assert_eq!(runtime.snapshot(None).last_turn_error, None);

        runtime
            .core
            .fail_turn_recoverably(1, "INVALID_ARGUMENT (code 400)");
        assert_eq!(
            runtime.snapshot(None).last_turn_error.as_deref(),
            Some("INVALID_ARGUMENT (code 400)")
        );

        // An active turn never advertises a stale error from an earlier turn.
        runtime.core.status = crate::ChatStatus::Waiting;
        assert_eq!(runtime.snapshot(None).last_turn_error, None);

        runtime.core.status = crate::ChatStatus::Ready;
        assert!(runtime.core.push_user_message("Retry the step."));
        assert_eq!(runtime.snapshot(None).last_turn_error, None);
    }
}
