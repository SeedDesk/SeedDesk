use super::{
    attempt_owner_release, durably_release_chat_owner, AgentRunner, ChatHostRuntime,
    OwnerReleaseAttempt, MAX_CHAT_HOST_REQUESTS_PER_TICK, MAX_GATE_LIFECYCLE_EVENTS_PER_TICK,
    PREVIEW_LIVENESS_INTERVAL, SHARED_SUBMISSION_RETRY_MAX,
};
use crate::events::mpsc::TryRecvError;
use crate::{
    candidate_claims_active_preview, diagnostic_line, diagnostic_timing, elapsed_milliseconds,
    release_preview_activation, spawn_preview_probe, vm_lease, AgentPollBudget, ChatSpend,
    ChatStatus, PreviewActivationProbe,
};
use anyhow::Result;
use std::time::Duration;

impl ChatHostRuntime {
    /// Synchronize the broker's durable permission question into the host
    /// snapshot. Polling is read-only; only the host command the person's
    /// Start press sends can make the broker start work.
    fn poll_soak_consent(&mut self) {
        let pending = self
            .host
            .session
            .build_broker
            .soak_controller
            .pending_consent();
        if let Some(consent) = pending.as_ref() {
            if self.pending_diagnostic.is_some() || self.pending_prepared_chat.is_some() {
                if self
                    .host
                    .session
                    .build_broker
                    .soak_controller
                    .deny(&consent.operation_id)
                    .is_ok()
                    && self.pending_soak.take().is_some()
                {
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                return;
            }
        }
        if self.pending_soak != pending {
            self.pending_soak = pending;
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }

    /// Promote broker gate milestones to system notices (visible across frontends and restarts,
    /// never handed to providers); retire an event only after transcript acceptance, letting
    /// recorder retry and deduplication settle uncertain syncs.
    pub fn poll_gate_lifecycle(&mut self) -> bool {
        let mut changed = false;
        for _ in 0..MAX_GATE_LIFECYCLE_EVENTS_PER_TICK {
            let Some(event) = self.host.session.build_broker.next_gate_lifecycle_event() else {
                break;
            };
            if !self.core.apply_and_record(event.transcript_record()) {
                break;
            }
            changed = true;
            if let Err(error) = self
                .host
                .session
                .build_broker
                .retire_gate_lifecycle_event(&event)
            {
                let _ = diagnostic_line(format!(
                    "mutator_gate_lifecycle_retire_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                break;
            }
        }
        changed
    }

    pub fn tick(&mut self) {
        self.last_tick_started = seeddesk_core::clock::behaviour();
        self.last_tick_wall_unix_ms = crate::host::wire::REQUEST_LIFETIME.wall_unix_millis();
        let spend = self.core.spend.clone();
        let attention = self.attention_inputs();
        self.advance();
        self.poll_provider_account();
        self.publish_spend_change(&spend);
        self.publish_projection_change(self.attention_inputs() != attention);
    }

    /// Reduces the host snapshot to the answers a window's attention sign acts on, whose changes
    /// invalidate every window's projection; waiting/streaming transitions are excluded because
    /// transcript streaming has separate append readiness.
    pub fn attention_inputs(&self) -> AttentionInputs {
        AttentionInputs {
            agent_running: crate::agent_is_running_for_state(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            ),
            provider_parked: self.provider_parked(),
            messages_queued: self
                .host
                .session
                .runner
                .as_ref()
                .is_some_and(|runner| !runner.pending.is_empty()),
            waits_for_provider: self.core.status.waits_for_provider(),
            submission_fenced: self.host.session.subagent_handoff.is_some()
                || self.transcript_durability_frozen
                || self.post_turn_barrier_holds_messages()
                || self.automatic_sync_pending.is_some(),
            questions_for_person: self
                .core
                .questions
                .cards
                .iter()
                .filter(|card| card.waits_for_person())
                .count(),
            awaits_reports: self.suspension.pending_landing().is_some(),
            trusted_card: self.pending_soak.is_some()
                || self.pending_diagnostic.as_ref().is_some_and(|pending| {
                    pending
                        .durable
                        .as_ref()
                        .is_none_or(|durable| durable.awaiting_wire().is_some())
                })
                || self
                    .pending_prepared_chat
                    .as_ref()
                    .is_some_and(|pending| pending.durable.awaiting_wire().is_some()),
        }
    }

    /// Wake other processes for changed offers, gate state, or attention (sharing one publication
    /// per owner turn); transcript deltas use separate append readiness without generating a
    /// durable notice.
    fn publish_projection_change(&mut self, attention_changed: bool) {
        let projection = super::readiness::Projection::of(self);
        if self
            .published_projection
            .as_ref()
            .is_some_and(|previous| previous.active_gate_changed(&projection))
        {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        if attention_changed || self.published_projection.as_ref() != Some(&projection) {
            self.published_projection = Some(projection);
            let session = &self.host.session;
            session
                .ownership
                .store
                .publish_chat_change(&session.workspace.identity);
        }
    }

    /// Publish spend changes since `before` so frontends write the spend sidecar from snapshots,
    /// catching mid-turn provider stops whose charge no caller reports separately.
    fn publish_spend_change(&mut self, before: &ChatSpend) {
        if self.core.spend != *before {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }

    fn advance(&mut self) {
        // Before anything else this tick: an archived chat loses its VM
        // whatever its agent is in the middle of.
        self.poll_subagent_limit();
        self.advance_vm();
        self.poll_soak_consent();
        self.poll_flake_gate(false);
        self.poll_diagnostic_portal();
        self.poll_prepare_chat_portal();
        self.release_abandoned_handover_preparation();
        self.release_abandoned_retarget_preparation();
        self.restore_transcript_durability_if_due();
        self.freeze_poisoned_transcript();
        // Even while transcript recovery freezes mutations, answer blocking portal/tool clients
        // immediately with that refusal instead of making them wait for their transport deadline.
        if self.transcript_durability_frozen {
            self.poll_picture_portal();
            self.poll_flake_declarations();
            self.poll_question_tools();
            self.poll_worktree_openings();
            self.refuse_landing_park_requests("This chat's transcript is waiting to recover.");
            self.refuse_restart_park_requests("This chat's transcript is waiting to recover.");
            self.refuse_release_check_park_requests(
                "This chat's transcript is waiting to recover.",
            );
        }
        if !self.transcript_durability_frozen {
            self.poll_suspension();
            // After the waits, so what it hands the agent wakes a wait that
            // has finished parking rather than one still on its way there.
            self.advance_question_routing();
            self.poll_children();
            // After the gate wait, which carries the restart itself when this
            // chat was parked on one.
            self.poll_restart_notice();
            self.poll_checkout_warning();
            // Last of the things that write to a resting agent, so a reminder
            // never stands in front of something with more to say.
            self.watch_keep_going();
            if self.poll_gate_lifecycle() {
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            self.freeze_poisoned_transcript();
        }
        if !self.transcript_durability_frozen {
            if self.poll_automatic_protocol_sync_result() {
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            self.freeze_poisoned_transcript();
        }
        if !self.transcript_durability_frozen {
            // Run before the provider poll below: a scripted first turn stands in for a provider
            // and either finishes idle or fails and starts the model that this tick's provider poll
            // must find.
            if self.advance_scripted_turn() {
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            self.freeze_poisoned_transcript();
        }
        if !self.transcript_durability_frozen {
            if self.poll_workspace_observation_result() {
                self.revision = self.revision.wrapping_add(1).max(1);
                // What the chat owes the Flake Gate is measured against the
                // base just observed, and nothing else wakes this host for it.
                self.poll_flake_gate(true);
            }
            if self.note_classification_attention() {
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            self.freeze_poisoned_transcript();
            // Whatever the agent is doing: its tools read the list in the
            // middle of the turn that made a worktree's first commit.
            self.follow_asset_repository_list();
            if self
                .host
                .session
                .runner
                .as_ref()
                .is_none_or(|runner| runner.stream_ended || runner.client.stop_started())
            {
                let had_questions = self.core.questions.cards.iter().any(|card| {
                    matches!(
                        card.state,
                        crate::questions::QuestionState::Pending
                            | crate::questions::QuestionState::Sending
                    )
                });
                if had_questions {
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                if let Err(error) = self.core.questions.disconnect(None) {
                    self.core
                        .fail(format!("Could not close the agent’s questions: {error:#}"));
                }
            }
            if let Err(error) = self.core.record_question_history() {
                self.core
                    .fail(format!("Could not save the question history: {error:#}"));
            }
            let was_ready = matches!(self.core.status, ChatStatus::Ready);
            let provider_was_live = self
                .host
                .session
                .runner
                .as_ref()
                .is_some_and(|runner| !runner.stream_ended && !runner.termination_started());
            let subordinate_agents_before_poll = self.core.live_subordinate_agents;
            let pending_before_poll = self.host.session.durable_pending_message_count();
            let mut budget = AgentPollBudget::for_ui_turn();
            // Provider-blocking prompts (raw evidence, prepared chat, etc.) explain provider
            // silence; clarification requests grant no authority over protected ops, and
            // user-initiated attachments hold no provider so never explain silence.
            let blocked_on_consent = self.diagnostic_call_is_still_waiting()
                || self.pending_prepared_chat.is_some()
                || self.provider_parked()
                || self.suspension.pending_landing().is_some()
                || self.core.questions.blocks_watchdog();
            match self
                .host
                .session
                .poll_agent(&mut self.core, &mut budget, blocked_on_consent)
            {
                Ok(true) => self.revision = self.revision.wrapping_add(1).max(1),
                Ok(false) => {}
                Err(error) => {
                    self.core
                        .fail(format!("hosted provider poll failed: {error:#}"));
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
            }
            let provider_became_ready = !was_ready
                && matches!(self.core.status, ChatStatus::Ready)
                && self
                    .host
                    .session
                    .runner
                    .as_ref()
                    .is_some_and(|runner| !runner.stream_ended);
            if std::mem::take(&mut self.host.session.provider_starts_repeated) {
                self.core.upsert_system_notice(
                    "agent-restarts-repeated".to_owned(),
                    format!(
                        "This chat's agent was started {} times in the last {} minutes. Something \
                         may be waking it again and again without giving it anything new to do. \
                         The transcript shows what each start was for, and Stop keeps the chat \
                         stopped until you write to it.",
                        self.host.session.provider_starts.recent(),
                        crate::host::wake::REPEATED_STARTS_WINDOW.as_secs() / 60,
                    ),
                );
                self.revision = self.revision.wrapping_add(1).max(1);
            }
            if provider_became_ready {
                if let Some(started) = self.host.session.agent_startup_started_at.take() {
                    let _ = diagnostic_timing(format!(
                        "mutator_agent_ready chat={} elapsed_ms={}\n",
                        self.host.session.workspace.identity,
                        elapsed_milliseconds(started)
                    ));
                }
            }
            // A picture client blocks the provider operation that launched it.
            // Poll provider output first so text written before that operation
            // reaches the transcript before the separate picture bubble.
            self.poll_picture_portal();
            // A declaration's call blocks its turn the same way, and the text
            // the agent wrote before it stands before it.
            self.poll_flake_declarations();
            // So does a question tool's call.
            self.poll_question_tools();
            // So does an opening, which the agent waits on to work in it.
            self.poll_worktree_openings();
            self.freeze_poisoned_transcript();
            if !self.transcript_durability_frozen {
                let durable_progress =
                    self.host.session.durable_pending_message_count() < pending_before_poll;
                let provider_healthy = self
                    .host
                    .session
                    .runner
                    .as_ref()
                    .is_some_and(|runner| !runner.stream_ended)
                    && !matches!(
                        self.core.status,
                        ChatStatus::Connecting | ChatStatus::Failed(_)
                    );
                self.provider_recovery_retry.observe_health(
                    seeddesk_core::clock::behaviour(),
                    provider_healthy,
                    durable_progress,
                );
                // In the very tick that observed the provider end, and before
                // anything below reads the count to decide this chat is busy.
                if self.forget_dead_provider_work() {
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                if provider_was_live
                    && self
                        .host
                        .session
                        .runner
                        .as_ref()
                        .is_some_and(|runner| runner.stream_ended && !runner.termination_started())
                {
                    self.cancel_unparked_gate_for_dead_provider();
                }
                // After the dead-provider check, so a phantom count never
                // starts a quiet spell, and before the observation retry
                // below, which is what an overdue spell unblocks.
                if self.observe_background_quiescence() {
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                // If a collaboration child is announced after the root turn reaches Ready, raise
                // the post-work workspace barrier so queued input and candidate offers cannot rely
                // on a pre-child observation.
                if subordinate_agents_before_poll == 0 && self.core.live_subordinate_agents > 0 {
                    self.request_workspace_observation(true);
                }
                if !was_ready && matches!(self.core.status, ChatStatus::Ready) {
                    self.request_workspace_observation(true);
                }
                if self.refresh_before_dispatch && self.workspace_observation_pending.is_none() {
                    self.request_workspace_observation(true);
                }
                if self.recover_pending_provider_if_due() {
                    self.revision = self.revision.wrapping_add(1).max(1);
                }
                self.freeze_poisoned_transcript();
                if !self.transcript_durability_frozen
                    && !self.provider_parked()
                    && !self.subagent_restart_fencing()
                    && !self.post_turn_barrier_holds_messages()
                    && self.automatic_sync_pending.is_none()
                    // Resumed providers can announce Ready before this tick consumes IPC's newest
                    // merge stage; keep provider-limit outbox entries on the post-IPC path where
                    // capacity and that stage are fenced together.
                    && self.core.usage_limit.is_none()
                {
                    match self.host.session.dispatch_waiting_message(&mut self.core) {
                        Ok(true) => self.revision = self.revision.wrapping_add(1).max(1),
                        Ok(false) => {}
                        Err(error) => {
                            self.core.fail(format!(
                                "hosted durable message delivery failed and remains queued: {error:#}"
                            ));
                            self.revision = self.revision.wrapping_add(1).max(1);
                        }
                    }
                    self.freeze_poisoned_transcript();
                }
            }
        }
        self.refresh_preview_liveness();
        for _ in 0..MAX_CHAT_HOST_REQUESTS_PER_TICK {
            match self.ipc.requests.try_recv() {
                Ok(request) => {
                    let started = seeddesk_core::clock::measurement();
                    let queue_elapsed = started.saturating_duration_since(request.queued_at);
                    let response = self.answer_ipc(&request.request);
                    self.freeze_poisoned_transcript();
                    let accepted = response.ok;
                    let replied = request.reply.try_send(response).is_ok();
                    if matches!(
                        request.request.command,
                        crate::ChatHostWireCommand::Submit { .. }
                    ) {
                        let _ = diagnostic_line(format!(
                            "mutator_host_submit_timing chat={} request={} queue_us={} handle_us={} ok={} reply_listening={}\n",
                            self.host.session.workspace.identity,
                            request.request.request_id,
                            queue_elapsed.as_micros(),
                            seeddesk_core::clock::measured_since(started).as_micros(),
                            accepted,
                            replied,
                        ));
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if !self.transcript_durability_frozen && self.poll_codex_account_recovery() {
            self.revision = self.revision.wrapping_add(1).max(1);
            self.freeze_poisoned_transcript();
        }
        if !self.transcript_durability_frozen && self.poll_gemini_account_recovery() {
            self.revision = self.revision.wrapping_add(1).max(1);
            self.freeze_poisoned_transcript();
        }
        if !self.transcript_durability_frozen && self.poll_usage_limit() {
            self.revision = self.revision.wrapping_add(1).max(1);
            self.freeze_poisoned_transcript();
        }
        if !self.transcript_durability_frozen && self.automatic_sync_pending.is_none() {
            self.schedule_automatic_protocol_sync_if_needed();
            self.freeze_poisoned_transcript();
        }
        if self.transcript_durability_frozen {
            return;
        }
        let transcript_sync_error = self
            .core
            .recorder
            .as_mut()
            .and_then(|recorder| recorder.sync_pending_if_due().err());
        if transcript_sync_error.is_some() {
            debug_assert!(self.core.transcript_durability_problem().is_some());
            self.freeze_poisoned_transcript();
        }
    }

    /// Expire an abandoned mixed-provider handover preparation after its renewable request
    /// deadline, killing and reaping the retained child first so expiration never bypasses the
    /// process fence.
    pub fn release_abandoned_handover_preparation(&mut self) -> bool {
        let now = crate::host::wire::REQUEST_LIFETIME.wall_unix_millis();
        if !self
            .handover_preparation
            .as_ref()
            .is_some_and(|preparation| preparation.deadline_unix_ms <= now)
        {
            return false;
        }
        let already_stopping = self
            .host
            .session
            .runner
            .as_ref()
            .is_none_or(AgentRunner::termination_started);
        if let Some(runner) = self.host.session.runner.as_mut() {
            runner.terminate(&mut self.core);
        }
        if !already_stopping {
            return true;
        }
        match self.host.session.poll_terminated_runner() {
            Ok(false) => true,
            Ok(true) => {
                self.handover_preparation = None;
                self.revision = self.revision.wrapping_add(1).max(1);
                let _ = diagnostic_line(format!(
                    "mutator_chat_handover_abandoned chat={}\n",
                    self.host.session.workspace.identity
                ));
                true
            }
            Err(error) => {
                if let Some(preparation) = self.handover_preparation.as_mut() {
                    preparation.deadline_unix_ms = now.saturating_add(
                        u64::try_from(SHARED_SUBMISSION_RETRY_MAX.as_millis()).unwrap_or(u64::MAX),
                    );
                }
                let _ = diagnostic_line(format!(
                    "mutator_chat_handover_abandon_reap_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                true
            }
        }
    }

    /// Release an abandoned unstarted model-retarget fence only after the old process tree is gone;
    /// if an uncertain transcript sync already exposed the transition record, that recovery fence
    /// remains authoritative.
    fn release_abandoned_retarget_preparation(&mut self) -> bool {
        let now = crate::host::wire::REQUEST_LIFETIME.wall_unix_millis();
        if !self
            .retarget_preparation
            .as_ref()
            .is_some_and(|preparation| preparation.deadline_unix_ms <= now)
        {
            return false;
        }
        let already_stopping = self
            .host
            .session
            .runner
            .as_ref()
            .is_none_or(AgentRunner::termination_started);
        if let Some(runner) = self.host.session.runner.as_mut() {
            runner.terminate(&mut self.core);
        }
        if !already_stopping {
            return true;
        }
        match self.host.session.poll_terminated_runner() {
            Ok(false) => true,
            Ok(true) => {
                self.retarget_preparation = None;
                self.revision = self.revision.wrapping_add(1).max(1);
                let _ = diagnostic_line(format!(
                    "mutator_chat_retarget_abandoned chat={}\n",
                    self.host.session.workspace.identity
                ));
                true
            }
            Err(error) => {
                if let Some(preparation) = self.retarget_preparation.as_mut() {
                    preparation.deadline_unix_ms = now.saturating_add(
                        u64::try_from(SHARED_SUBMISSION_RETRY_MAX.as_millis()).unwrap_or(u64::MAX),
                    );
                }
                let _ = diagnostic_line(format!(
                    "mutator_chat_retarget_abandon_reap_failed chat={} reason={}\n",
                    self.host.session.workspace.identity,
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                true
            }
        }
    }

    /// Stop at the first transcript append with uncertain crash durability (`record` can poison
    /// during immediate User/Final/System appends, not just heartbeat sync); every host mutation
    /// boundary must call this first.
    pub fn freeze_poisoned_transcript(&mut self) -> bool {
        if self.transcript_durability_frozen {
            return true;
        }
        let Some(problem) = self.core.transcript_durability_problem().map(str::to_owned) else {
            return false;
        };
        let _ = diagnostic_line(format!(
            "mutator_chat_host_transcript_sync_failed chat={} reason={}\n",
            self.host.session.workspace.identity,
            serde_json::to_string(&problem).unwrap_or_default()
        ));
        // A complete record may already be visible but not proven durable,
        // or a partial append rollback may itself be uncertain. Freeze the
        // provider tree and reject later mutations until a validated reopen.
        if let Some(mut runner) = self.host.session.runner.take() {
            runner.terminate(&mut self.core);
            // Retain the durable outbox projection while frozen. Recovery
            // reloads this exact queue from its sidecar after the reopen.
            self.host.session.runner = Some(runner);
        }
        self.core.status = ChatStatus::Failed(format!(
            "durable history is uncertain: {problem}; the provider was stopped"
        ));
        self.transcript_durability_frozen = true;
        self.transcript_recovery_retry
            .failed(seeddesk_core::clock::behaviour());
        self.revision = self.revision.wrapping_add(1).max(1);
        true
    }

    /// Reopen and validate a poisoned transcript before any provider, worktree, or IPC mutation: a
    /// failed `sync_data` leaves a complete line visible yet unpersisted, so only `open_recorder`'s
    /// full validation and sync fence may thaw it.
    pub fn restore_transcript_durability_if_due(&mut self) -> bool {
        if !self.transcript_durability_frozen {
            return true;
        }
        let now = seeddesk_core::clock::behaviour();
        if !self.transcript_recovery_retry.ready(now) {
            return false;
        }
        drop(self.core.recorder.take());
        match self
            .host
            .session
            .ownership
            .store
            .open_recorder(&self.host.session.workspace.identity)
        {
            Ok(recorder) => {
                self.core.recorder = Some(recorder);
                self.transcript_durability_frozen = false;
                self.transcript_recovery_retry.reset();
                // If transcript poison stopped a mixed chat's last model after a handover already
                // left the durable outbox, nothing remains for recovery to replay; discard the
                // fenced dead process projection so a new model can take the turn.
                self.host
                    .session
                    .restore_idle_mixed_after_transcript_recovery(&mut self.core);
                self.revision = self.revision.wrapping_add(1).max(1);
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_transcript_recovered chat={}\n",
                    self.host.session.workspace.identity
                ));
                true
            }
            Err(error) => {
                let delay = self.transcript_recovery_retry.failed(now);
                let _ = diagnostic_line(format!(
                    "mutator_chat_host_transcript_recovery_deferred chat={} retry_ms={} reason={}\n",
                    self.host.session.workspace.identity,
                    delay.as_millis(),
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                false
            }
        }
    }

    pub fn provider_turn_epoch(&self) -> u64 {
        self.host
            .session
            .runner
            .as_ref()
            .map_or(0, |runner| runner.turn_epoch)
    }

    pub fn refresh_preview_liveness(&mut self) {
        while let Ok(result) = self.preview_probe_receiver.try_recv() {
            let pending_matches = self.preview_probe_pending.as_ref().is_some_and(
                |(candidate_id, activation_token)| {
                    result.chat_identity == self.host.session.workspace.identity
                        && result.candidate_id == *candidate_id
                        && result.activation_token == *activation_token
                },
            );
            if pending_matches {
                self.preview_probe_pending = None;
            }
            let Some(candidate) = self.host.session.candidate.as_mut() else {
                continue;
            };
            if !pending_matches
                || candidate.candidate_id.as_deref() != Some(&result.candidate_id)
                || candidate.activation_token.as_deref() != Some(&result.activation_token)
                || !candidate_claims_active_preview(candidate)
            {
                continue;
            }
            if matches!(result.response, Ok(PreviewActivationProbe::Inactive)) {
                release_preview_activation(candidate);
                self.revision = self.revision.wrapping_add(1).max(1);
            }
        }
        let now = seeddesk_core::clock::behaviour();
        if now < self.next_preview_liveness_check || self.preview_probe_pending.is_some() {
            return;
        }
        self.next_preview_liveness_check = now + PREVIEW_LIVENESS_INTERVAL;
        let Some(candidate) = self.host.session.candidate.as_mut() else {
            return;
        };
        if !candidate_claims_active_preview(candidate) {
            return;
        }
        let (Some(candidate_id), Some(activation_token)) = (
            candidate.candidate_id.clone(),
            candidate.activation_token.clone(),
        ) else {
            release_preview_activation(candidate);
            self.revision = self.revision.wrapping_add(1).max(1);
            return;
        };
        let identity = self.host.session.workspace.identity.clone();
        match spawn_preview_probe(
            identity.clone(),
            candidate_id.clone(),
            activation_token.clone(),
            self.preview_probe_sender.clone(),
        ) {
            Ok(()) => {
                self.preview_probe_pending = Some((candidate_id, activation_token));
            }
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_preview_probe_start_failed chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
            }
        }
    }

    pub fn ready_to_exit(&mut self) -> Result<bool> {
        // On Stop, invalidate the VM lease, shut down and reap QEMU before freeing the slot; if
        // this host dies earlier, the durable record and the kernel's parent-death signal ensure
        // cleanup.
        if self.shutdown_requested_at.is_some() {
            let released = self.vm.release(vm_lease::VmRelease::HostShutdown);
            self.stop_vm_worker();
            if let Some(authority) = released.filter(|_| self.vm_worker.is_none()) {
                let _ = self.vm.note_stopped(authority);
                self.vm_artifact_guard = None;
            }
            self.publish_vm_authority();
        }
        // Going dormant is not a reason to take a person's VM away. A chat
        // whose agent has finished keeps its host for exactly as long as that
        // person's VM stands, because the VM is the host's to own.
        if self.vm.run().is_some() {
            self.advance_vm();
            return Ok(false);
        }
        let recovery_fences_clear = !self.transcript_durability_frozen
            && self.workspace_observation_pending.is_none()
            && self.automatic_sync_pending.is_none()
            && self.retarget_preparation.is_none();
        let provider_must_exit = self.shutdown_requested_at.is_some()
            || self.diagnostic_transaction_needs_the_provider_gone()
            || self.prepared_chat_transaction_needs_the_provider_gone()
            || self.host.session.terminal_single_agent_host();
        if recovery_fences_clear && provider_must_exit {
            let already_stopping = self
                .host
                .session
                .runner
                .as_ref()
                .is_none_or(AgentRunner::termination_started);
            let spend = self.core.spend.clone();
            if let Some(runner) = self.host.session.runner.as_mut() {
                runner.terminate(&mut self.core);
            }
            self.publish_spend_change(&spend);
            if !already_stopping {
                return Ok(false);
            }
            if !self.host.session.poll_terminated_runner()? {
                return Ok(false);
            }
        }
        let ready = recovery_fences_clear
            && if let Some(requested_at) = self.shutdown_requested_at {
                seeddesk_core::clock::behaviour_since(requested_at) >= Duration::from_millis(250)
                    && self
                        .host
                        .session
                        .runner
                        .as_ref()
                        .is_none_or(|runner| runner.stream_ended)
            } else {
                self.pending_diagnostic.is_none()
                    && self.pending_prepared_chat.is_none()
                    && self.pending_soak.is_none()
                    // Hold the host while `provider_parked()`: parking already reaped the provider,
                    // so otherwise the host exits within one tick of the gate finishing before
                    // reporting the result, leaving a durable record misread as a restart (bounded
                    // by wake).
                    && !self.provider_parked()
                    // Hold the host during landing/restart waits because window reports only reach
                    // a running host, and during `pending_landing` because it holds its caller's
                    // turn until answered or stopped.
                    && self.suspension.landing().is_none()
                    && self.suspension.restart().is_none()
                    && self.suspension.pending_landing().is_none()
                    // A question of its own only a running host shows a
                    // window, and anything of its on the way to another
                    // chat only a running host's snapshot carries.
                    && !self.question_routing_holds_the_host()
                    // Hold the host during a provider wait: moving a chat to an account with room
                    // ends the old provider first, passing all other exit checks in the gap before
                    // continuation.
                    && !self.provider_wait_holds_the_host()
                    && !self.provider_queue_recovery_needed
                    && self.host.session.terminal_single_agent_host()
                    && self.host.session.durable_pending_message_count() == 0
                    && self.core.background_tasks == 0
                    && self.core.live_subordinate_agents == 0
                    && !self.host.session.build_broker.build_in_progress()
                    && !self.has_owed_gate_completion()
            };
        if !ready {
            return Ok(false);
        }
        if self.shutdown_finalized {
            return Ok(true);
        }
        let now = seeddesk_core::clock::behaviour();
        match attempt_owner_release(&mut self.owner_release_retry, now, || {
            durably_release_chat_owner(
                &self.host.session.ownership.store,
                &self.host.session.workspace.identity,
                &self.owner,
            )
        }) {
            OwnerReleaseAttempt::Waiting => Ok(false),
            OwnerReleaseAttempt::Released => {
                self.shutdown_finalized = true;
                Ok(true)
            }
            OwnerReleaseAttempt::Failed { report, error } => {
                if report {
                    let _ = diagnostic_line(format!(
                        "mutator_chat_host_owner_release_deferred chat={} reason={}\n",
                        self.host.session.workspace.identity,
                        serde_json::to_string(&error).unwrap_or_default()
                    ));
                }
                Ok(false)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttentionInputs {
    agent_running: bool,
    provider_parked: bool,
    messages_queued: bool,
    waits_for_provider: bool,
    submission_fenced: bool,
    questions_for_person: usize,
    trusted_card: bool,
    awaits_reports: bool,
}

#[cfg(test)]
mod tests {
    use crate::questions::{Question, QuestionCard};
    use crate::tests_prelude::*;

    const EPOCH: &str = "98989898-7676-4545-8323-101010101010";
    const NONCE: &str = "0f1e2d3c4b5a69780f1e2d3c4b5a6978";

    /// Publishes immediately when a turn comes to rest or its post-turn barrier drops so unread
    /// waiting chats surface at once instead of waiting on long-list background rotation.
    #[test]
    fn a_turn_coming_to_rest_tells_every_window_to_ask_its_host_again() {
        let (_temporary, host, chat) = test_hosted_single_chat(981);
        let identity = host.session.workspace.identity.clone();
        let store = host.session.ownership.store.clone();
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-981-attention.sock");
        // The turn has ended with the provider's last reports still counted,
        // though the process that made them is gone. The post-turn barrier
        // stands, and the observation it waits for is out.
        runtime.core.status = ChatStatus::Ready;
        runtime.core.background_tasks = 1;
        runtime.core.live_subordinate_agents = 1;
        runtime.refresh_before_dispatch = true;
        let pending = HostWorkspaceObservationPending {
            serial: 97,
            workspace_epoch: runtime.host.session.workspace_observation_epoch,
            provider_turn_epoch: runtime.provider_turn_epoch(),
            required_before_dispatch: true,
        };
        runtime.workspace_observation_pending = Some(pending);
        assert!(runtime.host.session.runner.is_none());
        let _ = store.take_chat_changes();

        runtime.tick();

        assert_eq!(
            (
                runtime.core.background_tasks,
                runtime.core.live_subordinate_agents
            ),
            (0, 0),
            "the fixture's chat must come to rest in this tick"
        );
        assert_eq!(
            store.take_chat_changes(),
            vec![identity.clone()],
            "a chat that came to rest must not wait for a window's rotation to be seen"
        );

        runtime.tick();
        assert!(
            store.take_chat_changes().is_empty(),
            "a tick that changes nothing the attention sign reads tells no window anything"
        );

        runtime
            .workspace_observation_sender
            .send(WorkspaceObservationResult {
                spend_observation: None,
                serial: pending.serial,
                chat_identity: identity.clone(),
                workspace_path: runtime.host.session.workspace.path.clone(),
                workspace_epoch: Some(pending.workspace_epoch),
                outcome: Ok(WorkspaceObservation::Local {
                    assessment: Box::new(runtime.host.session.workspace_assessment.clone()),
                    build_input_stamp: runtime.host.session.build_input_stamp.clone(),
                    build_readiness: runtime.host.session.build_readiness,
                    build_state_revision: runtime.host.session.build_state_revision,
                    incoming_merge_forecast: None,
                }),
                settled: true,
                checkout_departures: None,
            })
            .unwrap();
        runtime.tick();

        assert!(!runtime.refresh_before_dispatch);
        assert_eq!(
            store.take_chat_changes(),
            vec![identity],
            "the barrier coming down settles what the finished turn may merge"
        );
    }

    /// A Pi model switch changes what the Settings card shows. It touches no
    /// transcript, workspace or attention state, so the projection notice is
    /// what tells windows to ask the host for the confirmed model.
    #[test]
    fn a_pi_model_change_publishes_a_chat_change_notice() {
        let pi_model = AgentModel::ALL
            .into_iter()
            .find(|model| model.backend() == Some(Backend::Pi))
            .expect("Pi model is catalogued");
        let (_temporary, host, chat) = test_hosted_single_chat_for(983, pi_model);
        let identity = host.session.workspace.identity.clone();
        let store = host.session.ownership.store.clone();
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-983-pi-model.sock");
        let first = crate::agents::PiModel {
            provider: "seeddesk-local".to_owned(),
            id: "seeddesk-local-model".to_owned(),
            name: "SeedDesk Local Model".to_owned(),
        };
        let second = crate::agents::PiModel {
            provider: "seeddesk-local".to_owned(),
            id: "seeddesk-local-model-two".to_owned(),
            name: "SeedDesk Local Model Two".to_owned(),
        };
        runtime.host.session.runner = Some(
            crate::host::runtime::test_support::test_pi_runner_with_models(
                runtime.core.agent,
                &identity,
                first.clone(),
                vec![first, second.clone()],
            ),
        );
        runtime.tick();
        let _ = store.take_chat_changes();

        let crate::AgentClient::Pi(client) = &mut runtime
            .host
            .session
            .runner
            .as_mut()
            .expect("the Pi runner")
            .client
        else {
            unreachable!("the test installed Pi")
        };
        client.test_set_current_model(second);
        runtime.tick();
        assert_eq!(
            store.take_chat_changes(),
            vec![identity],
            "the confirmed Pi model changed, so windows must ask the host again"
        );
    }

    /// Guards against polling storms: turns churn between waiting, streaming, and stalled as often
    /// as the provider speaks, so publishing those would force every window to query every working
    /// chat's host.
    #[test]
    fn only_a_change_in_what_the_attention_sign_acts_on_is_published() {
        let (_temporary, host, chat) = test_hosted_single_chat(982);
        let mut runtime = test_chat_host_runtime(host, chat, EPOCH, NONCE, "i-982-attention.sock");
        runtime.core.status = ChatStatus::Waiting;
        let working = runtime.attention_inputs();
        runtime.core.status = ChatStatus::Streaming;
        assert_eq!(runtime.attention_inputs(), working);
        runtime.core.status = ChatStatus::Stalled;
        assert_eq!(runtime.attention_inputs(), working);
        runtime.core.status = ChatStatus::Ready;
        runtime.core.background_tasks = 1;
        assert_eq!(
            runtime.attention_inputs(),
            working,
            "a turn that ended with background work running has not come to rest"
        );
        runtime.core.background_tasks = 2;
        assert_eq!(runtime.attention_inputs(), working);

        runtime.core.background_tasks = 0;
        let resting = runtime.attention_inputs();
        assert_ne!(
            resting, working,
            "a chat at rest is what the sign waits for"
        );

        let question = |holder: Option<&str>| {
            QuestionCard::asked_with_tool(
                vec![Question {
                    id: "q1".to_owned(),
                    header: String::new(),
                    text: "Keep the existing coverage?".to_owned(),
                    options: Vec::new(),
                }],
                false,
                holder.map(str::to_owned),
            )
            .unwrap()
        };
        runtime
            .core
            .questions
            .cards
            .push(question(Some(&"a".repeat(32))));
        assert_eq!(
            runtime.attention_inputs(),
            resting,
            "a question another chat holds first asks nothing of the person yet"
        );
        runtime.core.questions.cards.push(question(None));
        assert_ne!(
            runtime.attention_inputs(),
            resting,
            "a question for the person is"
        );
    }
}
